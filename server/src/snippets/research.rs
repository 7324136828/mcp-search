//! Port of server/snippets/research/*.py (web_search, extract_page,
//! find_documents, find_links, book_search, download_file).
//!
//! Read-only: no form submit, login or cart. Blocked and challenge pages are
//! reported with status "blocked" (never bypassed). book_search calls the
//! public Open Library API over HTTP (reqwest) instead of the browser's request
//! context; download_file sends the page's cookies for each URL as the Python
//! version did (read with Network.getCookies for that URL).

use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use chromiumoxide::cdp::browser_protocol::network::GetCookiesParams;
use chromiumoxide::Page;
use indexmap::IndexMap;
use regex::Regex;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, LOCATION, USER_AGENT};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use url::Url;

use super::js;
use super::{
    arg_f64, arg_list, arg_bool, arg_i64, arg_str, elem_str, eval_fn, field, goto_dom, int_or,
    is_http_url, nav_status, opt, page_title, page_url, percent_decode, py_repr, quote_plus,
    req, take_list, truthy, wait_for_visible, wait_ms, Descriptor, SnippetError,
};

pub(super) const WEB_SEARCH: Descriptor = Descriptor {
    site: "research",
    name: "web_search",
    description: "Runs a web search in the browser (Bing or DuckDuckGo HTML) and returns title/url/snippet results.",
    params: &[
        req(
            "QUERY",
            r#"search terms ("" = parse the results page already open in the tab)"#,
        ),
        opt("MAX_RESULTS", "10", "maximum number of results to return"),
        opt("ENGINE", r#""bing""#, r#""bing" (default) or "duckduckgo""#),
    ],
};

pub(super) const EXTRACT_PAGE: Descriptor = Descriptor {
    site: "research",
    name: "extract_page",
    description: "Renders a page and returns its title, headings outline, main text (bounded), links (bounded) and optional keyword hits.",
    params: &[
        opt(
            "URL",
            r#""""#,
            r#"page to open ("" = use the page already open in the tab)"#,
        ),
        opt("MAX_CHARS", "12000", "maximum characters of main text to return"),
        opt("MAX_LINKS", "100", "maximum number of links to return"),
        opt(
            "KEYWORDS",
            "[]",
            "optional list of keywords; matching sentences are returned in keyword_hits",
        ),
        opt(
            "WAIT_MS",
            "2000",
            "extra wait after DOMContentLoaded for client-side rendering",
        ),
    ],
};

pub(super) const FIND_DOCUMENTS: Descriptor = Descriptor {
    site: "research",
    name: "find_documents",
    description: "Lists document links (PDF, Office, EPUB, ZIP, ...) found on a page, as absolute URLs with link text.",
    params: &[
        opt(
            "URL",
            r#""""#,
            r#"page to scan ("" = use the page already open in the tab)"#,
        ),
        opt(
            "EXTENSIONS",
            r#"["pdf", "doc", "docx", "ppt", "pptx", "xls", "xlsx", "epub", "zip"]"#,
            "file extensions to look for (without dots)",
        ),
        opt("MAX_LINKS", "100", "maximum number of document links to return"),
        opt(
            "WAIT_MS",
            "2000",
            "extra wait after DOMContentLoaded for client-side rendering",
        ),
    ],
};

pub(super) const FIND_LINKS: Descriptor = Descriptor {
    site: "research",
    name: "find_links",
    description: "Lists links on a page whose URL or link text contains any of the given keywords (e.g. syllabus, outline, study guide).",
    params: &[
        opt(
            "URL",
            r#""""#,
            r#"page to scan ("" = use the page already open in the tab)"#,
        ),
        opt(
            "KEYWORDS",
            "[]",
            "substrings to match against link URL + text (empty = all links)",
        ),
        opt("MAX_LINKS", "50", "maximum number of links to return"),
        opt(
            "SAME_SITE",
            "false",
            "only keep links on the page's registrable domain (approximate: last 2 labels, 3 under suffixes like co.uk/ac.uk/com.au; IPs exact)",
        ),
        opt(
            "WAIT_MS",
            "2000",
            "extra wait after DOMContentLoaded for client-side rendering",
        ),
    ],
};

pub(super) const BOOK_SEARCH: Descriptor = Descriptor {
    site: "research",
    name: "book_search",
    description: "Searches books via the public Open Library search API and returns title, authors, year, publisher, ISBNs and links.",
    params: &[
        req("QUERY", "free-text book search (title, subject, author, ...)"),
        opt("LIMIT", "10", "maximum number of books to return (1-100)"),
        opt("AUTHOR", r#""""#, "optional author filter"),
    ],
};

pub(super) const DOWNLOAD_FILE: Descriptor = Descriptor {
    site: "research",
    name: "download_file",
    description: "Downloads a file (PDF, document, archive, ...) by URL into this step's artifacts folder and returns path/size/content_type/sha256.",
    params: &[
        req("URL", "http(s) URL of the file to download"),
        opt("MAX_MB", "50", "refuse files larger than this many megabytes"),
        opt(
            "FILENAME",
            r#""""#,
            r#"optional filename to save as ("" = derive from the response/URL); sanitized"#,
        ),
        opt(
            "TIMEOUT_MS",
            "120000",
            "overall download timeout in milliseconds",
        ),
    ],
};

// ---------------------------------------------------------------------------
// JavaScript run in the page (verbatim from the Python snippets)
// ---------------------------------------------------------------------------

const FIND_LINKS_JS: &str = r##"() => [...document.querySelectorAll('a[href], area[href]')].map(a => ({
        url: a.href,
        text: (a.innerText || a.textContent || a.getAttribute('title') || a.getAttribute('aria-label') || '').replace(/\s+/g, ' ').trim().slice(0, 200)
    }))"##;

const OPEN_LIBRARY_FIELDS: &str =
    "key,title,subtitle,author_name,first_publish_year,publisher,isbn,edition_count,ebook_access,has_fulltext,ia";

const USER_AGENT_BOOKS: &str = "mcp-search-server/snippet book_search";

const RESERVED_FILES: [&str; 5] = [
    "page.html",
    "network.json",
    "requests.json",
    "responses.json",
    "blocked.json",
];

// ---------------------------------------------------------------------------
// web_search
// ---------------------------------------------------------------------------

/// Searches Bing or DuckDuckGo (HTML) and parses the results page. Challenge
/// and consent walls without results return status "blocked".
pub(super) async fn web_search(
    page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let query = arg_str(p, "QUERY");
    let raw_engine = arg_str(p, "ENGINE");
    let base = if raw_engine.is_empty() { "bing".to_string() } else { raw_engine.clone() };
    let mut engine = base.trim().to_lowercase();
    if matches!(engine.as_str(), "ddg" | "duck" | "duckduckgo.com") {
        engine = "duckduckgo".to_string();
    }
    if engine != "bing" && engine != "duckduckgo" {
        return Ok(json!({
            "status": "error",
            "error": format!(
                "unsupported ENGINE {}; use 'bing' or 'duckduckgo'",
                py_repr(&raw_engine)
            ),
        }));
    }
    let max_results = int_or(p, "MAX_RESULTS", 10).clamp(1, 50) as usize;

    if !query.is_empty() {
        let search_url = if engine == "bing" {
            format!("https://www.bing.com/search?q={}", quote_plus(&query))
        } else {
            format!("https://html.duckduckgo.com/html/?q={}", quote_plus(&query))
        };
        if let Err(e) = goto_dom(page, &search_url, 60_000).await {
            return Ok(json!({
                "status": "error",
                "error": format!("navigation failed: {e}"),
                "url": search_url,
            }));
        }
        wait_for_visible(
            page,
            "li.b_algo, .result, .results_links, #b_results, #links",
            6000,
        )
        .await;
        wait_ms(800).await;
    }

    let data = match eval_fn(page, js::PARSE_JS, &json!(engine)).await {
        Ok(d) => d,
        Err(e) => {
            return Ok(json!({
                "status": "error",
                "error": format!("parse failed: {e}"),
                "url": page_url(page).await,
            }))
        }
    };

    let results: Vec<Value> = field(&data, "results").as_array().cloned().unwrap_or_default();
    let challenge = truthy(&field(&data, "challenge"));
    let consent = truthy(&field(&data, "consent"));
    if results.is_empty() && (challenge || consent) {
        return Ok(json!({
            "status": "blocked",
            "reason": if challenge { "challenge" } else { "consent" },
            "engine": engine,
            "query": query,
            "url": page_url(page).await,
            "title": field(&data, "title"),
        }));
    }

    let results: Vec<Value> = results.into_iter().take(max_results).collect();
    let count = results.len();
    Ok(json!({
        "status": if count > 0 { "ok" } else { "not_found" },
        "engine": engine,
        "query": query,
        "url": page_url(page).await,
        "count": count,
        "results": results,
    }))
}

// ---------------------------------------------------------------------------
// extract_page
// ---------------------------------------------------------------------------

/// Splits text like Python `re.split(r"(?<=[.!?])\s+|\n+", text)`.
pub(super) fn split_segments(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() && i > 0 && matches!(chars[i - 1], '.' | '!' | '?') {
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            out.push(chars[start..i].iter().collect());
            start = j;
            i = j;
            continue;
        }
        if c == '\n' {
            let mut j = i;
            while j < chars.len() && chars[j] == '\n' {
                j += 1;
            }
            out.push(chars[start..i].iter().collect());
            start = j;
            i = j;
            continue;
        }
        i += 1;
    }
    out.push(chars[start..].iter().collect());
    out
}

/// Renders a page and extracts title, headings, main text, links and keyword hits.
pub(super) async fn extract_page(
    page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let url = arg_str(p, "URL");
    let max_chars = arg_i64(p, "MAX_CHARS");
    let max_links = arg_i64(p, "MAX_LINKS");
    let keywords_raw = arg_list(p, "KEYWORDS");
    let wait = arg_i64(p, "WAIT_MS");

    let mut http_status = Value::Null;
    if !url.is_empty() {
        if !is_http_url(&url) {
            return Ok(json!({"status": "error", "error": "URL must be http(s)", "url": url}));
        }
        if let Err(e) = goto_dom(page, &url, 60_000).await {
            return Ok(json!({
                "status": "error",
                "error": format!("navigation failed: {e}"),
                "url": url,
            }));
        }
        http_status = nav_status(page).await;
        wait_ms(wait).await;
    }

    let data = match eval_fn(page, js::EXTRACT_JS, &json!([max_chars, max_links])).await {
        Ok(d) => d,
        Err(e) => {
            return Ok(json!({
                "status": "error",
                "error": format!("extract failed: {e}"),
                "url": page_url(page).await,
            }))
        }
    };
    let mut data: Map<String, Value> = match data {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let full_text = data
        .remove("full_text")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let has_password = data.remove("has_password").map(|v| truthy(&v)).unwrap_or(false);
    let challenge = data.remove("challenge").map(|v| truthy(&v)).unwrap_or(false);
    let text_length = data.get("text_length").and_then(Value::as_i64).unwrap_or(0);

    let keys: Vec<String> = keywords_raw
        .iter()
        .map(elem_str)
        .filter(|k| !k.trim().is_empty())
        .map(|k| k.to_lowercase())
        .collect();
    let mut keyword_hits: Vec<String> = Vec::new();
    if !keys.is_empty() {
        for seg in split_segments(&full_text) {
            let seg = seg.trim();
            let len = seg.chars().count();
            if len > 15
                && len < 500
                && keys.iter().any(|k| seg.to_lowercase().contains(k.as_str()))
                && !keyword_hits.iter().any(|h| h.as_str() == seg)
            {
                keyword_hits.push(seg.to_string());
            }
            if keyword_hits.len() >= 50 {
                break;
            }
        }
    }

    let status = if challenge && text_length < 1500 {
        "blocked"
    } else if has_password && text_length < 1500 {
        "login_required"
    } else {
        "ok"
    };

    let mut out = Map::new();
    out.insert("status".into(), json!(status));
    out.insert("url".into(), json!(page_url(page).await));
    out.insert("http_status".into(), http_status);
    for (k, v) in data {
        out.insert(k, v);
    }
    if !keys.is_empty() {
        out.insert("keyword_hits".into(), json!(keyword_hits));
    }
    Ok(Value::Object(out))
}

// ---------------------------------------------------------------------------
// find_documents
// ---------------------------------------------------------------------------

/// Resolves `u` against `base` like Python `urljoin` (absolute URLs are kept as-is).
pub(super) fn join_url(base: &str, u: &str) -> String {
    if Url::parse(u).is_ok() {
        return u.to_string();
    }
    match Url::parse(base) {
        Ok(b) => b.join(u).map(|x| x.to_string()).unwrap_or_else(|_| u.to_string()),
        Err(_) => u.to_string(),
    }
}

/// Document extension (lowercase) of an http(s) URL path, if it matches.
pub(super) fn doc_ext(u: &str, ext_rx: &Regex) -> Option<String> {
    let parsed = Url::parse(u).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let path = percent_decode(parsed.path());
    ext_rx
        .captures(&path)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_lowercase())
}

struct Doc {
    url: String,
    text: String,
    extension: String,
    source: String,
    by_hint: bool,
}

/// Lists document links on the page (anchors, embeds, and raw-HTML URLs).
pub(super) async fn find_documents(
    page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let url = arg_str(p, "URL");
    let exts_set: BTreeSet<String> = arg_list(p, "EXTENSIONS")
        .iter()
        .map(elem_str)
        .filter(|e| !e.trim().is_empty())
        .map(|e| e.to_lowercase().trim_start_matches('.').trim().to_string())
        .collect();
    let exts: Vec<String> = exts_set.into_iter().collect();
    if exts.is_empty() {
        return Ok(json!({"status": "error", "error": "EXTENSIONS is empty"}));
    }
    let max_links = int_or(p, "MAX_LINKS", 100).max(1) as usize;
    let wait = arg_i64(p, "WAIT_MS");

    let mut http_status = Value::Null;
    if !url.is_empty() {
        if !is_http_url(&url) {
            return Ok(json!({"status": "error", "error": "URL must be http(s)", "url": url}));
        }
        if let Err(e) = goto_dom(page, &url, 60_000).await {
            return Ok(json!({
                "status": "error",
                "error": format!("navigation failed: {e}"),
                "url": url,
            }));
        }
        http_status = nav_status(page).await;
        wait_ms(wait).await;
    }

    let data = match eval_fn(page, js::COLLECT_JS, &Value::Null).await {
        Ok(d) => d,
        Err(e) => {
            return Ok(json!({
                "status": "error",
                "error": format!("scan failed: {e}"),
                "url": page_url(page).await,
            }))
        }
    };
    let html = match page.content().await {
        Ok(h) => h,
        Err(e) => {
            return Ok(json!({
                "status": "error",
                "error": format!("scan failed: {e}"),
                "url": page_url(page).await,
            }))
        }
    };

    let current_url = page_url(page).await;
    let base = data
        .get("base")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| current_url.clone());

    let alts = exts.iter().map(|e| regex::escape(e)).collect::<Vec<_>>().join("|");
    let ext_rx = Regex::new(&format!(r"(?i)\.({alts})$"))
        .map_err(|e| format!("invalid EXTENSIONS: {e}"))?;
    let hint_rx = Regex::new(r"(?i)\bpdf\b|application/pdf").map_err(|e| e.to_string())?;
    let has_pdf = exts.iter().any(|e| e == "pdf");

    let mut found: IndexMap<String, Doc> = IndexMap::new();
    for it in field(&data, "items").as_array().cloned().unwrap_or_default() {
        let raw_u = field(&it, "url");
        let raw_u = raw_u.as_str().unwrap_or("").trim().to_string();
        if raw_u.is_empty() {
            continue;
        }
        let u = join_url(&base, &raw_u);
        let item_text = field(&it, "text").as_str().unwrap_or("").to_string();
        let item_type = field(&it, "type").as_str().unwrap_or("").to_string();
        let mut ext = doc_ext(&u, &ext_rx);
        let mut by_hint = false;
        if ext.is_none() {
            let hint = format!("{item_type} {item_text}");
            if has_pdf && hint_rx.is_match(&hint) && is_http_url(&u) {
                ext = Some("pdf".to_string());
                by_hint = true;
            } else {
                continue;
            }
        }
        let key = u.split('#').next().unwrap_or("").to_string();
        if let Some(existing) = found.get_mut(&key) {
            if existing.text.is_empty() && !item_text.is_empty() {
                existing.text = item_text;
            }
            continue;
        }
        let source = field(&it, "source")
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("link")
            .to_string();
        found.insert(
            key,
            Doc {
                url: u,
                text: item_text,
                extension: ext.unwrap_or_default(),
                source,
                by_hint,
            },
        );
    }

    // Raw-HTML sweep: catches URLs only present in scripts / data attributes.
    // (Python used a lookahead for the terminator; the terminator is consumed
    // here and excluded from the captured URL.)
    let raw_rx = Regex::new(&format!(
        r##"(?i)((?:https?:)?//[^\s"'<>()\\]+?\.(?:{alts})(?:[?#][^\s"'<>()\\]*)?)(?:[\s"'<>)\\]|$)"##
    ))
    .map_err(|e| format!("invalid EXTENSIONS: {e}"))?;
    for cap in raw_rx.captures_iter(&html) {
        let m = cap.get(1).map(|m| m.as_str()).unwrap_or("").replace("&amp;", "&");
        let u = join_url(&base, &m);
        let key = u.split('#').next().unwrap_or("").to_string();
        if let Some(ext) = doc_ext(&u, &ext_rx) {
            if !found.contains_key(&key) {
                found.insert(
                    key,
                    Doc {
                        url: u,
                        text: String::new(),
                        extension: ext,
                        source: "html".to_string(),
                        by_hint: false,
                    },
                );
            }
        }
    }

    let mut docs: Vec<Doc> = found.into_values().collect();
    let mut by_ext: Map<String, Value> = Map::new();
    for d in &docs {
        let n = by_ext.get(&d.extension).and_then(Value::as_i64).unwrap_or(0);
        by_ext.insert(d.extension.clone(), json!(n + 1));
    }
    let truncated = docs.len() > max_links;
    docs.truncate(max_links);
    let documents: Vec<Value> = docs
        .into_iter()
        .map(|d| {
            json!({
                "url": d.url,
                "text": d.text,
                "extension": d.extension,
                "source": d.source,
                "by_hint": d.by_hint,
            })
        })
        .collect();

    Ok(json!({
        "status": if documents.is_empty() { "not_found" } else { "ok" },
        "url": page_url(page).await,
        "http_status": http_status,
        "title": page_title(page).await,
        "count": documents.len(),
        "truncated": truncated,
        "by_extension": by_ext,
        "documents": documents,
    }))
}

// ---------------------------------------------------------------------------
// find_links
// ---------------------------------------------------------------------------

const MULTI_LABEL_SLD: [&str; 20] = [
    "co", "ac", "gov", "edu", "org", "net", "com", "gob", "go", "or", "ne", "govt", "mil", "sch",
    "nhs", "ltd", "plc", "nic", "res", "gen",
];

const MULTI_SUFFIXES: [&str; 17] = [
    "github.io",
    "gitlab.io",
    "blogspot.com",
    "herokuapp.com",
    "netlify.app",
    "vercel.app",
    "pages.dev",
    "web.app",
    "firebaseapp.com",
    "appspot.com",
    "azurewebsites.net",
    "cloudfront.net",
    "s3.amazonaws.com",
    "wordpress.com",
    "substack.com",
    "readthedocs.io",
    "sharepoint.com",
];

/// Approximate registrable domain of a host (Python `_site` in find_links).
pub(super) fn registrable_site(host: &str) -> String {
    let host = host.to_lowercase();
    let host = host.trim_matches('.');
    if host.is_empty()
        || host.contains(':')
        || host.chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        return host.to_string();
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() <= 2 {
        return host.to_string();
    }
    let n = parts.len();
    let last2 = format!("{}.{}", parts[n - 2], parts[n - 1]);
    if MULTI_SUFFIXES.contains(&last2.as_str())
        || (parts[n - 1].len() == 2 && MULTI_LABEL_SLD.contains(&parts[n - 2]))
    {
        return parts[n - 3..].join(".");
    }
    last2
}

fn url_host(u: &str) -> String {
    Url::parse(u)
        .ok()
        .and_then(|x| x.host_str().map(str::to_lowercase))
        .unwrap_or_default()
}

/// Lists links whose URL or text contains one of KEYWORDS (optionally same-site only).
pub(super) async fn find_links(
    page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let url = arg_str(p, "URL");
    let keywords_raw = arg_list(p, "KEYWORDS");
    let max_links = int_or(p, "MAX_LINKS", 50).max(1) as usize;
    let same_site = arg_bool(p, "SAME_SITE");
    let wait = arg_i64(p, "WAIT_MS");

    let mut http_status = Value::Null;
    if !url.is_empty() {
        if !is_http_url(&url) {
            return Ok(json!({"status": "error", "error": "URL must be http(s)", "url": url}));
        }
        if let Err(e) = goto_dom(page, &url, 60_000).await {
            return Ok(json!({
                "status": "error",
                "error": format!("navigation failed: {e}"),
                "url": url,
            }));
        }
        http_status = nav_status(page).await;
        wait_ms(wait).await;
    }

    let raw = match eval_fn(page, FIND_LINKS_JS, &Value::Null).await {
        Ok(r) => r,
        Err(e) => {
            return Ok(json!({
                "status": "error",
                "error": format!("scan failed: {e}"),
                "url": page_url(page).await,
            }))
        }
    };

    let keys: Vec<String> = keywords_raw
        .iter()
        .map(elem_str)
        .filter(|k| !k.trim().is_empty())
        .map(|k| k.to_lowercase())
        .collect();

    let current_url = page_url(page).await;
    let page_site = registrable_site(&url_host(&current_url));

    let mut out: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut total: usize = 0;
    for it in raw.as_array().cloned().unwrap_or_default() {
        let u = field(&it, "url").as_str().unwrap_or("").to_string();
        if !is_http_url(&u) {
            continue;
        }
        let key = u.split('#').next().unwrap_or("").to_string();
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        if same_site && registrable_site(&url_host(&u)) != page_site {
            continue;
        }
        let text = field(&it, "text").as_str().unwrap_or("").to_string();
        let blob = format!("{u} {text}").to_lowercase();
        let matched: Vec<String> = keys.iter().filter(|k| blob.contains(k.as_str())).cloned().collect();
        if !keys.is_empty() && matched.is_empty() {
            continue;
        }
        total += 1;
        if out.len() < max_links {
            out.push(json!({"url": u, "text": text, "matched": matched}));
        }
    }

    Ok(json!({
        "status": if out.is_empty() { "not_found" } else { "ok" },
        "url": current_url,
        "http_status": http_status,
        "title": page_title(page).await,
        "count": out.len(),
        "total_matches": total,
        "links": out,
    }))
}

// ---------------------------------------------------------------------------
// book_search
// ---------------------------------------------------------------------------

/// Searches Open Library (public JSON API) and returns book metadata.
pub(super) async fn book_search(
    _page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let query = arg_str(p, "QUERY");
    let author = arg_str(p, "AUTHOR");
    if query.trim().is_empty() && author.trim().is_empty() {
        return Ok(json!({"status": "error", "error": "QUERY or AUTHOR is required"}));
    }
    let limit = int_or(p, "LIMIT", 10).clamp(1, 100) as usize;

    let mut params: Vec<(&str, String)> = vec![
        ("fields", OPEN_LIBRARY_FIELDS.to_string()),
        ("limit", limit.to_string()),
    ];
    if !query.trim().is_empty() {
        params.push(("q", query.clone()));
    }
    if !author.trim().is_empty() {
        params.push(("author", author.clone()));
    }
    let api_url = format!(
        "https://openlibrary.org/search.json?{}",
        params
            .iter()
            .map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v)))
            .collect::<Vec<_>>()
            .join("&")
    );

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(USER_AGENT_BOOKS)
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return Ok(json!({"status": "error", "error": format!("request failed: {e}"), "url": api_url}))
        }
    };
    let resp = match client.get(&api_url).send().await {
        Ok(r) => r,
        Err(e) => {
            return Ok(json!({"status": "error", "error": format!("request failed: {e}"), "url": api_url}))
        }
    };
    let code = resp.status().as_u16();
    if code == 403 || code == 429 {
        return Ok(json!({"status": "blocked", "http_status": code, "url": api_url}));
    }
    if !resp.status().is_success() {
        return Ok(json!({"status": "error", "http_status": code, "url": api_url}));
    }
    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            return Ok(json!({"status": "error", "error": format!("invalid JSON: {e}"), "url": api_url}))
        }
    };

    let mut books: Vec<Value> = Vec::new();
    for d in field(&data, "docs").as_array().cloned().unwrap_or_default().iter().take(limit) {
        let key = field(d, "key").as_str().unwrap_or("").to_string();
        let ia = field(d, "ia").as_array().cloned().unwrap_or_default();
        let archive_url = ia
            .first()
            .and_then(Value::as_str)
            .map(|id| format!("https://archive.org/details/{id}"));
        books.push(json!({
            "title": field(d, "title"),
            "subtitle": field(d, "subtitle"),
            "authors": take_list(&field(d, "author_name"), 5),
            "year": field(d, "first_publish_year"),
            "publishers": take_list(&field(d, "publisher"), 3),
            "isbn": take_list(&field(d, "isbn"), 3),
            "editions": field(d, "edition_count"),
            "ebook_access": field(d, "ebook_access"),
            "has_fulltext": field(d, "has_fulltext"),
            "url": if key.is_empty() { Value::Null } else { json!(format!("https://openlibrary.org{key}")) },
            "archive_url": archive_url.map(Value::String).unwrap_or(Value::Null),
        }));
    }

    let num_found = match data.get("numFound") {
        Some(v) => v.clone(),
        None => field(&data, "num_found"),
    };
    Ok(json!({
        "status": if books.is_empty() { "not_found" } else { "ok" },
        "query": query,
        "num_found": num_found,
        "count": books.len(),
        "books": books,
    }))
}

// ---------------------------------------------------------------------------
// download_file
// ---------------------------------------------------------------------------

/// Replaces each maximal run of chars matching `pred` with one `repl`.
pub(super) fn collapse_runs(s: &str, pred: impl Fn(char) -> bool, repl: char) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_run = false;
    for c in s.chars() {
        if pred(c) {
            if !in_run {
                out.push(repl);
                in_run = true;
            }
        } else {
            out.push(c);
            in_run = false;
        }
    }
    out
}

/// Port of `_sanitize` in download_file.py.
pub(super) fn sanitize_filename(raw: &str) -> String {
    let decoded = percent_decode(raw).replace('\\', "/");
    let last = decoded.rsplit('/').next().unwrap_or("").to_string();
    // [\x00-\x1f<>:"|?*]+ -> "_"
    let name = collapse_runs(&last, |c| (c as u32) <= 0x1f || "<>:\"|?*".contains(c), '_');
    // [^A-Za-z0-9._ ()+-] -> "_" (per character)
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._ ()+-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    // \s+ -> " ", strip(" ."), _{2,} -> _
    let name = collapse_runs(&name, |c| c.is_whitespace(), ' ');
    let name = name.trim_matches(|c| c == ' ' || c == '.').to_string();
    let name = collapse_runs(&name, |c| c == '_', '_');

    let (stem, ext) = match name.rfind('.') {
        Some(i) => (name[..i].to_string(), name[i + 1..].to_string()),
        None => (name.clone(), String::new()),
    };
    let ext: String = ext.chars().take(12).collect();
    let mut stem = stem;
    let upper = stem.to_uppercase();
    let head = upper.split('.').next().unwrap_or("");
    let reserved_device = matches!(head, "CON" | "PRN" | "AUX" | "NUL")
        || (head.len() == 4
            && (head.starts_with("COM") || head.starts_with("LPT"))
            && head.as_bytes()[3].is_ascii_digit()
            && head.as_bytes()[3] != b'0');
    if reserved_device {
        stem = format!("_{stem}");
    }
    let stem_max = if ext.is_empty() { 120 } else { 120 - ext.len() - 1 };
    let stem: String = stem.chars().take(stem_max).collect();
    let name = if ext.is_empty() { stem } else { format!("{stem}.{ext}") };
    if name.trim_matches(|c| c == '.' || c == '_' || c == ' ').is_empty() {
        String::new()
    } else {
        name
    }
}

/// Port of `_disposition_name` in download_file.py.
pub(super) fn disposition_name(cd: &str) -> String {
    if cd.is_empty() {
        return String::new();
    }
    let rx1 = Regex::new(r"(?i)filename\*\s*=\s*(?:[\w-]+)?'[^']*'([^;]+)").expect("static regex");
    if let Some(c) = rx1.captures(cd) {
        let v = c.get(1).map(|m| m.as_str()).unwrap_or("");
        return percent_decode(v.trim().trim_matches('"'));
    }
    let rx2 = Regex::new(r#"(?i)filename\s*=\s*"([^"]+)""#).expect("static regex");
    let rx3 = Regex::new(r"(?i)filename\s*=\s*([^;]+)").expect("static regex");
    rx2.captures(cd)
        .or_else(|| rx3.captures(cd))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .unwrap_or_default()
}

/// Extension for a content type (small subset of Python `mimetypes`).
pub(super) fn guess_extension(content_type: &str) -> &'static str {
    match content_type {
        "application/pdf" => ".pdf",
        "application/zip" => ".zip",
        "application/epub+zip" => ".epub",
        "application/rtf" => ".rtf",
        "application/json" => ".json",
        "application/xml" | "text/xml" => ".xml",
        "application/msword" => ".doc",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => ".docx",
        "application/vnd.ms-excel" => ".xls",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => ".xlsx",
        "application/vnd.ms-powerpoint" => ".ppt",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => ".pptx",
        "application/octet-stream" => ".bin",
        "text/plain" => ".txt",
        "text/html" => ".html",
        "text/csv" => ".csv",
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/gif" => ".gif",
        _ => "",
    }
}

/// Cookies Chrome would send to `url`, as a Cookie header value.
async fn cookie_header_for(page: &Page, url: &str) -> String {
    let params = GetCookiesParams {
        urls: Some(vec![url.to_string()]),
        ..Default::default()
    };
    match page.execute(params).await {
        Ok(resp) => resp
            .result
            .cookies
            .iter()
            .filter(|c| !c.name.is_empty())
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; "),
        Err(_) => String::new(),
    }
}

enum StreamEnd {
    Done,
    TooLarge,
    Timeout,
    Failed(String),
}

/// Downloads an http(s) file into artifacts_dir, with size cap, redirect checks
/// and challenge-page detection (returned as status "blocked").
pub(super) async fn download_file(
    page: &Page,
    artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    std::fs::create_dir_all(artifacts_dir)
        .map_err(|e| format!("could not create artifacts_dir: {e}"))?;
    let adir = artifacts_dir.to_path_buf();

    let url = arg_str(p, "URL").trim().to_string();
    let valid = Url::parse(&url)
        .ok()
        .map(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(|h| !h.is_empty()))
        .unwrap_or(false);
    if !valid {
        return Ok(json!({"status": "error", "error": "only http(s) URLs can be downloaded", "url": url}));
    }

    let max_mb = match arg_f64(p, "MAX_MB") {
        Some(v) => v,
        None => {
            let shown = match p.get("MAX_MB") {
                Some(Value::String(s)) => py_repr(s),
                Some(other) => other.to_string(),
                None => "None".to_string(),
            };
            return Ok(json!({"status": "error", "error": format!("invalid MAX_MB {shown}")}));
        }
    };
    let max_bytes = (max_mb * 1024.0 * 1024.0) as i64;
    if max_bytes <= 0 {
        return Ok(json!({"status": "error", "error": "MAX_MB must be positive"}));
    }

    let timeout_s = (int_or(p, "TIMEOUT_MS", 120_000) as f64 / 1000.0).max(1.0);
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_s);
    let per_request = Duration::from_secs_f64(timeout_s.min(30.0));

    // Manual redirect handling: every hop must stay http(s).
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => return Ok(json!({"status": "error", "error": format!("request failed: {e}"), "url": url})),
    };

    let mut hop = url.clone();
    let mut resp: Option<reqwest::Response> = None;
    for _ in 0..11 {
        let cookie = cookie_header_for(page, &hop).await;
        let mut rb = client
            .get(&hop)
            .header(ACCEPT, "*/*")
            .header(ACCEPT_ENCODING, "identity")
            .header(USER_AGENT, "mcp-server-download_file");
        if !cookie.is_empty() {
            rb = rb.header(COOKIE, cookie);
        }
        let r = match tokio::time::timeout(per_request, rb.send()).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                return Ok(json!({
                    "status": "error",
                    "error": format!("request failed: {e}"),
                    "url": url,
                    "final_url": hop,
                }))
            }
            Err(_) => {
                return Ok(json!({
                    "status": "error",
                    "error": "request failed: timed out",
                    "url": url,
                    "final_url": hop,
                }))
            }
        };
        let code = r.status().as_u16();
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            let loc = r
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            drop(r);
            let nxt = join_url(&hop, &loc);
            let next_ok = !loc.is_empty()
                && Url::parse(&nxt)
                    .ok()
                    .map(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
                    .unwrap_or(false);
            if !next_ok {
                return Ok(json!({
                    "status": "error",
                    "error": "redirect to a non-http(s) or empty location refused",
                    "url": url,
                    "final_url": hop,
                    "location": loc,
                }));
            }
            hop = nxt;
            continue;
        }
        resp = Some(r);
        break;
    }
    let mut resp = match resp {
        Some(r) => r,
        None => {
            return Ok(json!({"status": "error", "error": "too many redirects", "url": url, "final_url": hop}))
        }
    };

    let status_code = resp.status().as_u16();
    let final_url = hop.clone();
    let headers = resp.headers().clone();
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if !(200..300).contains(&status_code) {
        let st = match status_code {
            401 => "login_required",
            403 | 429 => "blocked",
            404 | 410 => "not_found",
            _ => "error",
        };
        return Ok(json!({
            "status": st,
            "http_status": status_code,
            "url": url,
            "final_url": final_url,
            "content_type": content_type,
        }));
    }

    let content_length = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok());
    if let Some(len) = content_length {
        if len > max_bytes {
            return Ok(json!({
                "status": "too_large",
                "url": url,
                "content_length": len,
                "max_bytes": max_bytes,
            }));
        }
    }

    // Stream into a temp file inside artifacts_dir; stop once the cap is passed.
    let tmp = adir.join(format!(".download_{}.partial", uuid::Uuid::new_v4().simple()));
    let mut file = match tokio::fs::File::create(&tmp).await {
        Ok(f) => f,
        Err(e) => {
            return Ok(json!({"status": "error", "error": format!("download failed: {e}"), "url": url}))
        }
    };
    let mut total: i64 = 0;
    let mut first: Vec<u8> = Vec::new();
    let mut hasher = Sha256::new();
    let end = loop {
        let now = Instant::now();
        if now >= deadline {
            break StreamEnd::Timeout;
        }
        let chunk = match tokio::time::timeout(deadline - now, resp.chunk()).await {
            Err(_) => break StreamEnd::Timeout,
            Ok(Err(e)) => break StreamEnd::Failed(e.to_string()),
            Ok(Ok(None)) => break StreamEnd::Done,
            Ok(Ok(Some(c))) => c,
        };
        total += chunk.len() as i64;
        if total > max_bytes {
            break StreamEnd::TooLarge;
        }
        if first.len() < 20_000 {
            let take = (20_000 - first.len()).min(chunk.len());
            first.extend_from_slice(&chunk[..take]);
        }
        hasher.update(&chunk);
        if let Err(e) = file.write_all(&chunk).await {
            break StreamEnd::Failed(e.to_string());
        }
    };
    drop(file);
    drop(resp);
    match end {
        StreamEnd::Done => {}
        StreamEnd::TooLarge => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Ok(json!({
                "status": "too_large",
                "url": url,
                "bytes_received": total,
                "max_bytes": max_bytes,
            }));
        }
        StreamEnd::Timeout => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Ok(json!({
                "status": "error",
                "error": format!("timed out after {:.0}s", timeout_s),
                "url": url,
                "bytes_received": total,
            }));
        }
        StreamEnd::Failed(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Ok(json!({"status": "error", "error": format!("download failed: {e}"), "url": url}));
        }
    }

    if content_type == "text/html" || content_type == "application/xhtml+xml" {
        let head = String::from_utf8_lossy(&first).to_lowercase();
        const MARKERS: [&str; 6] = [
            "challenges.cloudflare.com",
            "cf-challenge",
            "challenge-form",
            "just a moment...",
            "verify you are human",
            "g-recaptcha",
        ];
        if MARKERS.iter().any(|m| head.contains(m)) {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Ok(json!({
                "status": "blocked",
                "reason": "challenge page served instead of the file",
                "url": url,
                "final_url": final_url,
                "http_status": status_code,
            }));
        }
    }

    // Filename: FILENAME, Content-Disposition, URL path, then "download".
    let mut name = String::new();
    let filename_arg = arg_str(p, "FILENAME");
    if !filename_arg.is_empty() {
        name = sanitize_filename(&filename_arg);
    }
    if name.is_empty() {
        let cd = headers
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        name = sanitize_filename(&disposition_name(cd));
    }
    if name.is_empty() {
        let path = Url::parse(&final_url)
            .or_else(|_| Url::parse(&url))
            .map(|u| u.path().trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string())
            .unwrap_or_default();
        name = sanitize_filename(&path);
    }
    if name.is_empty() {
        name = "download".to_string();
    }
    if !name.contains('.') && !content_type.is_empty() {
        name.push_str(guess_extension(&content_type));
    }
    if RESERVED_FILES.contains(&name.to_lowercase().as_str()) {
        name = format!("download_{name}");
    }

    let (stem, suffix) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.clone(), String::new()),
    };
    let mut target = adir.join(&name);
    let mut i = 1;
    while target.exists() {
        target = adir.join(format!("{stem}_{i}{suffix}"));
        i += 1;
    }
    if target.parent() != Some(adir.as_path()) {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Ok(json!({"status": "error", "error": "refusing to write outside artifacts_dir", "filename": name}));
    }
    if let Err(e) = tokio::fs::rename(&tmp, &target).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Ok(json!({
            "status": "error",
            "error": format!("could not save file: {e}"),
            "filename": name,
        }));
    }

    Ok(json!({
        "status": "ok",
        "url": url,
        "final_url": final_url,
        "http_status": status_code,
        "path": target.to_string_lossy(),
        "filename": target.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
        "size": total,
        "content_type": content_type,
        "sha256": format!("{:x}", hasher.finalize()),
    }))
}
