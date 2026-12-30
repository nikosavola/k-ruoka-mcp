//! Read-only latency sample through the MCP router and a real Chrome session.

mod support;

use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use k_ruoka_mcp::browser::{LaunchMode, Session};
use k_ruoka_mcp::mcp::CartServer;
use rmcp::ServiceExt;
use serde_json::{Value, json};

fn has_products(result: &Value) -> bool {
    result["results"].as_array().is_some_and(|products| {
        products.iter().any(|product| {
            product["isAvailable"] == true && product["ean"].as_str().is_some_and(|s| !s.is_empty())
        })
    })
}

fn complete(result: &Value, queries: &[&str]) -> bool {
    if queries.is_empty() {
        return has_products(result);
    }
    result["unfinished_queries"]
        .as_array()
        .is_some_and(Vec::is_empty)
        && result["history_unavailable"] == false
        && queries.iter().all(|q| has_products(&result["results"][*q]))
}

#[test]
fn latency_requires_available_hits_for_every_query() {
    let hit = json!({"results":[{"isAvailable":true,"ean":"123"}]});
    let mut batch =
        json!({"results":{"milk":hit},"unfinished_queries":[],"history_unavailable":false});
    assert!(complete(&hit, &[]));
    assert!(!complete(&json!({"results":[]}), &[]));
    assert!(complete(&batch, &["milk"]));
    assert!(!complete(&batch, &["milk", "eggs"]));
    batch["results"]["milk"]["results"][0]["isAvailable"] = json!(false);
    assert!(!complete(&batch, &["milk"]));
}

#[tokio::test]
#[ignore = "live K-Ruoka search, optional private history"]
async fn shopping_latency() -> Result<()> {
    let profile = std::env::var_os("K_RUOKA_PROFILE")
        .context("Set K_RUOKA_PROFILE to a dedicated scratch directory")?;
    let store = std::env::var("K_RUOKA_TEST_STORE").unwrap_or_else(|_| support::STORE.into());
    let session = Arc::new(Session::new(profile, LaunchMode::Headless)?);
    let server = CartServer::new(session.clone());
    let (a, b) = tokio::io::duplex(1 << 16);
    let handle = tokio::spawn(async move {
        server
            .serve(a)
            .await?
            .waiting()
            .await
            .map_err(anyhow::Error::from)
    });
    let client = ().serve(b).await?;
    let queries = ["naudan jauheliha", "tomaattimurska", "lasagnelevy"];
    let mut cases = vec![
        (
            "single",
            "search_products",
            json!({"query":queries[0],"store_id":store,"limit":5}),
        ),
        (
            "batch",
            "search_products_batch",
            json!({"queries":queries,"store_id":store}),
        ),
    ];
    if std::env::var("K_RUOKA_BENCH_HISTORY").as_deref() == Ok("1") {
        cases.push((
            "history",
            "search_products_batch",
            json!({"queries":queries,"store_id":store,"use_history":true}),
        ));
    }
    let measurement = async {
        if std::env::var("K_RUOKA_BENCH_PREWARM").as_deref() == Ok("1") {
            let start = Instant::now();
            session.with_page(|_| async { Ok(()) }).await?;
            println!("browser prewarm {:?}", start.elapsed());
        }
        for (case, tool, args) in cases {
            let mut warm = Vec::new();
            for run in 0..6 {
                let start = Instant::now();
                let result = support::call_tool(&client, tool, args.clone())
                    .await
                    .map_err(|_| anyhow::anyhow!("{case} failed"))?;
                let elapsed = start.elapsed();
                ensure!(
                    complete(&result, if case == "single" { &[] } else { &queries }),
                    "incomplete {case}"
                );
                if case == "history" {
                    ensure!(
                        result["delivered_orders_checked"]
                            .as_u64()
                            .unwrap_or_default()
                            > 0,
                        "no delivered orders"
                    );
                }
                if run == 0 {
                    println!("{case} first {elapsed:?}");
                } else {
                    warm.push(elapsed);
                }
            }
            warm.sort_unstable();
            println!(
                "{case} warm median {:?}, range {:?} to {:?}",
                warm[2], warm[0], warm[4]
            );
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    client.cancel().await?;
    session.close().await?;
    handle.await??;
    measurement
}
