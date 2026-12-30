use std::collections::BTreeMap;
use std::time::Duration;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};

use super::batch::{Line, valid_ean, validate_lines};
use super::{CartServer, ToolFailure, delivery_time, to_tool_failure};
use crate::mcp::cart_comparison::baseline;
use crate::types::discounts::{Discount, Pricing, Source, cents};
use crate::types::{Basket, CartView, ProductView, SearchProduct};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    store_id: Option<String>,
    /// Desired minimum totals across the cart. Up to 20 distinct fixed-price packages including existing lines.
    #[schemars(length(min = 1, max = 20))]
    minimums: Option<Vec<Line>>,
    /// Check shared `OmaPlussa` limits in the preview.
    include_personal_offers: Option<bool>,
    /// Future RFC3339 delivery time with offset for the preview.
    delivery_at: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct View {
    #[serde(flatten)]
    cart: CartView,
    #[serde(skip_serializing_if = "Option::is_none")]
    estimate: Option<Estimate>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Estimate {
    current: Subtotal,
    projected: Subtotal,
    additional_cents: i64,
    personal_offers_checked: bool,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Subtotal {
    total_cents: u64,
    savings_cents: u64,
    applied: Vec<Applied>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Applied {
    source: Source,
    eans: Vec<String>,
    bundles: u32,
    savings_cents: u64,
    assumes_mix_and_match: bool,
}

#[derive(Default, PartialEq, Eq)]
struct Counts {
    current: u32,
    projected: u32,
}

struct Package {
    ean: String,
    normal: u32,
    counts: Counts,
    offers: Vec<Discount>,
}

impl Package {
    fn new(
        product: SearchProduct,
        counts: Counts,
        pricing: &Pricing<'_>,
    ) -> Result<Self, ToolFailure> {
        // A cheap pack can complete a profitable bundle with a more expensive one.
        let offers = pricing.eligible_offers(&product);
        let view = ProductView::from(product);
        let normal = view
            .price
            .and_then(cents)
            .filter(|n| *n > 0)
            .ok_or_else(|| ToolFailure(format!("Missing price for {}.", view.ean)))?;
        Ok(Self {
            ean: view.ean,
            normal,
            counts,
            offers,
        })
    }
}

fn quantities(
    basket: &Basket,
    store: &str,
    minimums: &[Line],
) -> Result<BTreeMap<String, Counts>, ToolFailure> {
    if basket.user_info.display().is_none()
        || basket.id.is_empty()
        || basket.store.as_ref().is_none_or(|s| s.id != store)
    {
        return Err(ToolFailure(
            "Cannot confirm a signed-in cart for this store.".into(),
        ));
    }
    let mut counts = BTreeMap::new();
    if basket.items.len() > 20 {
        return Err(too_many());
    }
    for item in &basket.items {
        let current = baseline(basket, store, &item.ean).map_err(|s| ToolFailure(s.into()))?;
        if !valid_ean(&item.ean) || current > 999 {
            return Err(ToolFailure("Cannot verify package quantity or EAN.".into()));
        }
        counts.insert(
            item.ean.clone(),
            Counts {
                current,
                projected: current,
            },
        );
    }
    for line in minimums {
        let count = counts.entry(line.ean.clone()).or_default();
        count.projected = count.current.max(u32::from(line.quantity));
    }
    if counts.len() > 20 {
        return Err(too_many());
    }
    Ok(counts)
}

fn too_many() -> ToolFailure {
    ToolFailure("Preview supports at most 20 distinct products including the cart.".into())
}

impl CartServer {
    pub(super) async fn read_cart(&self, args: Request) -> Result<View, ToolFailure> {
        let store = self.resolve_store(args.store_id)?;
        let cart = self.cart();
        let personal = args.include_personal_offers.unwrap_or(false);
        let Some(minimums) = args.minimums else {
            if personal || args.delivery_at.is_some() {
                return Err(ToolFailure("Pass minimums for a price preview.".into()));
            }
            let basket = cart.active(&store).await.map_err(to_tool_failure)?;
            return Ok(View {
                cart: basket.into(),
                estimate: None,
            });
        };
        validate_lines(&minimums, 20)?;
        let at = delivery_time(args.delivery_at.as_deref())?;
        let deadline = Instant::now() + Duration::from_secs(24);
        timeout_at(deadline, async {
            let basket = cart.active(&store).await.map_err(to_tool_failure)?;
            let counts = quantities(&basket, &store, &minimums)?;
            let catalog = self.catalog();
            let mut products = Vec::new();
            for ean in counts.keys() {
                let (hit, _) = catalog
                    .product(&store, ean)
                    .await
                    .map_err(to_tool_failure)?;
                if !hit.product.is_packaged_at(&store) {
                    return Err(ToolFailure(format!(
                        "Cannot verify an available fixed-price package for {ean}."
                    )));
                }
                products.push(hit.product);
            }
            let (offers, unavailable) = self.lookup_personal(&store, personal, deadline).await;
            if unavailable == Some(true) {
                return Err(ToolFailure(
                    "OmaPlussa unavailable. Retry or omit personal offers.".into(),
                ));
            }
            let after = cart.active(&store).await.map_err(to_tool_failure)?;
            if basket.id != after.id
                || basket.user_info.display() != after.user_info.display()
                || quantities(&after, &store, &minimums)? != counts
            {
                return Err(ToolFailure(
                    "Cart changed during preview. Retry get_cart.".into(),
                ));
            }
            let pricing = Pricing {
                store: &store,
                at: at.unwrap_or_else(Timestamp::now),
                personal: &offers,
                quantity: 1,
            };
            let mut packs = Vec::new();
            for (product, counts) in products.into_iter().zip(counts.into_values()) {
                packs.push(Package::new(product, counts, &pricing)?);
            }
            Ok(View {
                cart: after.into(),
                estimate: Some(estimate(&mut packs, personal)?),
            })
        })
        .await
        .map_err(|_| ToolFailure("Price preview timed out. No cart changes made.".into()))?
    }
}

fn estimate(packs: &mut [Package], personal: bool) -> Result<Estimate, ToolFailure> {
    // When uses are capped, the estimate gives the allowance to the priciest packs.
    packs.sort_by_key(|p| std::cmp::Reverse(p.normal));
    let current = subtotal(packs, |c| c.current)?;
    let projected = subtotal(packs, |c| c.projected)?;
    let additional_cents =
        i64::try_from(i128::from(projected.total_cents) - i128::from(current.total_cents))
            .map_err(|_| ToolFailure("Price difference out of range.".into()))?;
    Ok(Estimate {
        current,
        projected,
        additional_cents,
        personal_offers_checked: personal,
    })
}

fn subtotal(packs: &[Package], count: impl Fn(&Counts) -> u32) -> Result<Subtotal, ToolFailure> {
    let mut regular = 0;
    let mut choices = Vec::new();
    let mut variants = 1_usize;
    for pack in packs {
        let n = count(&pack.counts);
        regular += u64::from(n) * u64::from(pack.normal);
        if n > 0 && !pack.offers.is_empty() {
            choices.push((pack, n));
            variants = variants.saturating_mul(pack.offers.len());
        }
    }
    if variants > 4096 {
        return Err(ToolFailure(
            "Too many overlapping offers for a reliable estimate.".into(),
        ));
    }
    let mut best = Subtotal {
        total_cents: regular,
        savings_cents: 0,
        applied: vec![],
    };
    // Each digit selects one offer for a whole EAN. No pack can fund two discounts.
    for mut variant in 0..variants {
        let mut groups: Vec<Group<'_>> = Vec::new();
        for &(pack, n) in &choices {
            let deal = &pack.offers[variant % pack.offers.len()];
            variant /= pack.offers.len();
            if let Some(group) = groups.iter_mut().find(|g| g.shares(deal)) {
                if group.deal != deal {
                    return Err(ToolFailure(
                        "Inconsistent terms for a shared campaign.".into(),
                    ));
                }
                group.packs.push((pack, n));
            } else {
                groups.push(Group {
                    deal,
                    packs: vec![(pack, n)],
                });
            }
        }
        let applied: Vec<_> = groups.into_iter().filter_map(Group::apply).collect();
        let savings_cents = applied.iter().map(|a| a.savings_cents).sum();
        if savings_cents > best.savings_cents {
            best = Subtotal {
                total_cents: regular - savings_cents,
                savings_cents,
                applied,
            };
        }
    }
    Ok(best)
}

struct Group<'a> {
    deal: &'a Discount,
    packs: Vec<(&'a Package, u32)>,
}

impl Group<'_> {
    fn shares(&self, other: &Discount) -> bool {
        (self.deal.personal_offer_index.is_some()
            && self.deal.personal_offer_index == other.personal_offer_index)
            || (self.deal.campaign.is_some() && self.deal.campaign == other.campaign)
    }

    fn profitable_bundles(&self) -> u32 {
        let size = u32::from(self.deal.bundle_size);
        let price = u64::from(self.deal.price_cents);
        let limit = self.deal.bundles(self.packs.iter().map(|(_, n)| n).sum());
        let dearer: u32 = self
            .packs
            .iter()
            .take_while(|(pack, _)| u64::from(pack.normal) * u64::from(size) > price)
            .map(|(_, n)| n)
            .sum();
        let full = dearer / size;
        if full >= limit || dearer.is_multiple_of(size) {
            return full.min(limit);
        }
        // In descending price order only one bundle can straddle the break-even price.
        let marginal: u64 = self
            .packs
            .iter()
            .flat_map(|(pack, n)| std::iter::repeat_n(u64::from(pack.normal), *n as usize))
            .skip((full * size) as usize)
            .take(size as usize)
            .sum();
        full + u32::from(marginal > price)
    }

    fn apply(self) -> Option<Applied> {
        let size = u32::from(self.deal.bundle_size);
        let bundles = self.profitable_bundles();
        if bundles == 0 {
            return None;
        }
        let mut needed = bundles * size;
        let mut eans = Vec::new();
        let mut regular = 0;
        let mut mixed = false;
        for (pack, n) in self.packs {
            let used = n.min(needed);
            mixed |= used % size != 0;
            regular += u64::from(used) * u64::from(pack.normal);
            eans.push(pack.ean.clone());
            needed -= used;
            if needed == 0 {
                break;
            }
        }
        Some(Applied {
            source: self.deal.source,
            eans,
            bundles,
            savings_cents: regular - u64::from(self.deal.price_cents) * u64::from(bundles),
            assumes_mix_and_match: mixed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PersonalOffer;
    use serde_json::json;

    fn package(
        ean: &str,
        normal: f64,
        campaign: Option<&str>,
        personal: &[PersonalOffer],
    ) -> Package {
        let pricing = Pricing {
            store: "N1",
            at: "2026-03-01T00:00:00Z".parse().unwrap(),
            personal,
            quantity: 1,
        };
        let product = serde_json::from_value(json!({
            "ean":ean, "store":{"id":"N1","isLocal":false}, "isAvailable":true,
            "mobilescan":{"discountLimited":false,"pricing":{
                "normal":{"price":normal,"unit":"kpl","soldBy":{"kind":"piece"},"isApproximate":false},
                "batch":{"campaignId":campaign,"discountSource":"SAP","price":4,"amount":2,"maxItems":3,
                    "unit":"kpl","isApproximate":false,"soldBy":{"kind":"piece"},
                    "discountType":"PLUSSA","discountAvailability":{"web":true},
                    "startDate":"2020-01-01T00:00:00Z","endDate":"2090-01-01T00:00:00Z"}
            }}
        })).unwrap();
        Package::new(
            product,
            Counts {
                current: 0,
                projected: 1,
            },
            &pricing,
        )
        .unwrap_or_else(|e| panic!("{}", e.0))
    }

    fn allowance() -> Vec<PersonalOffer> {
        serde_json::from_value(json!([{
            "pricing":{"price":1.00,"unit":{"fi":"kpl"}},"validUntil":"2080-01-01T00:00:00Z",
            "remainingQuantity":1,"products":[{"product":{"ean":"11","isAvailable":true}},
                {"product":{"ean":"22","isAvailable":true}}]
        }]))
        .unwrap()
    }

    #[test]
    fn mixed_bundles_stop_when_the_next_bundle_would_cost_more() {
        for (expensive, cheap, total, bundles) in [
            (1, 1, 400, 1),
            (0, 2, 200, 0),
            (1, 3, 600, 1),
            (3, 3, 1000, 2),
        ] {
            let mut packs = [
                package("11", 5.0, Some("a"), &[]),
                package("22", 1.0, Some("a"), &[]),
            ];
            for (pack, n) in packs.iter_mut().zip([expensive, cheap]) {
                pack.counts.projected = n;
                pack.offers[0].max_items = None;
            }
            let price = estimate(&mut packs, false).unwrap_or_else(|e| panic!("{}", e.0));
            assert_eq!(price.projected.total_cents, total);
            assert_eq!(
                price
                    .projected
                    .applied
                    .iter()
                    .map(|a| a.bundles)
                    .sum::<u32>(),
                bundles
            );
        }
    }

    #[test]
    fn identical_prices_do_not_prove_a_shared_campaign() {
        for (a, b) in [(None, None), (Some("a"), Some("b"))] {
            let mut packs = [package("11", 3.0, a, &[]), package("22", 3.0, b, &[])];
            let price = estimate(&mut packs, false).unwrap_or_else(|e| panic!("{}", e.0));
            assert_eq!(price.additional_cents, 600);
        }
    }

    #[test]
    fn one_personal_use_goes_to_the_larger_saving_without_stacking() {
        let personal = allowance();
        let mut packs = [
            package("11", 2.5, Some("a"), &personal),
            package("22", 5.0, Some("a"), &personal),
        ];
        packs[0].counts.current = 1;
        let price = estimate(&mut packs, true).unwrap_or_else(|e| panic!("{}", e.0));
        assert_eq!(price.current.total_cents, 100);
        assert_eq!(price.projected.total_cents, 350);
        assert_eq!(price.additional_cents, 250);
        assert_eq!(price.projected.applied.len(), 1);
        assert_eq!(price.projected.applied[0].source, Source::OmaPlussa);
        assert_eq!(price.projected.applied[0].eans, ["22"]);
    }

    #[test]
    fn public_and_personal_limits_apply_once_across_the_cart() {
        let personal = allowance();
        let mut packs = [
            package("11", 3.0, Some("a"), &personal),
            package("22", 5.0, Some("a"), &personal),
        ];
        for p in &mut packs {
            p.counts.projected = 2;
        }
        let price = estimate(&mut packs, true).unwrap_or_else(|e| panic!("{}", e.0));
        assert_eq!(price.projected.total_cents, 800);
        assert_eq!(price.projected.applied.len(), 2);
        for p in &mut packs {
            p.offers.retain(|d| d.source != Source::OmaPlussa);
        }
        let price = estimate(&mut packs, false).unwrap_or_else(|e| panic!("{}", e.0));
        assert_eq!(price.projected.total_cents, 1000);
        assert_eq!(price.projected.applied[0].bundles, 1);
    }

    #[test]
    fn filling_a_bundle_can_reduce_the_cart_price() {
        let mut packs = [
            package("11", 5.0, Some("a"), &[]),
            package("22", 5.0, Some("a"), &[]),
        ];
        packs[0].counts.current = 1;
        let price = estimate(&mut packs, false).unwrap_or_else(|e| panic!("{}", e.0));
        assert_eq!(price.additional_cents, -100);
        packs[1].offers[0].price_cents += 1;
        assert!(estimate(&mut packs, false).is_err());
    }
}
