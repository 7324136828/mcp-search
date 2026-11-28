//! Port of test_multi_session.py: explicit session ids, default-session
//! selection and closing sessions one at a time. Launches Edge, so #[ignore].

#[allow(dead_code)]
mod common;

use common::{data_page, isolate_edge, run};
use mcp_search_server::browser::BrowserManager;
use serde_json::json;

#[tokio::test]
#[ignore = "launches Edge"]
async fn explicit_and_default_sessions() {
    let _root = isolate_edge("multi");
    let manager = BrowserManager::new();

    println!("=== Opening session_a and session_b ===");
    let a = manager
        .open_session(Some("session_a"), Some(true))
        .await
        .expect("open session_a");
    assert_eq!(a.session_id, "session_a");
    let b = manager
        .open_session(Some("session_b"), Some(true))
        .await
        .expect("open session_b");
    assert_eq!(b.session_id, "session_b");

    let status = manager.status().await;
    assert_eq!(status.sessions.len(), 2);
    assert_eq!(status.default_session_id.as_deref(), Some("session_b"));

    println!("=== Interacting with session_a explicitly ===");
    let res_a = run(
        &a,
        json!([
            {"op": "goto", "url": data_page("a-title", "a-body")},
            {"op": "title"}
        ]),
    )
    .await;
    assert_eq!(res_a["status"], "success", "{res_a}");
    assert_eq!(res_a["result"][1], "a-title");
    assert_eq!(res_a["session_id"], "session_a");

    println!("=== Interacting with session_b via the default session ===");
    let default = manager.get_session(None).await.expect("default session");
    assert_eq!(default.session_id, "session_b");
    let res_b = run(&default, json!([{"op": "evaluate", "script": "'done_b'"}])).await;
    assert_eq!(res_b["result"][0], "done_b", "{res_b}");
    assert_eq!(res_b["session_id"], "session_b");

    println!("=== Closing session_b ===");
    let close_b = manager.close_session(Some("session_b")).await;
    assert_eq!(close_b["status"], "closed");
    let remaining = close_b["remaining_sessions"].as_array().expect("remaining list");
    assert!(remaining.iter().any(|s| s == "session_a"), "{close_b}");
    assert_eq!(close_b["default_session_id"], "session_a");

    println!("=== Closing session_a ===");
    let close_a = manager.close_session(None).await;
    assert_eq!(close_a["status"], "closed");
    assert!(close_a["remaining_sessions"].as_array().expect("list").is_empty());
    assert!(manager.browser().await.is_none());
}
