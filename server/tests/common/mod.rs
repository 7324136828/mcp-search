//! Helpers shared by the browser-backed integration tests.
//!
//! Every helper here points Edge at a throwaway profile and an unreachable CDP
//! port, so the tests never attach to or change the user's real Edge profile.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use mcp_search_server::browser::Session;
use mcp_search_server::interact::{execute, Program, Step};
use serde_json::Value;

/// A fresh, empty directory under the system temp folder.
pub fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "mcp-search-test-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Sets the Edge environment to a throwaway profile and returns its root.
pub fn isolate_edge(tag: &str) -> PathBuf {
    let root = unique_dir(tag);
    std::env::set_var("MCP_EDGE_USER_DATA_DIR", root.join("user-data"));
    std::env::set_var("MCP_EDGE_CLONE_DIR", root.join("clone"));
    std::env::set_var("MCP_EDGE_CDP_URL", "http://127.0.0.1:9");
    root
}

/// Builds a steps program from a JSON array of step objects.
pub fn program(steps: Value) -> Program {
    let steps: Vec<Step> = serde_json::from_value(steps).expect("valid steps JSON");
    Program::Steps(steps)
}

/// Runs a JSON array of steps on `session` and returns the response dict.
pub async fn run(session: &Arc<Session>, steps: Value) -> Value {
    execute(session, program(steps)).await
}

/// A data: URL page with the given title and body text (no network needed).
pub fn data_page(title: &str, body: &str) -> String {
    format!("data:text/html,<title>{title}</title><body>{body}</body>")
}
