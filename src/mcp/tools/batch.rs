use std::collections::{BTreeMap, HashSet};

use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

use super::{CartServer, ToolFailure, delivery_time, to_tool_failure};
use crate::browser::catalog::{Catalog, MAX_LIMIT};
use crate::browser::session::ApiError;
use crate::types::ProductSearchResponse;
use crate::types::details::ProductFacts;
use crate::types::discounts::Pricing;
use crate::types::{AmountInfo, Basket, BasketEvent, DEFAULT_UNIT, NewItem, ProductSearchView};
use jiff::Timestamp;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Search {
    pub store_id: Option<String>,
    #[schemars(length(min = 1, max = 8))]
    pub queries: Vec<SearchTerm>,
    /// Count purchases in up to five recent deliveries.
    pub use_history: Option<bool>,
    /// Check private `OmaPlussa` offers.
    pub include_personal_offers: Option<bool>,
    /// Future RFC3339 delivery time with offset. Defaults to now.
    pub delivery_at: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct SearchTerm {
    #[schemars(length(min = 1))]
    query: String,
    /// Default 10 for one search, 5 each for multiple.
    #[schemars(range(min = 1, max = 50))]
    limit: Option<u32>,
    /// Packages for bestDeal, default 1.
    #[schemars(range(min = 1, max = 999))]
    quantity: Option<u16>,
    /// Filter hits to offers. With quantity, require actual savings.
    offers_only: Option<bool>,
    /// Exact EAN only. Fetch ingredients, allergens, labels, origin and nutrition. Missing declarations are unknown.
    details: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Matches {
    results: BTreeMap<String, ProductSearchView>,
    unfinished_queries: Vec<String>,
    delivered_orders_checked: Option<usize>,
    purchases_by_ean: BTreeMap<String, usize>,
    history_unavailable: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub store_id: Option<String>,
    #[schemars(length(min = 1, max = 6))]
    pub items: Vec<Line>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct Line {
    #[schemars(regex(pattern = r"^([0-9]{8}|[0-9]{12,14})$"))]
    pub(super) ean: String,
    #[schemars(range(min = 1, max = 999))]
    pub(super) quantity: u16,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    verified_eans: Vec<String>,
    unverified_eans: Vec<String>,
    stopped_reason: Option<String>,
}

pub(super) fn valid_ean(ean: &str) -> bool {
    matches!(ean.len(), 8 | 12..=14) && ean.bytes().all(|b| b.is_ascii_digit())
}

pub(super) fn validate_lines(lines: &[Line], max: usize) -> Result<(), ToolFailure> {
    let mut seen = HashSet::new();
    if !(1..=max).contains(&lines.len())
        || lines.iter().any(|line| {
            !(1..=999).contains(&line.quantity) || !valid_ean(&line.ean) || !seen.insert(&line.ean)
        })
    {
        return Err(ToolFailure(format!(
            "Use 1 to {max} distinct numeric EANs and positive whole package totals up to 999."
        )));
    }
    Ok(())
}

impl SearchTerm {
    fn limit(&self, default: u32) -> u32 {
        self.limit.unwrap_or(if self.details == Some(true) {
            1
        } else {
            default
        })
    }

    async fn lookup(
        &self,
        catalog: &Catalog<'_>,
        store: &str,
        limit: u32,
    ) -> Result<(ProductSearchResponse, Option<ProductFacts>), ApiError> {
        let query = self.query.trim();
        if self.details == Some(true) {
            let (hit, attrs) = catalog.product(store, query).await?;
            let facts = ProductFacts::parse(&attrs, query).ok_or_else(|| {
                ApiError::InvalidRequest(format!("No verified product details for {query}."))
            })?;
            return Ok((
                ProductSearchResponse {
                    result: vec![hit],
                    total_hits: 1,
                },
                Some(facts),
            ));
        }
        let scan = if self.offers_only == Some(true) {
            MAX_LIMIT
        } else {
            limit
        };
        Ok((
            catalog.search_products(store, query, Some(scan)).await?,
            None,
        ))
    }

    async fn offers(
        &self,
        catalog: &Catalog<'_>,
        pricing: &Pricing<'_>,
        mut view: ProductSearchView,
        limit: usize,
        deadline: Instant,
    ) -> ProductSearchView {
        let mut seen = HashSet::new();
        let mut stable_total = true;
        let mut filter = |page: &mut ProductSearchView| {
            page.results.retain(|p| {
                if p.ean.is_empty() || !seen.insert(p.ean.clone()) {
                    return false;
                }
                if self.quantity.is_some() {
                    p.best_deal.is_some()
                } else {
                    !p.discounts.is_empty()
                }
            });
        };
        filter(&mut view);
        // Keep broad queries from exhausting the shared Assist deadline.
        for offset in [MAX_LIMIT, 2 * MAX_LIMIT] {
            if view.results.len() >= limit
                || view.scanned_hits != offset as usize
                || view.total_hits <= u64::from(offset)
            {
                break;
            }
            let next = catalog.product_page(pricing.store, self.query.trim(), offset, MAX_LIMIT);
            let Ok(Ok(found)) = timeout_at(deadline, next).await else {
                break;
            };
            stable_total &= found.total_hits == view.total_hits;
            let mut page = pricing.search(found);
            filter(&mut page);
            view.scanned_hits += page.scanned_hits;
            view.results.extend(page.results);
        }
        view.offers_exhaustive = Some(
            stable_total
                && seen.len() == view.scanned_hits
                && view.personal_offers_unavailable != Some(true)
                && view.scanned_hits as u64 == view.total_hits
                && view.results.len() <= limit,
        );
        view.results.truncate(limit);
        view
    }
}

impl CartServer {
    pub(super) async fn batch_search(&self, args: Search) -> Result<Matches, ToolFailure> {
        let store = self.resolve_store(args.store_id)?;
        let at = delivery_time(args.delivery_at.as_deref())?;
        if !(1..=8).contains(&args.queries.len())
            || args.queries.iter().any(|q| q.query.trim().is_empty())
        {
            return Err(ToolFailure(
                "Supply 1 to 8 Finnish queries. Queries must not be empty.".into(),
            ));
        }
        let default_limit = if args.queries.len() == 1 { 10 } else { 5 };
        let mut budget = 50;
        let mut seen = HashSet::new();
        for q in &args.queries {
            let limit = q.limit(default_limit);
            if !(1..=999).contains(&q.quantity.unwrap_or(1)) || !(1..=budget).contains(&limit) {
                return Err(ToolFailure(
                    "Use 1-999 packages and 1-50 hits per query, at most 50 hits in total.".into(),
                ));
            }
            if q.details == Some(true)
                && (!valid_ean(q.query.trim()) || q.offers_only == Some(true) || limit != 1)
            {
                return Err(ToolFailure(
                    "For details use one exact EAN per query, omit offers_only and limit.".into(),
                ));
            }
            if !seen.insert(q.query.trim()) {
                return Err(ToolFailure("Use distinct queries.".into()));
            }
            budget -= limit;
        }
        // Assist cancels the entire tool at 30 seconds, including transport time.
        let deadline = Instant::now() + Duration::from_secs(24);
        let mut pages = Vec::new();
        let mut unfinished_queries = Vec::new();
        let catalog = self.catalog();
        let mut queries = args.queries.iter();
        while let Some(q) = queries.next() {
            let query = q.query.trim();
            let limit = q.limit(default_limit);
            match timeout_at(deadline, q.lookup(&catalog, &store, limit)).await {
                Ok(Ok((found, facts))) => {
                    pages.push((query, found, facts, q, limit));
                }
                Ok(Err(err)) if pages.is_empty() => return Err(to_tool_failure(err)),
                _ => {
                    unfinished_queries.push(query.to_owned());
                    unfinished_queries.extend(queries.map(|q| q.query.trim().to_owned()));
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
        let at = at.unwrap_or_else(Timestamp::now);
        let mut results = BTreeMap::new();
        for (query, found, facts, q, limit) in pages {
            let pricing = Pricing {
                store: &store,
                at,
                personal: &personal,
                quantity: q.quantity.unwrap_or(1),
            };
            let mut view = pricing.search(found);
            view.details = facts;
            view.personal_offers_unavailable = unavailable;
            if q.offers_only == Some(true) {
                view = q
                    .offers(&catalog, &pricing, view, limit as usize, deadline)
                    .await;
            }
            results.insert(query.to_owned(), view);
        }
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
        let orders = self.delivered(store).await?;
        let mut counts = BTreeMap::new();
        for order in &orders {
            for ean in order.eans().filter(|ean| candidates.contains(ean)) {
                *counts.entry(ean.to_owned()).or_default() += 1;
            }
        }
        Ok((orders.len(), counts))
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
        validate_lines(&args.items, 6)?;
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
