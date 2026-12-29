//! Store offers for exact package prices in online orders.

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    DEFAULT_UNIT, ProductSearchResponse, ProductSearchView, ProductView, SearchProduct, SoldBy,
};

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all(serialize = "camelCase", deserialize = "UPPERCASE"))]
pub enum Source {
    Standard,
    Plussa,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Discount {
    pub source: Source,
    /// Price for the whole bundle, in euro cents.
    pub price_cents: u32,
    pub bundle_size: u16,
    pub valid_until: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Campaign {
    discount_type: Source,
    discount_availability: Availability,
    price: f64,
    unit: String,
    sold_by: SoldBy,
    is_approximate: bool,
    amount: Option<u16>,
    start_date: String,
    end_date: String,
}

#[derive(Deserialize)]
struct Availability {
    web: bool,
}

fn cents(price: f64) -> Option<u32> {
    let scaled = price * 100.0;
    if !(0.0..=f64::from(u32::MAX)).contains(&scaled) || (scaled.round() - scaled).abs() > 0.000_001
    {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "The range and cent precision are checked above."
    )]
    Some(scaled.round() as u32)
}

fn campaign(raw: &serde_json::Value, batch: bool, at: Timestamp) -> Option<Discount> {
    // An unfamiliar promotion must not break normal product searches or cart preflight.
    let offer = Campaign::deserialize(raw).ok()?;
    let bundle_size = match (batch, offer.amount) {
        (true, Some(n)) if n > 1 => n,
        (false, None | Some(1)) => 1,
        _ => return None,
    };
    if !offer.discount_availability.web
        || offer.unit != DEFAULT_UNIT
        || offer.is_approximate
        || offer.sold_by.kind.as_deref() != Some("piece")
        || offer.start_date.parse::<Timestamp>().ok()? > at
        || offer.end_date.parse::<Timestamp>().ok()? < at
    {
        return None;
    }
    Some(Discount {
        source: offer.discount_type,
        price_cents: cents(offer.price)?,
        bundle_size,
        valid_until: offer.end_date,
    })
}

fn discounts(p: &SearchProduct, store: &str, at: Timestamp) -> Vec<Discount> {
    if !p.is_packaged_at(store) || p.ean.is_empty() {
        return vec![];
    }
    let Some(scan) = &p.mobilescan else {
        return vec![];
    };
    let Some(pricing) = &scan.pricing else {
        return vec![];
    };
    let Some(normal) = pricing
        .normal
        .as_ref()
        .and_then(|n| n.price)
        .and_then(cents)
    else {
        return vec![];
    };
    if scan.discount_limited != Some(false) {
        return vec![];
    }
    [(&pricing.discount, false), (&pricing.batch, true)]
        .into_iter()
        .filter_map(|(raw, batch)| campaign(raw.as_ref()?, batch, at))
        .filter(|deal| {
            u64::from(deal.price_cents) < u64::from(normal) * u64::from(deal.bundle_size)
        })
        .collect()
}

impl ProductSearchView {
    pub(crate) fn for_store(found: ProductSearchResponse, store: &str) -> Self {
        let at = Timestamp::now();
        let results = found
            .result
            .into_iter()
            .map(|hit| {
                let discounts = discounts(&hit.product, store, at);
                ProductView {
                    discounts,
                    ..hit.product.into()
                }
            })
            .collect();
        Self {
            total_hits: found.total_hits,
            results,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn product() -> serde_json::Value {
        let normal =
            json!({"price": 2.39, "isApproximate": false, "unit":"kpl","soldBy":{"kind":"piece"}});
        let mut offer = normal.clone();
        offer.as_object_mut().unwrap().extend(
            json!({
                "price": 2.10, "discountType":"STANDARD", "discountAvailability":{"web":true},
                "startDate":"2026-01-01T00:00:00+02:00", "endDate":"2026-01-31T23:59:59+02:00"
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let mut batch = offer.clone();
        batch["discountType"] = json!("PLUSSA");
        batch["amount"] = json!(2);
        batch["price"] = json!(4.00);
        json!({"store":{"id":"N123","isLocal":false},"ean":"1234567890128","isAvailable":true,
               "mobilescan":{"discountLimited":false,"pricing":{"normal":normal,"discount":offer,"batch":batch}}})
    }

    fn evaluate(raw: serde_json::Value) -> Vec<Discount> {
        discounts(
            &serde_json::from_value(raw).unwrap(),
            "N123",
            "2026-01-12T00:00:00Z".parse().unwrap(),
        )
    }

    #[test]
    fn online_package_campaigns() {
        let deals = evaluate(product());
        assert_eq!(deals.len(), 2);
        assert_eq!(deals[0].price_cents, 210);
        assert_eq!(deals[0].bundle_size, 1);
        assert_eq!(json!(deals[0].source), "standard");
        assert_eq!(deals[1].price_cents, 400);
        assert_eq!(deals[1].bundle_size, 2);
        assert_eq!(json!(deals[1].source), "plussa");
    }

    #[test]
    fn skip_unsafe_prices() {
        for (path, value) in [
            ("/store/id", json!("N124")),
            ("/isAvailable", json!(false)),
            ("/mobilescan/discountLimited", json!(true)),
            ("/mobilescan/pricing/normal/price", json!(1.99)),
            ("/mobilescan/pricing/normal/isApproximate", json!(true)),
            ("/mobilescan/pricing/normal/price", json!(-1.0)),
        ] {
            let mut raw = product();
            *raw.pointer_mut(path).unwrap() = value;
            assert!(evaluate(raw).is_empty(), "{path}");
        }
    }

    #[test]
    fn ignore_only_the_ineligible_campaign() {
        for (field, value) in [
            ("discountAvailability", json!({"web":false})),
            ("unit", json!("kg")),
            ("isApproximate", json!(true)),
            ("discountType", json!("UNKNOWN")),
            ("price", json!(2.001)),
            ("price", json!("2")),
            ("amount", json!(3)),
            ("startDate", json!("2026-01-12T03:00:00+02:00")),
            ("endDate", json!("2026-01-12T01:00:00+02:00")),
        ] {
            let mut raw = product();
            raw["mobilescan"]["pricing"]["discount"][field] = value;
            let deals = evaluate(raw);
            assert_eq!(deals.len(), 1, "{field}");
            assert_eq!(deals[0].source, Source::Plussa);
        }
    }
}
