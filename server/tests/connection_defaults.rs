//! Two MCP clients on one streamable HTTP server: each connection gets its own
//! default session, so omitting `session_id` never steers another client's tab.
//! Explicit session ids stay shareable. Launches Edge, so #[ignore].

#[allow(dead_code)]
mod common;

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{data_page, unique_dir};
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{json, Map, Value};

const BIN: &str = env!("CARGO_BIN_EXE_mcp-search-server");

type Client = RunningService<RoleClient, ()>;

fn free_port() -> u16 {
    TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .and_then(|l| l.local_addr())
        .expect("bind ephemeral port")
        .port()
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server(port: u16) -> Server {
    let root = unique_dir("conn-defaults");
    let mut child = Command::new(BIN)
        .args(["--transport", "streamable-http", "--host", "127.0.0.1", "--port"])
        .arg(port.to_string())
        // Throwaway profile and no CDP attach: never touch the real Edge profile.
        .env("MCP_EDGE_USER_DATA_DIR", root.join("user-data"))
        .env("MCP_EDGE_CLONE_DIR", root.join("clone"))
        .env("MCP_EDGE_CDP_URL", "http://127.0.0.1:9")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn HTTP server");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            panic!("server exited early: {status}");
        }
        if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return Server(child);
        }
        assert!(Instant::now() < deadline, "server did not open port {port}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

async fn connect(port: u16) -> Client {
    let transport = StreamableHttpClientTransport::from_uri(format!("http://127.0.0.1:{port}/mcp"));
    ().serve(transport).await.expect("MCP initialize")
}

async fn call(client: &Client, tool: &'static str, args: Value) -> Value {
    let args: Map<String, Value> = match args {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let result = client
        .call_tool(CallToolRequestParams::new(tool).with_arguments(args))
        .await
        .unwrap_or_else(|e| panic!("{tool}: {e}"));
    result.structured_content.unwrap_or(Value::Null)
}

async fn title(client: &Client, session_id: Option<&str>) -> Value {
    let mut args = json!({"steps": [{"op": "title"}]});
    if let Some(id) = session_id {
        args["session_id"] = json!(id);
    }
    call(client, "interact", args).await
}

#[tokio::test]
#[ignore = "launches Edge"]
async fn each_connection_has_its_own_default_session() {
    let port = free_port();
    let _server = start_server(port);
    let a = connect(port).await;
    let b = connect(port).await;

    // A fresh connection with no session of its own sees the shared default.
    let none = title(&a, None).await;
    assert_eq!(none["status"], "error", "{none}");
    assert!(none["error"].as_str().unwrap_or("").contains("No active browser session"), "{none}");

    // Both clients open a session without an id.
    let oa = call(&a, "open_session", json!({"headless": true})).await;
    let ob = call(&b, "open_session", json!({"headless": true})).await;
    let (ida, idb) = (
        oa["session_id"].as_str().expect("a id").to_string(),
        ob["session_id"].as_str().expect("b id").to_string(),
    );
    assert_ne!(ida, idb, "two id-less opens must not collide");
    assert_eq!(oa["is_default_session"], true);
    assert_eq!(ob["is_default_session"], true);

    // Each drives its own tab; B opening last did not redirect A's default.
    call(&a, "interact", json!({"steps": [{"op": "goto", "url": data_page("a-title", "a")}]})).await;
    call(&b, "interact", json!({"steps": [{"op": "goto", "url": data_page("b-title", "b")}]})).await;
    assert_eq!(title(&a, None).await["result"][0], "a-title");
    assert_eq!(title(&b, None).await["result"][0], "b-title");

    // list_sessions reports each connection's own default and the shared one.
    let la = call(&a, "list_sessions", json!({})).await;
    let lb = call(&b, "list_sessions", json!({})).await;
    assert_eq!(la["default_session_id"], json!(ida), "{la}");
    assert_eq!(lb["default_session_id"], json!(idb), "{lb}");
    assert_eq!(la["shared_default_session_id"], json!(idb), "{la}");
    assert_eq!(la["total_active"], 2);

    // Explicit ids still cross connections (the documented, deliberate sharing).
    assert_eq!(title(&a, Some(&idb)).await["result"][0], "b-title");

    // A fresh third connection with no session of its own falls back to the shared default.
    let c = connect(port).await;
    let lc = call(&c, "list_sessions", json!({})).await;
    assert_eq!(lc["default_session_id"], json!(idb), "{lc}");
    assert_eq!(title(&c, None).await["result"][0], "b-title");

    // A closes its default: its omitted-id calls fail rather than landing on B's tab,
    // and B's tab and default are untouched.
    let closed = call(&a, "close_session", json!({})).await;
    assert_eq!(closed["status"], "closed", "{closed}");
    assert_eq!(closed["session_id"], json!(ida));
    assert_eq!(closed["default_session_id"], Value::Null, "{closed}");
    let after = title(&a, None).await;
    assert_eq!(after["status"], "error", "{after}");
    assert!(after["error"].as_str().unwrap_or("").contains("No active browser session"), "{after}");
    assert_eq!(title(&b, None).await["result"][0], "b-title");
    let again = call(&a, "close_session", json!({})).await;
    assert_eq!(again["status"], "not_found", "{again}");

    // A can open a new session and gets a working default again.
    call(&a, "open_session", json!({"session_id": "a-again", "headless": true})).await;
    call(&a, "interact", json!({"steps": [{"op": "goto", "url": data_page("a2-title", "a2")}]})).await;
    assert_eq!(title(&a, None).await["result"][0], "a2-title");
    assert_eq!(title(&b, None).await["result"][0], "b-title");

    call(&a, "close_session", json!({})).await;
    call(&b, "close_session", json!({})).await;
    let _ = (a.cancel().await, b.cancel().await, c.cancel().await);
}

/// A's default is closed by B and the id is then reused by B's new tab: A's
/// omitted-id calls must not land on B's tab.
#[tokio::test]
#[ignore = "launches Edge"]
async fn a_reused_session_id_does_not_capture_another_clients_default() {
    let port = free_port();
    let _server = start_server(port);
    let a = connect(port).await;
    let b = connect(port).await;

    // With nothing open, an id-less open gets the fixed id "default".
    let oa = call(&a, "open_session", json!({"headless": true})).await;
    assert_eq!(oa["session_id"], "default", "{oa}");
    let closed = call(&b, "close_session", json!({"session_id": "default"})).await;
    assert_eq!(closed["status"], "closed", "{closed}");
    let ob = call(&b, "open_session", json!({"headless": true})).await;
    assert_eq!(ob["session_id"], "default", "id reused by B: {ob}");
    call(&b, "interact", json!({"steps": [{"op": "goto", "url": data_page("b-title", "b")}]})).await;

    let stale = title(&a, None).await;
    assert_eq!(stale["status"], "error", "A must not reach B's reused tab: {stale}");
    assert!(stale["error"].as_str().unwrap_or("").contains("No active browser session"), "{stale}");
    assert_eq!(title(&b, None).await["result"][0], "b-title");
    let la = call(&a, "list_sessions", json!({})).await;
    assert_eq!(la["default_session_id"], Value::Null, "{la}");

    call(&b, "close_session", json!({})).await;
    let _ = (a.cancel().await, b.cancel().await);
}

/// One client with two sessions: closing the newer default falls back to the
/// older session it opened, and a fresh connection that closes the shared
/// default does not inherit another client's tab.
#[tokio::test]
#[ignore = "launches Edge"]
async fn default_falls_back_to_own_sessions_only() {
    let port = free_port();
    let _server = start_server(port);
    let a = connect(port).await;

    call(&a, "open_session", json!({"session_id": "one", "headless": true})).await;
    call(&a, "interact", json!({"steps": [{"op": "goto", "url": data_page("one-title", "1")}]})).await;
    call(&a, "open_session", json!({"session_id": "two", "headless": true})).await;
    let closed = call(&a, "close_session", json!({})).await;
    assert_eq!(closed["session_id"], "two", "{closed}");
    assert_eq!(closed["default_session_id"], "one", "{closed}");
    assert_eq!(title(&a, None).await["result"][0], "one-title");

    // Fresh connection C follows the shared default ("one" is the only session),
    // and closing it leaves C without a default rather than promoting another tab.
    call(&a, "open_session", json!({"session_id": "three", "headless": true})).await;
    let c = connect(port).await;
    let closed = call(&c, "close_session", json!({})).await;
    assert_eq!(closed["session_id"], "three", "{closed}");
    let after = title(&c, None).await;
    assert_eq!(after["status"], "error", "C must not inherit A's other tab: {after}");
    assert_eq!(title(&a, None).await["result"][0], "one-title");

    call(&a, "close_session", json!({})).await;
    let _ = (a.cancel().await, c.cancel().await);
}
