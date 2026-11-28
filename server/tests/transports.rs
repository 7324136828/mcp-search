//! Port of test_transports.py: the server's stdio and streamable HTTP transports
//! expose the MCP tools, `http` is an alias of `streamable-http`, and the legacy
//! `sse` transport is refused (rmcp 3.x has no SSE server transport).
//!
//! These tests only initialize MCP and list tools; they never open a browser.

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::ServiceExt;

const BIN: &str = env!("CARGO_BIN_EXE_mcp-search-server");

const REQUIRED_TOOLS: [&str; 2] = ["open_session", "interact"];

fn free_port() -> u16 {
    TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .and_then(|l| l.local_addr())
        .expect("bind ephemeral port")
        .port()
}

/// Waits until the server accepts TCP connections on `port`.
fn wait_for_port(child: &mut std::process::Child, port: u16) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            panic!("server exited before opening port {port}: {status}");
        }
        if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return;
        }
        assert!(Instant::now() < deadline, "server did not open port {port} within 15s");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn assert_required_tools(names: &[String], label: &str) {
    for required in REQUIRED_TOOLS {
        assert!(
            names.iter().any(|n| n == required),
            "{label}: {required} was not exposed (tools: {names:?})"
        );
    }
}

#[test]
fn sse_transport_is_refused_with_a_clear_error() {
    let out = Command::new(BIN)
        .args(["--transport", "sse"])
        .output()
        .expect("run server binary");
    assert_eq!(out.status.code(), Some(2), "exit code");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not supported"), "stderr: {stderr}");
    assert!(stderr.contains("streamable-http"), "stderr should name the replacement: {stderr}");
}

#[test]
fn diagnostic_subcommand_runs() {
    let out = Command::new(BIN)
        .arg("diagnostic")
        .output()
        .expect("run server binary");
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("openlibrary"), "stdout: {stdout}");
}

#[tokio::test]
async fn stdio_initialize_and_list_tools() {
    let mut cmd = tokio::process::Command::new(BIN);
    cmd.args(["--transport", "stdio"]);
    let transport = TokioChildProcess::new(cmd).expect("spawn stdio server");
    let client = ().serve(transport).await.expect("MCP initialize over stdio");
    let tools = client.list_all_tools().await.expect("tools/list");
    let names: Vec<String> = tools.iter().map(|t| t.name.to_string()).collect();
    assert_required_tools(&names, "stdio");
    println!("stdio: connected and listed {} tools", names.len());
    let _ = client.cancel().await;
}

async fn check_streamable_http(transport_arg: &str) {
    let port = free_port();
    let mut child = Command::new(BIN)
        .args(["--transport", transport_arg, "--host", "127.0.0.1", "--port"])
        .arg(port.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn HTTP server");
    wait_for_port(&mut child, port);

    let url = format!("http://127.0.0.1:{port}/mcp");
    let result = async {
        let transport = StreamableHttpClientTransport::from_uri(url.clone());
        let client = ().serve(transport).await.map_err(|e| format!("initialize: {e}"))?;
        let tools = client
            .list_all_tools()
            .await
            .map_err(|e| format!("tools/list: {e}"))?;
        let names: Vec<String> = tools.iter().map(|t| t.name.to_string()).collect();
        let _ = client.cancel().await;
        Ok::<Vec<String>, String>(names)
    }
    .await;

    let _ = child.kill();
    let _ = child.wait();
    let names = result.unwrap_or_else(|e| panic!("{transport_arg} ({url}): {e}"));
    assert_required_tools(&names, transport_arg);
    println!("{transport_arg} ({url}): listed {} tools", names.len());
}

#[tokio::test]
async fn streamable_http_lists_tools() {
    check_streamable_http("streamable-http").await;
}

#[tokio::test]
async fn http_alias_lists_tools() {
    check_streamable_http("http").await;
}
