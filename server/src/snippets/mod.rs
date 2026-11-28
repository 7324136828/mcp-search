//! Snippet registry: Rust port of the Python `SnippetLibrary` (server.py) and of
//! the snippets under server/snippets/<site>/<name>.py.
//!
//! Each snippet is a function in one of the site modules (`common`, `research`,
//! `bestbuy`) plus a static descriptor (site, name, description, params). Params
//! are passed as a JSON object; defaults come from the descriptor. The Python
//! `__NAME__` templating is gone: values are read from the resolved param map.
//!
//! Error convention (mirrors the Python `run`):
//! - `validate` / `run_by_name` return `Err(message)` with the same message the
//!   Python `SnippetLibrary.render` raised (bad site/name, missing or unknown
//!   params).
//! - A snippet that Python `return`ed a dict with `status: "error"` returns
//!   `Ok(json)`. A snippet that Python let an exception escape returns `Err`.

mod bestbuy;
mod common;
mod js;
mod research;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::time::{Duration, Instant};

use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use chromiumoxide::Page;
use serde::Serialize;
use serde_json::{Map, Value};

/// Error text of a failed snippet run (Python exception message).
pub type SnippetError = String;

/// Descriptor of one snippet, as shown by list_snippets.
#[derive(Debug, Clone, Serialize)]
pub struct SnippetInfo {
    pub site: String,
    pub name: String,
    pub description: String,
    pub params: Vec<SnippetParam>,
}

/// One named input of a snippet.
#[derive(Debug, Clone, Serialize)]
pub struct SnippetParam {
    pub name: String,
    pub required: bool,
    pub default: Option<Value>,
    pub description: String,
}

/// Static spec of one parameter. `default` is a JSON literal (`None` = required).
pub(crate) struct ParamSpec {
    pub name: &'static str,
    pub default: Option<&'static str>,
    pub description: &'static str,
}

/// A required parameter (no `@default`).
pub(crate) const fn req(name: &'static str, description: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        default: None,
        description,
    }
}

/// An optional parameter with a JSON-literal default.
pub(crate) const fn opt(
    name: &'static str,
    default: &'static str,
    description: &'static str,
) -> ParamSpec {
    ParamSpec {
        name,
        default: Some(default),
        description,
    }
}

/// Static descriptor of one snippet.
pub(crate) struct Descriptor {
    pub site: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub params: &'static [ParamSpec],
}

static DESCRIPTORS: &[Descriptor] = &[
    common::NAVIGATE,
    common::PAGE_TEXT,
    common::SCRAPE_LINKS,
    research::WEB_SEARCH,
    research::EXTRACT_PAGE,
    research::FIND_DOCUMENTS,
    research::FIND_LINKS,
    research::BOOK_SEARCH,
    research::DOWNLOAD_FILE,
    bestbuy::SEARCH_PRODUCTS,
    bestbuy::PRODUCT_DETAILS,
    bestbuy::CHECK_AVAILABILITY,
    bestbuy::GET_REVIEWS,
];

/// All snippets known to the server, sorted by site folder then name (same
/// order as the Python `SnippetLibrary.list`).
pub fn list() -> Vec<SnippetInfo> {
    let mut sorted: Vec<&Descriptor> = DESCRIPTORS.iter().collect();
    sorted.sort_by(|a, b| (a.site, a.name).cmp(&(b.site, b.name)));
    sorted.into_iter().map(info_of).collect()
}

fn info_of(d: &Descriptor) -> SnippetInfo {
    SnippetInfo {
        site: d.site.to_string(),
        name: d.name.to_string(),
        description: d.description.to_string(),
        params: d
            .params
            .iter()
            .map(|p| SnippetParam {
                name: p.name.to_string(),
                required: p.default.is_none(),
                default: p
                    .default
                    .map(|lit| serde_json::from_str(lit).unwrap_or(Value::Null)),
                description: p.description.to_string(),
            })
            .collect(),
    }
}

/// Checks the site/name exist and the params match the descriptor
/// (missing required, unknown). Messages match `SnippetLibrary.render`.
pub fn validate(
    site: &str,
    name: &str,
    params: &Map<String, Value>,
) -> Result<(), String> {
    let desc = find(site, name)?;
    resolve(desc, params).map(|_| ())
}

/// Runs a snippet on the page. Params are validated first (same errors as
/// `validate`), then defaults are applied and the snippet runs.
pub async fn run_by_name(
    page: &Page,
    artifacts_dir: &Path,
    site: &str,
    name: &str,
    params: &Map<String, Value>,
) -> Result<Value, String> {
    let desc = find(site, name)?;
    let p = resolve(desc, params)?;
    match (desc.site, desc.name) {
        ("common", "navigate") => common::navigate(page, artifacts_dir, &p).await,
        ("common", "page_text") => common::page_text(page, artifacts_dir, &p).await,
        ("common", "scrape_links") => common::scrape_links(page, artifacts_dir, &p).await,
        ("research", "web_search") => research::web_search(page, artifacts_dir, &p).await,
        ("research", "extract_page") => research::extract_page(page, artifacts_dir, &p).await,
        ("research", "find_documents") => {
            research::find_documents(page, artifacts_dir, &p).await
        }
        ("research", "find_links") => research::find_links(page, artifacts_dir, &p).await,
        ("research", "book_search") => research::book_search(page, artifacts_dir, &p).await,
        ("research", "download_file") => {
            research::download_file(page, artifacts_dir, &p).await
        }
        ("bestbuy", "search_products") => {
            bestbuy::search_products(page, artifacts_dir, &p).await
        }
        ("bestbuy", "product_details") => {
            bestbuy::product_details(page, artifacts_dir, &p).await
        }
        ("bestbuy", "check_availability") => {
            bestbuy::check_availability(page, artifacts_dir, &p).await
        }
        ("bestbuy", "get_reviews") => bestbuy::get_reviews(page, artifacts_dir, &p).await,
        _ => Err(format!("No snippet '{site}/{name}'")),
    }
}

// ---------------------------------------------------------------------------
// Validation (port of SnippetLibrary._snippet_path / render)
// ---------------------------------------------------------------------------

fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn find(site: &str, name: &str) -> Result<&'static Descriptor, String> {
    if !name_ok(site) || !name_ok(name) {
        return Err("site and name must match ^[a-z0-9_]+$".to_string());
    }
    DESCRIPTORS
        .iter()
        .find(|d| d.site == site && d.name == name)
        .ok_or_else(|| format!("No snippet '{site}/{name}'"))
}

/// Returns the resolved param map: provided values overlaid on defaults.
fn resolve(d: &Descriptor, provided: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let missing: Vec<&str> = d
        .params
        .iter()
        .filter(|p| p.default.is_none() && !provided.contains_key(p.name))
        .map(|p| p.name)
        .collect();
    if !missing.is_empty() {
        let available: Vec<&str> = d.params.iter().map(|p| p.name).collect();
        return Err(format!(
            "Missing required params for '{}/{}': {}. Available params: {}",
            d.site,
            d.name,
            py_list(&missing),
            py_list(&available)
        ));
    }
    let mut known: Vec<&str> = d.params.iter().map(|p| p.name).collect();
    known.sort_unstable();
    let mut unknown: Vec<&str> = provided
        .keys()
        .map(|k| k.as_str())
        .filter(|k| !known.contains(k))
        .collect();
    unknown.sort_unstable();
    if !unknown.is_empty() {
        return Err(format!(
            "Unknown params for '{}/{}': {}. Known params: {}",
            d.site,
            d.name,
            py_list(&unknown),
            py_list(&known)
        ));
    }
    let mut out = Map::new();
    for p in d.params {
        if let Some(v) = provided.get(p.name) {
            out.insert(p.name.to_string(), v.clone());
        } else if let Some(lit) = p.default {
            out.insert(
                p.name.to_string(),
                serde_json::from_str(lit).unwrap_or(Value::Null),
            );
        }
    }
    Ok(out)
}

/// Python `repr(list_of_str)`, e.g. `['URL', 'COUNT']`.
fn py_list(items: &[&str]) -> String {
    let inner: Vec<String> = items.iter().map(|s| py_repr(s)).collect();
    format!("[{}]", inner.join(", "))
}

/// Python `repr(str)` for the plain strings used here (single quotes unless the
/// text contains a single quote and no double quote).
fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::new();
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

// ---------------------------------------------------------------------------
// Param accessors (Python-like coercions on the resolved map)
// ---------------------------------------------------------------------------

/// Python `str(x)` for a param value (None -> "").
fn arg_str(p: &Map<String, Value>, k: &str) -> String {
    match p.get(k) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

/// Python truthiness of a param value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn arg_bool(p: &Map<String, Value>, k: &str) -> bool {
    p.get(k).map(truthy).unwrap_or(false)
}

/// Python `int(x)`; unparsable values give 0.
fn arg_i64(p: &Map<String, Value>, k: &str) -> i64 {
    match p.get(k) {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(0),
        Some(Value::Bool(b)) => i64::from(*b),
        Some(Value::String(s)) => s.trim().parse::<f64>().map(|f| f.trunc() as i64).unwrap_or(0),
        _ => 0,
    }
}

/// Python `int(x or default)`.
fn int_or(p: &Map<String, Value>, k: &str, default: i64) -> i64 {
    let v = arg_i64(p, k);
    if v == 0 {
        default
    } else {
        v
    }
}

/// Python `float(x)`; None when it cannot be converted.
fn arg_f64(p: &Map<String, Value>, k: &str) -> Option<f64> {
    match p.get(k) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::Bool(b)) => Some(f64::from(u8::from(*b))),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// Elements of a list param (Python iteration; a string iterates its characters).
fn arg_list(p: &Map<String, Value>, k: &str) -> Vec<Value> {
    match p.get(k) {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::String(s)) => s.chars().map(|c| Value::String(c.to_string())).collect(),
        _ => Vec::new(),
    }
}

/// Python `str(e)` for one list element.
fn elem_str(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// `dict.get(key)` on a JSON object, Null when missing.
fn field(v: &Value, key: &str) -> Value {
    v.get(key).cloned().unwrap_or(Value::Null)
}

/// Python `(seq or [])[:n]` for a JSON array (non-arrays give []).
fn take_list(v: &Value, n: usize) -> Value {
    match v.as_array() {
        Some(a) => Value::Array(a.iter().take(n).cloned().collect()),
        None => Value::Array(Vec::new()),
    }
}

/// Python `urllib.parse.quote_plus`.
fn quote_plus(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b' ' => out.push('+'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Python `urllib.parse.unquote` (UTF-8, invalid sequences replaced).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Python `urlparse(u).scheme.lower()` (empty when there is no scheme).
fn url_scheme(u: &str) -> String {
    match u.find(':') {
        Some(i)
            if i > 0
                && u[..i].chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
                && u[..i]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.') =>
        {
            u[..i].to_ascii_lowercase()
        }
        _ => String::new(),
    }
}

fn is_http_url(u: &str) -> bool {
    matches!(url_scheme(u).as_str(), "http" | "https")
}

// ---------------------------------------------------------------------------
// Page helpers
// ---------------------------------------------------------------------------

/// Evaluates `function_src` in the page with `arg` as its JSON argument and
/// returns the result by value. Awaits promises. Mirrors Playwright's
/// `page.evaluate(fn, arg)`.
async fn eval_fn(page: &Page, function_src: &str, arg: &Value) -> Result<Value, String> {
    let arg_json = serde_json::to_string(arg).map_err(|e| e.to_string())?;
    let expression = format!("({function_src})({arg_json})");
    let params = EvaluateParams::builder()
        .expression(expression)
        .return_by_value(true)
        .await_promise(true)
        .build()
        .map_err(|e| e.to_string())?;
    let res = page.evaluate(params).await.map_err(|e| e.to_string())?;
    Ok(res.value().cloned().unwrap_or(Value::Null))
}

/// Current page URL ("" when unknown).
async fn page_url(page: &Page) -> String {
    page.url().await.ok().flatten().unwrap_or_default()
}

/// Current page title ("" when unknown).
async fn page_title(page: &Page) -> String {
    page.get_title().await.ok().flatten().unwrap_or_default()
}

/// Playwright-style `page.wait_for_timeout`.
async fn wait_ms(ms: i64) {
    if ms > 0 {
        tokio::time::sleep(Duration::from_millis(ms as u64)).await;
    }
}

/// Waits until `document.readyState` leaves "loading" (bounded).
async fn wait_dom_ready(page: &Page, timeout_ms: u64) {
    let start = Instant::now();
    loop {
        let state = eval_fn(page, "() => document.readyState", &Value::Null)
            .await
            .unwrap_or(Value::Null);
        if matches!(state.as_str(), Some("interactive") | Some("complete")) {
            return;
        }
        if start.elapsed() >= Duration::from_millis(timeout_ms) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Navigates the page to `url` and waits for DOMContentLoaded (bounded by
/// `timeout_ms`). Errors carry the navigation failure text.
async fn goto_dom(page: &Page, url: &str, timeout_ms: u64) -> Result<(), String> {
    match tokio::time::timeout(Duration::from_millis(timeout_ms), page.goto(url)).await {
        Err(_) => Err(format!("Timeout {timeout_ms}ms exceeded navigating to {url}")),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(_)) => {
            wait_dom_ready(page, timeout_ms).await;
            Ok(())
        }
    }
}

/// HTTP status of the page's main navigation, or null when unknown.
async fn nav_status(page: &Page) -> Value {
    let js = "() => { const e = performance.getEntriesByType('navigation')[0]; \
              return e && e.responseStatus ? e.responseStatus : null; }";
    eval_fn(page, js, &Value::Null).await.unwrap_or(Value::Null)
}

/// Polls until a visible element matching `selector` exists or the timeout
/// passes. Returns whether it was found.
async fn wait_for_visible(page: &Page, selector: &str, timeout_ms: u64) -> bool {
    let js = "(sel) => { const el = document.querySelector(sel); \
              return !!el && el.getClientRects().length > 0; }";
    let start = Instant::now();
    let arg = Value::String(selector.to_string());
    loop {
        if eval_fn(page, js, &arg).await.ok().and_then(|v| v.as_bool()) == Some(true) {
            return true;
        }
        if start.elapsed() >= Duration::from_millis(timeout_ms) {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[cfg(test)]
mod helper_tests {
    use super::*;

    #[test]
    fn py_repr_quotes_like_python() {
        assert_eq!(py_repr("URL"), "'URL'");
        assert_eq!(py_repr("it's"), "\"it's\"");
        assert_eq!(py_repr("a\\b"), "'a\\\\b'");
    }

    #[test]
    fn quote_plus_matches_python() {
        assert_eq!(quote_plus("a b&c=d/é"), "a+b%26c%3Dd%2F%C3%A9");
        assert_eq!(quote_plus("x~_.-"), "x~_.-");
    }

    #[test]
    fn percent_decode_roundtrip() {
        assert_eq!(percent_decode("a%20b%2Fc"), "a b/c");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn url_scheme_detection() {
        assert_eq!(url_scheme("HTTPS://x.test/a"), "https");
        assert_eq!(url_scheme("example.com"), "");
        assert_eq!(url_scheme("mailto:a@b"), "mailto");
        assert_eq!(url_scheme("/relative"), "");
        assert!(!is_http_url("javascript:alert(1)"));
    }
}
