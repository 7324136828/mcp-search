//! Port of test_server.py: open the default session, navigate, read the page,
//! check the saved artifacts, close. Launches Edge and needs internet
//! (https://example.com), so it is #[ignore]d; run with
//! `cargo test --test server -- --ignored`.

#[allow(dead_code)]
mod common;

use std::path::Path;

use common::{isolate_edge, run};
use mcp_search_server::browser::BrowserManager;
use serde_json::json;

#[tokio::test]
#[ignore = "launches Edge and needs internet access"]
async fn default_session_navigate_read_close() {
    let _root = isolate_edge("server");
    let manager = BrowserManager::new();

    println!("=== TEST 1: open default session ===");
    let sess = manager
        .open_session(None, Some(true))
        .await
        .expect("open default session");
    assert_eq!(sess.page.url().await.ok().flatten().as_deref(), Some("about:blank"));
    let session_id = sess.session_id.clone();

    println!("=== TEST 2: list sessions ===");
    let status = manager.status().await;
    assert_eq!(status.sessions.len(), 1);
    assert_eq!(status.default_session_id.as_deref(), Some(session_id.as_str()));

    println!("=== TEST 3: navigate and read the title ===");
    let res = run(
        &sess,
        json!([
            {"op": "goto", "url": "https://example.com"},
            {"op": "title"}
        ]),
    )
    .await;
    assert_eq!(res["status"], "success", "{res}");
    assert!(res["page_url"].as_str().unwrap_or("").starts_with("https://example.com"));
    assert_eq!(res["result"][1], "Example Domain", "{res}");

    let html_file = Path::new(res["files"]["html_file"].as_str().unwrap());
    let network_file = Path::new(res["files"]["network_file"].as_str().unwrap());
    let latest_html = Path::new(res["files"]["latest_html_file"].as_str().unwrap());
    assert!(html_file.exists(), "missing {}", html_file.display());
    assert!(network_file.exists(), "missing {}", network_file.display());
    assert!(latest_html.exists(), "missing {}", latest_html.display());
    let html = std::fs::read_to_string(html_file).expect("read html");
    assert!(html.contains("Example Domain"));
    let network: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(network_file).expect("read network"))
            .expect("network.json is JSON");
    assert!(network.as_array().map(|a| !a.is_empty()).unwrap_or(false), "no network entries");

    println!("=== TEST 4: second interaction reads the paragraph ===");
    let res2 = run(&sess, json!([{"op": "text", "selector": "p"}])).await;
    assert_eq!(res2["status"], "success", "{res2}");
    let paragraph = res2["result"][0].as_str().unwrap_or("");
    assert!(paragraph.contains("documentation examples"), "{paragraph}");
    assert!(res2["files"]["html_file"].as_str().unwrap().contains("step_002"));

    println!("=== TEST 5: close session ===");
    let closed = manager.close_session(Some(&session_id)).await;
    assert_eq!(closed["status"], "closed", "{closed}");
    assert!(manager.status().await.sessions.is_empty());
    assert!(manager.browser().await.is_none());
}
