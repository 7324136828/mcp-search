//! MCP connection and tool-call helpers.
//!
//! The client speaks streamable HTTP (`/mcp`). rmcp 3.x has no legacy SSE
//! client transport, so `/sse` endpoints are rejected with a clear message.

use anyhow::{bail, Context, Result};
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{json, Map, Value};

use crate::store;

pub type McpClient = RunningService<RoleClient, ()>;

/// Connects to the server's streamable HTTP MCP endpoint and completes the
/// MCP initialize handshake.
pub async fn connect(server_url: &str) -> Result<McpClient> {
    if server_url.trim_end_matches('/').ends_with("/sse") {
        bail!(
            "'{server_url}' is a legacy SSE endpoint, which this client does not support. \
             Start the server with streamable HTTP (e.g. server.bat streamable-http) and use \
             the /mcp endpoint, e.g. --server http://127.0.0.1:8152/mcp"
        );
    }
    let transport = StreamableHttpClientTransport::from_uri(server_url.to_string());
    ().serve(transport)
        .await
        .with_context(|| format!("failed to connect to MCP server at {server_url}"))
}

/// Calls an MCP tool and records the request and response in the interaction log.
///
/// Returns the tool's structured result, or its JSON text content when no
/// structured content is present. Tool-level errors (`isError`) are returned
/// as `Err`, like the Python client's raised `ToolError`.
pub async fn call_tool(client: &McpClient, tool: &'static str, args: Map<String, Value>) -> Result<Value> {
    let logged_args = Value::Object(args.clone());
    let params = CallToolRequestParams::new(tool).with_arguments(args);

    let result = match client.call_tool(params).await {
        Ok(result) => result,
        Err(err) => {
            let message = err.to_string();
            log_call(tool, &logged_args, "error", Value::String(message.clone()));
            bail!("{message}");
        }
    };

    if result.is_error == Some(true) {
        let message = error_text(&result);
        log_call(tool, &logged_args, "error", Value::String(message.clone()));
        bail!("{message}");
    }

    let data = extract_data(&result);
    log_call(tool, &logged_args, "data", data.clone());
    Ok(data)
}

fn log_call(tool: &str, args: &Value, key: &str, value: Value) {
    let mut entry = Map::new();
    entry.insert("event".into(), json!("tool_call"));
    entry.insert("tool".into(), json!(tool));
    entry.insert("args".into(), args.clone());
    entry.insert(key.into(), value);
    store::log_interaction(entry);
}

fn extract_data(result: &CallToolResult) -> Value {
    if let Some(structured) = &result.structured_content {
        return structured.clone();
    }
    for block in &result.content {
        if let Some(text) = block.as_text() {
            return serde_json::from_str(&text.text)
                .unwrap_or_else(|_| Value::String(text.text.clone()));
        }
    }
    Value::Null
}

fn error_text(result: &CallToolResult) -> String {
    let text: Vec<&str> = result
        .content
        .iter()
        .filter_map(|block: &ContentBlock| block.as_text().map(|t| t.text.as_str()))
        .collect();
    if text.is_empty() {
        "tool returned an error".to_string()
    } else {
        text.join("\n")
    }
}
