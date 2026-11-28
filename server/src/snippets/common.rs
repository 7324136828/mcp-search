//! Port of server/snippets/common/*.py (navigate, page_text, scrape_links).

use std::collections::HashSet;
use std::path::Path;

use chromiumoxide::cdp::browser_protocol::input::{DispatchMouseEventParams, DispatchMouseEventType};
use chromiumoxide::Page;
use fancy_regex::Regex;
use serde_json::{json, Map, Value};

use super::{arg_i64, arg_str, eval_fn, goto_dom, opt, page_title, page_url, req, wait_ms};
use super::{Descriptor, SnippetError};

pub(super) const NAVIGATE: Descriptor = Descriptor {
    site: "common",
    name: "navigate",
    description: "Navigates the session page to URL and returns url/title/visible text.",
    params: &[
        req("URL", "absolute URL to open"),
        opt("WAIT_MS", "4000", "settle time in ms after domcontentloaded"),
    ],
};

pub(super) const PAGE_TEXT: Descriptor = Descriptor {
    site: "common",
    name: "page_text",
    description: "Returns the current page's visible text (bounded by MAX_CHARS).",
    params: &[opt(
        "MAX_CHARS",
        "8000",
        "maximum characters of body text to return",
    )],
};

pub(super) const SCRAPE_LINKS: Descriptor = Descriptor {
    site: "common",
    name: "scrape_links",
    description: "Collects anchor hrefs matching a regex while scrolling the current page.",
    params: &[
        req("PATTERN", r#"regex applied to each link href (e.g. r"/p/|/reel/")"#),
        opt("MAX_SCROLLS", "8", "scroll rounds"),
        opt("MAX_LINKS", "200", "stop after this many unique links"),
    ],
};

const BODY_TEXT_JS: &str = "() => (document.body.innerText || '').slice(0, 6000)";
const PAGE_TEXT_JS: &str = "(n) => (document.body.innerText || '').slice(0, n)";
const HREFS_JS: &str = "() => [...document.querySelectorAll('a[href]')].map(a => a.href)";

/// Navigates to URL, waits WAIT_MS, returns url/title/visible text (first 6000 chars).
pub(super) async fn navigate(
    page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let url = arg_str(p, "URL");
    let wait = arg_i64(p, "WAIT_MS");
    goto_dom(page, &url, 60_000).await?;
    wait_ms(wait).await;
    let text = eval_fn(page, BODY_TEXT_JS, &Value::Null).await?;
    Ok(json!({
        "url": page_url(page).await,
        "title": page_title(page).await,
        "text": text,
    }))
}

/// Returns the visible text of the current page, bounded by MAX_CHARS.
pub(super) async fn page_text(
    page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let max_chars = arg_i64(p, "MAX_CHARS");
    let text = eval_fn(page, PAGE_TEXT_JS, &json!(max_chars)).await?;
    Ok(json!({
        "url": page_url(page).await,
        "title": page_title(page).await,
        "text": text,
    }))
}

/// Collects unique hrefs matching PATTERN while scrolling (CDP mouse wheel
/// of 1200 px, then 1.5 s settle), stopping at MAX_LINKS or MAX_SCROLLS.
pub(super) async fn scrape_links(
    page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    // fancy-regex accepts the Python `re` syntax used by callers (lookaround,
    // backreferences) that the plain `regex` crate rejects.
    let rx = Regex::new(&arg_str(p, "PATTERN"))
        .map_err(|e| format!("invalid regex in PATTERN: {e}"))?;
    let max_scrolls = arg_i64(p, "MAX_SCROLLS");
    let max_links = arg_i64(p, "MAX_LINKS").max(0) as usize;

    let mut links: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut scrolled: i64 = 0;
    for _ in 0..max_scrolls.max(0) {
        let batch = eval_fn(page, HREFS_JS, &Value::Null).await?;
        for h in batch.as_array().cloned().unwrap_or_default() {
            let h = h.as_str().unwrap_or("").to_string();
            // A runtime match error (e.g. backtrack limit) is reported, not treated as no-match.
            let matched = rx
                .is_match(&h)
                .map_err(|e| format!("regex match failed for PATTERN: {e}"))?;
            if !h.is_empty() && matched && !seen.contains(&h) {
                seen.insert(h.clone());
                links.push(h);
            }
        }
        if links.len() >= max_links {
            break;
        }
        let mut wheel = DispatchMouseEventParams::new(DispatchMouseEventType::MouseWheel, 0.0, 0.0);
        wheel.delta_x = Some(0.0);
        wheel.delta_y = Some(1200.0);
        page.execute(wheel)
            .await
            .map_err(|e| format!("mouse wheel failed: {e}"))?;
        wait_ms(1500).await;
        scrolled += 1;
    }

    links.truncate(max_links);
    Ok(json!({
        "count": links.len(),
        "links": links,
        "scrolls": scrolled,
        "url": page_url(page).await,
    }))
}
