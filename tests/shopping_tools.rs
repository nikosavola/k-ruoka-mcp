mod support;

use rmcp::model::CallToolRequestParams;
use serde_json::{Value, json};
use support::{BANANA, LOOSE_MINCE, MockApi, SALAD, STORE, call_tool, connect};

fn check_result_fields(schema: &Value) {
    match schema {
        Value::Array(values) => values.iter().for_each(check_result_fields),
        Value::Object(object) => {
            if let Some(fields) = schema["properties"].as_object() {
                for name in fields.keys() {
                    assert!(!name.contains('_'), "Expected camelCase for {name}");
                }
            }
            object.values().for_each(check_result_fields);
        }
        _ => {}
    }
}

#[tokio::test]
async fn routes_and_schema_limits() -> anyhow::Result<()> {
    let (client, api) = connect(MockApi::new()).await?;
    let tools = client.list_all_tools().await?;
    assert_eq!(tools.len(), 19);
    for tool in &tools {
        check_result_fields(&serde_json::to_value(tool.output_schema.as_ref().unwrap())?);
    }
    for name in [
        "add_to_cart",
        "add_to_cart_batch",
        "update_cart_item",
        "remove_from_cart",
        "search_products_batch",
    ] {
        assert!(!tools.iter().any(|t| t.name == name));
        assert!(
            client
                .call_tool(CallToolRequestParams::new(name))
                .await
                .is_err()
        );
    }
    assert!(
        tools
            .iter()
            .all(|t| t.annotations.as_ref().is_some_and(|a| a.title.is_some()))
    );
    let schema = |name| {
        serde_json::to_value(&tools.iter().find(|t| t.name == name).unwrap().input_schema).unwrap()
    };
    let searches = &schema("search_products")["properties"]["queries"];
    assert_eq!(searches["maxItems"], 8);
    assert_eq!(searches["items"]["properties"]["limit"]["maximum"], 50);
    let lines = &schema("ensure_cart_items")["properties"]["items"];
    assert_eq!(lines["minItems"], 1);
    assert_eq!(lines["maxItems"], 6);
    let qty = &lines["items"]["properties"]["quantity"];
    assert_eq!(qty["minimum"], 1);
    assert_eq!(qty["maximum"], 999);
    for (name, count) in [("set_cart_item", 2), ("compare_packages", 3)] {
        let options = schema(name)["oneOf"].as_array().unwrap().clone();
        assert_eq!(options.len(), count);
        assert!(options.iter().all(|o| o["additionalProperties"] == true));
    }
    assert!(api.calls().is_empty());
    Ok(())
}

#[tokio::test]
async fn keeps_structured_data_and_readable_failures() -> anyhow::Result<()> {
    let (client, _) = connect(MockApi::new()).await?;
    let params = CallToolRequestParams::new("get_cart")
        .with_arguments(json!({"store_id":STORE}).as_object().unwrap().clone());
    let result = client.call_tool(params).await?;
    assert!(result.structured_content.unwrap()["items"].is_array());
    assert_eq!(result.content.len(), 1);
    assert_eq!(
        result.content[0].as_text().unwrap().text,
        "See structuredContent."
    );
    let error = client
        .call_tool(CallToolRequestParams::new("get_cart"))
        .await?;
    assert_eq!(error.is_error, Some(true));
    assert!(
        error.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("set_default_store")
    );
    Ok(())
}

#[tokio::test]
async fn search_filters_per_term_and_shares_personal_offers() -> anyhow::Result<()> {
    let (client, api) = connect(MockApi::new()).await?;
    let mut args = json!({"store_id":"N999","queries":[
        {"query":"kahvi","quantity":1,"offers_only":true,"limit":8},
        {"query":"suodatinkahvi","quantity":2,"offers_only":true}
    ]});
    let view = call_tool(&client, "search_products", args.clone())
        .await
        .unwrap();
    assert_eq!(view["results"]["kahvi"]["results"], json!([]));
    assert_eq!(
        view["results"]["suodatinkahvi"]["results"][0]["bestDeal"]["totalCents"],
        800
    );
    assert!(api.calls()[0].path.ends_with("limit=50"));
    assert!(api.calls()[1].path.ends_with("limit=50"));
    args["include_personal_offers"] = json!(true);
    let view = call_tool(&client, "search_products", args).await.unwrap();
    assert_eq!(
        view["results"]["kahvi"]["results"][0]["bestDeal"]["source"],
        "omaPlussa"
    );
    assert_eq!(api.calls().len(), 5);
    assert_eq!(api.calls()[4].path, "/kr-api/tos-offers");
    assert_eq!(view["unfinishedQueries"], json!([]));
    assert!(api.mutations().is_empty());
    Ok(())
}

#[tokio::test]
async fn search_preserves_history_and_query_keys() -> anyhow::Result<()> {
    let (client, api) = connect(MockApi::new()).await?;
    let view = call_tool(
        &client,
        "search_products",
        json!({"store_id":STORE,"queries":[{"query":"salaatti"}],"use_history":true}),
    )
    .await
    .unwrap();
    assert!(api.calls()[0].path.ends_with("limit=10"));
    assert_eq!(view["purchasesByEan"], json!({(SALAD):1}));
    assert_eq!(view["deliveredOrdersChecked"], 1);
    assert_eq!(view["historyUnavailable"], false);
    let recurring = call_tool(&client, "get_recurring_products", json!({"store_id":STORE}))
        .await
        .unwrap();
    assert_eq!(recurring["deliveredOrdersChecked"], 1);
    let view = call_tool(
        &client,
        "compare_packages",
        json!({"store_id":STORE,"query":"jauheliha","reference_ean":"111","grams":600}),
    )
    .await
    .unwrap();
    assert_eq!(view["reference"]["totalCents"], 1198);
    assert_eq!(view["alternatives"][1]["savingsVsReferenceCents"], 99);
    assert!(api.mutations().is_empty());
    Ok(())
}

#[tokio::test]
async fn rejects_bad_requests_before_store_access() -> anyhow::Result<()> {
    let (client, api) = connect(MockApi::new()).await?;
    for queries in [
        json!([]),
        json!([{"query":" " }]),
        json!([{"query":"a"},{"query":" a "}]),
        json!([{"query":"a","limit":40},{"query":"b","limit":11}]),
        json!([{"query":"a","quantity":0}]),
        json!([{"query":"a","limit":0}]),
        json!([{"query":"a","quantity":1000}]),
        json!([{"query":"a","offersOnly":true}]),
        json!(vec![json!({"query":"a"}); 9]),
    ] {
        assert!(
            call_tool(
                &client,
                "search_products",
                json!({"store_id":STORE,"queries":queries})
            )
            .await
            .is_err()
        );
    }
    for mut args in [
        json!({"quantity":1}),
        json!({"item_id":BANANA,"ean":BANANA,"quantity":1}),
        json!({"ean":BANANA,"quantity":0}),
        json!({"ean":BANANA,"quantity":1,"allowSubstitutes":false}),
        json!({"ean":BANANA,"quantity":1000}),
        json!({"item_id":BANANA,"quantity":-1}),
        json!({"item_id":" ","quantity":1}),
        json!({"item_id":BANANA,"quantity":1,"allow_substitutes":true}),
        json!({"item_id":BANANA,"quantity":1,"local_store_id":STORE}),
    ] {
        args["store_id"] = json!(STORE);
        assert!(call_tool(&client, "set_cart_item", args).await.is_err());
    }
    for args in [
        json!({"store_id":STORE,"items":[{"ean":BANANA,"quantity":1,"allowSubstitutes":false}]}),
        json!({"store_id":STORE,"items":[{"ean":BANANA,"quantity":1}],"allowSubstitutes":false}),
    ] {
        assert!(call_tool(&client, "ensure_cart_items", args).await.is_err());
    }
    assert!(api.calls().is_empty());
    Ok(())
}

#[tokio::test]
async fn minimums_and_exact_changes_are_distinct() -> anyhow::Result<()> {
    let (client, api) = connect(
        MockApi::new()
            .signed_in_as("Test", "User", "test@example.org")
            .with_item(BANANA, 4.0, "kpl"),
    )
    .await?;
    let args =
        json!({"store_id":STORE,"items":[{"ean":BANANA,"quantity":2},{"ean":SALAD,"quantity":1}]});
    for _ in 0..2 {
        let receipt = call_tool(&client, "ensure_cart_items", args.clone())
            .await
            .unwrap();
        assert_eq!(receipt["verifiedEans"], json!([BANANA, SALAD]));
        assert_eq!(receipt["unverifiedEans"], json!([]));
        assert_eq!(receipt.get("stoppedReason"), Some(&Value::Null));
    }
    assert_eq!(api.mutations().len(), 1);
    let cart = call_tool(
        &client,
        "set_cart_item",
        json!({"store_id":STORE,"ean":BANANA,"quantity":2}),
    )
    .await
    .unwrap();
    assert_eq!(
        cart["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["ean"] == BANANA)
            .unwrap()["amount"],
        2.0
    );
    Ok(())
}

#[tokio::test]
async fn updates_inherit_weight_and_allow_removal_by_item_id() -> anyhow::Result<()> {
    let (client, api) = connect(MockApi::new().with_item(LOOSE_MINCE, 1.5, "kg")).await?;
    for quantity in [0.75, 0.0] {
        let cart = call_tool(
            &client,
            "set_cart_item",
            json!({"store_id":STORE,"item_id":LOOSE_MINCE,"quantity":quantity}),
        )
        .await
        .unwrap();
        if quantity == 0.0 {
            assert_eq!(cart["items"], json!([]));
        } else {
            assert_eq!(cart["items"][0]["unit"], "kg");
        }
    }
    assert_eq!(
        api.mutations()[0].body.as_ref().unwrap()[0]["value"],
        json!({"amount":0.75,"unit":"kg"})
    );
    Ok(())
}

#[tokio::test]
async fn reports_unverified_batch_writes() -> anyhow::Result<()> {
    let (client, _) = connect(
        MockApi::new()
            .signed_in_as("Test", "User", "test@example.org")
            .deaf_to("ADD-ITEM"),
    )
    .await?;
    let receipt = call_tool(
        &client,
        "ensure_cart_items",
        json!({"store_id":STORE,"items":[{"ean":SALAD,"quantity":2}]}),
    )
    .await
    .unwrap();
    assert_eq!(receipt["unverifiedEans"], json!([SALAD]));
    assert!(receipt["stoppedReason"].is_string());
    Ok(())
}

#[tokio::test]
async fn recipe_search_sends_each_result_once() -> anyhow::Result<()> {
    let (client, _) = connect(MockApi::new()).await?;
    let terms = ["salaatti", "banaani", "jauheliha"];
    let args = json!({"store_id":STORE, "queries": terms.map(|query|json!({"query":query}))});
    let result = client
        .call_tool(
            CallToolRequestParams::new("search_products")
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await?;
    assert_eq!(result.content.len(), 1);
    assert_eq!(
        result.content[0].as_text().unwrap().text,
        "See structuredContent."
    );
    let data = result.structured_content.unwrap();
    for term in terms {
        assert!(data["results"][term]["results"].is_array());
    }
    Ok(())
}

#[tokio::test]
async fn incomplete_responses_cannot_prove_there_are_no_offers() -> anyhow::Result<()> {
    let (client, _) = connect(MockApi::new()).await?;
    for term in ["missingHits", "missingTotal"] {
        let args = json!({"store_id": STORE, "queries":[{"query":term,"offers_only":true}]});
        assert!(call_tool(&client, "search_products", args).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn offers_fill_the_requested_limit_and_report_incomplete_scans() -> anyhow::Result<()> {
    for (term, limit, hits, scanned, exhaustive) in [
        ("empty", 1, 0, 0, true),
        ("paged", 1, 1, 50, false),
        ("paged", 2, 2, 52, false),
        ("paged", 3, 3, 52, true),
        ("moving", 4, 3, 53, false),
        ("repeat", 4, 1, 100, false),
        ("long", 4, 3, 150, false),
    ] {
        let (client, api) = connect(MockApi::new()).await?;
        let response = call_tool(
            &client,
            "search_products",
            json!({
                "store_id": STORE, "queries":[{"query":term,"limit":limit,"offers_only":true}]
            }),
        )
        .await
        .unwrap();
        let view = &response["results"][term];
        assert_eq!(view["results"].as_array().unwrap().len(), hits);
        assert_eq!(view["scannedHits"], scanned);
        assert_eq!(view["offersExhaustive"], exhaustive);
        assert!(api.mutations().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn product_declarations_are_bound_to_the_exact_barcode_and_store() -> anyhow::Result<()> {
    let (client, api) = connect(MockApi::new()).await?;
    let result = call_tool(&client, "search_products", json!({
        "store_id": STORE, "queries":[{"query":SALAD,"details":true},{"query":BANANA,"details":true}]
    })).await.unwrap();
    let facts = &result["results"][SALAD]["details"];
    assert_eq!(facts["ingredients"], "Maito, kaura");
    assert_eq!(facts["countryOfOrigin"], "fi");
    assert_eq!(facts["contains"], json!(["Maito"]));
    assert_eq!(facts["mayContain"], json!(["Nuts"]));
    assert!(facts["freeFrom"].is_null());
    assert_eq!(facts["labels"], json!(["freeOfLactose"]));
    assert_eq!(facts["nutrition"][0]["basis"], "100 g");
    assert_eq!(facts["nutrition"][0]["proteinG"], 3.1);
    assert!(facts.get("contactInformation").is_none());
    let vegan = &result["results"][BANANA]["details"];
    assert_eq!(vegan["labels"], json!(["vegan"]));
    assert!(vegan["contains"].is_null());
    assert!(api.calls().iter().all(|c| c.method == "GET"));
    for (store, term) in [
        (STORE, support::PHANTOM),
        (STORE, LOOSE_MINCE),
        ("N000", SALAD),
        (STORE, "maito"),
    ] {
        assert!(
            call_tool(
                &client,
                "search_products",
                json!({
                    "store_id":store, "queries":[{"query":term,"details":true}]
                })
            )
            .await
            .is_err()
        );
    }
    assert_eq!(api.calls().len(), 5);
    assert!(api.mutations().is_empty());
    Ok(())
}

#[tokio::test]
async fn preview_completes_shared_bundles_without_changing_the_cart() -> anyhow::Result<()> {
    let mock = MockApi::new()
        .signed_in_as("Test", "Shopper", "test@example.com")
        .with_item(SALAD, 1.0, "kpl");
    let (client, api) = connect(mock).await?;
    let args = json!({"store_id": STORE, "minimums":[{"ean":SALAD,"quantity":1},{"ean":BANANA,"quantity":1}]});
    let view = call_tool(&client, "get_cart", args.clone()).await.unwrap();
    assert_eq!(view["items"].as_array().unwrap().len(), 1);
    let price = &view["estimate"];
    assert_eq!(price["current"]["totalCents"], 500);
    assert_eq!(price["projected"]["totalCents"], 800);
    assert_eq!(price["additionalCents"], 300);
    let deal = &price["projected"]["applied"][0];
    assert_eq!(deal["assumesMixAndMatch"], true);
    assert_eq!(deal["eans"], json!([BANANA, SALAD]));
    assert_eq!(deal["source"], "plussa");
    assert_eq!(api.calls().len(), 4);
    let mut later = args;
    later["delivery_at"] = json!("2091-01-01T10:00:00+02:00");
    let view = call_tool(&client, "get_cart", later).await.unwrap();
    assert_eq!(view["estimate"]["additionalCents"], 500);
    assert!(api.mutations().is_empty());
    assert_eq!(api.items(), vec![(SALAD.to_owned(), 1.0, "kpl".to_owned())]);
    Ok(())
}

#[tokio::test]
async fn preview_rejects_unverified_prices_and_preserves_larger_quantities() -> anyhow::Result<()> {
    let signed = || MockApi::new().signed_in_as("Test", "Shopper", "test@example.com");
    let args = json!({"store_id":STORE,"minimums":[{"ean":SALAD,"quantity":1}]});
    for mock in [
        MockApi::new(),
        signed().with_item(BANANA, 0.5, "kg"),
        signed().with_item(BANANA, 1.5, "kpl"),
        signed()
            .with_item(SALAD, 1.0, "kpl")
            .with_item(SALAD, 1.0, "kpl"),
        signed().with_item(support::LOCAL_BREAD, 1.0, "kpl"),
    ] {
        let (client, api) = connect(mock).await?;
        assert!(call_tool(&client, "get_cart", args.clone()).await.is_err());
        assert!(api.mutations().is_empty());
    }
    let mut changing = signed().with_item(SALAD, 1.0, "kpl");
    changing.change_cart_on_lookup = true;
    let (client, api) = connect(changing).await?;
    assert!(
        call_tool(&client, "get_cart", args.clone())
            .await
            .unwrap_err()
            .contains("Cart changed")
    );
    assert!(api.mutations().is_empty());
    let (client, api) = connect(signed().with_item(SALAD, 3.0, "kpl")).await?;
    let view = call_tool(&client, "get_cart", args).await.unwrap();
    assert_eq!(view["estimate"]["additionalCents"], 0);
    assert_eq!(view["estimate"]["projected"]["totalCents"], 1300);
    assert!(api.mutations().is_empty());
    Ok(())
}
