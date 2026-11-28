//! Port of server/snippets/bestbuy/*.py (search_products, product_details,
//! check_availability, get_reviews).
//!
//! Read-only. Pages are opened with a plain navigation; the JavaScript is run
//! with page.evaluate. Bot-check, access-denied and country-splash pages are
//! reported as "blocked" / "country_splash" and never bypassed. The only
//! network calls are the same read-only GraphQL / fulfillment GETs the product
//! page itself makes, executed in the page context (same-origin fetch).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use chromiumoxide::cdp::browser_protocol::input::{DispatchMouseEventParams, DispatchMouseEventType};
use chromiumoxide::cdp::browser_protocol::network::GetCookiesParams;
use chromiumoxide::Page;
use regex::Regex;
use serde_json::{json, Map, Value};

use super::js;
use super::{
    arg_bool, arg_i64, arg_list, arg_str, elem_str, eval_fn, field, nav_status, opt, page_url,
    quote_plus, req, truthy, wait_ms, Descriptor, SnippetError,
};

const BB: &str = "https://www.bestbuy.com";
const CARD_SEL: &str = ".list-item, .product-list-item, .sku-block, .sku-item, li[data-sku-id]";
const PDP_READY_SEL: &str = "h1, script[type='application/ld+json'], [data-testid='price-block']";
const READY_SEL: &str =
    "h1, script[type='application/ld+json'], [data-testid='price-block'], .list-item, .sku-item";
const PAGE_SIZE: i64 = 10;
const MAX_API_PAGES: i64 = 30;
const FIELDS_FULL: &str =
    "rating title text userNickname submissionTime daysOfOwnership isVerifiedPurchaser isRecommended";
const FIELDS_SAFE: &str = "rating title text userNickname daysOfOwnership isVerifiedPurchaser isRecommended";

pub(super) const SEARCH_PRODUCTS: Descriptor = Descriptor {
    site: "bestbuy",
    name: "search_products",
    description: "Searches Best Buy and returns product cards (name, sku, price, rating, url). Read-only.",
    params: &[
        req("QUERY", r#"search text, e.g. "external hard drive""#),
        opt("MAX_RESULTS", "20", "maximum number of products to return"),
        opt(
            "MAX_PAGES",
            "3",
            "maximum result pages to walk (cp=1..N) to reach MAX_RESULTS",
        ),
        opt(
            "INCLUDE_SPONSORED",
            "true",
            "include sponsored / featured product cards",
        ),
    ],
};

pub(super) const PRODUCT_DETAILS: Descriptor = Descriptor {
    site: "bestbuy",
    name: "product_details",
    description: "Reads a Best Buy product page: title, price, rating, specs and availability text. Read-only.",
    params: &[
        req("SKU", "Best Buy SKU number or full bestbuy.com product URL"),
        opt(
            "SPEC_KEYS",
            "[]",
            r#"optional list of spec labels to look up by exact line match, e.g. ["Storage Capacity"]"#,
        ),
        opt("MAX_SPECS", "150", "maximum number of spec rows to return"),
        opt(
            "USE_API",
            "true",
            "also query Best Buy's productBySkuId GraphQL (read-only) for name/price/rating",
        ),
    ],
};

pub(super) const CHECK_AVAILABILITY: Descriptor = Descriptor {
    site: "bestbuy",
    name: "check_availability",
    description: "Checks Best Buy shipping and store-pickup availability for a SKU (read-only GET).",
    params: &[
        req(
            "SKU",
            "Best Buy SKU number or bestbuy.com product URL containing /sku/<id>",
        ),
        opt(
            "ZIP",
            r#""""#,
            "destination ZIP code for shipping/delivery (blank = use the session's location cookie if any)",
        ),
        opt(
            "STORE_ID",
            r#""""#,
            r#"Best Buy store id for pickup, e.g. "1028" (blank = use the session's store cookie if any)"#,
        ),
        opt(
            "SHOW_NEARBY",
            "true",
            "ask Best Buy to include nearby store locations with stock",
        ),
        opt(
            "INCLUDE_RAW",
            "false",
            "include the raw fulfillmentOptions JSON (truncated) in the result",
        ),
    ],
};

pub(super) const GET_REVIEWS: Descriptor = Descriptor {
    site: "bestbuy",
    name: "get_reviews",
    description: "Reads Best Buy customer reviews for a SKU (rating, title, text, author, date). Read-only.",
    params: &[
        req(
            "SKU",
            "Best Buy SKU number or bestbuy.com product URL containing /sku/<id>",
        ),
        opt("MAX_REVIEWS", "20", "maximum number of reviews to return"),
        opt("MIN_RATING", "1", "lowest star rating to include (1-5)"),
        opt("MAX_RATING", "5", "highest star rating to include (1-5)"),
        opt(
            "SORT",
            r#""MOST_RELEVANT""#,
            "MOST_RELEVANT | MOST_RECENT | MOST_HELPFUL | HIGHEST_RATED | LOWEST_RATED",
        ),
        opt(
            "SAVE_JSON",
            "false",
            "also save the reviews as JSON under the step's artifacts_dir",
        ),
    ],
};

// ---------------------------------------------------------------------------
// Shared helpers (BB_STATE / _bb_open / _parse_sku / cookies / mouse wheel)
// ---------------------------------------------------------------------------

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

fn block_net_re() -> Regex {
    re(r"(?i)ERR_HTTP2_PROTOCOL_ERROR|ERR_CONNECTION_RESET|ERR_CONNECTION_CLOSED|ERR_EMPTY_RESPONSE|ERR_BLOCKED_BY_RESPONSE")
}

/// Python `_with_nosplash`.
pub(super) fn with_nosplash(url: &str) -> String {
    if url.contains("intl=nosplash") {
        url.to_string()
    } else {
        format!("{url}{}intl=nosplash", if url.contains('?') { "&" } else { "?" })
    }
}

/// Python `_bb_state`: classifies the current page (ok | blocked | country_splash | not_found).
async fn bb_state(page: &Page, ready_sel: Option<&str>) -> Value {
    let arg = match ready_sel {
        Some(s) => Value::String(s.to_string()),
        None => Value::Null,
    };
    match eval_fn(page, js::BB_STATE_JS, &arg).await {
        Ok(v) => v,
        Err(e) => json!({
            "state": "loading",
            "ready": false,
            "error": e.chars().take(200).collect::<String>(),
        }),
    }
}

/// Python `_bb_open`: navigates and waits for `ready_sel`. Returns None when the
/// page is usable, otherwise the status dict to return to the caller.
async fn bb_open(page: &Page, url: &str, ready_sel: &str, timeout_s: f64) -> Option<Value> {
    let url = with_nosplash(url);
    let nav = tokio::time::timeout(
        Duration::from_millis(45_000),
        page.goto(url.as_str()),
    )
    .await;
    let mut http: Option<i64> = None;
    match nav {
        Err(_) => {
            let msg = format!("Timeout 45000ms exceeded navigating to {url}");
            if let Some(blocked) = nav_failure(&url, &msg) {
                return Some(blocked);
            }
        }
        Ok(Err(e)) => {
            let full = e.to_string();
            let msg: String = full.lines().next().unwrap_or("").chars().take(300).collect();
            if let Some(out) = nav_failure(&url, &msg) {
                return Some(out);
            }
        }
        Ok(Ok(_)) => {
            http = nav_status(page).await.as_i64();
        }
    }

    let deadline = Instant::now() + Duration::from_secs_f64(timeout_s);
    let mut st = json!({});
    loop {
        st = bb_state(page, Some(ready_sel)).await;
        let state = st["state"].as_str().unwrap_or("");
        if matches!(state, "blocked" | "country_splash" | "not_found") || truthy(&st["ready"]) {
            break;
        }
        if Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let current = page_url(page).await;
    if current.starts_with("chrome-error:") {
        return Some(json!({
            "status": "error",
            "url": url,
            "error": "navigation ended on the browser error page",
        }));
    }
    let state = st["state"].as_str().unwrap_or("");
    let ready = truthy(&st["ready"]);
    let title = field(&st, "title");
    if state == "blocked" || (matches!(http, Some(403) | Some(429)) && !ready) {
        return Some(json!({
            "status": "blocked",
            "url": current,
            "http_status": http,
            "title": title,
            "reason": "Best Buy returned an access-denied / bot-check page",
        }));
    }
    if state == "country_splash" {
        return Some(json!({
            "status": "country_splash",
            "url": current,
            "title": title,
            "reason": "Best Buy showed its country-selector splash; not clicking it",
        }));
    }
    if state == "not_found" || http == Some(404) {
        return Some(json!({
            "status": "not_found",
            "url": current,
            "http_status": http,
            "title": title,
        }));
    }
    None
}

/// Navigation-error branch of `_bb_open`. Returns Some(result) to stop, None to
/// keep waiting for the page (client-side redirect interrupted the navigation).
fn nav_failure(url: &str, msg: &str) -> Option<Value> {
    if msg.contains("interrupted by another navigation") && !msg.contains("chrome-error") {
        return None;
    }
    if block_net_re().is_match(msg) {
        return Some(json!({
            "status": "blocked",
            "url": url,
            "reason": format!("Best Buy reset the connection (bot protection likely): {msg}"),
        }));
    }
    Some(json!({"status": "error", "url": url, "error": msg}))
}

/// Python `_parse_sku` (check_availability / get_reviews): numeric SKU or URL.
pub(super) fn parse_sku_only(value: &str) -> Option<String> {
    let s = value.trim();
    if re(r"^[0-9]{5,9}$").is_match(s) {
        return Some(s.to_string());
    }
    capture_sku(s)
}

/// Shared SKU extraction from a URL fragment.
pub(super) fn capture_sku(s: &str) -> Option<String> {
    for pat in [
        r"/sku/([0-9]{5,9})",
        r"[?&]skuId=([0-9]{5,9})",
        r"/([0-9]{6,9})\.p(?:[?#]|$)",
    ] {
        if let Some(c) = re(pat).captures(s) {
            return c.get(1).map(|m| m.as_str().to_string());
        }
    }
    None
}

/// Python `_parse_sku` (product_details): returns (sku, product_url).
pub(super) fn parse_sku_pair(value: &str) -> (Option<String>, Option<String>) {
    let s = value.trim();
    if re(r"^[0-9]{5,9}$").is_match(s) {
        return (Some(s.to_string()), None);
    }
    if re(r"(?i)^https?://(www\.)?bestbuy\.com/").is_match(s) {
        return (capture_sku(s), Some(s.to_string()));
    }
    (None, None)
}

/// Cookies Chrome would send to `url`, by name (Python `context.cookies`).
async fn cookies_for(page: &Page, url: &str) -> HashMap<String, String> {
    let params = GetCookiesParams {
        urls: Some(vec![url.to_string()]),
        ..Default::default()
    };
    match page.execute(params).await {
        Ok(resp) => resp
            .result
            .cookies
            .into_iter()
            .map(|c| (c.name, c.value))
            .collect(),
        Err(_) => HashMap::new(),
    }
}

/// Mouse wheel at (0, 0), like Playwright `page.mouse.wheel(0, dy)`.
async fn wheel(page: &Page, dy: f64) -> Result<(), String> {
    let mut ev = DispatchMouseEventParams::new(DispatchMouseEventType::MouseWheel, 0.0, 0.0);
    ev.delta_x = Some(0.0);
    ev.delta_y = Some(dy);
    page.execute(ev)
        .await
        .map(|_| ())
        .map_err(|e| format!("mouse wheel failed: {e}"))
}

/// First element of a JSON array, or an empty object (Python `(x or [{}])[0] or {}`).
pub(super) fn first_elem(v: &Value) -> Value {
    match v.as_array().and_then(|a| a.first()) {
        Some(e) if truthy(e) => e.clone(),
        _ => json!({}),
    }
}

/// Python `_first(items, sku)`: the item whose sku matches, else the first item.
pub(super) fn first_matching(items: &Value, sku: &str) -> Value {
    let list = items.as_array().cloned().unwrap_or_default();
    for it in &list {
        let s = match field(it, "sku") {
            Value::Null => String::new(),
            v if truthy(&v) => elem_str(&v),
            _ => String::new(),
        };
        let s = if s.is_empty() {
            match field(it, "skuId") {
                Value::Null => String::new(),
                v => elem_str(&v),
            }
        } else {
            s
        };
        if s == sku {
            return it.clone();
        }
    }
    list.into_iter().next().unwrap_or_else(|| json!({}))
}

/// Python `urllib.parse.quote(s)` with the default safe="/".
pub(super) fn quote_path(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Python `int(x)` that fails on non-integer text (used for MIN_RATING/MAX_RATING).
pub(super) fn int_strict(p: &Map<String, Value>, k: &str) -> Option<i64> {
    match p.get(k) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Some(Value::Bool(b)) => Some(i64::from(*b)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// Python `_bb_state` default call used as a "is this a usable bestbuy page" probe.
async fn page_is_usable(page: &Page) -> bool {
    let st = bb_state(page, None).await;
    let url = page_url(page).await;
    url.starts_with(&format!("{BB}/"))
        && st["state"].as_str() == Some("ok")
        && st["text_len"].as_i64().unwrap_or(0) > 0
}

// ---------------------------------------------------------------------------
// search_products
// ---------------------------------------------------------------------------

/// Searches Best Buy product cards (up to MAX_PAGES result pages).
pub(super) async fn search_products(
    page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let query = arg_str(p, "QUERY").trim().to_string();
    if query.is_empty() {
        return Ok(json!({"status": "error", "error": "QUERY must be a non-empty string"}));
    }
    let max_results = arg_i64(p, "MAX_RESULTS").max(1) as usize;
    let max_pages = arg_i64(p, "MAX_PAGES").min(10).max(1) as usize;
    let include_sponsored = arg_bool(p, "INCLUDE_SPONSORED");
    let q = quote_plus(&query);
    let redirect_re = re(r"/product/|\.p\?skuId=|/site/[^?]*/[0-9]{6,9}\.p");

    let mut results: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut pages_loaded: i64 = 0;
    let mut notes: Vec<String> = Vec::new();
    for page_no in 1..=max_pages {
        let mut url = format!("{BB}/site/searchpage.jsp?st={q}");
        if page_no > 1 {
            url.push_str(&format!("&cp={page_no}"));
        }
        if let Some(mut problem) = bb_open(page, &url, CARD_SEL, 20.0).await {
            if !results.is_empty() {
                let status = problem["status"].as_str().unwrap_or("").to_string();
                notes.push(format!("stopped at page {page_no}: {status}"));
                break;
            }
            problem["query"] = json!(query);
            return Ok(problem);
        }
        pages_loaded += 1;

        let current = page_url(page).await;
        if redirect_re.is_match(&current) {
            // Exact SKU/model searches jump straight to the product page.
            let item = eval_fn(page, js::PDP_SUMMARY_JS, &Value::Null).await?;
            return Ok(json!({
                "status": "ok",
                "query": query,
                "redirected_to_product": true,
                "url": current,
                "count": 1,
                "results": [item],
            }));
        }

        // Scroll to trigger lazy-loaded cards; stop once the card count settles.
        let mut last: i64 = -1;
        let mut stable = 0;
        for _ in 0..6 {
            let count = eval_fn(
                page,
                "(s) => document.querySelectorAll(s).length",
                &json!(CARD_SEL),
            )
            .await?
            .as_i64()
            .unwrap_or(0);
            if count == last {
                stable += 1;
                if stable >= 2 {
                    break;
                }
            } else {
                stable = 0;
            }
            last = count;
            wheel(page, 1600.0).await?;
            wait_ms(800).await;
        }

        let data = eval_fn(page, js::SEARCH_CARDS_JS, &json!(300)).await?;
        let items = field(&data, "items").as_array().cloned().unwrap_or_default();
        let no_results = truthy(&field(&data, "no_results"));
        if items.is_empty() && no_results {
            if !results.is_empty() {
                break;
            }
            return Ok(json!({
                "status": "not_found",
                "query": query,
                "url": page_url(page).await,
                "count": 0,
                "results": [],
                "reason": "Best Buy reported no results",
            }));
        }

        let mut new = 0usize;
        for item in items {
            if truthy(&field(&item, "sponsored")) && !include_sponsored {
                continue;
            }
            let key = match field(&item, "sku") {
                v if truthy(&v) => elem_str(&v),
                _ => field(&item, "url").as_str().unwrap_or("").to_string(),
            };
            if seen.contains(&key) {
                continue;
            }
            seen.insert(key);
            results.push(item);
            new += 1;
            if results.len() >= max_results {
                break;
            }
        }
        if results.len() >= max_results || new == 0 {
            break;
        }
        if field(&data, "has_next").is_null() && new < 10 {
            break;
        }
    }

    let mut status = "ok".to_string();
    if results.is_empty() {
        let st = bb_state(page, Some(CARD_SEL)).await;
        notes.push("no product cards found; Best Buy layout may have changed".to_string());
        status = match st["state"].as_str() {
            Some("ok") => "not_found".to_string(),
            Some(s) => s.to_string(),
            None => "error".to_string(),
        };
    }
    results.truncate(max_results);
    Ok(json!({
        "status": status,
        "query": query,
        "url": page_url(page).await,
        "pages_loaded": pages_loaded,
        "count": results.len(),
        "results": results,
        "notes": notes,
    }))
}

// ---------------------------------------------------------------------------
// product_details
// ---------------------------------------------------------------------------

/// GraphQL ReviewSnapshot-style product summary request (read-only), run in the page.
async fn graphql_post(page: &Page, query: &str, sku: &str) -> Result<Value, SnippetError> {
    let body = json!({
        "operationName": "ReviewSnapshot",
        "variables": {"skuId": sku},
        "query": query,
    });
    eval_fn(
        page,
        js::API_JS,
        &json!({"path": "/gateway/graphql", "body": body, "opName": "ReviewSnapshot"}),
    )
    .await
}

/// Reads a product page (JSON-LD, price block, specs, availability) and an
/// optional productBySkuId summary.
pub(super) async fn product_details(
    page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let sku_input = arg_str(p, "SKU");
    let spec_keys: Vec<String> = arg_list(p, "SPEC_KEYS").iter().map(elem_str).collect();
    let max_specs = arg_i64(p, "MAX_SPECS");
    let use_api = arg_bool(p, "USE_API");

    let (mut sku, product_url) = parse_sku_pair(&sku_input);
    if sku.is_none() && product_url.is_none() {
        return Ok(json!({
            "status": "error",
            "error": "SKU must be a numeric Best Buy SKU or a bestbuy.com product URL",
            "input": sku_input,
        }));
    }

    let problem: Option<Value> = if let Some(url) = product_url.as_deref() {
        bb_open(page, url, PDP_READY_SEL, 20.0).await
    } else {
        let sku_str = sku.clone().unwrap_or_default();
        let search_url = format!("{BB}/site/searchpage.jsp?st={sku_str}");
        let combined = format!("{PDP_READY_SEL}, {CARD_SEL}");
        let mut problem = bb_open(page, &search_url, &combined, 20.0).await;
        if problem.is_none()
            && !re(r"/product/|\.p\?skuId=|/site/[^?]*[0-9]{6,9}\.p").is_match(&page_url(page).await)
        {
            let link = eval_fn(page, js::FIND_SKU_LINK_JS, &json!(sku_str)).await?;
            match link.as_str().filter(|s| !s.is_empty()) {
                Some(link) => {
                    problem = bb_open(page, link, PDP_READY_SEL, 20.0).await;
                }
                None => {
                    let has_cards = eval_fn(
                        page,
                        "(s) => !!document.querySelector(s)",
                        &json!(CARD_SEL),
                    )
                    .await?;
                    if truthy(&has_cards) {
                        return Ok(json!({
                            "status": "not_found",
                            "sku": sku_str,
                            "url": page_url(page).await,
                            "reason": "search for the SKU did not lead to its product page",
                        }));
                    }
                }
            }
        }
        problem
    };
    if let Some(mut pr) = problem {
        pr["sku"] = json!(sku);
        return Ok(pr);
    }

    wheel(page, 900.0).await?;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let pdp_arg = json!({"specKeys": spec_keys, "maxSpecs": max_specs});
    let data = eval_fn(page, js::PDP_JS, &pdp_arg).await?;

    if sku.is_none() {
        sku = field(&data, "sku").as_str().map(str::to_string);
    }

    let mut data_map: Map<String, Value> = match data {
        Value::Object(m) => m,
        _ => Map::new(),
    };

    let mut api = Value::Null;
    if use_api {
        if let Some(sku_s) = sku.clone() {
            let query = concat!(
                "query ReviewSnapshot($skuId:String!){productBySkuId(skuId:$skuId){",
                "skuId name{short} price(input:{salesChannel:\"www\"}){currentPrice} reviewInfo{averageRating}}}"
            );
            let r = graphql_post(page, query, &sku_s).await?;
            let j = field(&r, "json");
            let prod = field(&field(&j, "data"), "productBySkuId");
            let prod = if prod.is_null() { json!({}) } else { prod };
            let errors = first_truthy(&[
                field(&j, "errors"),
                field(&r, "network_error"),
                field(&r, "text"),
            ]);
            api = json!({
                "http_status": field(&r, "status"),
                "name": field(&field(&prod, "name"), "short"),
                "current_price": field(&prod, "price").get("currentPrice").cloned().unwrap_or(Value::Null),
                "average_rating": field(&field(&prod, "reviewInfo"), "averageRating"),
                "errors": errors,
            });
            if !truthy(&field(&data_map_value(&data_map), "price"))
                && truthy(&api["current_price"])
            {
                let cp = elem_str(&api["current_price"]);
                data_map.insert("price".to_string(), json!(format!("${cp}")));
            }
            if !truthy(&field(&data_map_value(&data_map), "title")) && truthy(&api["name"]) {
                data_map.insert("title".to_string(), api["name"].clone());
            }
        }
    }

    let has_title = truthy(&field(&data_map_value(&data_map), "title"));
    let has_ld = truthy(&field(&data_map_value(&data_map), "json_ld"));
    let status = if has_title || has_ld { "ok" } else { "error" };
    let mut out = Map::new();
    out.insert("status".into(), json!(status));
    out.insert("sku".into(), json!(sku));
    for (k, v) in data_map {
        out.insert(k, v);
    }
    out.insert("api".into(), api);
    if status != "ok" {
        out.insert(
            "error".into(),
            json!("no product data found on page; Best Buy layout may have changed"),
        );
    }
    Ok(Value::Object(out))
}

/// Wraps a map as a JSON value for the `field` accessor.
fn data_map_value(m: &Map<String, Value>) -> Value {
    Value::Object(m.clone())
}

/// Python `a or b or c`: first truthy value, else null.
fn first_truthy(values: &[Value]) -> Value {
    values
        .iter()
        .find(|v| truthy(v))
        .cloned()
        .unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
// check_availability
// ---------------------------------------------------------------------------

/// Builds the compact JSON variables for the fulfillment GET (key order as in
/// the Python dict construction).
pub(super) fn fulfillment_variables(sku: &str, zip: &str, store: &str, show_nearby: bool) -> String {
    let q = |s: &str| serde_json::to_string(s).unwrap_or_default();
    let mut button: Vec<String> = vec![format!("\"context\":{}", q("PDP"))];
    let mut fo: Vec<String> = vec![format!("\"sku\":{}", q(sku))];
    if !zip.is_empty() {
        button.push(format!("\"destinationZipCode\":{}", q(zip)));
        fo.push(format!(
            "\"delivery\":{{\"deliveryDateOption\":\"EARLIEST_AVAILABLE_DATE\",\"destinationZipCode\":{}}}",
            q(zip)
        ));
        fo.push(format!("\"shipping\":{{\"destinationZipCode\":{}}}", q(zip)));
    }
    if !store.is_empty() {
        button.push(format!("\"storeId\":{}", q(store)));
        fo.push(format!(
            "\"inStorePickup\":{{\"searchNearby\":true,\"showNearbyLocations\":{},\"storeId\":{}}}",
            show_nearby,
            q(store)
        ));
    }
    fo.push(format!("\"buttonState\":{{{}}}", button.join(",")));
    format!("{{\"fulfillmentOptionsInput\":{{{}}}}}", fo.join(","))
}

/// Reads shipping/pickup availability from the fulfillment endpoint (read-only GET).
pub(super) async fn check_availability(
    page: &Page,
    _artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let sku_input = arg_str(p, "SKU");
    let show_nearby = arg_bool(p, "SHOW_NEARBY");
    let include_raw = arg_bool(p, "INCLUDE_RAW");

    let sku = match parse_sku_only(&sku_input) {
        Some(s) => s,
        None => {
            return Ok(json!({
                "status": "error",
                "error": "SKU must be a numeric Best Buy SKU or a URL containing /sku/<id> or skuId=<id>",
                "input": sku_input,
            }))
        }
    };

    let mut zip = arg_str(p, "ZIP").trim().to_string();
    let mut store_id = arg_str(p, "STORE_ID").trim().to_string();
    if !zip.is_empty() && !re(r"^[0-9]{5}(-[0-9]{4})?$").is_match(&zip) {
        return Ok(json!({
            "status": "error",
            "error": "ZIP must be a 5-digit US ZIP code",
            "input": arg_str(p, "ZIP"),
        }));
    }
    if !store_id.is_empty() && !re(r"^[0-9]{1,6}$").is_match(&store_id) {
        return Ok(json!({
            "status": "error",
            "error": "STORE_ID must be numeric",
            "input": arg_str(p, "STORE_ID"),
        }));
    }

    // Same-origin requests need a bestbuy.com page; reuse the current one when usable.
    if !page_is_usable(page).await {
        let search_url = format!("{BB}/site/searchpage.jsp?st={sku}");
        if let Some(mut problem) = bb_open(page, &search_url, READY_SEL, 20.0).await {
            problem["sku"] = json!(sku);
            return Ok(problem);
        }
    }

    // Read-only fallback to the session's own location cookies (never written).
    let mut sources = Map::new();
    sources.insert(
        "zip".into(),
        if zip.is_empty() { Value::Null } else { json!("param") },
    );
    sources.insert(
        "store_id".into(),
        if store_id.is_empty() { Value::Null } else { json!("param") },
    );
    if zip.is_empty() || store_id.is_empty() {
        let cookies = cookies_for(page, BB).await;
        if zip.is_empty() {
            for name in ["locDestZip", "locZip", "zipCode"] {
                let v = cookies.get(name).map(|s| s.trim().to_string()).unwrap_or_default();
                if re(r"^[0-9]{5}$").is_match(&v) {
                    zip = v;
                    sources.insert("zip".into(), json!(format!("cookie:{name}")));
                    break;
                }
            }
        }
        if store_id.is_empty() {
            for name in ["locStoreId", "storeId"] {
                let v = cookies.get(name).map(|s| s.trim().to_string()).unwrap_or_default();
                if re(r"^[0-9]{1,6}$").is_match(&v) {
                    store_id = v;
                    sources.insert("store_id".into(), json!(format!("cookie:{name}")));
                    break;
                }
            }
        }
    }

    let call = |show: bool| {
        let vars = fulfillment_variables(&sku, &zip, &store_id, show);
        format!("/gateway/graphql/fulfillment?variables={}", quote_path(&vars))
    };
    let mut r = eval_fn(
        page,
        js::API_JS,
        &json!({"path": call(show_nearby), "body": null, "opName": "fulfillment"}),
    )
    .await?;
    let mut j = field(&r, "json");
    let fo_present = truthy(&field(&field(&j, "data"), "fulfillmentOptions"));
    if show_nearby && truthy(&field(&j, "errors")) && !fo_present {
        // Some inputs reject showNearbyLocations; retry without it.
        r = eval_fn(
            page,
            js::API_JS,
            &json!({"path": call(false), "body": null, "opName": "fulfillment"}),
        )
        .await?;
        j = field(&r, "json");
    }

    let current = page_url(page).await;
    let mut page_lines = Value::Null;
    if current.contains(&sku) {
        page_lines = eval_fn(page, js::PAGE_AVAIL_JS, &Value::Null)
            .await
            .unwrap_or(Value::Null);
    }

    let opt_str = |s: &str| if s.is_empty() { Value::Null } else { json!(s) };
    let base = json!({
        "sku": sku,
        "zip": opt_str(&zip),
        "store_id": opt_str(&store_id),
        "sources": Value::Object(sources),
        "http_status": field(&r, "status"),
        "url": current,
        "page_text": page_lines,
    });
    let r_status = field(&r, "status").as_i64().unwrap_or(-1);
    let r_text = field(&r, "text");
    let r_text_s = r_text.as_str().unwrap_or("");
    if r_status == 0
        || r_status == 403
        || r_status == 429
        || re(r"(?i)access denied").is_match(r_text_s)
    {
        return Ok(merge(
            json!({"status": "blocked"}),
            &base,
            json!({
                "reason": "Best Buy rejected the fulfillment request (bot protection likely)",
                "detail": first_truthy(&[field(&r, "network_error"), r_text.clone()]),
            }),
        ));
    }

    let f = field(&field(&j, "data"), "fulfillmentOptions");
    if !truthy(&f) {
        let hint = if !zip.is_empty() && !store_id.is_empty() {
            Value::Null
        } else {
            json!("pass ZIP and STORE_ID explicitly")
        };
        return Ok(merge(
            json!({"status": "error"}),
            &base,
            json!({
                "errors": first_truthy(&[field(&j, "errors"), r_text.clone()]),
                "hint": hint,
            }),
        ));
    }

    let b = first_matching(&field(&f, "buttonStates"), &sku);
    let d = first_matching(&field(&f, "ispuDetails"), &sku);
    let a = first_elem(&field(&d, "ispuAvailability"));
    let near = field(&d, "nearbyLocation");
    let near = if truthy(&near) { near } else { json!({}) };
    let na = first_elem(&field(&near, "availability"));
    let sh = first_matching(&field(&f, "shippingDetails"), &sku);
    let sa = first_elem(&field(&sh, "shippingAvailability"));
    let los = first_elem(&field(&sa, "customerLOSGroup"));
    let nearby_list = {
        let a1 = field(&d, "nearbyLocations");
        if truthy(&a1) {
            a1
        } else {
            let a2 = field(&d, "nearbyStores");
            if truthy(&a2) {
                a2
            } else {
                json!([])
            }
        }
    };
    let nearby_locations = match nearby_list.as_array() {
        Some(arr) => Value::Array(arr.iter().take(20).cloned().collect()),
        None => nearby_list.clone(),
    };
    let mut keys: Vec<String> = f
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();

    let mut out = Map::new();
    out.insert("status".into(), json!("ok"));
    if let Value::Object(m) = &base {
        for (k, v) in m {
            out.insert(k.clone(), v.clone());
        }
    }
    out.insert(
        "button".into(),
        json!({"state": field(&b, "buttonState"), "text": field(&b, "displayText")}),
    );
    out.insert(
        "shipping".into(),
        json!({
            "eligible": field(&sa, "shippingEligible"),
            "min_date": field(&los, "minLineItemMaxDate"),
            "max_date": field(&los, "maxLineItemMaxDate"),
        }),
    );
    out.insert(
        "pickup".into(),
        json!({
            "eligible": field(&a, "pickupEligible"),
            "in_store_inventory": field(&a, "instoreInventoryAvailable"),
            "fulfillment_type": field(&a, "fulfillmentType"),
            "min_date": field(&a, "minDate"),
            "max_date": field(&a, "maxDate"),
            "quantity": field(&a, "quantity"),
            "store": field(&d, "store"),
        }),
    );
    let nearby = if truthy(&field(&d, "nearbyLocation")) {
        json!({
            "store": field(&near, "store"),
            "min_date": field(&na, "minDate"),
            "quantity": field(&na, "quantity"),
            "fulfillment_type": field(&na, "fulfillmentType"),
        })
    } else {
        Value::Null
    };
    out.insert("nearby".into(), nearby);
    out.insert("nearby_locations".into(), nearby_locations);
    out.insert("response_keys".into(), json!(keys));
    out.insert("errors".into(), field(&j, "errors"));
    if include_raw {
        let raw = serde_json::to_string(&f).unwrap_or_default();
        out.insert("raw".into(), json!(raw.chars().take(20_000).collect::<String>()));
    }
    Ok(Value::Object(out))
}

/// Merges `head` (status), `base` and `extra` into one object, in that order.
fn merge(head: Value, base: &Value, extra: Value) -> Value {
    let mut out = Map::new();
    if let Value::Object(m) = head {
        out.extend(m);
    }
    if let Value::Object(m) = base {
        out.extend(m.clone());
    }
    if let Value::Object(m) = extra {
        out.extend(m);
    }
    Value::Object(out)
}

// ---------------------------------------------------------------------------
// get_reviews
// ---------------------------------------------------------------------------

/// Builds the ReviewSnapshot GraphQL query (summary block on page 1 only).
pub(super) fn reviews_query(page_no: i64, fields: &str, with_summary: bool, ratings: &str, sort: &str) -> String {
    let mut q = String::from("query ReviewSnapshot($skuId:String!){productBySkuId(skuId:$skuId){skuId ");
    if with_summary {
        q.push_str("name{short} reviewInfo{averageRating} ");
        let parts: Vec<String> = (1..=5)
            .map(|n| {
                format!(
                    "r{n}:reviews(filter:{{page:1,pageSize:1,ratings:\"{n}\",sortBy:MOST_RELEVANT}}){{totalResults}}"
                )
            })
            .collect();
        q.push_str(&parts.join(" "));
        q.push(' ');
    }
    q.push_str(&format!(
        "list:reviews(filter:{{page:{page_no},pageSize:{PAGE_SIZE},ratings:\"{ratings}\",sortBy:{sort}}})"
    ));
    q.push_str("{totalResults results{");
    q.push_str(fields);
    q.push_str("}}}}");
    q
}

/// Writes the payload as pretty JSON to artifacts_dir/bestbuy_reviews_<sku>.json.
fn save_reviews(artifacts_dir: &Path, sku: &str, payload: &Value) -> Result<String, String> {
    let target = artifacts_dir.join(format!("bestbuy_reviews_{sku}.json"));
    let text = serde_json::to_string_pretty(payload).map_err(|e| e.to_string())?;
    std::fs::write(&target, text).map_err(|e| format!("could not write reviews file: {e}"))?;
    Ok(target.to_string_lossy().into_owned())
}

/// Reads customer reviews through the ReviewSnapshot GraphQL query, paging up to
/// MAX_REVIEWS; falls back to parsing the visible review blocks on the page.
pub(super) async fn get_reviews(
    page: &Page,
    artifacts_dir: &Path,
    p: &Map<String, Value>,
) -> Result<Value, SnippetError> {
    let sku_input = arg_str(p, "SKU");
    let sku = match parse_sku_only(&sku_input) {
        Some(s) => s,
        None => {
            return Ok(json!({
                "status": "error",
                "error": "SKU must be a numeric Best Buy SKU or a URL containing /sku/<id> or skuId=<id>",
                "input": sku_input,
            }))
        }
    };
    let (lo, hi) = match (int_strict(p, "MIN_RATING"), int_strict(p, "MAX_RATING")) {
        (Some(lo), Some(hi)) => (lo, hi),
        _ => {
            return Ok(json!({
                "status": "error",
                "error": "MIN_RATING and MAX_RATING must be integers 1-5",
            }))
        }
    };
    let lo = lo.clamp(1, 5);
    let hi = hi.clamp(1, 5);
    if lo > hi {
        return Ok(json!({"status": "error", "error": "MIN_RATING must be <= MAX_RATING"}));
    }
    let sort_raw = arg_str(p, "SORT");
    let sort_base = if sort_raw.is_empty() { "MOST_RELEVANT".to_string() } else { sort_raw.clone() };
    let sort = sort_base.trim().to_uppercase();
    if !re(r"^[A-Z_]{3,40}$").is_match(&sort) {
        return Ok(json!({
            "status": "error",
            "error": "SORT must be an UPPER_CASE GraphQL enum value",
            "input": sort_raw,
        }));
    }
    let max_reviews = arg_i64(p, "MAX_REVIEWS").max(1) as usize;
    let save_json = arg_bool(p, "SAVE_JSON");
    let ratings = (lo..=hi).map(|n| n.to_string()).collect::<Vec<_>>().join(",");

    // Same-origin requests need a bestbuy.com page; reuse the current one when usable.
    if !page_is_usable(page).await {
        let search_url = format!("{BB}/site/searchpage.jsp?st={sku}");
        if let Some(mut problem) = bb_open(page, &search_url, READY_SEL, 20.0).await {
            problem["sku"] = json!(sku);
            return Ok(problem);
        }
    }

    let mut reviews: Vec<Value> = Vec::new();
    let mut summary = Value::Null;
    let mut total = Value::Null;
    let mut fields = FIELDS_FULL;
    let mut api_error = Value::Null;
    let mut blocked: Option<Value> = None;
    let mut page_no: i64 = 1;
    while (reviews.len() as usize) < max_reviews && page_no <= MAX_API_PAGES {
        let q = reviews_query(page_no, fields, page_no == 1, &ratings, &sort);
        let r = graphql_post(page, &q, &sku).await?;
        let r_status = field(&r, "status").as_i64().unwrap_or(0);
        let r_text = field(&r, "text");
        let text_s = r_text.as_str().unwrap_or("");
        if r_status == 0
            || r_status == 403
            || r_status == 429
            || re(r"(?i)access denied").is_match(text_s)
        {
            blocked = Some(first_truthy(&[
                field(&r, "network_error"),
                r_text.clone(),
                json!(format!("HTTP {}", elem_str(&field(&r, "status")))),
            ]));
            break;
        }
        let j = field(&r, "json");
        let errs = field(&j, "errors");
        let errs_list = errs.as_array().cloned().unwrap_or_default();
        let prod = field(&field(&j, "data"), "productBySkuId");
        if !errs_list.is_empty() && fields == FIELDS_FULL && !truthy(&prod) {
            // Schema rejected an optional field (e.g. submissionTime); retry with the known-good set.
            fields = FIELDS_SAFE;
            continue;
        }
        if prod.is_null() {
            api_error = if !errs_list.is_empty() {
                Value::Array(errs_list)
            } else if !text_s.is_empty() {
                r_text.clone()
            } else {
                json!(format!("HTTP {}", elem_str(&field(&r, "status"))))
            };
            break;
        }
        if page_no == 1 {
            let mut counts = Map::new();
            for n in 1..=5 {
                counts.insert(
                    n.to_string(),
                    field(&field(&prod, &format!("r{n}")), "totalResults"),
                );
            }
            summary = json!({
                "name": field(&field(&prod, "name"), "short"),
                "average_rating": field(&field(&prod, "reviewInfo"), "averageRating"),
                "rating_counts": Value::Object(counts),
            });
        }
        let lst = field(&prod, "list");
        total = field(&lst, "totalResults");
        let batch = field(&lst, "results").as_array().cloned().unwrap_or_default();
        for x in &batch {
            reviews.push(json!({
                "rating": field(x, "rating"),
                "title": field(x, "title"),
                "text": field(x, "text"),
                "author": field(x, "userNickname"),
                "date": field(x, "submissionTime"),
                "days_of_ownership": field(x, "daysOfOwnership"),
                "verified_purchase": field(x, "isVerifiedPurchaser"),
                "recommended": field(x, "isRecommended"),
            }));
            if (reviews.len() as usize) >= max_reviews {
                break;
            }
        }
        let total_reached = match total.as_i64() {
            Some(t) => page_no * PAGE_SIZE >= t,
            None => false,
        };
        if (batch.len() as i64) < PAGE_SIZE || total_reached {
            break;
        }
        page_no += 1;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    let mut source = "api";
    if blocked.is_some() && reviews.is_empty() {
        return Ok(json!({
            "status": "blocked",
            "sku": sku,
            "url": page_url(page).await,
            "reason": "Best Buy rejected the reviews request (bot protection likely)",
            "detail": blocked,
        }));
    }
    if truthy(&api_error) && reviews.is_empty() {
        // API changed or failed without a block: read whatever reviews the current page shows.
        source = "page";
        let st = bb_state(page, None).await;
        let state = st["state"].as_str().unwrap_or("error").to_string();
        if state != "ok" {
            return Ok(json!({
                "status": state,
                "sku": sku,
                "url": page_url(page).await,
                "api_error": api_error,
            }));
        }
        let parsed = eval_fn(
            page,
            js::REVIEW_LINES_JS,
            &json!({"maxN": max_reviews, "minR": lo, "maxR": hi}),
        )
        .await?;
        reviews = field(&parsed, "reviews").as_array().cloned().unwrap_or_default();
    }

    let mut result = Map::new();
    result.insert("status".into(), json!("ok"));
    result.insert("sku".into(), json!(sku));
    result.insert("source".into(), json!(source));
    result.insert("rating_filter".into(), json!(ratings));
    result.insert("sort".into(), json!(sort));
    result.insert("total_matching".into(), total);
    result.insert("summary".into(), summary);
    result.insert("count".into(), json!(reviews.len()));
    result.insert("reviews".into(), json!(reviews));
    result.insert("url".into(), json!(page_url(page).await));
    if fields == FIELDS_SAFE {
        result.insert(
            "note".into(),
            json!("review dates unavailable: API rejected submissionTime"),
        );
    }
    if truthy(&api_error) {
        result.insert("api_error".into(), api_error);
    }
    if let Some(b) = &blocked {
        let text = elem_str(b);
        result.insert(
            "note_blocked".into(),
            json!(format!("stopped paging: {}", text.chars().take(200).collect::<String>())),
        );
    }
    if save_json {
        let payload = Value::Object(result.clone());
        match save_reviews(artifacts_dir, &sku, &payload) {
            Ok(path) => {
                result.insert("saved_file".into(), json!(path));
            }
            Err(err) => {
                result.insert("saved_file".into(), Value::Null);
                result.insert("status".into(), json!("error"));
                result.insert("error".into(), json!(err));
            }
        }
    }
    Ok(Value::Object(result))
}
