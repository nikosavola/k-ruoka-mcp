//! The account's saved shopping lists (ostoslistat), read-only.

use std::collections::HashSet;

use crate::browser::catalog::percent_encode;
use crate::browser::session::{ApiError, KrApi};
use crate::types::{ShoppingList, ShoppingListSummaryView};

// Bound the number of requests even if the shop never returns an empty page.
const MAX_PAGES: usize = 50;

pub struct ShoppingLists<'a> {
    api: &'a dyn KrApi,
}

impl<'a> ShoppingLists<'a> {
    pub fn new(api: &'a dyn KrApi) -> Self {
        Self { api }
    }

    async fn page(&self, store_id: &str, offset: usize) -> Result<Vec<ShoppingList>, ApiError> {
        let path = format!(
            "/kr-api/shopping-lists?storeId={}&offset={offset}",
            percent_encode(store_id)
        );
        let value = match self.api.call("GET", &path, None).await {
            // The session can include a response body in an API error.
            Err(ApiError::Api { status, .. }) => {
                return Err(ApiError::Api {
                    status,
                    message: "Could not read shopping lists.".into(),
                });
            }
            other => other?,
        };
        serde_json::from_value(value)
            .map_err(|_| ApiError::Other(anyhow::anyhow!("Unexpected shopping list response.")))
    }

    // The web client advances by the number of lists received until an empty page.
    // A detail lookup can stop at the first match.
    async fn visit(
        &self,
        store_id: &str,
        mut select: impl FnMut(&ShoppingList) -> bool,
    ) -> Result<Option<ShoppingList>, ApiError> {
        let mut seen = HashSet::new();
        for _ in 0..MAX_PAGES {
            let page = self.page(store_id, seen.len()).await?;
            if page.is_empty() {
                return Ok(None);
            }
            for list in page {
                if list.id.trim().is_empty() || !seen.insert(list.id.clone()) {
                    return Err(ApiError::Other(anyhow::anyhow!(
                        "Shopping list page changed. Retry."
                    )));
                }
                if select(&list) {
                    return Ok(Some(list));
                }
            }
        }
        Err(ApiError::Other(anyhow::anyhow!(
            "Too many shopping list pages."
        )))
    }

    pub async fn list(&self, store_id: &str) -> Result<Vec<ShoppingListSummaryView>, ApiError> {
        let mut lists = Vec::new();
        self.visit(store_id, |list| {
            lists.push(ShoppingListSummaryView::from(list));
            false
        })
        .await?;
        Ok(lists)
    }

    pub async fn get(&self, store_id: &str, list_id: &str) -> Result<ShoppingList, ApiError> {
        let id = list_id.trim();
        if id.is_empty() {
            return Err(ApiError::InvalidRequest(
                "list_id must not be empty. Use list_shopping_lists to find one.".into(),
            ));
        }
        // Match only lists returned for this account. The id never goes into a URL.
        self.visit(store_id, |list| list.id == id)
            .await?
            .ok_or_else(|| {
                ApiError::InvalidRequest(
                    "Shopping list not found. Refresh with list_shopping_lists.".into(),
                )
            })
    }
}
