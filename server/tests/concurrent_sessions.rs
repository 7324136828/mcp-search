//! Port of test_concurrent_sessions.py: several sessions run `interact` at the
//! same time, stay isolated (own tab, page state, artifacts), same-session calls
//! are serialized, different sessions run in parallel. Launches Edge, so #[ignore].
//!
//! Not ported: the Python checks on captured sys.stdout/sys.stderr. Steps have
//! no stdout in the Rust port, so that part is covered by per-step results.

#[allow(dead_code)]
mod common;

use std::time::{Duration, Instant};

use common::{data_page, isolate_edge, program, run};
use mcp_search_server::browser::BrowserManager;
use mcp_search_server::interact::execute;
use serde_json::{json, Value};

const NAMES: [&str; 3] = ["alpha", "beta", "gamma"];

#[tokio::test]
#[ignore = "launches Edge"]
async fn concurrent_sessions_are_isolated_and_serialized() {
    let _root = isolate_edge("concurrent");
    let manager = BrowserManager::new();

    for n in NAMES {
        manager
            .open_session(Some(n), Some(true))
            .await
            .unwrap_or_else(|e| panic!("open {n}: {e}"));
    }
    assert_eq!(manager.status().await.sessions.len(), 3);
    let browser = manager.browser().await.expect("browser running");
    assert_eq!(browser.pages().await.expect("pages").len(), 3, "one tab per session");
    println!("opened 3 sessions, 3 tabs");

    // Overlapping executions: each waits a different time so the runs interleave.
    let runs = NAMES.iter().enumerate().map(|(i, n)| {
        let manager = &manager;
        async move {
            let sess = manager.get_session(Some(n)).await.expect("session");
            let steps = json!([
                {"op": "goto", "url": data_page(&format!("{n}-title"), &format!("{n}-body"))},
                {"op": "wait_ms", "ms": 400 + 200 * i},
                {"op": "evaluate", "script": format!("'{n}-result'")},
            ]);
            (n, execute(&sess, program(steps)).await)
        }
    });
    let results = futures::future::join_all(runs).await;

    let mut html_files = std::collections::HashSet::new();
    for (n, res) in &results {
        assert_eq!(res["status"], "success", "{n}: {res}");
        assert_eq!(res["session_id"].as_str(), Some(**n));
        assert_eq!(res["result"][2], format!("{n}-result"), "{n}: {res}");
        assert_eq!(res["page_title"], format!("{n}-title"), "{n}: {res}");
        let html_file = res["files"]["html_file"].as_str().expect("html_file").to_string();
        let html = std::fs::read_to_string(&html_file).expect("read html");
        assert!(html.contains(&format!("{n}-body")), "{n}: wrong page in {html_file}");
        html_files.insert(html_file);
    }
    assert_eq!(html_files.len(), 3, "sessions must not share artifacts");
    println!("3 concurrent interacts: results and artifacts isolated per session");

    // Same session used by two concurrent calls: serialized, not overlapping.
    let timing = json!([{
        "op": "evaluate",
        "script": "const t0 = Date.now(); await new Promise(r => setTimeout(r, 300)); return [t0, Date.now()];"
    }]);
    let alpha = manager.get_session(Some("alpha")).await.expect("alpha");
    let (a, b) = futures::future::join(run(&alpha, timing.clone()), run(&alpha, timing)).await;
    let span = |r: &Value| {
        (
            r["result"][0][0].as_f64().unwrap_or(0.0),
            r["result"][0][1].as_f64().unwrap_or(0.0),
        )
    };
    let mut spans = [span(&a), span(&b)];
    spans.sort_by(|x, y| x.0.total_cmp(&y.0));
    let ((_s1, e1), (s2, _e2)) = (spans[0], spans[1]);
    assert!(s2 >= e1 - 10.0, "same-session calls overlapped: {spans:?}");
    println!("same-session concurrent calls serialized OK");

    // Different sessions run genuinely in parallel.
    let started = Instant::now();
    let sleep = json!([{"op": "wait_ms", "ms": 600}]);
    let sa = manager.get_session(Some("alpha")).await.expect("alpha");
    let sb = manager.get_session(Some("beta")).await.expect("beta");
    let sg = manager.get_session(Some("gamma")).await.expect("gamma");
    futures::future::join3(
        run(&sa, sleep.clone()),
        run(&sb, sleep.clone()),
        run(&sg, sleep),
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(2), "different sessions serialized");
    println!("cross-session parallelism OK");

    // Closing one session leaves the others working.
    manager.close_session(Some("beta")).await;
    let gamma = manager.get_session(Some("gamma")).await.expect("gamma alive");
    let ok = run(&gamma, json!([{"op": "evaluate", "script": "document.title"}])).await;
    assert_eq!(ok["result"][0], "gamma-title", "{ok}");
    assert_eq!(browser.pages().await.expect("pages").len(), 2);

    manager.close_session(Some("alpha")).await;
    manager.close_session(Some("gamma")).await;
    assert!(manager.status().await.sessions.is_empty());
    assert!(manager.browser().await.is_none());
    println!(">>> CONCURRENT SESSION TESTS PASSED <<<");
}
