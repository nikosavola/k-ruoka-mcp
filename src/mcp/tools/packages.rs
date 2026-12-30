use std::collections::HashSet;
use std::time::Duration;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};

use super::{CartServer, ToolFailure, delivery_time, to_tool_failure};
use crate::mcp::cart_comparison::{baseline, eligible_alternative};
use crate::types::discounts::{Pricing, cents};
use crate::types::{Basket, ProductSearchResponse, ProductView, SearchProduct};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
// Home Assistant validates each branch separately and defaults to rejecting other fields.
#[schemars(extend("oneOf" = [
    {
        "additionalProperties": true,
        "required": ["grams"],
        "properties": {
            "grams": {"type": "integer"},
            "from_cart": {"enum": [false, null]},
            "millilitres": {"type": "null"}
        }
    },
    {
        "additionalProperties": true,
        "required": ["millilitres"],
        "properties": {
            "millilitres": {"type": "integer"},
            "from_cart": {"enum": [false, null]},
            "grams": {"type": "null"}
        }
    },
    {
        "additionalProperties": true,
        "required": ["from_cart"],
        "properties": {
            "from_cart": {"const": true},
            "grams": {"type": "null"},
            "millilitres": {"type": "null"}
        }
    }
]))]
pub struct Request {
    store_id: Option<String>,
    #[schemars(length(min = 1))]
    query: String,
    #[schemars(regex(pattern = r"^[0-9]+$"))]
    reference_ean: String,
    #[schemars(range(min = 1))]
    grams: Option<u32>,
    #[schemars(range(min = 1))]
    millilitres: Option<u32>,
    from_cart: Option<bool>,
    include_personal_offers: Option<bool>,
    delivery_at: Option<String>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    category_path: String,
    ingredient_id: String,
    scanned_hits: usize,
    total_hits: u64,
    unit: String,
    required: u32,
    skipped_shared_offers: usize,
    personal_offers_unavailable: Option<bool>,
    reference: Quote,
    alternatives: Vec<Quote>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Quote {
    product: ProductView,
    pack_size: u32,
    packs: u16,
    excess: u32,
    total_cents: u64,
    savings_vs_reference_cents: u64,
}

fn size(product: &SearchProduct) -> Option<(&'static str, u32)> {
    let price = product
        .mobilescan
        .as_ref()?
        .pricing
        .as_ref()?
        .normal
        .as_ref()?
        .unit_price
        .as_ref()?;
    let unit = match price.unit.as_deref()? {
        "kg" => "g",
        "l" => "ml",
        _ => return None,
    };
    let value = price.content_size? * 1000.0;
    if !(1.0..=f64::from(u32::MAX)).contains(&value) || (value.round() - value).abs() > 0.000_001 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Checked integral grams or millilitres in u32 range."
    )]
    Some((unit, value.round() as u32))
}

fn quote(
    product: SearchProduct,
    pricing: &Pricing<'_>,
    unit: &str,
    required: u32,
) -> Option<Quote> {
    let (label, pack_size) = size(&product)?;
    if label != unit
        || !product.is_packaged_at(pricing.store)
        || product.ean.is_empty()
        || !product.ean.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let packs = u16::try_from(required.div_ceil(pack_size)).ok()?;
    if !(1..=999).contains(&packs) {
        return None;
    }
    let product = Pricing {
        quantity: packs,
        ..*pricing
    }
    .product(product);
    let price = product.price.and_then(cents).filter(|p| *p > 0)?;
    let total_cents = product
        .best_deal
        .as_ref()
        .map_or(u64::from(price) * u64::from(packs), |d| d.total_cents);
    Some(Quote {
        product,
        pack_size,
        packs,
        excess: pack_size
            .checked_mul(u32::from(packs))?
            .checked_sub(required)?,
        total_cents,
        savings_vs_reference_cents: 0,
    })
}

impl Request {
    fn target(&self) -> Result<Option<(&'static str, u32)>, ToolFailure> {
        if self.query.trim().is_empty()
            || self.reference_ean.is_empty()
            || !self.reference_ean.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(ToolFailure(
                "Supply a Finnish search and a numeric reference EAN.".into(),
            ));
        }
        match (
            self.grams,
            self.millilitres,
            self.from_cart.unwrap_or(false),
        ) {
            (Some(g), None, false) if g > 0 => Ok(Some(("g", g))),
            (None, Some(ml), false) if ml > 0 => Ok(Some(("ml", ml))),
            (None, None, true) => Ok(None),
            _ => Err(ToolFailure(
                "Choose positive grams, millilitres or from_cart=true.".into(),
            )),
        }
    }
}

impl CartServer {
    pub(super) async fn compare(&self, args: Request) -> Result<Comparison, ToolFailure> {
        let target = args.target()?;
        let store = self.resolve_store(args.store_id)?;
        let at = delivery_time(args.delivery_at.as_deref())?;
        let deadline = Instant::now() + Duration::from_secs(24);
        let (found, basket) = timeout_at(deadline, async {
            let found = self
                .catalog()
                .search_products(&store, &args.query, Some(50))
                .await
                .map_err(to_tool_failure)?;
            let basket = if target.is_none() {
                Some(self.cart().active(&store).await.map_err(to_tool_failure)?)
            } else {
                None
            };
            Ok::<_, ToolFailure>((found, basket))
        })
        .await
        .map_err(|_| ToolFailure("Package lookup timed out.".into()))??;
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
        let mut comparison = compare(
            found,
            &args.reference_ean,
            target,
            basket.as_ref(),
            &pricing,
        )?;
        comparison.personal_offers_unavailable = unavailable;
        Ok(comparison)
    }
}

fn shares_allowance(quote: &Quote, pricing: &Pricing<'_>, cart: &Basket, reference: &str) -> bool {
    let Some(best) = &quote.product.best_deal else {
        return false;
    };
    quote
        .product
        .discounts
        .get(best.discount_index)
        .and_then(|d| d.personal_offer_index)
        .and_then(|i| pricing.personal.get(i))
        .is_some_and(|offer| {
            offer.products.iter().any(|p| {
                let ean = &p.product.ean;
                ean != reference && cart.items.iter().any(|item| item.ean == *ean)
            })
        })
}

fn compare(
    mut found: ProductSearchResponse,
    ean: &str,
    target: Option<(&str, u32)>,
    basket: Option<&Basket>,
    pricing: &Pricing<'_>,
) -> Result<Comparison, ToolFailure> {
    let scanned_hits = found.result.len();
    let index = found
        .result
        .iter()
        .position(|h| h.product.ean == ean)
        .ok_or_else(|| {
            ToolFailure("Reference missing from first 50 hits. Narrow the query.".into())
        })?;
    let product = found.result.swap_remove(index).product;
    let missing = || {
        ToolFailure(
            "Cannot verify reference category, ingredient ID, package size or price.".into(),
        )
    };
    let category_path = product
        .category
        .as_ref()
        .and_then(|c| c.path.clone())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(missing)?;
    let ingredient_id = product
        .ingredient_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(missing)?;
    let (unit, required) = if let Some(cart) = basket {
        let packs = baseline(cart, pricing.store, ean).map_err(|s| ToolFailure(s.into()))?;
        let (unit, amount) = size(&product).ok_or_else(missing)?;
        (unit, amount.checked_mul(packs).ok_or_else(missing)?)
    } else {
        target.ok_or_else(missing)?
    };
    let reference = quote(product, pricing, unit, required).ok_or_else(missing)?;
    if basket.is_some_and(|cart| shares_allowance(&reference, pricing, cart, ean)) {
        return Err(ToolFailure(
            "Another cart line shares the reference OmaPlussa offer. Cannot estimate savings."
                .into(),
        ));
    }
    let mut skipped_shared_offers = 0;
    let mut seen = HashSet::new();
    let mut alternatives: Vec<_> = found
        .result
        .into_iter()
        .map(|h| h.product)
        .filter(|p| {
            p.ean != ean
                && p.ingredient_id.as_ref() == Some(&ingredient_id)
                && p.category.as_ref().and_then(|c| c.path.as_ref()) == Some(&category_path)
                && basket.is_none_or(|b| eligible_alternative(b, &p.ean))
        })
        .filter_map(|p| quote(p, pricing, unit, required))
        .filter(|q| q.total_cents < reference.total_cents && seen.insert(q.product.ean.clone()))
        .filter(|q| {
            let shared = basket.is_some_and(|cart| shares_allowance(q, pricing, cart, ean));
            skipped_shared_offers += usize::from(shared);
            !shared
        })
        .collect();
    alternatives.sort_by_key(|q| (q.total_cents, q.excess, q.packs));
    alternatives.truncate(5);
    for alternative in &mut alternatives {
        alternative.savings_vs_reference_cents = reference.total_cents - alternative.total_cents;
    }
    Ok(Comparison {
        category_path,
        ingredient_id,
        scanned_hits,
        total_hits: found.total_hits,
        unit: unit.into(),
        required,
        reference,
        alternatives,
        skipped_shared_offers,
        personal_offers_unavailable: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::discounts::Source;
    use serde_json::json;

    #[test]
    fn milk_uses_remaining_personal_redemptions_once_and_respects_delivery() {
        let product: SearchProduct = serde_json::from_value(json!({
            "ean":"123","store":{"id":"N1","isLocal":false},"isAvailable":true,
            "mobilescan":{"pricing":{"normal":{"price":1.5,"unit":"kpl","soldBy":{"kind":"piece"},
                "unitPrice":{"unit":"l","contentSize":0.5}}}}
        }))
        .unwrap();
        let personal=[serde_json::from_value(json!({
            "pricing":{"price":1.99,"unit":{"fi":"2 kpl"}},"remainingQuantity":1,
            "validUntil":"2026-12-31T23:59:59Z","products":[{"product":{"ean":"123","isAvailable":true}}]
        })).unwrap()];
        let mut pricing = Pricing {
            store: "N1",
            at: "2026-12-30T12:00:00Z".parse().unwrap(),
            personal: &personal,
            quantity: 1,
        };
        let deal = quote(product.clone(), &pricing, "ml", 1800).unwrap();
        assert_eq!((deal.packs, deal.excess, deal.total_cents), (4, 200, 499));
        assert_eq!(deal.product.best_deal.unwrap().source, Source::OmaPlussa);
        pricing.at = "2027-01-01T00:00:00Z".parse().unwrap();
        assert_eq!(
            quote(product, &pricing, "ml", 1800).unwrap().total_cents,
            600
        );
    }

    #[test]
    fn retained_cart_line_cannot_fund_a_swap_with_the_same_personal_offer() {
        let pack = |ean: &str, price: f64| {
            json!({"product":{
                "ean":ean,"category":{"path":"milk"},"ingredientId":"milk","isAvailable":true,
                "store":{"id":"N1","isLocal":false},
                "mobilescan":{"pricing":{"normal":{"price":price,"unit":"kpl","soldBy":{"kind":"piece"},
                    "unitPrice":{"unit":"l","contentSize":1}}}}
            }})
        };
        let found: ProductSearchResponse = serde_json::from_value(
            json!({"totalHits":2,"result":[pack("111",4.0),pack("222",5.0)]}),
        )
        .unwrap();
        let cart:Basket=serde_json::from_value(json!({
            "id":"cart","store":{"id":"N1"},"userInfo":{"firstName":"Test"},
            "items":[{"ean":"111","id":"a","productDetails":{"attributes":{}},"amountInfo":{"amount":1,"unit":"kpl"},
                      "pricing":{"price":4.0,"unit":"kpl","isApproximate":false}},{"ean":"333","id":"c"}]
        })).unwrap();
        let offer = |ean: &str, other: &str| {
            serde_json::from_value(json!({
            "pricing":{"price":1.0,"unit":{"fi":"kpl"}},"remainingQuantity":1,
            "validUntil":"2026-12-31T23:59:59Z","products":[{"product":{"ean":ean,"isAvailable":true}},{"product":{"ean":other,"isAvailable":true}}]
        })).unwrap()
        };
        let run = |personal: &[crate::types::PersonalOffer]| {
            compare(
                found.clone(),
                "111",
                None,
                Some(&cart),
                &Pricing {
                    store: "N1",
                    at: "2026-12-30T12:00:00Z".parse().unwrap(),
                    personal,
                    quantity: 1,
                },
            )
        };
        let result = run(&[offer("222", "333")]).ok().unwrap();
        assert_eq!(result.skipped_shared_offers, 1);
        assert!(result.alternatives.is_empty());
        assert!(run(&[offer("111", "333")]).is_err());
        let result = run(&[offer("222", "444")]).ok().unwrap();
        assert_eq!(result.alternatives[0].savings_vs_reference_cents, 300);
    }
}
