//! A fake K-Ruoka, and the plumbing to run the real MCP server against it.
//!
//! The point of the [`KrApi`] seam is that everything above it -- event
//! construction, validation, the phantom-add rollback, error mapping onto MCP --
//! is ordinary logic with no browser in it. `MockApi` stands in for the browser so
//! those paths can be tested in milliseconds, deterministically, and without
//! touching anyone's cart.
//!
//! It also reaches places the live suite cannot: a signed-in account, an expired
//! session, a Cloudflare block. Those need a real login or a real block to observe
//! for real, so a fake is the only way to test the code that handles them.
//!
//! `MockApi` models K-Ruoka's *observed* behaviour rather than sane behaviour. In
//! particular it accepts any EAN and inserts an "Unknown product"
//! placeholder, and it ignores `SET-ITEM-AMOUNT` for an item that is not present.
//! A mock that behaved sensibly would let the guards against those pass vacuously.

#![expect(dead_code, reason = "each test binary uses a different subset of this")]

use std::sync::{Arc, Mutex};

use k_ruoka_mcp::browser::{ApiError, KrApi};
use serde_json::{Value, json};

pub const STORE: &str = "N137";
pub const STORE_NAME: &str = "K-Citymarket Helsinki Ruoholahti";
pub const BASKET_ID: &str = "c0fa67a6-4b56-4dc6-9a7e-506c2b29b7cf";

/// A real EAN, and the shape K-Ruoka returns for it.
pub const BANANA: &str = "2000818700008";
/// A weight-priced line catches accidental resets to the default piece unit.
pub const LOOSE_MINCE: &str = "2000111100001";
/// An EAN K-Ruoka has no record of.
pub const PHANTOM: &str = "0000000000000";
/// One of two alternative EANs behind a single personal offer.
pub const OFFER_COFFEE_A: &str = "6420101887654";
pub const OFFER_COFFEE_B: &str = "6420101887647";
/// A store id `/kr-api/tos-offers` returns no offers for. Real K-Ruoka never gave the
/// account zero offers at any store this was tried against; this exists to exercise
/// that shape rather than pretend it never happens. Also the anonymous-session shape,
/// measured against a fresh, never-logged-in profile: `200 {"offers": []}`.
pub const NO_OFFERS_STORE: &str = "N000";

/// Synthetic order ids. The newest is still undelivered, as the newest real one was
/// when the endpoint was measured.
pub const ORDER_NEW: &str = "A1B2C3D4";
pub const ORDER_OLD: &str = "E5F6G7H8";
/// The salad mix from the motivating request. A public product barcode.
pub const SALAD: &str = "6410405055194";
/// A store-local bakery product, which `set_cart_item` needs `local_store_id` for.
pub const LOCAL_BREAD: &str = "2000123400001";
/// Planted in every personal field the live history endpoint returns. None of them may
/// ever reach a tool result.
pub const PII_SENTINELS: [&str; 6] = [
    "SENTINEL-FIRST",
    "SENTINEL-EMAIL@example.com",
    "SENTINEL-STREET 1",
    "SENTINEL-PLUSSA",
    "SENTINEL-INSTRUMENT",
    "SENTINEL-DOORCODE",
];

/// One recorded request.
#[derive(Debug, Clone)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub body: Option<Value>,
}

impl Call {
    /// The `type` values of the basket events this call carried, if any.
    pub fn event_types(&self) -> Vec<String> {
        self.body
            .as_ref()
            .and_then(|b| b.as_array())
            .map(|events| {
                events
                    .iter()
                    .filter_map(|e| e["type"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// What the fake should do next.
#[derive(Debug, Clone, Default)]
pub enum Behaviour {
    #[default]
    Normal,
    /// Every call fails this way. For the branches a live anonymous session cannot
    /// reach.
    Fail(&'static str),
    /// Fail the first `n` calls, then behave normally. For asserting that a retry
    /// happens, and happens only once.
    FailFirst { n: usize, kind: &'static str },
}

#[derive(Debug, Default)]
struct State {
    /// `(item_id, ean, amount, unit)`.
    items: Vec<(String, String, f64, String)>,
    calls: Vec<Call>,
    behaviour: Behaviour,
    signed_in: Option<(&'static str, &'static str, &'static str)>,
    /// Event types to record, answer 200 to, and then ignore. K-Ruoka's signature
    /// move: success with nothing changed.
    deaf_to: Vec<&'static str>,
    no_orders: bool,
    shopping_lists: Vec<Value>,
}

#[derive(Clone, Default)]
pub struct MockApi {
    pub delay: std::time::Duration,
    pub lose_patch_response: bool,
    pub change_cart_on_lookup: bool,
    state: Arc<Mutex<State>>,
}

impl MockApi {
    pub fn new() -> Self {
        Self::default()
    }

    /// Report a signed-in account, the way a real logged-in session would.
    pub fn signed_in_as(
        self,
        first: &'static str,
        last: &'static str,
        email: &'static str,
    ) -> Self {
        self.state.lock().unwrap().signed_in = Some((first, last, email));
        self
    }

    pub fn failing_with(self, kind: &'static str) -> Self {
        self.state.lock().unwrap().behaviour = Behaviour::Fail(kind);
        self
    }

    pub fn failing_first(self, n: usize, kind: &'static str) -> Self {
        self.state.lock().unwrap().behaviour = Behaviour::FailFirst { n, kind };
        self
    }

    /// Accept the given event type, answer 200, and change nothing.
    ///
    /// This is not a hypothetical: K-Ruoka does exactly this for `REMOVE-ITEM` and
    /// `SET-ITEM-AMOUNT` with an item id it does not hold, and "it returned 200"
    /// proving nothing is the recurring failure mode this whole codebase guards
    /// against. Without a fake that can be deaf, a guard that checks
    /// the *result* is indistinguishable from one that checks the status.
    pub fn deaf_to(self, event_type: &'static str) -> Self {
        self.state.lock().unwrap().deaf_to.push(event_type);
        self
    }

    pub fn with_shopping_lists(self, lists: Vec<Value>) -> Self {
        self.state.lock().unwrap().shopping_lists = lists;
        self
    }

    /// An account that has never ordered online.
    pub fn without_orders(self) -> Self {
        self.state.lock().unwrap().no_orders = true;
        self
    }

    /// Seed an item, bypassing the API, so tests can start from a populated cart.
    pub fn with_item(self, ean: &str, amount: f64, unit: &str) -> Self {
        self.state.lock().unwrap().items.push((
            ean.to_string(),
            ean.to_string(),
            amount,
            unit.to_string(),
        ));
        self
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }

    /// Requests that carried basket events, i.e. the mutations.
    pub fn mutations(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.method == "PATCH")
            .collect()
    }

    /// Flattened event types across every mutation, in order.
    pub fn events(&self) -> Vec<String> {
        self.mutations()
            .iter()
            .flat_map(Call::event_types)
            .collect()
    }

    pub fn items(&self) -> Vec<(String, f64, String)> {
        self.state
            .lock()
            .unwrap()
            .items
            .iter()
            .map(|(id, _, amount, unit)| (id.clone(), *amount, unit.clone()))
            .collect()
    }
}

fn basket_json(state: &State) -> Value {
    let items: Vec<Value> = state
        .items
        .iter()
        .map(|(id, ean, amount, unit)| {
            // The placeholder K-Ruoka inserts for an EAN it does not know: no
            // `productDetails.attributes`, no pricing.
            if ean == PHANTOM {
                json!({
                    "id": id, "ean": ean,
                    "name": {"finnish": "Tuntematon tuote", "english": "Unknown product"},
                    "amountInfo": {"amount": amount, "unit": unit},
                    "pricing": null,
                    "productDetails": {"availability": {}},
                })
            } else {
                json!({
                    "id": id, "ean": ean,
                    "name": {"finnish": "Pirkka banaani", "english": "Pirkka banana"},
                    "amountInfo": {"amount": amount, "unit": unit},
                    // Real weight-priced items carry unit "kg" and isApproximate true;
                    // everything else is priced per piece and must NOT be approximate.
                    "pricing": {"price": 0.29, "unit": unit, "isApproximate": unit == "kg"},
                    "allowSubstitutes": true,
                    "productDetails": {
                        "attributes": {"ean": ean}, "availability": {},
                        "category": {}, "soldBy": "piece",
                    },
                })
            }
        })
        .collect();

    let total = 0.29 * state.items.iter().map(|(_, _, a, _)| *a).sum::<f64>();
    let (first, last, email) = state.signed_in.unwrap_or(("", "", ""));
    json!({
        "schemaVersion": 5,
        "id": BASKET_ID,
        "name": "Ostoskori",
        "userInfo": {"firstName": first, "lastName": last, "email": email, "phoneNumber": ""},
        "items": items,
        "priceSummary": {
            "itemsSubTotal": total, "grandTotal": total,
            "plussaSavings": {"total": 0, "type": "POTENTIAL"},
        },
        "store": {"id": STORE, "name": STORE_NAME},
        "substitutionDefault": true,
    })
}

/// `ADD-ITEM`: replaces the amount for an EAN already present rather than
/// accumulating, caps at 999 (both observed against the live site), and a
/// non-positive amount adds nothing.
fn apply_add_item(state: &mut State, event: &Value) {
    let item = &event["item"];
    let ean = item["ean"].as_str().unwrap_or_default().to_string();
    let amount = item["amountInfo"]["amount"].as_f64().unwrap_or(0.0);
    let unit = item["amountInfo"]["unit"]
        .as_str()
        .unwrap_or("kpl")
        .to_string();
    if amount <= 0.0 {
        return;
    }
    let amount = amount.min(999.0);
    match state.items.iter_mut().find(|(_, e, _, _)| *e == ean) {
        Some(existing) => {
            existing.2 = amount;
            existing.3 = unit;
        }
        // The item id happens to equal the EAN for ordinary products.
        None => state.items.push((ean.clone(), ean, amount, unit)),
    }
}

/// `SET-ITEM-AMOUNT`: an unknown item id is a silent no-op, and 0 or negative
/// removes. Both are faithfully unhelpful here on purpose, matching what was
/// observed against the live site.
fn apply_set_item_amount(state: &mut State, event: &Value) {
    let id = event["itemId"].as_str().unwrap_or_default();
    let amount = event["value"]["amount"].as_f64().unwrap_or(0.0);
    let unit = event["value"]["unit"].as_str().unwrap_or("kpl").to_string();
    let Some(pos) = state.items.iter().position(|(i, _, _, _)| i == id) else {
        return;
    };
    if amount <= 0.0 {
        state.items.remove(pos);
    } else {
        state.items[pos].2 = amount;
        state.items[pos].3 = unit;
    }
}

fn apply_events(state: &mut State, events: &Value) {
    for event in events.as_array().into_iter().flatten() {
        let event_type = event["type"].as_str().unwrap_or_default();
        if state.deaf_to.contains(&event_type) {
            continue;
        }
        match event_type {
            "ADD-ITEM" => apply_add_item(state, event),
            "SET-ITEM-AMOUNT" => apply_set_item_amount(state, event),
            "REMOVE-ITEM" => {
                let id = event["itemId"].as_str().unwrap_or_default();
                state.items.retain(|(i, _, _, _)| i != id);
            }
            "CLEAR-ITEMS" => state.items.clear(),
            _ => {}
        }
    }
}

fn mock_failure(kind: &str) -> ApiError {
    match kind {
        "auth" => ApiError::AuthExpired,
        "cloudflare" => ApiError::Cloudflare {
            detail: "API response, status 403, cf-mitigated: challenge".into(),
        },
        "invalid-store" => ApiError::Api {
            status: 422,
            message: r#"{"name":"InvalidStoreIdError","message":"Invalid store ID undefined"}"#
                .into(),
        },
        other => ApiError::Api {
            status: 500,
            message: format!("mock failure: {other}"),
        },
    }
}

fn paged_offers(path: &str) -> Option<Value> {
    let (term, params) = path
        .strip_prefix("/kr-api/v2/product-search/")?
        .split_once('?')?;
    let offset = params
        .split_once("offset=")?
        .1
        .split_once('&')?
        .0
        .parse::<usize>()
        .ok()?;
    let total = match term {
        "missingTotal" => return Some(json!({"result":[]})),
        "missingHits" => return Some(json!({"totalHits":0})),
        "empty" => 0,
        "paged" => 52,
        "moving" => 52 + usize::from(offset > 0),
        "repeat" => 100,
        "long" => 151,
        _ => return None,
    };
    let mut result = Vec::new();
    for i in offset..total.min(offset + 50) {
        let n = if term == "repeat" { i % 50 } else { i };
        let mut hit = sample_product(&format!("64104050{n:05}"));
        if !matches!(n, 10 | 50 | 51) {
            hit["product"]["mobilescan"]["pricing"]["batch"] = Value::Null;
        }
        result.push(hit);
    }
    Some(json!({"totalHits":total, "result":result}))
}

fn sample_product(ean: &str) -> Value {
    json!({"product":{"store":{"id":STORE,"isLocal":false},"ean":ean,"isAvailable":true,
    "mobilescan":{"discountLimited":false,"pricing":{
        "normal":{"price":5.00,"unit":"kpl","soldBy":{"kind":"piece"},"isApproximate":false},
        "batch":{"campaignId":"42","discountSource":"SAP","price":8.00,"amount":2,"unit":"kpl","isApproximate":false,"soldBy":{"kind":"piece"},
            "discountType":"PLUSSA","discountAvailability":{"web":true},
            "startDate":"2020-01-01T00:00:00Z","endDate":"2090-01-01T00:00:00Z"}
    }}}})
}

fn product_details(ean: &str) -> Value {
    let mut hit = sample_product(ean);
    if ean == PHANTOM {
        hit["product"]["ean"] = json!(SALAD);
    }
    if ean == LOCAL_BREAD {
        hit["product"]["store"]["isLocal"] = json!(true);
    }
    hit["product"]["productAttributes"] = match ean {
        SALAD => json!({
            "ean":ean, "productContents":{"fi":"Maito, kaura","en":"Milk, oat"},
            "localizedAllergens":{"contains":{"fi":["Maito"]},"mayContain":{"en":["Nuts"]},"freeFrom":{"fi":[]}},
            "origin":{"countryOfOrigin":"fi"},
            "localizedNutritionalAttributes":[{"attribute":"freeOfLactose"}],
            "nutritionalContents":[{"basis":{"fi":"100 g"},"nutrients":{"energyKcal":46,"protein":{"amount":3.1}}}],
            "contactInformation":"ignored"
        }),
        LOOSE_MINCE => json!({"ean":SALAD}),
        BANANA => json!({"ean":ean,"responsibility":[{"name":"vegan"}]}),
        _ => json!({"ean":ean}),
    };
    hit
}

fn package_lookup(path: &str) -> Option<Value> {
    if let Some((ean, _)) = path
        .strip_prefix("/kr-api/v4/products/")
        .and_then(|p| p.split_once('?'))
    {
        return Some(product_details(ean));
    }
    if let Some(page) = paged_offers(path) {
        return Some(page);
    }
    if path.starts_with("/kr-api/v2/product-search/jauheliha?") {
        let pack = |ean: &str, ingredient: &str, path: &str, price: f64, size: f64, unit: &str| {
            json!({
                "product":{"ean":ean,"category":{"path":path},"ingredientId":ingredient,"isAvailable":true,
                    "store":{"id":STORE,"isLocal":false},"localizedName":{"finnish":"Jauheliha"},
                    "mobilescan":{"discountLimited":false,"pricing":{"normal":{
                        "price":price,"unit":"kpl","soldBy":{"kind":"piece"},"isApproximate":false,
                        "unitPrice":{"contentSize":size,"unit":unit}
                    }}}}
            })
        };
        let mut bundle = pack("333", "beef", "mince", 7.0, 0.3, "kg");
        bundle["product"]["mobilescan"]["pricing"]["batch"] = json!({
            "price":8.0,"amount":2,"unit":"kpl","isApproximate":false,"soldBy":{"kind":"piece"},
            "discountType":"PLUSSA","discountAvailability":{"web":true},
            "startDate":"2020-01-01T00:00:00Z","endDate":"2090-01-01T00:00:00Z"});
        return Some(json!({"totalHits":8,"result":[
            pack("111","beef","mince",5.99,0.4,"kg"),
            pack("222","beef","mince",10.99,0.6,"kg"),bundle,
            pack("444","mixed","mince",1.0,0.6,"kg"),
            pack("555","beef","prepared",1.0,0.6,"kg"),
            pack("666","beef","mince",1.0,0.6,"l"),
            pack("777","","mince",1.0,0.6,"kg"),
            pack("888","beef","mince",1.0,0.6001,"kg")]}));
    }
    if path.starts_with("/kr-api/v2/product-search/") && path.contains("storeId=N999&") {
        return Some(json!({"totalHits":80,"result":[
            {"product":{"store":{"id":"N999","isLocal":false},"ean":OFFER_COFFEE_A,"isAvailable":true,
                "mobilescan":{"discountLimited":false,"pricing":{
                    "normal":{"price":5.00,"unit":"kpl","soldBy":{"kind":"piece"},"isApproximate":false},
                    "batch":{"price":8.00,"amount":2,"unit":"kpl","isApproximate":false,"soldBy":{"kind":"piece"},
                        "discountType":"PLUSSA","discountAvailability":{"web":true},
                        "startDate":"2020-01-01T00:00:00Z","endDate":"2090-01-01T00:00:00Z"}
                }}}},
            {"product":{"ean":OFFER_COFFEE_B,"isAvailable":false}}
        ]}));
    }
    let (query, _) = path
        .strip_prefix("/kr-api/v2/product-search/")?
        .split_once('?')?;
    let ean = if query == "salaatti" { SALAD } else { query };
    if !matches!(
        ean,
        BANANA | SALAD | PHANTOM | LOOSE_MINCE | LOCAL_BREAD | OFFER_COFFEE_A | OFFER_COFFEE_B
    ) {
        return None;
    }
    let kind = if ean == LOOSE_MINCE {
        "weight"
    } else {
        "piece"
    };
    let store = if ean == OFFER_COFFEE_B { "N000" } else { STORE };
    Some(json!({
        "totalHits": 1,
        "result": [{"product": {
            "ean": ean,
            "isAvailable": ean != OFFER_COFFEE_A,
            "store": {"id": store, "isLocal": ean == LOCAL_BREAD},
            "mobilescan": {"pricing": {"normal": {
                "soldBy": {"kind": kind}, "unit": "kpl", "isApproximate": false
            }}}
        }}]
    }))
}

/// Read-only endpoints whose answer depends on nothing but the request.
fn canned_response(path: &str, body: Option<&Value>) -> Option<Value> {
    if let Some(reply) = body.and_then(|b| store_promotions(path, b)) {
        return Some(reply);
    }
    if let Some(hit) = package_lookup(path) {
        return Some(hit);
    }
    // Search: shaped like the live responses, including the awkward bits the view
    // types have to cope with. Price lives under `mobilescan`, not at the top level,
    // and the second hit deliberately has neither a price nor a brand -- a real
    // search returns such rows, and a fake that always supplies them would let a
    // panicking unwrap through.
    if path.starts_with("/kr-api/v2/product-search/") {
        return Some(json!({
            "totalHits": 169,
            "result": [
                {"product": {
                    "ean": BANANA,
                    "isAvailable": true,
                    "localizedName": {"finnish": "Pirkka banaani", "english": "Pirkka banana"},
                    "brand": {"name": "Pirkka"},
                    "mobilescan": {"pricing": {"normal": {
                        "price": 0.3, "unit": "kpl", "isApproximate": true,
                        "unitPrice": {"value": 1.69, "unit": "kg"},
                    }}},
                }},
                {"product": {
                    "ean": LOOSE_MINCE,
                    "isAvailable": false,
                    "localizedName": {"finnish": "Irtojauheliha"},
                }},
            ],
        }));
    }
    if path == "/kr-api/stores/search" {
        return Some(json!({
            "totalHits": 2,
            "results": [
                {
                    "id": STORE, "name": STORE_NAME, "location": "Helsinki",
                    "chainName": "K-Citymarket", "isWebStore": true,
                    "hasPickup": true, "hasHomeDelivery": true,
                },
                // A real store with no online cart, which the tool has to surface
                // rather than hide: its id is valid but useless to the other tools.
                {
                    "id": "K815", "name": "K-Market Ruoholahti", "location": "Helsinki",
                    "chainName": "K-Market", "isWebStore": false,
                },
            ],
        }));
    }

    // Two offers, each exercising a case the first alone would not: multiple
    // alternative products (only one of which is available), and a missing
    // `normalPricing` alongside a bundle `unit` ("3 kpl", not a per-item one).
    if path == "/kr-api/tos-offers" {
        let store_id = body.and_then(|b| b["storeId"].as_str()).unwrap_or_default();
        if store_id == "N998" {
            return Some(json!({"offers":"malformed"}));
        }
        if store_id == "N999" {
            return Some(json!({"offers":[{
                "pricing":{"price":3.00,"unit":{"fi":"pkt"}},"validUntil":"2080-01-01T00:00:00Z",
                "remainingQuantity":1,"products":[{"product":{"ean":OFFER_COFFEE_A,"isAvailable":true}}]
            }]}));
        }
        if store_id == NO_OFFERS_STORE {
            return Some(json!({ "offers": [] }));
        }
        return Some(json!({
            "offers": [
                {
                    "localizedTitle": {"finnish": "PIRKKA Kanan fileesuikaleet 400-450 g"},
                    "normalPricing": {"price": 3.77},
                    "pricing": {
                        "price": 3.25, "discountPercentage": "-13 %",
                        "unit": {"fi": "rs", "sv": "rs"},
                    },
                    "remainingQuantity": 2,
                    "validUntil": "2026-08-09T20:59:59.999Z",
                    "products": [
                        {"product": {
                            "ean": BANANA,
                            "localizedName": {"finnish": "Pirkka banaani"},
                            "isAvailable": true,
                        }},
                    ],
                },
                {
                    "localizedTitle": {"finnish": "KULTA KATRIINA Jauhetut kahvit"},
                    "pricing": {
                        "price": 10.0, "discountPercentage": "-57-65 %",
                        "unit": {"fi": "3 kpl", "sv": "3 st"},
                    },
                    "products": [
                        {"product": {
                            "ean": OFFER_COFFEE_A,
                            "localizedName": {"finnish": "Kulta Katriina vaalea"},
                            "isAvailable": true,
                        }},
                        {"product": {
                            "ean": OFFER_COFFEE_B,
                            "localizedName": {"finnish": "Kulta Katriina tumma"},
                            "isAvailable": false,
                        }},
                    ],
                },
            ],
        }));
    }
    None
}

#[async_trait::async_trait]
impl KrApi for MockApi {
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ApiError> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let mut state = self.state.lock().unwrap();
        state.calls.push(Call {
            method: method.to_string(),
            path: path.to_string(),
            body: body.cloned(),
        });

        let failure = match state.behaviour {
            Behaviour::Normal => None,
            Behaviour::Fail(kind) => Some(kind),
            Behaviour::FailFirst { n, kind } => {
                if state.calls.len() <= n {
                    Some(kind)
                } else {
                    None
                }
            }
        };
        if let Some(kind) = failure {
            return Err(mock_failure(kind));
        }

        if self.change_cart_on_lookup && path.starts_with("/kr-api/v4/products/") {
            state.items[0].2 += 1.0;
        }
        if let Some(response) = canned_response(path, body) {
            return Ok(response);
        }

        if let Some(query) = path.strip_prefix("/kr-api/shopping-lists?storeId=") {
            // Small synthetic pages exercise both a full page and a short final one.
            let (_, offset) = query.split_once("&offset=").expect("missing offset");
            let offset = offset.parse::<usize>().expect("numeric offset");
            let page = state
                .shopping_lists
                .iter()
                .skip(offset)
                .take(2)
                .collect::<Vec<_>>();
            return Ok(json!(page));
        }

        if let Some(rest) = path.strip_prefix("/kr-api/v2/shoppinghistory") {
            return shopping_history(rest, state.no_orders);
        }

        if path.starts_with("/kr-api/basket/by-id/")
            && let Some(events) = body
        {
            apply_events(&mut state, events);
            if self.lose_patch_response {
                return Err(mock_failure("lost response"));
            }
        }
        Ok(basket_json(&state))
    }
}

/// Run the real `CartServer` against `api`, over a real in-process MCP connection.
///
/// Not a shortcut past the protocol: this is `tokio::io::duplex`, so requests are
/// serialised to JSON-RPC, framed, parsed, routed by rmcp and deserialised into the
/// tool argument structs exactly as they are for a real client over stdio. Calling
/// the Rust methods directly would skip the schemas, the argument deserialisation
/// and the error mapping, which is most of what can break.
pub async fn connect(
    api: MockApi,
) -> anyhow::Result<(rmcp::service::RunningService<rmcp::RoleClient, ()>, MockApi)> {
    connect_server(api, std::convert::identity).await
}

async fn connect_server(
    api: MockApi,
    configure: impl FnOnce(k_ruoka_mcp::mcp::CartServer) -> k_ruoka_mcp::mcp::CartServer,
) -> anyhow::Result<(rmcp::service::RunningService<rmcp::RoleClient, ()>, MockApi)> {
    use rmcp::ServiceExt;

    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    let handle = api.clone();
    let server = k_ruoka_mcp::mcp::CartServer::new(Arc::new(api));
    let server = configure(server);
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_io).await {
            let _ = running.waiting().await;
        }
    });
    let client = ().serve(client_io).await?;
    Ok((client, handle))
}

/// Like [`connect`], but with a persistence file for the default store at `store_path`.
pub async fn connect_with_store_path(
    api: MockApi,
    store_path: std::path::PathBuf,
) -> anyhow::Result<(rmcp::service::RunningService<rmcp::RoleClient, ()>, MockApi)> {
    connect_server(api, |server| server.with_default_store_path(store_path)).await
}

/// A scripted [`LoginFlow`], so the login tools can be tested without a browser.
///
/// The real one spawns `k-ruoka-mcp login` and waits for a human, which no test can do.
/// What is worth testing above that seam is the same thing as everywhere else here: that
/// the tool exists, routes, and hands the caller something usable.
#[derive(Clone, Default)]
pub struct MockLogin {
    state: Arc<Mutex<MockLoginState>>,
}

#[derive(Default)]
struct MockLoginState {
    calls: Vec<String>,
    /// What `status` should report next, so a test can walk through the flow.
    next_state: Option<(&'static str, Option<&'static str>)>,
}

impl MockLogin {
    pub fn new() -> Self {
        Self::default()
    }

    /// Make the next `login_status` report this state, and account if any.
    pub fn reporting(self, state: &'static str, account: Option<&'static str>) -> Self {
        self.state.lock().unwrap().next_state = Some((state, account));
        self
    }

    pub fn calls(&self) -> Vec<String> {
        self.state.lock().unwrap().calls.clone()
    }
}

#[async_trait::async_trait]
impl k_ruoka_mcp::login_flow::LoginFlow for MockLogin {
    async fn start(
        &self,
        debug_port: u16,
    ) -> Result<k_ruoka_mcp::login_flow::LoginProgress, ApiError> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(format!("start:{debug_port}"));
        Ok(serde_json::from_value(json!({
            "state": "waiting",
            "detail": "A browser is open.",
            "instructions": "1. Switch to it and pick the tab titled ...",
        }))
        .unwrap())
    }

    async fn status(&self) -> Result<k_ruoka_mcp::login_flow::LoginProgress, ApiError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push("status".to_string());
        let (name, account) = state.next_state.unwrap_or(("waiting", None));
        Ok(serde_json::from_value(json!({
            "state": name,
            "detail": "scripted",
            "account": account,
        }))
        .unwrap())
    }

    async fn cancel(&self) -> Result<k_ruoka_mcp::login_flow::LoginProgress, ApiError> {
        self.state.lock().unwrap().calls.push("cancel".to_string());
        Ok(serde_json::from_value(json!({
            "state": "notStarted",
            "detail": "Login cancelled.",
        }))
        .unwrap())
    }
}

/// Like [`connect`], with the login tools wired to a scripted flow.
pub async fn connect_with_login(
    api: MockApi,
    login: MockLogin,
) -> anyhow::Result<(
    rmcp::service::RunningService<rmcp::RoleClient, ()>,
    MockApi,
    MockLogin,
)> {
    use rmcp::ServiceExt;

    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    let api_handle = api.clone();
    let login_handle = login.clone();
    let server = k_ruoka_mcp::mcp::CartServer::with_login(Arc::new(api), Arc::new(login));
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_io).await {
            let _ = running.waiting().await;
        }
    });
    let client = ().serve(client_io).await?;
    Ok((client, api_handle, login_handle))
}

/// How the server reported a failure. MCP has two channels and the difference
/// decides whether the model ever sees the text (see `ToolFailure`).
#[derive(Debug)]
pub enum Failure {
    /// A JSON-RPC error. The client may treat this as a transport failure.
    Protocol(String),
    /// A normal result carrying `isError: true`. The model sees the text.
    ToolError(String),
}

impl Failure {
    pub fn text(&self) -> &str {
        match self {
            Self::Protocol(t) | Self::ToolError(t) => t,
        }
    }
}

/// Like [`call_tool`], but keeps the two failure channels distinguishable.
pub async fn try_call_tool(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &'static str,
    args: Value,
) -> Result<Value, Failure> {
    use rmcp::model::CallToolRequestParams;

    let mut params = CallToolRequestParams::new(name);
    if let Some(obj) = args.as_object() {
        params = params.with_arguments(obj.clone());
    }
    let result = match client.call_tool(params).await {
        Ok(r) => r,
        Err(e) => return Err(Failure::Protocol(e.to_string())),
    };
    let text = result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n");
    if result.is_error.unwrap_or(false) {
        return Err(Failure::ToolError(text));
    }
    Ok(result.structured_content.unwrap_or(Value::String(text)))
}

/// Call a tool and return its structured result, or the error message.
pub async fn call_tool(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &'static str,
    args: Value,
) -> Result<Value, String> {
    try_call_tool(client, name, args)
        .await
        .map_err(|f| f.text().to_string())
}

/// Each order carries the personal fields the live one does, filled with
/// [`PII_SENTINELS`], so a test can prove none of them leak.
fn order_json(id: &str, status: &str, editable: bool, with_items: bool) -> Value {
    let mut order = json!({
        "orderId": id,
        "createdAt": "2026-11-20T08:13:46.862Z",
        "updatedAt": "2026-11-20T08:13:46.862Z",
        "cutOffTime": "2026-11-20T20:00:00+02:00",
        "orderStatus": status,
        "isEditable": editable,
        "deliveryMethod": "homeDelivery",
        "deliveryPrice": 7.9,
        "deliveryTime": {
            "allowAlcohol": true, "areaId": 1,
            "deliveryStart": "2026-11-21T08:00:00+02:00",
            "deliveryEnd": "2026-11-21T10:00:00+02:00",
        },
        "storeId": STORE,
        "storeName": STORE_NAME,
        "totalPrice": 42.5,
        "lang": "fi",
        "shoppingListName": "",
        "ageVerificationRequired": false,
        "messageToDelivery": PII_SENTINELS[5],
        "paymentInfo": {
            "marketPayInstrumentId": PII_SENTINELS[4],
            "paymentMethod": "card",
            "usePlussaraha": false,
        },
        "userInfo": {
            "firstName": PII_SENTINELS[0], "lastName": PII_SENTINELS[0],
            "email": PII_SENTINELS[1], "phoneNumber": PII_SENTINELS[0],
            "streetAddress": PII_SENTINELS[2], "zipCode": "00100", "city": "Helsinki",
            "plussaCard": PII_SENTINELS[3],
        },
    });
    if with_items {
        order["deliveryItemEan"] = json!("2000000000017");
        order["deliveryReservationId"] = json!("res-1");
        order["items"] = json!([
            {
                "ean": SALAD,
                "name": "Pirkka Provence salaattisekoitus 150 g",
                "localizedName": {"finnish": "Pirkka Provence salaattisekoitus 150 g"},
                "amountInfo": {"amount": 2, "unit": "kpl"},
                "allowSubstitutes": false,
                "available": true, "isAvailable": true,
                "isUtility": false, "nonExisting": false,
                "visiblePrice": 1.99, "visiblePriceUnit": "kpl",
                "rawProduct": {"ean": SALAD, "store": {"id": STORE, "isLocal": false}},
            },
            {
                "ean": LOCAL_BREAD,
                "name": "Leipomon ruisleipa",
                "localizedName": {},
                "amountInfo": {"amount": 1, "unit": "kpl"},
                "allowSubstitutes": true,
                "available": true, "isAvailable": true,
                "visiblePrice": 3.49,
                "rawProduct": {"ean": LOCAL_BREAD, "store": {"id": STORE, "isLocal": true}},
            },
        ]);
    }
    order
}

/// `rest` is what follows `/kr-api/v2/shoppinghistory` in the path.
fn shopping_history(rest: &str, no_orders: bool) -> Result<Value, ApiError> {
    let all = if no_orders {
        vec![]
    } else {
        vec![
            (ORDER_NEW, "ORDER_RECEIVED", true),
            (ORDER_OLD, "ORDER_DELIVERED", false),
        ]
    };
    if let Some(id) = rest.strip_prefix('/') {
        return all
            .iter()
            .find(|(o, ..)| *o == id)
            .map(|(o, status, editable)| order_json(o, status, *editable, true))
            .ok_or(ApiError::Api {
                status: 404,
                message: "Not Found".into(),
            });
    }
    let param = |name: &str| -> usize {
        rest.trim_start_matches('?')
            .split('&')
            .find_map(|kv| kv.strip_prefix(&format!("{name}=")))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    let (offset, limit) = (param("offset"), param("limit"));
    let data: Vec<Value> = all
        .iter()
        .skip(offset)
        .take(if limit == 0 { 20 } else { limit })
        .map(|(o, status, editable)| order_json(o, status, *editable, false))
        .collect();
    Ok(json!({ "offset": offset, "limit": limit, "data": data }))
}

fn promotion(ean: &str, price: f64, bundle: u16) -> Value {
    let mut offer = json!({"campaignId":"chain","price":price,"unit":"kpl","isApproximate":false,
        "soldBy":{"kind":"piece"},"discountAvailability":{"web":true},"discountType":"PLUSSA",
        "startDate":"2020-01-01T00:00:00Z","endDate":"2080-01-01T00:00:00Z","maxItems":4});
    let key = if bundle > 1 {
        offer["amount"] = json!(bundle);
        "batch"
    } else {
        "discount"
    };
    json!({"product":{"ean":ean,"localizedName":{"finnish":"Testi"},"store":{"id":STORE,"isLocal":false},
        "isAvailable":true,"mobilescan":{"discountLimited":false,"pricing":{
        "normal":{"price":5.0,"unit":"kpl","isApproximate":false,"soldBy":{"kind":"piece"}},(key):offer}}}})
}

fn store_promotions(path: &str, body: &Value) -> Option<Value> {
    match path {
        "/kr-api/offer-categories" => {
            Some(json!({"offerCategories":[{"slug":"juomat","count":20}]}))
        }
        "/kr-api/offer-category" => Some(json!({"totalHits":20,"offers":[
            {"id":"a","campaignId":"chain","product":promotion(BANANA,4.0,1)},
            {"id":"b","campaignId":"chain","localizedTitle":{"finnish":"Kahvit"}},
            {"id":"c","campaignId":"other","product":promotion(SALAD,1.0,1)},
            {"id":"d","campaignId":"chain","product":promotion(BANANA,4.0,1)}
        ]})),
        "/kr-api/fetch-offers" if body["storeId"] == NO_OFFERS_STORE => {
            Some(json!({"error":"missing"}))
        }
        "/kr-api/fetch-offers" => Some(json!({"offers":[
            {"id":"b","campaignId":"chain","localizedTitle":{"finnish":"Kahvit"},
              "products":[promotion(OFFER_COFFEE_A,7.0,2),promotion(OFFER_COFFEE_B,6.0,2)]},
            {"id":"unknown","campaignId":"chain","products":[promotion(SALAD,1.0,1)]}
        ]})),
        _ => None,
    }
}
