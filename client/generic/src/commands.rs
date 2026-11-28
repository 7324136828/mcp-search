//! Subcommand implementations. Output text mirrors the Python client.py.

use anyhow::Result;
use serde_json::{json, Map, Value};

use crate::mcp;
use crate::store;

/// Python-style display of a JSON value (`None`, `True`, `False`, or the raw string).
pub fn show(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Python truthiness for JSON values.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&Value::Null)
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn non_empty(id: Option<&str>) -> Option<&str> {
    id.filter(|s| !s.is_empty())
}

/// Session id from the explicit argument, else the saved one.
fn resolve_session(explicit: Option<&str>) -> Option<String> {
    non_empty(explicit)
        .map(str::to_owned)
        .or_else(store::load_saved_session_id)
}

fn with_session(mut args: Map<String, Value>, session_id: Option<&str>) -> Map<String, Value> {
    if let Some(id) = session_id {
        args.insert("session_id".into(), json!(id));
    }
    args
}

/// Sets `session_id` to the given id, or drops it when there is none.
fn set_session_arg(args: &mut Map<String, Value>, session_id: Option<&str>) {
    match session_id {
        Some(id) => {
            args.insert("session_id".into(), json!(id));
        }
        None => {
            args.remove("session_id");
        }
    }
}

pub async fn open(server: &str, session_id: Option<&str>, headless: Option<bool>) -> Result<()> {
    println!("Connecting to MCP server at {server}...");
    let client = mcp::connect(server).await?;
    let mut args = Map::new();
    if let Some(id) = non_empty(session_id) {
        args.insert("session_id".into(), json!(id));
    }
    if let Some(h) = headless {
        args.insert("headless".into(), json!(h));
    }
    let data = mcp::call_tool(&client, "open_session", args).await?;
    store::save_session_id(str_field(&data, "session_id").as_deref())?;

    println!("\nSession Opened Successfully!");
    println!("  Session ID  : {}", show(field(&data, "session_id")));
    println!("  Initial URL : {}", show(field(&data, "url")));
    println!("  Profile Mode: {}", show(field(&data, "profile_mode")));
    println!("  Storage Dir : {}", show(field(&data, "storage_dir")));
    Ok(())
}

/// Byte-order mark U+FEFF. Windows PowerShell 5.1 and some editors put it at the start of text files.
const BOM: char = '\u{feff}';

/// Removes a leading U+FEFF byte-order mark, if present.
pub fn strip_bom(text: &str) -> &str {
    text.strip_prefix(BOM).unwrap_or(text)
}

/// Decodes the bytes of a steps file. Accepts UTF-8 with or without a BOM, and
/// UTF-16 LE/BE with a BOM (Windows PowerShell 5.1 `Out-File` and `>` write UTF-16 LE).
pub fn decode_text(bytes: &[u8]) -> Result<String, String> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, u16::from_be_bytes);
    }
    decode_utf8(bytes)
}

fn decode_utf8(bytes: &[u8]) -> Result<String, String> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|err| format!("not valid UTF-8: {err}"))
}

fn decode_utf16(bytes: &[u8], to_unit: fn([u8; 2]) -> u16) -> Result<String, String> {
    if bytes.len() % 2 != 0 {
        return Err("UTF-16 text has an odd number of bytes".to_string());
    }
    let units: Vec<u16> = bytes.chunks_exact(2).map(|pair| to_unit([pair[0], pair[1]])).collect();
    String::from_utf16(&units).map_err(|err| format!("not valid UTF-16: {err}"))
}

/// Turns the payload into an `interact` steps array. A JSON array is used as-is
/// (so `[]` runs zero steps), a JSON object becomes a one-step array, and anything
/// else is a single `evaluate` step whose script is the raw text.
pub fn parse_steps(payload: &str) -> Value {
    let payload = strip_bom(payload);
    match serde_json::from_str::<Value>(payload) {
        Ok(Value::Array(steps)) => Value::Array(steps),
        Ok(step @ Value::Object(_)) => Value::Array(vec![step]),
        _ => json!([{ "op": "evaluate", "script": payload }]),
    }
}

/// Why `interact` may be retried on a fresh session. Each variant is a session-level
/// failure the server reports before any step runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionLoss {
    /// The session id is unknown, or no session is open.
    Missing,
    /// The session's page was closed underneath the server.
    PageClosed,
}

const NO_ACTIVE_SESSION: &str = "No active browser session found. Please call open_session first.";

/// Classifies an `interact` response for auto-recovery. Only the server's exact
/// session-level errors qualify (from `get_session` in server/src/browser/mod.rs).
/// Step-level failures never do, so steps are never re-run after a step failed,
/// for example on an unknown key name or a missing selector.
pub fn session_loss(data: &Value) -> Option<SessionLoss> {
    if str_field(data, "status").as_deref() != Some("error") {
        return None;
    }
    // Step failures come from interact::execute, which always reports page_url.
    // Session-level errors are returned without it.
    if data.get("page_url").is_some() {
        return None;
    }
    let error = str_field(data, "error")?;
    if error == NO_ACTIVE_SESSION
        || (error.starts_with("Session '") && error.contains("' not found. Available sessions: ["))
    {
        return Some(SessionLoss::Missing);
    }
    if error.starts_with("The browser page for session '")
        && error.contains("' was closed. Please call open_session")
    {
        return Some(SessionLoss::PageClosed);
    }
    None
}

pub async fn interact(server: &str, payload: &str, session_id: Option<&str>) -> Result<()> {
    let client = mcp::connect(server).await?;
    let active_id = resolve_session(session_id);
    let mut args = Map::new();
    args.insert("steps".into(), parse_steps(payload));
    if let Some(id) = &active_id {
        args.insert("session_id".into(), json!(id));
    }

    println!(
        "Sending steps to session '{}'...",
        active_id.as_deref().unwrap_or("default")
    );
    let mut data = mcp::call_tool(&client, "interact", args.clone()).await?;

    // Retry at most once, and only for a session-level loss. The steps have not run yet,
    // so re-sending them on a new session is safe. Any other error is printed as-is.
    match session_loss(&data) {
        Some(SessionLoss::Missing) => {
            println!(
                "\nSession '{}' is no longer valid. Auto-opening a new session...",
                active_id.as_deref().unwrap_or("None")
            );
            let opened = mcp::call_tool(&client, "open_session", Map::new()).await?;
            let new_id = str_field(&opened, "session_id");
            store::save_session_id(new_id.as_deref())?;
            println!(
                "Created new session: {}. Retrying steps execution...",
                new_id.as_deref().unwrap_or("None")
            );
            set_session_arg(&mut args, new_id.as_deref());
            data = mcp::call_tool(&client, "interact", args).await?;
        }
        Some(SessionLoss::PageClosed) => {
            println!(
                "\nSession '{}' page was closed. Reopening and retrying...",
                active_id.as_deref().unwrap_or("None")
            );
            let open_args = with_session(Map::new(), active_id.as_deref());
            let opened = mcp::call_tool(&client, "open_session", open_args).await?;
            let new_id = str_field(&opened, "session_id");
            store::save_session_id(new_id.as_deref())?;
            set_session_arg(&mut args, new_id.as_deref());
            data = mcp::call_tool(&client, "interact", args).await?;
        }
        None => {}
    }

    if let Some(id) = str_field(&data, "session_id").filter(|s| !s.is_empty()) {
        store::save_session_id(Some(&id))?;
    }

    print_interaction(&data);
    Ok(())
}

fn print_interaction(data: &Value) {
    println!("\n=== Interaction Result ===");
    println!("Status    : {}", show(field(data, "status")));
    println!("Session ID: {}", show(field(data, "session_id")));
    println!("Page URL  : {}", show(field(data, "page_url")));
    println!("Page Title: {}", show(field(data, "page_title")));

    if !field(data, "result").is_null() {
        println!("\nResult:\n{}", pretty(field(data, "result")));
    }
    if truthy(field(data, "stdout")) {
        println!("\nConsole Output:\n{}", show(field(data, "stdout")));
    }
    if truthy(field(data, "error")) {
        println!("\nError:\n{}", show(field(data, "error")));
    }

    let files = field(data, "files");
    if truthy(files) {
        println!("\nSaved Artifacts:");
        println!("  HTML File    : {}", show(field(files, "html_file")));
        println!("  Network File : {}", show(field(files, "network_file")));
        println!("  Requests File: {}", show(field(files, "requests_file")));
        println!("  Responses    : {}", show(field(files, "responses_file")));
    }

    let summary = field(data, "network_summary");
    if truthy(summary) {
        println!("\nNetwork Summary:");
        println!("  Requests  : {}", show(field(summary, "requests_captured")));
        println!("  Responses : {}", show(field(summary, "responses_captured")));
        println!("  Failed    : {}", show(field(summary, "failed_requests")));
    }
}

pub async fn close(server: &str, session_id: Option<&str>) -> Result<()> {
    let client = mcp::connect(server).await?;
    let active_id = resolve_session(session_id);
    let args = with_session(Map::new(), active_id.as_deref());
    let data = mcp::call_tool(&client, "close_session", args).await?;
    store::save_session_id(None)?;

    println!("\nSession Closed:");
    println!("  Status   : {}", show(field(&data, "status")));
    println!("  Closed ID: {}", show(field(&data, "session_id")));
    Ok(())
}

pub async fn status(server: &str) -> Result<()> {
    let client = mcp::connect(server).await?;
    let data = mcp::call_tool(&client, "list_sessions", Map::new()).await?;
    let saved_id = store::load_saved_session_id();

    println!("\nMCP Search Browser Server Status:");
    println!("  Profile Mode      : {}", show(field(&data, "profile_mode")));
    println!("  Server Default ID : {}", show(field(&data, "default_session_id")));
    println!("  Client Stored ID  : {}", saved_id.as_deref().unwrap_or("None"));
    println!("  Active Count      : {}", show(field(&data, "total_active")));

    let active = field(&data, "active_sessions")
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !active.is_empty() {
        println!("\nActive Sessions:");
        for session in &active {
            let is_saved = saved_id.is_some() && str_field(session, "session_id") == saved_id;
            let marker = if is_saved { " [CLIENT ACTIVE]" } else { "" };
            println!(
                "  - {}: {} (interactions: {}){marker}",
                show(field(session, "session_id")),
                show(field(session, "url")),
                show(field(session, "interaction_count")),
            );
        }
    }
    Ok(())
}

pub async fn snippets(server: &str) -> Result<()> {
    let client = mcp::connect(server).await?;
    let data = mcp::call_tool(&client, "list_snippets", Map::new()).await?;
    let items = field(&data, "snippets").as_array().cloned().unwrap_or_default();
    let count = match field(&data, "count") {
        Value::Null => items.len().to_string(),
        count => show(count),
    };

    println!("\n{count} snippets:");
    for item in &items {
        let params: Vec<String> = field(item, "params")
            .as_array()
            .map(|list| {
                list.iter()
                    .map(|p| {
                        let name = show(field(p, "name"));
                        if truthy(field(p, "required")) {
                            name
                        } else {
                            format!("{name}?")
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let description: String = str_field(item, "description")
            .unwrap_or_default()
            .chars()
            .take(70)
            .collect();
        let site = show(field(item, "site"));
        let name = show(field(item, "name"));
        println!("  {site}/{name:<22} {description}");
        if !params.is_empty() {
            println!("      params: {}", params.join(", "));
        }
    }
    Ok(())
}

/// Parses `KEY=VALUE`. VALUE is JSON-decoded when possible, otherwise kept as a string.
pub fn parse_kv_param(raw: &str) -> Result<(String, Value), String> {
    let (key, value) = raw
        .split_once('=')
        .ok_or_else(|| format!("Invalid --param '{raw}' (expected KEY=VALUE)"))?;
    let value = serde_json::from_str::<Value>(value)
        .unwrap_or_else(|_| Value::String(value.to_string()));
    Ok((key.trim().to_string(), value))
}

pub async fn action(
    server: &str,
    site: &str,
    name: &str,
    params: Map<String, Value>,
    session_id: Option<&str>,
) -> Result<()> {
    let client = mcp::connect(server).await?;
    let active_id = resolve_session(session_id);
    let mut args = Map::new();
    args.insert("site".into(), json!(site));
    args.insert("name".into(), json!(name));
    args.insert("params".into(), Value::Object(params));
    let args = with_session(args, active_id.as_deref());

    println!(
        "Running snippet {site}/{name} on session '{}'...",
        active_id.as_deref().unwrap_or("default")
    );
    let data = mcp::call_tool(&client, "run_snippet", args).await?;
    if let Some(id) = str_field(&data, "session_id").filter(|s| !s.is_empty()) {
        store::save_session_id(Some(&id))?;
    }

    println!("\n=== Snippet Result ===");
    println!("Status    : {}", show(field(&data, "status")));
    println!("Session ID: {}", show(field(&data, "session_id")));
    println!("Page URL  : {}", show(field(&data, "page_url")));
    if !field(&data, "result").is_null() {
        println!("\nResult:\n{}", pretty(field(&data, "result")));
    }
    if truthy(field(&data, "error")) {
        println!("\nError:\n{}", show(field(&data, "error")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{decode_text, parse_kv_param, parse_steps, session_loss, strip_bom, SessionLoss};
    use serde_json::{json, Value};

    /// Shape of a response from the server's `get_session` failure (`error_value` in server/src/tools.rs).
    fn session_error(error: &str) -> Value {
        json!({"status": "error", "error": error, "session_id": "s1", "blocked": null})
    }

    /// Shape of a step-level failure (`interact::execute`): always carries page_url and files.
    fn step_error(error: &str) -> Value {
        json!({
            "status": "error", "session_id": "s1", "page_url": "https://example.test/",
            "page_title": "t", "result": null, "error": error, "files": {}
        })
    }

    #[test]
    fn session_missing_from_server_triggers_recovery() {
        let data = session_error("Session 's1' not found. Available sessions: ['s2']");
        assert_eq!(session_loss(&data), Some(SessionLoss::Missing));
        let none = session_error("No active browser session found. Please call open_session first.");
        assert_eq!(session_loss(&none), Some(SessionLoss::Missing));
    }

    #[test]
    fn closed_page_triggers_page_recovery() {
        let data = session_error(
            "The browser page for session 's1' was closed. Please call open_session to start a new session.",
        );
        assert_eq!(session_loss(&data), Some(SessionLoss::PageClosed));
    }

    #[test]
    fn step_level_not_found_never_triggers_recovery() {
        // An unknown key name in `press` contains "not found" but is a step failure.
        assert_eq!(session_loss(&step_error("step 1 failed: Key not found: Hyper")), None);
        // The same text without the step envelope must still not match.
        assert_eq!(session_loss(&session_error("Key not found: Hyper")), None);
        // Browser-not-installed is an open_session failure, not a session loss.
        let edge = session_error("Microsoft Edge (msedge.exe) was not found; set MCP_EDGE_EXE to its path.");
        assert_eq!(session_loss(&edge), None);
    }

    #[test]
    fn session_text_inside_a_step_error_does_not_trigger_recovery() {
        // A page script that throws the server's wording still ran as a step, so it has page_url.
        let data = step_error("step 2 failed: Session 's1' not found. Available sessions: ['s2']");
        assert_eq!(session_loss(&data), None);
    }

    #[test]
    fn success_and_other_statuses_are_not_session_losses() {
        let ok = json!({"status": "success", "session_id": "s1", "page_url": "x", "error": null});
        assert_eq!(session_loss(&ok), None);
        let blocked = json!({"status": "blocked", "error": "Session 's1' not found. Available sessions: []"});
        assert_eq!(session_loss(&blocked), None);
    }

    #[test]
    fn empty_json_array_is_zero_steps() {
        assert_eq!(parse_steps("[]"), json!([]));
    }

    #[test]
    fn leading_bom_is_stripped_before_parsing() {
        let with_bom = "\u{feff}[{\"op\":\"title\"}]";
        assert_eq!(parse_steps(with_bom), json!([{"op": "title"}]));
        assert_eq!(strip_bom("\u{feff}abc"), "abc");
        assert_eq!(strip_bom("abc"), "abc");
        assert_eq!(
            parse_steps("\u{feff}document.title"),
            json!([{"op": "evaluate", "script": "document.title"}])
        );
    }

    #[test]
    fn decode_text_handles_utf8_with_and_without_bom() {
        assert_eq!(decode_text(b"\xEF\xBB\xBF[]").unwrap(), "[]");
        assert_eq!(decode_text(b"[]").unwrap(), "[]");
        // A lone UTF-8 lead byte is not valid text, so it is reported rather than mangled.
        assert!(decode_text(&[0xC3]).is_err());
    }

    #[test]
    fn decode_text_handles_powershell_utf16_files() {
        // Windows PowerShell 5.1 `Out-File` writes UTF-16 LE with a BOM.
        let text = "[{\"op\":\"title\"}]";
        let mut le = vec![0xFF, 0xFE];
        le.extend(text.encode_utf16().flat_map(|u| u.to_le_bytes()));
        assert_eq!(decode_text(&le).unwrap(), text);

        let mut be = vec![0xFE, 0xFF];
        be.extend(text.encode_utf16().flat_map(|u| u.to_be_bytes()));
        assert_eq!(decode_text(&be).unwrap(), text);
    }

    #[test]
    fn decode_text_rejects_truncated_utf16() {
        assert!(decode_text(&[0xFF, 0xFE, 0x41]).is_err());
    }

    #[test]
    fn kv_param_values_are_json_decoded_when_possible() {
        assert_eq!(parse_kv_param("MAX_RESULTS=3").unwrap(), ("MAX_RESULTS".to_string(), json!(3)));
        assert_eq!(parse_kv_param("HEADLESS=true").unwrap().1, json!(true));
        assert_eq!(parse_kv_param("QUERY=rust lang").unwrap().1, json!("rust lang"));
        assert_eq!(parse_kv_param("KEYS=[\"a\"]").unwrap().1, json!(["a"]));
    }

    #[test]
    fn kv_param_splits_on_the_first_equals_sign() {
        assert_eq!(
            parse_kv_param("URL=https://x.test/?a=b").unwrap(),
            ("URL".to_string(), json!("https://x.test/?a=b"))
        );
    }

    #[test]
    fn kv_param_requires_an_equals_sign() {
        assert!(parse_kv_param("NOEQUALS").is_err());
    }

    #[test]
    fn steps_payload_forms() {
        assert_eq!(parse_steps(r#"[{"op":"title"}]"#), json!([{"op": "title"}]));
        assert_eq!(parse_steps(r#"{"op":"url"}"#), json!([{"op": "url"}]));
        assert_eq!(
            parse_steps("document.title"),
            json!([{"op": "evaluate", "script": "document.title"}])
        );
    }
}
