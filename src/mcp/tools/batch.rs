use std::collections::{BTreeMap, HashSet};

use rmcp::schemars;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

use super::{CartServer, ToolFailure, delivery_time, to_tool_failure};
use crate::types::discounts::Pricing;
use crate::types::{AmountInfo, Basket, BasketEvent, DEFAULT_UNIT, NewItem, ProductSearchView};
use jiff::Timestamp;

#[derive(Deserialize, schemars::JsonSchema)]
pub struct Searches {
    pub store_id: Option<String>,
    pub queries: Vec<String>,
    pub use_history: Option<bool>,
    /// Include private `OmaPlussa` offers for the signed-in account.
    pub include_personal_offers: Option<bool>,
    /// Future RFC3339 delivery time with offset. Defaults to now.
    pub delivery_at: Option<String>,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct Matches {
    results: BTreeMap<String, ProductSearchView>,
    unfinished_queries: Vec<String>,
    delivered_orders_checked: Option<usize>,
    purchases_by_ean: BTreeMap<String, usize>,
    history_unavailable: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct Batch {
    pub store_id: Option<String>,
    pub items: Vec<Line>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct Line {
    ean: String,
    quantity: u16,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct Outcome {
    verified_eans: Vec<String>,
    unverified_eans: Vec<String>,
    stopped_reason: Option<String>,
}

impl CartServer {
    pub(super) async fn batch_search(&self, args: Searches) -> Result<Matches, ToolFailure> {
        let store = self.resolve_store(args.store_id)?;
        let at = delivery_time(args.delivery_at.as_deref())?;
        if !(1..=8).contains(&args.queries.len())
            || args.queries.iter().any(|q| q.trim().is_empty())
        {
            return Err(ToolFailure(
                "Supply 1 to 8 nonempty Finnish queries.".into(),
            ));
        }
        // Assist cancels the entire tool at 30 seconds, including transport time.
        let deadline = Instant::now() + Duration::from_secs(24);
        let mut results = BTreeMap::new();
        let mut unfinished_queries = Vec::new();
        let catalog = self.catalog();
        let mut queries = args.queries.iter().map(|q| q.trim());
        while let Some(query) = queries.next() {
            if results.contains_key(query) {
                continue;
            }
            match timeout_at(deadline, catalog.search_products(&store, query, Some(5))).await {
                Ok(Ok(found)) => {
                    results.insert(query.to_owned(), found);
                }
                Ok(Err(err)) if results.is_empty() => return Err(to_tool_failure(err)),
                _ => {
                    unfinished_queries.push(query.to_owned());
                    unfinished_queries.extend(
                        queries
                            .filter(|q| !results.contains_key(*q))
                            .map(str::to_owned),
                    );
                    break;
                }
            }
        }
        let (personal, unavailable) = self
            .lookup_personal(
                &store,
                args.include_personal_offers.unwrap_or(false),
                deadline,
            )
            .await;
        let pricing = Pricing {
            store: &store,
            at: at.unwrap_or_else(Timestamp::now),
            personal: &personal,
            quantity: 1,
        };
        let results = results
            .into_iter()
            .map(|(query, found)| {
                let mut view = pricing.search(found);
                view.personal_offers_unavailable = unavailable;
                (query, view)
            })
            .collect();
        let mut matches = Matches {
            results,
            unfinished_queries,
            delivered_orders_checked: None,
            purchases_by_ean: BTreeMap::new(),
            history_unavailable: false,
        };
        if args.use_history.unwrap_or(false) {
            if !matches.unfinished_queries.is_empty() {
                matches.history_unavailable = true;
                return Ok(matches);
            }
            match timeout_at(deadline, self.count_purchases(&store, &matches.results)).await {
                Ok(Ok((n, counts))) => {
                    matches.delivered_orders_checked = Some(n);
                    matches.purchases_by_ean = counts;
                }
                _ => matches.history_unavailable = true,
            }
        }
        Ok(matches)
    }

    async fn count_purchases(
        &self,
        store: &str,
        results: &BTreeMap<String, ProductSearchView>,
    ) -> Result<(usize, BTreeMap<String, usize>), crate::browser::session::ApiError> {
        let candidates: HashSet<_> = results
            .values()
            .flat_map(|r| &r.results)
            .filter(|p| p.is_available)
            .map(|p| p.ean.as_str())
            .collect();
        if candidates.is_empty() {
            return Ok((0, BTreeMap::new()));
        }
        let history = self.history();
        let page = history.list(0, Some(12)).await?;
        let mut counts = BTreeMap::new();
        let mut n = 0;
        for order in page
            .data
            .iter()
            .filter(|o| o.store_id == store && o.order_status.as_deref() == Some("ORDER_DELIVERED"))
            .take(5)
        {
            let detail = history.order(&order.order_id).await?;
            let mut seen = HashSet::new();
            for item in &detail.items {
                if candidates.contains(item.ean.as_str()) && seen.insert(&item.ean) {
                    *counts.entry(item.ean.clone()).or_default() += 1;
                }
            }
            n += 1;
        }
        Ok((n, counts))
    }

    async fn validate_packages(&self, store: &str, lines: &[Line]) -> Result<(), ToolFailure> {
        let catalog = self.catalog();
        for line in lines {
            let response = catalog
                .search_products(store, &line.ean, Some(5))
                .await
                .map_err(to_tool_failure)?;
            let mut hits = response
                .result
                .iter()
                .filter(|hit| hit.product.ean == line.ean);
            if !hits
                .next()
                .is_some_and(|hit| hit.product.is_packaged_at(store))
                || hits.next().is_some()
            {
                return Err(ToolFailure(format!(
                    "Cannot confirm {} as an available non-local piece product at {store}. No changes made.",
                    line.ean
                )));
            }
        }
        Ok(())
    }

    pub(super) async fn batch_add(&self, args: Batch) -> Result<Outcome, ToolFailure> {
        let store = self.resolve_store(args.store_id)?;
        let mut seen = HashSet::new();
        if !(1..=6).contains(&args.items.len())
            || args.items.iter().any(|line| {
                !(1..=999).contains(&line.quantity)
                    || !matches!(line.ean.len(), 8 | 12..=14)
                    || !line.ean.bytes().all(|b| b.is_ascii_digit())
                    || !seen.insert(&line.ean)
            })
        {
            return Err(ToolFailure(
                "Use 1 to 6 distinct numeric EANs and positive whole package totals up to 999."
                    .into(),
            ));
        }
        tokio::time::timeout(
            Duration::from_secs(18),
            self.validate_packages(&store, &args.items),
        )
        .await
        .map_err(|_| {
            ToolFailure("Product checks timed out. No changes made. Try a smaller batch.".into())
        })??;
        let _guard = self.writes.lock().await;
        let cart = self.cart();
        let initial = cart.active(&store).await.map_err(to_tool_failure)?;
        if initial.store.as_ref().is_none_or(|s| s.id != store) || initial.id.is_empty() {
            return Err(ToolFailure(
                "Could not confirm the requested basket and store.".into(),
            ));
        }
        if initial.user_info.display().is_none() {
            return Err(ToolFailure(
                "Sign in before adding a shopping batch.".into(),
            ));
        }
        let events = plan(&initial, &args.items)?;
        if events.is_empty() {
            return Ok(Outcome {
                verified_eans: args.items.into_iter().map(|line| line.ean).collect(),
                unverified_eans: vec![],
                stopped_reason: None,
            });
        }
        let mut stopped_reason = apply_batch(&cart, &initial, &args.items, &events).await?;
        let after = cart.active(&store).await.map_err(|_| {
            ToolFailure("Batch may be partially applied. Read get_cart before retrying.".into())
        })?;
        check_identity(&initial, &after)?;
        if !unknown_additions(&initial, &after, &args.items).is_empty() {
            stopped_reason =
                Some("An unknown product remains in the cart. Inspect get_cart.".into());
        }
        let mut outcome = Outcome {
            verified_eans: vec![],
            unverified_eans: vec![],
            stopped_reason,
        };
        for line in args.items {
            if existing(&after, &line.ean).is_ok_and(|item| {
                item.is_some_and(|i| i.amount_info.amount >= f64::from(line.quantity))
            }) {
                outcome.verified_eans.push(line.ean);
            } else {
                outcome.unverified_eans.push(line.ean);
            }
        }
        if !outcome.unverified_eans.is_empty() && outcome.stopped_reason.is_none() {
            outcome.stopped_reason = Some("Cart did not reach all requested totals.".into());
        }
        Ok(outcome)
    }
}

fn check_identity(before: &Basket, after: &Basket) -> Result<(), ToolFailure> {
    if before.id != after.id
        || before.store.as_ref().map(|s| &s.id) != after.store.as_ref().map(|s| &s.id)
        || before.user_info.display() != after.user_info.display()
    {
        return Err(ToolFailure(
            "Basket changed. Cannot verify batch. Read get_cart before retrying.".into(),
        ));
    }
    Ok(())
}

async fn apply_batch(
    cart: &crate::browser::basket::Cart<'_>,
    initial: &Basket,
    lines: &[Line],
    events: &[BasketEvent],
) -> Result<Option<String>, ToolFailure> {
    let updated = match cart.apply(&initial.id, events).await {
        Ok(basket) => basket,
        // A lost response can still mean the server applied the whole batch.
        Err(err) => return Ok(Some(to_tool_failure(err).0)),
    };
    check_identity(initial, &updated)?;
    let undo = unknown_additions(initial, &updated, lines);
    if undo.is_empty() {
        return Ok(None);
    }
    if !cart.apply(&initial.id, &undo).await.is_ok_and(|clean| {
        check_identity(initial, &clean).is_ok()
            && unknown_additions(initial, &clean, lines).is_empty()
    }) {
        return Ok(Some(
            "Unknown product removal not confirmed. Inspect get_cart.".into(),
        ));
    }
    Ok(Some(
        "Unknown product in batch. Inspect unverified EANs.".into(),
    ))
}

fn existing<'a>(
    basket: &'a Basket,
    ean: &str,
) -> Result<Option<&'a crate::types::BasketItem>, String> {
    let mut items = basket.items.iter().filter(|item| item.ean == ean);
    let first = items.next();
    if items.next().is_some()
        || first
            .is_some_and(|item| !item.is_known_product() || item.amount_info.unit != DEFAULT_UNIT)
    {
        return Err(format!(
            "Ambiguous, unknown or non-piece cart item {ean}. Inspect get_cart."
        ));
    }
    Ok(first)
}

fn plan(basket: &Basket, lines: &[Line]) -> Result<Vec<BasketEvent>, ToolFailure> {
    let mut events = Vec::new();
    for line in lines {
        let value = AmountInfo {
            amount: f64::from(line.quantity),
            unit: DEFAULT_UNIT.into(),
        };
        match existing(basket, &line.ean).map_err(ToolFailure)? {
            Some(item) if item.amount_info.amount >= value.amount => {}
            Some(item) => events.push(BasketEvent::SetItemAmount {
                item_id: item.id.clone(),
                value,
            }),
            None => events.push(BasketEvent::AddItem {
                item: NewItem {
                    ean: line.ean.clone(),
                    amount_info: value,
                    local_store_id: None,
                    allow_substitutes: false,
                },
            }),
        }
    }
    Ok(events)
}

fn unknown_additions(before: &Basket, after: &Basket, lines: &[Line]) -> Vec<BasketEvent> {
    after
        .items
        .iter()
        .filter(|item| {
            !item.is_known_product()
                && !item.id.is_empty()
                && lines.iter().any(|line| line.ean == item.ean)
                && !before
                    .items
                    .iter()
                    .any(|old| old.id == item.id || old.ean == item.ean)
        })
        .map(|item| BasketEvent::RemoveItem {
            item_id: item.id.clone(),
        })
        .collect()
}
