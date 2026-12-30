//! The account's past web orders, read-only.
//!
//! The frontend also edits (`/kr-api/orders/{id}/edit`) and cancels
//! (`DELETE /kr-api/orders/{id}`) placed orders. Both change a placed order, so they stay
//! out of this crate along with checkout. Reordering goes through `set_cart_item` instead.

use crate::browser::catalog::{clamp_limit, percent_encode};
use crate::browser::session::{ApiError, KrApi};
use crate::types::{Order, OrderHistoryPage};

pub struct History<'a> {
    api: &'a dyn KrApi,
}

impl<'a> History<'a> {
    pub fn new(api: &'a dyn KrApi) -> Self {
        Self { api }
    }

    /// One page of orders, newest first. Takes no store id, though every order on the
    /// measured account came from one store.
    ///
    /// Measured live: `limit` is honoured (the frontend omits it and gets 20), and the
    /// response has no total, so a short page is the only end-of-list signal. An
    /// anonymous session surfaces as `AuthExpired`.
    pub async fn list(
        &self,
        offset: u32,
        limit: Option<u32>,
    ) -> Result<OrderHistoryPage, ApiError> {
        let limit = clamp_limit(limit);
        let path = format!("/kr-api/v2/shoppinghistory?offset={offset}&limit={limit}");
        let value = self.api.call("GET", &path, None).await?;
        let mut page: OrderHistoryPage = serde_json::from_value(value).map_err(|e| {
            ApiError::Other(anyhow::anyhow!("unexpected shoppinghistory shape: {e}"))
        })?;
        let returned = u32::try_from(page.data.len()).unwrap_or(u32::MAX);
        page.next_offset = (returned >= limit).then(|| offset.saturating_add(returned));
        Ok(page)
    }

    /// One order with its items.
    pub async fn order(&self, order_id: &str) -> Result<Order, ApiError> {
        let order_id = order_id.trim();
        if order_id.is_empty() {
            return Err(ApiError::InvalidRequest(
                "order_id must not be empty. Use list_orders to find one.".to_string(),
            ));
        }
        let path = format!("/kr-api/v2/shoppinghistory/{}", percent_encode(order_id));
        let value = match self.api.call("GET", &path, None).await {
            // Measured live: an id the account does not have is a bare 404 "Not Found".
            Err(ApiError::Api { status: 404, .. }) => {
                return Err(ApiError::InvalidRequest(format!(
                    "No order with id {order_id} on this account. Use list_orders to find one."
                )));
            }
            other => other?,
        };
        serde_json::from_value(value)
            .map_err(|e| ApiError::Other(anyhow::anyhow!("unexpected order shape: {e}")))
    }

    /// The newest order, or `None` if the account has never ordered online.
    pub async fn latest(&self) -> Result<Option<Order>, ApiError> {
        let page = self.list(0, Some(1)).await?;
        match page.data.into_iter().next() {
            Some(summary) => self.order(&summary.order_id).await.map(Some),
            None => Ok(None),
        }
    }
}
