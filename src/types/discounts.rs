//! Store offers for exact package prices in online orders.

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    DEFAULT_UNIT, PersonalOffer, ProductSearchResponse, ProductSearchView, ProductView,
    SearchProduct, SoldBy,
};

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all(serialize = "camelCase", deserialize = "UPPERCASE"))]
pub enum Source {
    Standard,
    Plussa,
    #[serde(skip_deserializing)]
    OmaPlussa,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Discount {
    pub source: Source,
    /// Price for the whole bundle, in euro cents.
    pub price_cents: u32,
    pub bundle_size: u16,
    pub valid_until: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_redemptions: Option<u32>,
    /// Campaign cap in items. The account may have used part of it already.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_items: Option<u32>,
    /// Alternatives sharing this index draw on one allowance in this response.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personal_offer_index: Option<usize>,
    #[serde(skip)]
    pub(crate) campaign: Option<CampaignKey>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CampaignKey {
    source: String,
    id: String,
    store_id: Option<String>,
    start: String,
}

impl Discount {
    pub(crate) fn bundles(&self, quantity: u32) -> u32 {
        let size = u32::from(self.bundle_size);
        (quantity.min(self.max_items.unwrap_or(u32::MAX)) / size)
            .min(self.remaining_redemptions.unwrap_or(u32::MAX))
    }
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
    max_items: Option<u32>,
    start_date: String,
    end_date: String,
}

#[derive(Deserialize)]
struct Availability {
    web: bool,
}

pub(crate) fn cents(price: f64) -> Option<u32> {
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

fn campaign_key(raw: &serde_json::Value, start: String) -> Option<CampaignKey> {
    let field = |key: &str| {
        raw[key]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    };
    Some(CampaignKey {
        source: field("discountSource")?,
        id: field("campaignId")?,
        store_id: if raw["storeCampaignId"].is_null() {
            None
        } else {
            Some(field("storeCampaignId")?)
        },
        start,
    })
}

fn campaign(raw: &serde_json::Value, batch: bool, at: Timestamp) -> Option<Discount> {
    // An unfamiliar promotion must not break normal product searches or cart preflight.
    let offer = Campaign::deserialize(raw).ok()?;
    let bundle_size = match (batch, offer.amount) {
        (true, Some(n)) if n > 1 => n,
        (false, None | Some(1)) => 1,
        _ => return None,
    };
    if offer
        .max_items
        .is_some_and(|max| max < u32::from(bundle_size))
        || !offer.discount_availability.web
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
        remaining_redemptions: None,
        max_items: offer.max_items,
        personal_offer_index: None,
        campaign: campaign_key(raw, offer.start_date),
    })
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Estimate {
    pub source: Source,
    pub discount_index: usize,
    pub quantity: u16,
    pub total_cents: u64,
    pub savings_cents: u64,
}

fn package_count(unit: &str) -> Option<u16> {
    let mut parts = unit.split_whitespace();
    let first = parts.next()?;
    let (size, label) = match parts.next() {
        Some(label) => (first.parse().ok()?, label),
        None => (1, first),
    };
    (size > 0
        && parts.next().is_none()
        && matches!(label, "kpl" | "ps" | "pkt" | "rs" | "prk" | "tlk"))
    .then_some(size)
}

fn personal(offer: &PersonalOffer, index: usize, ean: &str, at: Timestamp) -> Option<Discount> {
    let pricing = offer.pricing.as_ref()?;
    let until = offer.valid_until.as_ref()?;
    if offer.remaining_quantity? == 0
        || until.parse::<Timestamp>().ok()? < at
        || !offer
            .products
            .iter()
            .any(|p| p.product.is_available && p.product.ean == ean)
    {
        return None;
    }
    Some(Discount {
        source: Source::OmaPlussa,
        bundle_size: package_count(pricing.unit.as_ref()?.fi.as_deref()?)?,
        price_cents: cents(pricing.price?)?,
        valid_until: until.clone(),
        remaining_redemptions: offer.remaining_quantity,
        max_items: None,
        personal_offer_index: Some(index),
        campaign: None,
    })
}

fn cheapest(deals: &[Discount], normal: u32, quantity: u16) -> Option<Estimate> {
    let regular = u64::from(normal) * u64::from(quantity);
    deals
        .iter()
        .enumerate()
        .filter_map(|(index, deal)| {
            let bundles = deal.bundles(u32::from(quantity));
            if bundles == 0 {
                return None;
            }
            let savings = (u64::from(normal) * u64::from(deal.bundle_size)
                - u64::from(deal.price_cents))
                * u64::from(bundles);
            Some(Estimate {
                source: deal.source,
                discount_index: index,
                quantity,
                total_cents: regular - savings,
                savings_cents: savings,
            })
        })
        .min_by_key(|e| (e.total_cents, e.source != Source::Standard))
}

pub(crate) struct Pricing<'a> {
    pub store: &'a str,
    pub at: Timestamp,
    pub personal: &'a [PersonalOffer],
    pub quantity: u16,
}

impl Pricing<'_> {
    pub(crate) fn eligible_offers(&self, p: &SearchProduct) -> Vec<Discount> {
        let eligible = p.is_packaged_at(self.store)
            && !p.ean.is_empty()
            && p.ean.bytes().all(|b| b.is_ascii_digit());
        let mut deals = vec![];
        if eligible
            && let Some(scan) = &p.mobilescan
            && scan.discount_limited != Some(true)
            && let Some(pricing) = &scan.pricing
        {
            if scan.discount_limited == Some(false) {
                deals.extend(
                    [(&pricing.discount, false), (&pricing.batch, true)]
                        .into_iter()
                        .filter_map(|(raw, batch)| campaign(raw.as_ref()?, batch, self.at)),
                );
            }
            deals.extend(
                self.personal
                    .iter()
                    .enumerate()
                    .filter_map(|(i, o)| personal(o, i, &p.ean, self.at)),
            );
        }
        deals
    }

    pub(crate) fn product(&self, p: SearchProduct) -> ProductView {
        let mut deals = self.eligible_offers(&p);
        let mut view = ProductView::from(p);
        if !deals.is_empty()
            && let Some(normal) = view.price.and_then(cents)
        {
            deals.retain(|d| {
                u64::from(d.price_cents) < u64::from(normal) * u64::from(d.bundle_size)
            });
            view.best_deal = cheapest(&deals, normal, self.quantity);
            view.discounts = deals;
        }
        view
    }

    pub fn search(&self, found: ProductSearchResponse) -> ProductSearchView {
        ProductSearchView {
            scanned_hits: found.result.len(),
            details: None,
            offers_exhaustive: None,
            personal_offers_unavailable: None,
            total_hits: found.total_hits,
            results: found
                .result
                .into_iter()
                .map(|h| self.product(h.product))
                .collect(),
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
        Pricing {
            store: "N123",
            at: "2026-01-12T00:00:00Z".parse().unwrap(),
            personal: &[],
            quantity: 1,
        }
        .product(serde_json::from_value(raw).unwrap())
        .discounts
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

    fn offer() -> serde_json::Value {
        json!({"pricing":{"price":4.00,"unit":{"fi":"3 kpl"}},"remainingQuantity":1,
            "validUntil":"2026-01-15T00:00:00Z",
            "products":[{"product":{"ean":"1234567890128","isAvailable":true}}]})
    }

    fn quote(raw: serde_json::Value, quantity: u16) -> ProductView {
        Pricing {
            store: "N123",
            at: "2026-01-12T00:00:00Z".parse().unwrap(),
            personal: &[serde_json::from_value(raw).unwrap()],
            quantity,
        }
        .product(serde_json::from_value(product()).unwrap())
    }

    #[test]
    fn exact_quantity_without_stacking() {
        for (n, source, total) in [
            (1, Source::Standard, 210),
            (2, Source::Plussa, 400),
            (3, Source::OmaPlussa, 400),
            (4, Source::OmaPlussa, 639),
            (6, Source::OmaPlussa, 1117),
            (10, Source::Plussa, 2000),
        ] {
            let view = quote(offer(), n);
            let best = view.best_deal.unwrap();
            assert_eq!(best.source, source, "{n}");
            assert_eq!(best.total_cents, total, "{n}");
            assert_eq!(best.savings_cents, 239 * u64::from(n) - total);
        }
    }

    #[test]
    fn campaign_cap_limits_complete_bundles_without_claiming_remaining_uses() {
        let mut raw = product();
        raw["mobilescan"]["pricing"]["batch"]["maxItems"] = json!(3);
        raw["mobilescan"]["pricing"]["discount"] = json!(null);
        let deals = evaluate(raw);
        assert_eq!(deals[0].max_items, Some(3));
        assert_eq!(deals[0].remaining_redemptions, None);
        assert_eq!(cheapest(&deals, 239, 4).unwrap().total_cents, 878);
    }

    #[test]
    fn personal_units_and_limits() {
        for unit in ["ps", "rs", "prk", "tlk", "pkt", "kpl"] {
            let mut raw = offer();
            raw["pricing"] = json!({"unit":{"fi":unit},"price":1.25});
            let view = quote(raw, 2);
            assert_eq!(view.best_deal.unwrap().total_cents, 364);
            assert_eq!(view.discounts[2].remaining_redemptions, Some(1));
        }
        for (path, value) in [
            ("/products/0/product/ean", json!("1234567890129")),
            ("/products/0/product/isAvailable", json!(false)),
            ("/remainingQuantity", json!(0)),
            ("/remainingQuantity", json!(null)),
            ("/validUntil", json!("2026-01-12T00:59:59+01:00")),
            ("/validUntil", json!(null)),
            ("/pricing/price", json!(null)),
            ("/pricing/unit/fi", json!("0 kpl")),
            ("/pricing/unit/fi", json!("kg")),
            ("/pricing/unit/fi", json!("3 kpl + 1")),
        ] {
            let mut raw = offer();
            *raw.pointer_mut(path).unwrap() = value;
            assert_eq!(quote(raw, 3).discounts.len(), 2, "{path}");
        }
    }
}
