use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use schemars::JsonSchema;
use serde::Serialize;
use tokio::time::Instant;

use super::{ApiError, CartServer};
use crate::types::{DEFAULT_UNIT, Order, OrderItemView};

type Items = BTreeMap<String, Option<(String, u16)>>;

pub(super) struct Delivered {
    id: String,
    store: String,
    created: Option<String>,
    fetched: Instant,
    items: Items,
}

impl Delivered {
    pub(super) fn eans(&self) -> impl Iterator<Item = &str> {
        self.items.keys().map(String::as_str)
    }

    fn from_order(order: Order) -> Self {
        let mut items = Items::new();
        for line in order.items {
            let local = line
                .raw_product
                .as_ref()
                .and_then(|p| p.store.as_ref())
                .is_some_and(|s| s.is_local);
            let item = OrderItemView::from(line);
            let qty = item.amount;
            let valid = item.unit == DEFAULT_UNIT
                && !local
                && !item.name.trim().is_empty()
                && !item.ean.is_empty()
                && item.ean.bytes().all(|b| b.is_ascii_digit())
                && (1.0..=999.0).contains(&qty)
                && qty.fract() == 0.0;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "Whole pieces in 1..=999 only."
            )]
            let amount = valid.then_some((item.name, qty as u16));
            // Duplicate lines can represent substitutions. Count the order once but omit its quantity.
            items
                .entry(item.ean)
                .and_modify(|v| *v = None)
                .or_insert(amount);
        }
        Self {
            id: order.order_id,
            store: order.store_id,
            created: order.created_at,
            fetched: Instant::now(),
            items,
        }
    }

    fn matches(&self, order: &Order) -> bool {
        self.id == order.order_id
            && self.store == order.store_id
            && self.created.is_some()
            && self.created == order.created_at
            && self.fetched.elapsed() < Duration::from_secs(900)
    }
}

impl CartServer {
    pub(super) async fn delivered(&self, store: &str) -> Result<Vec<Arc<Delivered>>, ApiError> {
        let history = self.history();
        // Re-authorize every read against the current account before reusing any details.
        let page = history.list(0, Some(12)).await?;
        let mut seen = HashSet::new();
        let mut orders = Vec::new();
        for summary in page
            .data
            .iter()
            .filter(|o| {
                o.store_id == store
                    && o.order_status.as_deref() == Some("ORDER_DELIVERED")
                    && !o.order_id.trim().is_empty()
                    && seen.insert(&o.order_id)
            })
            .take(5)
        {
            let cached = self
                .recent
                .lock()
                .await
                .iter()
                .find(|r| r.matches(summary))
                .map(Arc::clone);
            if let Some(order) = cached {
                orders.push(order);
                continue;
            }
            let detail = history.order(&summary.order_id).await?;
            if detail.order_id != summary.order_id
                || detail.store_id != store
                || detail.order_status.as_deref() != Some("ORDER_DELIVERED")
            {
                return Err(ApiError::InvalidRequest(
                    "Order details changed. Retry the history lookup.".into(),
                ));
            }
            orders.push(Arc::new(Delivered::from_order(detail)));
        }
        self.recent.lock().await.clone_from(&orders);
        Ok(orders)
    }
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Recurring {
    delivered_orders_checked: usize,
    products: Vec<Frequent>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Frequent {
    ean: String,
    name: String,
    orders: usize,
    orders_since_last: usize,
    typical_pieces: u16,
}

pub(super) fn summarize(orders: &[Arc<Delivered>]) -> Recurring {
    let mut groups = BTreeMap::new();
    for (index, order) in orders.iter().enumerate() {
        for (ean, entry) in &order.items {
            if let Some((name, qty)) = entry {
                groups
                    .entry(ean)
                    .or_insert_with(|| (name, index, Vec::new()))
                    .2
                    .push(*qty);
            }
        }
    }
    let mut products: Vec<_> = groups
        .into_iter()
        .filter(|(_, (_, _, q))| q.len() >= 3)
        .map(|(ean, (name, index, mut q))| {
            q.sort_unstable();
            Frequent {
                ean: ean.clone(),
                name: name.clone(),
                orders: q.len(),
                orders_since_last: index,
                typical_pieces: q[(q.len() - 1) / 2],
            }
        })
        .collect();
    products.sort_by_key(|p| (std::cmp::Reverse(p.orders), p.orders_since_last));
    Recurring {
        delivered_orders_checked: orders.len(),
        products,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample(id: usize, amount: u16) -> Order {
        serde_json::from_value(json!({"orderId":id.to_string(),"storeId":"N1","createdAt":"date",
            "items":[
                {"ean":"11","name":"Milk","amountInfo":{"amount":amount,"unit":"kpl"}},
                {"ean":"22","name":"Fruit","amountInfo":{"amount":1,"unit":"kg"}},
                {"ean":"33","name":"Bread","amountInfo":{"amount":1,"unit":"kpl"},"rawProduct":{"store":{"isLocal":true}}},
                {"ean":"44","name":"Tea","amountInfo":{"amount":1,"unit":"kpl"}},
                {"ean":"44","name":"Tea","amountInfo":{"amount":2,"unit":"kpl"}}
            ]})).unwrap()
    }

    #[test]
    fn only_repeated_unambiguous_pieces_get_a_typical_quantity() {
        let orders: Vec<_> = [0, 3, 1, 20, 2]
            .into_iter()
            .enumerate()
            .map(|(i, n)| Arc::new(Delivered::from_order(sample(i, n))))
            .collect();
        assert!(summarize(&orders[..3]).products.is_empty());
        let summary = summarize(&orders);
        assert_eq!(summary.products.len(), 1);
        let product = &summary.products[0];
        assert_eq!(product.ean, "11");
        assert_eq!(product.orders_since_last, 1);
        assert_eq!(product.orders, 4);
        assert_eq!(product.typical_pieces, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn cache_requires_fresh_matching_order_metadata() {
        let cached = Delivered::from_order(sample(1, 1));
        let mut summary = sample(1, 1);
        assert!(cached.matches(&summary));
        assert!(!cached.matches(&sample(2, 1)));
        summary.store_id = "N2".into();
        assert!(!cached.matches(&summary));
        summary.store_id = "N1".into();
        summary.created_at = None;
        assert!(!cached.matches(&summary));
        tokio::time::advance(Duration::from_secs(900)).await;
        assert!(!cached.matches(&sample(1, 1)));
    }
}
