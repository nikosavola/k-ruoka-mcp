//! Store promotions and the online products behind grouped offers.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
};

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::session::{ApiError, KrApi};
use crate::types::{
    LocalizedName, ProductHit,
    discounts::{Discount, Pricing, cents},
};

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Category {
    slug: String,
    count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Directory {
    offer_categories: Vec<Category>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    total_hits: u64,
    offers: Vec<Card>,
}

#[derive(Deserialize)]
struct Details {
    offers: Vec<Card>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Card {
    id: String,
    campaign_id: Option<String>,
    #[serde(default)]
    localized_title: LocalizedName,
    product: Option<Value>,
    #[serde(default)]
    products: Vec<Value>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Deal {
    title: String,
    example_product: String,
    ean: String,
    regular_bundle_cents: u64,
    discount: Discount,
    savings_cents: u64,
    percent_off: u64,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StoreOffers {
    store_id: String,
    category: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    categories: Vec<Category>,
    total_offers: u64,
    scanned_offers: u64,
    unresolved_groups: usize,
    next_offset: Option<u64>,
    offers: Vec<Deal>,
}

fn ranking(d: &Deal) -> (u64, u64) {
    (d.percent_off, d.savings_cents)
}

fn example(card: Card, pricing: &Pricing<'_>) -> Option<Deal> {
    let campaign = card.campaign_id?;
    let title = card.localized_title.best();
    card.product
        .into_iter()
        .chain(card.products)
        .filter_map(|raw| {
            let mut p = serde_json::from_value::<ProductHit>(raw).ok()?.product;
            let prices = p.mobilescan.as_mut()?.pricing.as_mut()?;
            // A product can also be on sale in a different campaign.
            for slot in [&mut prices.discount, &mut prices.batch] {
                slot.take_if(|v| v["campaignId"] != campaign && v["storeCampaignId"] != campaign);
            }
            let view = pricing.product(p);
            let price = u64::from(cents(view.price?)?);
            view.discounts
                .into_iter()
                .map(|discount| {
                    let regular = price * u64::from(discount.bundle_size);
                    let savings = regular - u64::from(discount.price_cents);
                    Deal {
                        title: title.clone(),
                        example_product: view.name.clone(),
                        ean: view.ean.clone(),
                        regular_bundle_cents: regular,
                        discount,
                        savings_cents: savings,
                        percent_off: 100 * savings / regular,
                    }
                })
                .max_by_key(ranking)
        })
        .max_by_key(ranking)
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ApiError> {
    serde_json::from_value(value)
        .map_err(|e| ApiError::Other(anyhow::anyhow!("unexpected store offers response: {e}")))
}

async fn groups(
    api: &dyn KrApi,
    store: &str,
    ids: &[&str],
) -> Result<HashMap<String, Card>, ApiError> {
    let body = json!({"storeId":store,"offerIds":ids,"pricing":{}});
    let details: Details = decode(
        api.call("POST", "/kr-api/fetch-offers", Some(&body))
            .await?,
    )?;
    Ok(details
        .offers
        .into_iter()
        .map(|c| (c.id.clone(), c))
        .collect())
}

pub(crate) async fn browse(
    api: &dyn KrApi,
    store: &str,
    category: &str,
    offset: u32,
    min_percent: u8,
    at: Option<Timestamp>,
) -> Result<StoreOffers, ApiError> {
    let (selector, categories) = match category {
        "featured" => {
            let body = json!({"storeId":store});
            let directory: Directory = decode(
                api.call("POST", "/kr-api/offer-categories", Some(&body))
                    .await?,
            )?;
            (json!({"kind":"edge"}), directory.offer_categories)
        }
        slug => (json!({"kind":"productCategory","slug":slug}), vec![]),
    };
    let body = json!({"storeId":store,"pricing":{},"category":selector,"offset":offset,"limit":12,
        "dietaryPreferences":{"dietary":[],"avoidable":[],"isTargetingOffersAllowed":false}});
    let page: Page = decode(
        api.call("POST", "/kr-api/offer-category", Some(&body))
            .await?,
    )?;
    let ids: Vec<_> = page
        .offers
        .iter()
        .filter(|o| o.product.is_none() && o.products.is_empty())
        .map(|o| o.id.as_str())
        .collect();
    let mut details = if ids.is_empty() {
        HashMap::new()
    } else {
        groups(api, store, &ids).await.unwrap_or_default()
    };
    let scanned_offers = page.offers.len() as u64;
    let end = u64::from(offset) + scanned_offers;
    let pricing = Pricing {
        store,
        at: at.unwrap_or_else(Timestamp::now),
        personal: &[],
        quantity: 1,
    };
    let mut unresolved_groups = 0;
    let mut offers = vec![];
    for mut card in page.offers {
        if card.product.is_none() && card.products.is_empty() {
            let Some(detail) = details
                .remove(&card.id)
                .filter(|d| d.campaign_id == card.campaign_id)
            else {
                unresolved_groups += 1;
                continue;
            };
            card = detail;
        }
        if let Some(deal) = example(card, &pricing)
            && deal.percent_off >= u64::from(min_percent)
        {
            offers.push(deal);
        }
    }
    offers.sort_by_key(|d| Reverse(ranking(d)));
    let mut seen = HashSet::new();
    offers.retain(|d| seen.insert(d.ean.clone()));
    Ok(StoreOffers {
        store_id: store.into(),
        category: category.into(),
        categories,
        total_offers: page.total_hits,
        scanned_offers,
        unresolved_groups,
        next_offset: (scanned_offers > 0 && end < page.total_hits).then_some(end),
        offers,
    })
}
