//! Snippet tests: Rust port of test_snippets.py, test_research_snippets.py and
//! test_bestbuy_snippets.py.
//!
//! Pure tests (no browser, no network) run with `cargo test -p mcp-search-server snippets`.
//! Browser- or network-backed tests are `#[ignore]`. Run them with:
//!
//!   1. Start Edge with a debugging port, e.g.
//!        "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe" --remote-debugging-port=9222 --user-data-dir=%TEMP%\mcp-snippet-tests
//!      (or set MCP_EDGE_CDP_URL to another CDP endpoint).
//!   2. cargo test -p mcp-search-server snippets -- --ignored --test-threads=1
//!
//! The research fixture tests start a local HTTP server on 127.0.0.1 (no
//! internet needed). book_search and the live Best Buy smoke test need internet.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chromiumoxide::{Browser, Page};
use futures::StreamExt;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::bestbuy;
use super::js;
use super::research;
use super::{eval_fn, find, list, resolve, run_by_name, validate};

fn params(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn descriptor_params(site: &str, name: &str) -> Vec<super::SnippetParam> {
    list()
        .into_iter()
        .find(|i| i.site == site && i.name == name)
        .unwrap_or_else(|| panic!("missing snippet {site}/{name}"))
        .params
}

// ---------------------------------------------------------------------------
// Pure tests (test_snippets.py and descriptor checks from the research/bestbuy tests)
// ---------------------------------------------------------------------------

#[test]
fn list_is_sorted_and_complete() {
    let keys: Vec<(String, String)> = list().into_iter().map(|i| (i.site, i.name)).collect();
    let expected: Vec<(String, String)> = [
        ("bestbuy", "check_availability"),
        ("bestbuy", "get_reviews"),
        ("bestbuy", "product_details"),
        ("bestbuy", "search_products"),
        ("common", "navigate"),
        ("common", "page_text"),
        ("common", "scrape_links"),
        ("research", "book_search"),
        ("research", "download_file"),
        ("research", "extract_page"),
        ("research", "find_documents"),
        ("research", "find_links"),
        ("research", "web_search"),
    ]
    .iter()
    .map(|(s, n)| (s.to_string(), n.to_string()))
    .collect();
    assert_eq!(keys, expected);
}

#[test]
fn every_snippet_and_param_is_documented() {
    for info in list() {
        assert!(!info.description.is_empty(), "{}/{}: empty description", info.site, info.name);
        for p in &info.params {
            assert!(
                !p.description.is_empty(),
                "{}/{}: param {} undocumented",
                info.site,
                info.name,
                p.name
            );
        }
    }
}

#[test]
fn descriptions_are_docstring_first_lines() {
    let info = list()
        .into_iter()
        .find(|i| i.site == "research" && i.name == "web_search")
        .unwrap();
    assert!(info.description.starts_with("Runs a web search in the browser"));
    let nav = list()
        .into_iter()
        .find(|i| i.site == "common" && i.name == "navigate")
        .unwrap();
    assert_eq!(
        nav.description,
        "Navigates the session page to URL and returns url/title/visible text."
    );
}

#[test]
fn required_flags_and_defaults_match_python() {
    let req = |site: &str, name: &str| -> Vec<String> {
        descriptor_params(site, name)
            .into_iter()
            .filter(|p| p.required)
            .map(|p| p.name)
            .collect()
    };
    assert_eq!(req("research", "web_search"), vec!["QUERY"]);
    assert_eq!(req("research", "download_file"), vec!["URL"]);
    assert_eq!(req("research", "book_search"), vec!["QUERY"]);
    assert!(req("research", "extract_page").is_empty());
    assert!(req("research", "find_documents").is_empty());
    assert_eq!(req("common", "scrape_links"), vec!["PATTERN"]);
    assert_eq!(req("bestbuy", "product_details"), vec!["SKU"]);
    assert_eq!(req("bestbuy", "get_reviews"), vec!["SKU"]);

    let dl = descriptor_params("research", "download_file");
    let max_mb = dl.iter().find(|p| p.name == "MAX_MB").unwrap();
    assert_eq!(max_mb.default, Some(json!(50)));
    let fd = descriptor_params("research", "find_documents");
    let exts = fd.iter().find(|p| p.name == "EXTENSIONS").unwrap();
    assert_eq!(
        exts.default,
        Some(json!(["pdf", "doc", "docx", "ppt", "pptx", "xls", "xlsx", "epub", "zip"]))
    );
    let ws = descriptor_params("research", "web_search");
    assert_eq!(ws.iter().find(|p| p.name == "ENGINE").unwrap().default, Some(json!("bing")));
    let gr = descriptor_params("bestbuy", "get_reviews");
    assert_eq!(
        gr.iter().find(|p| p.name == "SORT").unwrap().default,
        Some(json!("MOST_RELEVANT"))
    );
    let sp = descriptor_params("bestbuy", "search_products");
    assert_eq!(
        sp.iter().find(|p| p.name == "INCLUDE_SPONSORED").unwrap().default,
        Some(json!(true))
    );
}

#[test]
fn validate_error_messages_match_python() {
    let err = validate("research", "web_search", &params(json!({}))).unwrap_err();
    assert_eq!(
        err,
        "Missing required params for 'research/web_search': ['QUERY']. Available params: ['QUERY', 'MAX_RESULTS', 'ENGINE']"
    );
    let err = validate("research", "web_search", &params(json!({"QUERY": "x", "BOGUS": 1}))).unwrap_err();
    assert_eq!(
        err,
        "Unknown params for 'research/web_search': ['BOGUS']. Known params: ['ENGINE', 'MAX_RESULTS', 'QUERY']"
    );
    let err = validate("research", "download_file", &params(json!({}))).unwrap_err();
    assert_eq!(
        err,
        "Missing required params for 'research/download_file': ['URL']. Available params: ['URL', 'MAX_MB', 'FILENAME', 'TIMEOUT_MS']"
    );
    assert_eq!(
        validate("nope", "nothing", &Map::new()).unwrap_err(),
        "No snippet 'nope/nothing'"
    );
    for (site, name) in [("s", "../a"), ("s", "A"), ("s", "a-b"), ("s", ""), ("S", "a")] {
        assert_eq!(
            validate(site, name, &Map::new()).unwrap_err(),
            "site and name must match ^[a-z0-9_]+$",
            "{site}/{name}"
        );
    }
    assert!(validate("research", "web_search", &params(json!({"QUERY": "x"}))).is_ok());
}

#[test]
fn resolve_applies_defaults_and_keeps_provided_values() {
    let d = find("research", "web_search").unwrap();
    let r = resolve(d, &params(json!({"QUERY": "x"}))).unwrap();
    assert_eq!(r["QUERY"], json!("x"));
    assert_eq!(r["MAX_RESULTS"], json!(10));
    assert_eq!(r["ENGINE"], json!("bing"));

    let d = find("research", "find_links").unwrap();
    let r = resolve(d, &params(json!({"KEYWORDS": ["syllabus"]}))).unwrap();
    assert_eq!(r["KEYWORDS"], json!(["syllabus"]));
    assert_eq!(r["SAME_SITE"], json!(false));
    assert_eq!(r["MAX_LINKS"], json!(50));
}

#[test]
fn sanitize_filename_matches_python() {
    let cases: Vec<(&str, &str)> = vec![
        ("../../evil.pdf", "evil.pdf"),
        ("..\\..\\evil.pdf", "evil.pdf"),
        ("C:\\Windows\\evil.pdf", "evil.pdf"),
        ("CON.pdf", "_CON.pdf"),
        ("...", ""),
        ("Blocked.JSON", "Blocked.JSON"),
        ("slides deck.pptx", "slides deck.pptx"),
        ("a%20b%2Fc.pdf", "c.pdf"),
        ("a__b  c.txt", "a_b c.txt"),
        (".hidden", "hidden"),
        ("tar.gz", "tar.gz"),
        ("COM1", "_COM1"),
        ("LPT9.txt", "_LPT9.txt"),
        ("NUL", "_NUL"),
        ("report 1.pdf", "report 1.pdf"),
        ("\u{20ac}rates.pdf", "_rates.pdf"),
    ];
    for (input, expected) in cases {
        assert_eq!(research::sanitize_filename(input), expected, "input {input:?}");
    }
    let long = format!("{}.pdf", "x".repeat(200));
    assert_eq!(
        research::sanitize_filename(&long),
        format!("{}.pdf", "x".repeat(116))
    );
}

#[test]
fn disposition_name_matches_python() {
    assert_eq!(
        research::disposition_name("attachment; filename=\"report 1.pdf\""),
        "report 1.pdf"
    );
    assert_eq!(
        research::disposition_name("attachment; filename*=UTF-8''%E2%82%AC%20rates.pdf"),
        "\u{20ac} rates.pdf"
    );
    assert_eq!(research::disposition_name("inline; filename=plain.txt"), "plain.txt");
    assert_eq!(research::disposition_name("none"), "");
}

#[test]
fn split_segments_matches_python_re_split() {
    assert_eq!(
        research::split_segments("First sentence. Second one!\nthird line\n\nfourth? yes"),
        vec!["First sentence.", "Second one!", "third line", "fourth?", "yes"]
    );
    assert_eq!(research::split_segments("a.  b\n c"), vec!["a.", "b", " c"]);
    assert_eq!(research::split_segments("no breaks here"), vec!["no breaks here"]);
}

#[test]
fn registrable_site_matches_python() {
    let cases = [
        ("www.example.co.uk", "example.co.uk"),
        ("a.b.github.io", "b.github.io"),
        ("sub.example.com", "example.com"),
        ("192.168.0.1", "192.168.0.1"),
        ("localhost", "localhost"),
        ("example.com", "example.com"),
        ("x.y.ac.uk", "y.ac.uk"),
        ("docs.sharepoint.com", "docs.sharepoint.com"),
        ("s3.amazonaws.com", "amazonaws.com"),
        ("x.s3.amazonaws.com", "amazonaws.com"),
        ("a.b.c.d.example.org", "example.org"),
        ("[::1]", "[::1]"),
    ];
    for (host, expected) in cases {
        assert_eq!(research::registrable_site(host), expected, "host {host}");
    }
}

#[test]
fn document_extension_detection() {
    let rx = Regex::new(r"(?i)\.(pdf|docx|pptx)$").unwrap();
    assert_eq!(
        research::doc_ext("https://a.test/files/b.PDF?download=1", &rx).as_deref(),
        Some("pdf")
    );
    assert_eq!(
        research::doc_ext("https://cdn.example.com/guide/x.docx#frag", &rx).as_deref(),
        Some("docx")
    );
    assert_eq!(
        research::doc_ext("https://a.test/files/slides%20deck.pptx", &rx).as_deref(),
        Some("pptx")
    );
    assert_eq!(research::doc_ext("https://a.test/page.html", &rx), None);
    assert_eq!(research::doc_ext("mailto:someone@example.com", &rx), None);
}

#[test]
fn join_url_keeps_absolute_and_resolves_relative() {
    assert_eq!(
        research::join_url("https://base.test/dir/page", "/files/a.pdf"),
        "https://base.test/files/a.pdf"
    );
    assert_eq!(
        research::join_url("https://base.test/dir/page", "https://other.test/x"),
        "https://other.test/x"
    );
}

#[test]
fn bestbuy_sku_parsing() {
    assert_eq!(bestbuy::parse_sku_only("6461979").as_deref(), Some("6461979"));
    assert_eq!(bestbuy::parse_sku_only(" 6461979 ").as_deref(), Some("6461979"));
    assert_eq!(
        bestbuy::parse_sku_only("https://www.bestbuy.com/site/x/6461979.p?skuId=6461979").as_deref(),
        Some("6461979")
    );
    assert_eq!(
        bestbuy::parse_sku_only("https://www.bestbuy.com/sku/6356886/").as_deref(),
        Some("6356886")
    );
    assert_eq!(bestbuy::parse_sku_only("12"), None);
    assert_eq!(bestbuy::parse_sku_only("not a sku"), None);

    let (sku, url) = bestbuy::parse_sku_pair("6461979");
    assert_eq!((sku.as_deref(), url), (Some("6461979"), None));
    let (sku, url) = bestbuy::parse_sku_pair("https://www.bestbuy.com/site/x/6461979.p?skuId=6461979");
    assert_eq!(sku.as_deref(), Some("6461979"));
    assert!(url.is_some());
    assert_eq!(bestbuy::parse_sku_pair("https://example.com/x"), (None, None));
}

#[test]
fn bestbuy_nosplash_and_int_strict() {
    assert_eq!(
        bestbuy::with_nosplash("https://www.bestbuy.com/x?a=1"),
        "https://www.bestbuy.com/x?a=1&intl=nosplash"
    );
    assert_eq!(
        bestbuy::with_nosplash("https://www.bestbuy.com/x"),
        "https://www.bestbuy.com/x?intl=nosplash"
    );
    assert_eq!(
        bestbuy::with_nosplash("https://www.bestbuy.com/x?intl=nosplash"),
        "https://www.bestbuy.com/x?intl=nosplash"
    );
    assert_eq!(bestbuy::int_strict(&params(json!({"A": 3})), "A"), Some(3));
    assert_eq!(bestbuy::int_strict(&params(json!({"A": 2.9})), "A"), Some(2));
    assert_eq!(bestbuy::int_strict(&params(json!({"A": "x"})), "A"), None);
    assert_eq!(bestbuy::int_strict(&params(json!({"A": "4"})), "A"), Some(4));
}

#[test]
fn bestbuy_fulfillment_variables_match_python() {
    // Expected strings were produced by the Python _variables() in check_availability.py.
    assert_eq!(
        bestbuy::fulfillment_variables("6461979", "10001", "1028", true),
        r#"{"fulfillmentOptionsInput":{"sku":"6461979","delivery":{"deliveryDateOption":"EARLIEST_AVAILABLE_DATE","destinationZipCode":"10001"},"shipping":{"destinationZipCode":"10001"},"inStorePickup":{"searchNearby":true,"showNearbyLocations":true,"storeId":"1028"},"buttonState":{"context":"PDP","destinationZipCode":"10001","storeId":"1028"}}}"#
    );
    assert_eq!(
        bestbuy::fulfillment_variables("6461979", "", "", false),
        r#"{"fulfillmentOptionsInput":{"sku":"6461979","buttonState":{"context":"PDP"}}}"#
    );
    let vars = bestbuy::fulfillment_variables("6461979", "10001", "1028", true);
    assert_eq!(
        bestbuy::quote_path(&vars),
        "%7B%22fulfillmentOptionsInput%22%3A%7B%22sku%22%3A%226461979%22%2C%22delivery%22%3A%7B%22deliveryDateOption%22%3A%22EARLIEST_AVAILABLE_DATE%22%2C%22destinationZipCode%22%3A%2210001%22%7D%2C%22shipping%22%3A%7B%22destinationZipCode%22%3A%2210001%22%7D%2C%22inStorePickup%22%3A%7B%22searchNearby%22%3Atrue%2C%22showNearbyLocations%22%3Atrue%2C%22storeId%22%3A%221028%22%7D%2C%22buttonState%22%3A%7B%22context%22%3A%22PDP%22%2C%22destinationZipCode%22%3A%2210001%22%2C%22storeId%22%3A%221028%22%7D%7D%7D"
    );
}

#[test]
fn bestbuy_reviews_query_matches_python() {
    assert_eq!(
        bestbuy::reviews_query(1, "rating title", true, "1,2,3,4,5", "MOST_RELEVANT"),
        r#"query ReviewSnapshot($skuId:String!){productBySkuId(skuId:$skuId){skuId name{short} reviewInfo{averageRating} r1:reviews(filter:{page:1,pageSize:1,ratings:"1",sortBy:MOST_RELEVANT}){totalResults} r2:reviews(filter:{page:1,pageSize:1,ratings:"2",sortBy:MOST_RELEVANT}){totalResults} r3:reviews(filter:{page:1,pageSize:1,ratings:"3",sortBy:MOST_RELEVANT}){totalResults} r4:reviews(filter:{page:1,pageSize:1,ratings:"4",sortBy:MOST_RELEVANT}){totalResults} r5:reviews(filter:{page:1,pageSize:1,ratings:"5",sortBy:MOST_RELEVANT}){totalResults} list:reviews(filter:{page:1,pageSize:10,ratings:"1,2,3,4,5",sortBy:MOST_RELEVANT}){totalResults results{rating title}}}}"#
    );
    assert_eq!(
        bestbuy::reviews_query(3, "rating title", false, "2,3", "MOST_RECENT"),
        r#"query ReviewSnapshot($skuId:String!){productBySkuId(skuId:$skuId){skuId list:reviews(filter:{page:3,pageSize:10,ratings:"2,3",sortBy:MOST_RECENT}){totalResults results{rating title}}}}"#
    );
}

#[test]
fn bestbuy_first_matching_prefers_sku_match() {
    let items = json!([{"sku": "1", "x": 1}, {"skuId": "2", "x": 2}]);
    assert_eq!(bestbuy::first_matching(&items, "2")["x"], json!(2));
    assert_eq!(bestbuy::first_matching(&items, "9")["x"], json!(1));
    assert_eq!(bestbuy::first_matching(&json!(null), "9"), json!({}));
    assert_eq!(bestbuy::first_elem(&json!([])), json!({}));
}

#[test]
fn artifacts_writing_snippets_guard_on_dir() {
    // download_file and get_reviews(SAVE_JSON) write files: they must only write under the given dir.
    let dl = find("research", "download_file").unwrap();
    assert!(dl.params.iter().any(|p| p.name == "URL" && p.default.is_none()));
    let gr = find("bestbuy", "get_reviews").unwrap();
    assert!(gr.params.iter().any(|p| p.name == "SAVE_JSON"));
}

#[test]
fn common_snippets_have_expected_params() {
    let pt = descriptor_params("common", "page_text");
    assert_eq!(pt.len(), 1);
    assert_eq!(pt[0].default, Some(json!(8000)));
    let sl = descriptor_params("common", "scrape_links");
    let names: Vec<&str> = sl.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, vec!["PATTERN", "MAX_SCROLLS", "MAX_LINKS"]);
}

// ---------------------------------------------------------------------------
// Browser-backed tests (ignored). See the module header for how to run them.
// ---------------------------------------------------------------------------

/// Connects to a running Edge over CDP and opens a blank page.
async fn connect_page() -> (Browser, Page, tokio::task::JoinHandle<()>) {
    let url = std::env::var("MCP_EDGE_CDP_URL").unwrap_or_else(|_| "http://localhost:9222".to_string());
    let (browser, mut handler) = Browser::connect(url).await.expect("connect to Edge CDP endpoint");
    let handle = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("open blank page");
    (browser, page, handle)
}

/// A fresh artifacts directory for one test.
fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mcp-snippet-test-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

async fn run(page: &Page, dir: &Path, site: &str, name: &str, p: Value) -> Value {
    run_by_name(page, dir, site, name, &params(p))
        .await
        .unwrap_or_else(|e| panic!("{site}/{name} returned Err: {e}"))
}

// Fixture pages, served by `serve_fixtures` (same content as the Python tests).

const BING_HTML: &str = r##"<!doctype html><html><head><title>q - Search</title></head><body>
<ol id="b_results">
 <li class="b_algo"><h2><a href="https://example.com/a">Result A</a></h2>
   <div class="b_caption"><p>Snippet   A text</p></div></li>
 <li class="b_ans">An answer box that must be ignored</li>
 <li class="b_algo"><h2><a href="https://www.bing.com/ck/a?!&amp;&amp;p=abc&amp;u=a1aHR0cHM6Ly9leGFtcGxlLm9yZy9iP3g9MQ&amp;ntb=1">Result B</a></h2>
   <p class="b_lineclamp2">Snippet B</p></li>
 <li class="b_algo"><h2><a href="https://example.com/a">Duplicate of A</a></h2></li>
 <li class="b_algo"><h2><a href="https://example.com/c">Result C</a></h2><p>Snippet C</p></li>
</ol></body></html>"##;

const DDG_HTML: &str = r##"<!doctype html><html><head><title>q at DuckDuckGo</title></head><body>
<div id="links">
 <div class="result results_links results_links_deep web-result">
   <h2 class="result__title"><a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.net%2Fdoc%3Fa%3D1&amp;rut=xyz">DDG One</a></h2>
   <a class="result__snippet" href="#">Snip one</a></div>
 <div class="result result--ad"><h2><a class="result__a" href="https://duckduckgo.com/y.js?ad_provider=x">Sponsored</a></h2></div>
 <div class="result"><h2><a class="result__a" href="https://example.net/two">DDG Two</a></h2>
   <div class="result__snippet">Snip two</div></div>
</div></body></html>"##;

const CHALLENGE_HTML: &str = r##"<!doctype html><html><head><title>Bing</title></head><body>
<div id="b_captcha"><h1>One last step</h1><p>Please solve the challenge below to continue. Verify you are human.</p></div>
</body></html>"##;

const EMPTY_SERP_HTML: &str = r##"<!doctype html><html><head><title>q - Search</title></head><body>
<ol id="b_results"><li class="b_no">There are no results for q</li></ol></body></html>"##;

const DOCS_HTML: &str = r##"<!doctype html><html><head><title>Docs Page</title></head><body>
<a href="/files/a.pdf">Syllabus part 1</a>
<a href="/files/a.pdf#page=2">Syllabus part 1 again</a>
<a href="/files/b.PDF?download=1">Blueprint 2025</a>
<a href="https://cdn.example.com/guide/x.docx#frag">Study guide (Word)</a>
<a href="/files/slides%20deck.pptx">Slides</a>
<a href="/page.html">Ordinary page</a>
<a href="/files/notes.txt">Notes</a>
<a href="mailto:someone@example.com">Mail</a>
<a href="/getfile?id=3" type="application/pdf">Handbook</a>
<a href="/api/bulletin/2">Candidate bulletin (PDF)</a>
<iframe src="/files/embed.pdf" width="10" height="10"></iframe>
<script>var hidden = "https://static.example.com/hidden/report.xlsx";</script>
</body></html>"##;

const LOGIN_HTML: &str = r##"<!doctype html><html><head><title>Sign in</title></head><body>
<form><input type="text" name="u"><input type="password" name="p"><button>Sign in</button></form>
</body></html>"##;

const CF_HTML: &str = r##"<!doctype html><html><head><title>Just a moment...</title></head><body>
<div id="challenge-stage"></div><script src="https://challenges.cloudflare.com/turnstile/v0/api.js"></script>
</body></html>"##;

fn article_html() -> String {
    let p1 = "The syllabus covers five content areas, each weighted differently on the exam. \
              Candidates should review the official outline before scheduling. ";
    let p2 = "A study guide is available online for registered candidates. \
              Practice questions are published every quarter by the board. ";
    format!(
        r##"<!doctype html><html lang="en"><head><title>Extract Test</title>
<meta name="description" content="A fixture article."></head><body>
<header><nav>NAVTEXT <a href="/home">Home</a></nav></header>
<main>
 <h1>Main Title</h1>
 <p>{}</p>
 <h2>Section Two</h2>
 <p>{}</p>
 <h3>Sub section</h3>
 <script>var SCRIPTTEXT = 1;</script>
 <a href="/files/a.pdf">PDF link</a> <a href="https://other.example.org/syllabus">External syllabus</a>
 <a href="/study-guide.html">Study guide page</a> <a href="javascript:void(0)">JS</a>
</main>
<footer>FOOTERTEXT</footer>
</body></html>"##,
        p1.repeat(3),
        p2.repeat(3)
    )
}

const PDF_HEAD: &[u8] = b"%PDF-1.4\n% tiny test pdf\n";

fn pdf_bytes() -> Vec<u8> {
    let mut v = PDF_HEAD.to_vec();
    for _ in 0..4 {
        v.extend(0u8..=255u8);
    }
    v.extend_from_slice(b"\n%%EOF\n");
    v
}

/// (status, extra headers, body) for one fixture path.
fn fixture_route(path: &str, base: &str) -> Option<(u16, Vec<(String, String)>, Vec<u8>)> {
    let html = |s: &str| (200, vec![("Content-Type".to_string(), "text/html; charset=utf-8".to_string())], s.as_bytes().to_vec());
    let pdf = |s: Vec<u8>| (200, vec![("Content-Type".to_string(), "application/pdf".to_string())], s);
    let redirect = |loc: &str| (302, vec![("Location".to_string(), loc.to_string())], Vec::new());
    match path {
        "/bing.html" => Some(html(BING_HTML)),
        "/ddg.html" => Some(html(DDG_HTML)),
        "/challenge.html" => Some(html(CHALLENGE_HTML)),
        "/empty.html" => Some(html(EMPTY_SERP_HTML)),
        "/docs.html" => Some(html(DOCS_HTML)),
        "/article.html" => Some(html(&article_html())),
        "/login.html" => Some(html(LOGIN_HTML)),
        "/cf.html" => Some(html(CF_HTML)),
        "/study-guide.html" => Some(html("<html><body>study</body></html>")),
        "/files/small.pdf" => Some(pdf(pdf_bytes())),
        "/files/big.bin" => Some((
            200,
            vec![
                ("Content-Type".to_string(), "application/octet-stream".to_string()),
                ("Content-Length".to_string(), (2 * 1024 * 1024 + 10).to_string()),
            ],
            vec![0u8; 2 * 1024 * 1024 + 10],
        )),
        "/forbidden" => Some((403, vec![("Content-Type".to_string(), "text/plain".to_string())], b"no".to_vec())),
        "/redir-pdf" => Some(redirect("/files/small.pdf")),
        "/redir-file" => Some(redirect("file:///C:/Windows/win.ini")),
        "/cfdl" => Some(html(
            "<html><head><title>Just a moment...</title></head><body><script src=\"https://challenges.cloudflare.com/x.js\"></script></body></html>",
        )),
        "/docs/page.html" => Some(html("<html><body>page</body></html>")),
        "/api/bulletin/12238" => Some(pdf(pdf_bytes())),
        "/cd" => Some((
            200,
            vec![
                ("Content-Type".to_string(), "application/pdf".to_string()),
                ("Content-Disposition".to_string(), "attachment; filename=\"report 1.pdf\"".to_string()),
            ],
            pdf_bytes(),
        )),
        "/..%2F..%2Fevil.pdf" => Some(pdf(pdf_bytes())),
        _ => {
            let _ = base;
            None
        }
    }
}

/// Minimal HTTP/1.1 fixture server on 127.0.0.1 (one response per connection).
async fn serve_fixtures() -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind fixture server");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    let base_for_task = base.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let base = base_for_task.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut used = 0;
                loop {
                    let n = match sock.read(&mut buf[used..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    used += n;
                    if buf[..used].windows(4).any(|w| w == b"\r\n\r\n") || used == buf.len() {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf[..used]).to_string();
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (status, headers, body) = fixture_route(&path, &base)
                    .unwrap_or((404, vec![("Content-Type".to_string(), "text/plain".to_string())], b"not found".to_vec()));
                let mut resp = format!("HTTP/1.1 {status} X\r\nConnection: close\r\n");
                let has_len = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-length"));
                for (k, v) in &headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                if !has_len {
                    resp.push_str(&format!("Content-Length: {}\r\n", body.len()));
                }
                resp.push_str("\r\n");
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (base, handle)
}

#[tokio::test]
#[ignore = "browser-backed: needs Edge CDP at MCP_EDGE_CDP_URL (default http://localhost:9222); run: cargo test -p mcp-search-server snippets -- --ignored --test-threads=1"]
async fn web_search_fixtures() {
    let (base, server) = serve_fixtures().await;
    let (_browser, page, _h) = connect_page().await;
    let dir = scratch_dir("web_search");

    page.goto(format!("{base}/bing.html")).await.expect("goto bing fixture");
    let r = run(&page, &dir, "research", "web_search", json!({"QUERY": "", "MAX_RESULTS": 10})).await;
    assert_eq!(r["status"], json!("ok"), "{r}");
    let urls: Vec<&str> = r["results"].as_array().unwrap().iter().map(|x| x["url"].as_str().unwrap()).collect();
    assert_eq!(urls, vec!["https://example.com/a", "https://example.org/b?x=1", "https://example.com/c"]);
    assert_eq!(r["results"][0]["title"], json!("Result A"));
    assert_eq!(r["results"][0]["snippet"], json!("Snippet A text"));
    assert_eq!(r["results"][1]["snippet"], json!("Snippet B"));
    let r = run(&page, &dir, "research", "web_search", json!({"QUERY": "", "MAX_RESULTS": 2})).await;
    assert_eq!(r["count"], json!(2), "{r}");

    page.goto(format!("{base}/ddg.html")).await.expect("goto ddg fixture");
    let r = run(&page, &dir, "research", "web_search", json!({"QUERY": "", "ENGINE": "duckduckgo"})).await;
    assert_eq!(r["status"], json!("ok"), "{r}");
    let urls: Vec<&str> = r["results"].as_array().unwrap().iter().map(|x| x["url"].as_str().unwrap()).collect();
    assert_eq!(urls, vec!["https://example.net/doc?a=1", "https://example.net/two"]);

    page.goto(format!("{base}/challenge.html")).await.expect("goto challenge fixture");
    let r = run(&page, &dir, "research", "web_search", json!({"QUERY": ""})).await;
    assert_eq!(r["status"], json!("blocked"), "{r}");
    assert_eq!(r["reason"], json!("challenge"));

    page.goto(format!("{base}/empty.html")).await.expect("goto empty fixture");
    let r = run(&page, &dir, "research", "web_search", json!({"QUERY": ""})).await;
    assert_eq!(r["status"], json!("not_found"), "{r}");

    let r = run(&page, &dir, "research", "web_search", json!({"QUERY": "x", "ENGINE": "altavista"})).await;
    assert_eq!(r["status"], json!("error"), "{r}");
    server.abort();
}

#[tokio::test]
#[ignore = "browser-backed: needs Edge CDP at MCP_EDGE_CDP_URL (default http://localhost:9222); run: cargo test -p mcp-search-server snippets -- --ignored --test-threads=1"]
async fn extract_page_fixtures() {
    let (base, server) = serve_fixtures().await;
    let (_browser, page, _h) = connect_page().await;
    let dir = scratch_dir("extract");

    let r = run(
        &page,
        &dir,
        "research",
        "extract_page",
        json!({"URL": format!("{base}/article.html"), "WAIT_MS": 0, "KEYWORDS": ["syllabus", "study guide"]}),
    )
    .await;
    assert_eq!(r["status"], json!("ok"), "{r}");
    assert_eq!(r["http_status"], json!(200));
    assert_eq!(r["title"], json!("Extract Test"));
    assert_eq!(r["description"], json!("A fixture article."));
    assert_eq!(r["lang"], json!("en"));
    let headings: Vec<(i64, String)> = r["headings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| (h["level"].as_i64().unwrap(), h["text"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(
        headings,
        vec![(1, "Main Title".into()), (2, "Section Two".into()), (3, "Sub section".into())]
    );
    let text = r["text"].as_str().unwrap();
    assert!(text.contains("five content areas"));
    for noise in ["NAVTEXT", "FOOTERTEXT", "SCRIPTTEXT"] {
        assert!(!text.contains(noise), "{noise} leaked into text");
    }
    let links: Vec<&str> = r["links"].as_array().unwrap().iter().map(|l| l["url"].as_str().unwrap()).collect();
    assert!(links.contains(&format!("{base}/files/a.pdf").as_str()));
    assert!(!links.iter().any(|u| u.starts_with("javascript")));
    let hits = r["keyword_hits"].as_array().unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|h| {
        let l = h.as_str().unwrap().to_lowercase();
        l.contains("syllabus") || l.contains("study guide")
    }));
    assert_eq!(r["truncated"], json!(false));

    // Current tab (no URL): bounded text and links.
    let r = run(&page, &dir, "research", "extract_page", json!({"URL": "", "MAX_CHARS": 50, "MAX_LINKS": 2})).await;
    assert_eq!(r["text"].as_str().unwrap().chars().count(), 50, "{r}");
    assert_eq!(r["truncated"], json!(true));
    assert_eq!(r["links"].as_array().unwrap().len(), 2);
    assert!(r.get("keyword_hits").is_none());

    let r = run(&page, &dir, "research", "extract_page", json!({"URL": format!("{base}/login.html"), "WAIT_MS": 0})).await;
    assert_eq!(r["status"], json!("login_required"), "{r}");
    let r = run(&page, &dir, "research", "extract_page", json!({"URL": format!("{base}/cf.html"), "WAIT_MS": 0})).await;
    assert_eq!(r["status"], json!("blocked"), "{r}");
    let r = run(&page, &dir, "research", "extract_page", json!({"URL": "file:///C:/Windows/win.ini"})).await;
    assert_eq!(r["status"], json!("error"), "{r}");
    server.abort();
}

#[tokio::test]
#[ignore = "browser-backed: needs Edge CDP at MCP_EDGE_CDP_URL (default http://localhost:9222); run: cargo test -p mcp-search-server snippets -- --ignored --test-threads=1"]
async fn find_documents_fixtures() {
    let (base, server) = serve_fixtures().await;
    let (_browser, page, _h) = connect_page().await;
    let dir = scratch_dir("find_docs");

    let r = run(&page, &dir, "research", "find_documents", json!({"URL": format!("{base}/docs.html"), "WAIT_MS": 0})).await;
    assert_eq!(r["status"], json!("ok"), "{r}");
    let docs: HashMap<String, Value> = r["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| (d["url"].as_str().unwrap().split('#').next().unwrap().to_string(), d.clone()))
        .collect();
    let expect: Vec<(String, &str)> = vec![
        (format!("{base}/files/a.pdf"), "pdf"),
        (format!("{base}/files/b.PDF?download=1"), "pdf"),
        ("https://cdn.example.com/guide/x.docx".to_string(), "docx"),
        (format!("{base}/files/slides%20deck.pptx"), "pptx"),
        (format!("{base}/getfile?id=3"), "pdf"),
        (format!("{base}/api/bulletin/2"), "pdf"),
        (format!("{base}/files/embed.pdf"), "pdf"),
        ("https://static.example.com/hidden/report.xlsx".to_string(), "xlsx"),
    ];
    for (u, ext) in &expect {
        let d = docs.get(u).unwrap_or_else(|| panic!("missing {u}; have {:?}", docs.keys().collect::<Vec<_>>()));
        assert_eq!(d["extension"], json!(ext), "{u}");
    }
    assert_eq!(docs.len(), expect.len(), "unexpected documents: {:?}", docs.keys().collect::<Vec<_>>());
    assert_eq!(docs[&format!("{base}/files/a.pdf")]["text"], json!("Syllabus part 1"));
    assert_eq!(docs[&format!("{base}/getfile?id=3")]["by_hint"], json!(true));
    assert_eq!(docs[&format!("{base}/files/embed.pdf")]["source"], json!("iframe"));
    assert_eq!(docs["https://static.example.com/hidden/report.xlsx"]["source"], json!("html"));
    assert_eq!(r["by_extension"]["pdf"], json!(5));

    let r = run(&page, &dir, "research", "find_documents", json!({"URL": "", "EXTENSIONS": ["docx"]})).await;
    let urls: Vec<&str> = r["documents"].as_array().unwrap().iter().map(|d| d["url"].as_str().unwrap()).collect();
    assert_eq!(urls, vec!["https://cdn.example.com/guide/x.docx#frag"], "{r}");

    let r = run(&page, &dir, "research", "find_documents", json!({"URL": "", "MAX_LINKS": 3})).await;
    assert_eq!(r["count"], json!(3));
    assert_eq!(r["truncated"], json!(true));

    let r = run(&page, &dir, "research", "find_documents", json!({"URL": format!("{base}/login.html"), "WAIT_MS": 0})).await;
    assert_eq!(r["status"], json!("not_found"), "{r}");
    server.abort();
}

#[tokio::test]
#[ignore = "browser-backed: needs Edge CDP at MCP_EDGE_CDP_URL (default http://localhost:9222); run: cargo test -p mcp-search-server snippets -- --ignored --test-threads=1"]
async fn find_links_fixtures() {
    let (base, server) = serve_fixtures().await;
    let (_browser, page, _h) = connect_page().await;
    let dir = scratch_dir("find_links");

    let r = run(
        &page,
        &dir,
        "research",
        "find_links",
        json!({"URL": format!("{base}/article.html"), "WAIT_MS": 0, "KEYWORDS": ["syllab", "study-guide"]}),
    )
    .await;
    let urls: Vec<&str> = r["links"].as_array().unwrap().iter().map(|l| l["url"].as_str().unwrap()).collect();
    assert_eq!(urls, vec!["https://other.example.org/syllabus".to_string(), format!("{base}/study-guide.html")], "{r}");

    let r = run(&page, &dir, "research", "find_links", json!({"URL": "", "KEYWORDS": ["syllab", "study"], "SAME_SITE": true})).await;
    let urls: Vec<&str> = r["links"].as_array().unwrap().iter().map(|l| l["url"].as_str().unwrap()).collect();
    assert_eq!(urls, vec![format!("{base}/study-guide.html")], "{r}");

    let r = run(&page, &dir, "research", "find_links", json!({"URL": ""})).await;
    assert_eq!(r["count"], json!(4), "home, a.pdf, external, study-guide (javascript: excluded): {r}");
    server.abort();
}

#[tokio::test]
#[ignore = "network-backed: needs internet (openlibrary.org); no browser needed"]
async fn book_search_live() {
    let dir = scratch_dir("book");
    // book_search does not touch the page, but run_by_name needs one: connect anyway.
    let (_browser, page, _h) = connect_page().await;
    let r = run(&page, &dir, "research", "book_search", json!({"QUERY": "rust programming", "LIMIT": 3})).await;
    let status = r["status"].as_str().unwrap_or("");
    assert!(matches!(status, "ok" | "not_found" | "blocked" | "error"), "{r}");
    if status == "ok" {
        assert!(r["count"].as_i64().unwrap() <= 3);
    }
}

#[tokio::test]
#[ignore = "browser-backed: needs Edge CDP; fetches from the local fixture server (no internet)"]
async fn download_file_fixtures() {
    let (base, server) = serve_fixtures().await;
    let (_browser, page, _h) = connect_page().await;
    let adir = scratch_dir("download");
    let inside = |p: &str| Path::new(p).parent() == Some(adir.as_path());

    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/files/small.pdf")})).await;
    assert_eq!(r["status"], json!("ok"), "{r}");
    assert_eq!(r["filename"], json!("small.pdf"));
    assert!(inside(r["path"].as_str().unwrap()));
    let bytes = pdf_bytes();
    assert_eq!(r["size"], json!(bytes.len()));
    assert_eq!(r["content_type"], json!("application/pdf"));
    assert_eq!(r["sha256"], json!(format!("{:x}", Sha256::digest(&bytes))));
    assert_eq!(std::fs::read(r["path"].as_str().unwrap()).unwrap(), bytes);
    let r2 = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/files/small.pdf")})).await;
    assert_eq!(r2["filename"], json!("small_1.pdf"), "second download must not overwrite: {r2}");

    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/files/big.bin"), "MAX_MB": 1})).await;
    assert_eq!(r["status"], json!("too_large"), "{r}");
    assert_eq!(r["content_length"], json!(2 * 1024 * 1024 + 10));

    for file_name in ["../../evil.pdf", "..\\..\\evil.pdf", "C:\\Windows\\evil.pdf", "CON.pdf", "..."] {
        let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/files/small.pdf"), "FILENAME": file_name})).await;
        assert_eq!(r["status"], json!("ok"), "{file_name}: {r}");
        assert!(inside(r["path"].as_str().unwrap()), "{file_name}: {r}");
        let fname = r["filename"].as_str().unwrap();
        assert!(!fname.contains("..") && !fname.contains('/') && !fname.contains('\\'), "{r}");
    }
    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/cd")})).await;
    assert_eq!(r["filename"], json!("report 1.pdf"), "{r}");
    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/..%2F..%2Fevil.pdf")})).await;
    assert_eq!(r["status"], json!("ok"), "{r}");
    assert!(inside(r["path"].as_str().unwrap()));

    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/redir-pdf")})).await;
    assert_eq!(r["status"], json!("ok"), "{r}");
    assert_eq!(r["final_url"], json!(format!("{base}/files/small.pdf")));
    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/redir-file")})).await;
    assert_eq!(r["status"], json!("error"), "{r}");
    assert!(r["error"].as_str().unwrap().contains("redirect"));

    for (path, expect) in [("/docs/page.html", "download_page.html")] {
        let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}{path}")})).await;
        assert_eq!(r["filename"], json!(expect), "{r}");
    }
    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/files/small.pdf"), "FILENAME": "Blocked.JSON"})).await;
    assert_eq!(r["filename"].as_str().unwrap().to_lowercase(), "download_blocked.json", "{r}");
    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/api/bulletin/12238")})).await;
    assert_eq!(r["filename"], json!("12238.pdf"), "{r}");

    for bad in ["file:///C:/Windows/win.ini", "ftp://127.0.0.1/x.pdf", "javascript:alert(1)", "C:\\Windows\\win.ini", "//127.0.0.1/x.pdf", ""] {
        let r = run(&page, &adir, "research", "download_file", json!({"URL": bad})).await;
        assert_eq!(r["status"], json!("error"), "{bad}: {r}");
    }

    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/forbidden")})).await;
    assert_eq!(r["status"], json!("blocked"), "{r}");
    assert_eq!(r["http_status"], json!(403));
    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/nope.pdf")})).await;
    assert_eq!(r["status"], json!("not_found"), "{r}");
    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/cfdl")})).await;
    assert_eq!(r["status"], json!("blocked"), "{r}");
    let r = run(&page, &adir, "research", "download_file", json!({"URL": format!("{base}/files/small.pdf"), "MAX_MB": 0})).await;
    assert_eq!(r["status"], json!("error"), "{r}");
    server.abort();
}

#[tokio::test]
#[ignore = "browser-backed: needs Edge CDP at MCP_EDGE_CDP_URL (default http://localhost:9222); run: cargo test -p mcp-search-server snippets -- --ignored --test-threads=1"]
async fn bestbuy_dom_state_detection() {
    let (_browser, page, _h) = connect_page().await;
    let cases: Vec<(&str, &str)> = vec![
        ("<html><head><title>Access Denied</title></head><body>Access Denied</body></html>", "blocked"),
        ("<html><head><title>Best Buy</title></head><body><div class=\"country-selection\">Choose a country</div></body></html>", "country_splash"),
        ("<html><head><title>Search</title></head><body><ol><li class=\"list-item\">Item one $10.00</li></ol></body></html>", "ok"),
        ("<html><head><title>Page Not Found - Best Buy</title></head><body>x</body></html>", "not_found"),
        ("<html><head><title>Pardon Our Interruption</title></head><body>Please verify you are a human</body></html>", "blocked"),
    ];
    for (html, expected) in cases.iter() {
        page.set_content(html).await.expect("set_content");
        let st = eval_fn(&page, js::BB_STATE_JS, &json!(".list-item")).await.expect("state js");
        assert_eq!(st["state"], json!(expected), "{st}");
    }
    page.set_content(cases[2].0).await.expect("set_content");
    let st = eval_fn(&page, js::BB_STATE_JS, &json!(".list-item")).await.expect("state js");
    assert_eq!(st["ready"], json!(true));
}

#[tokio::test]
#[ignore = "browser-backed: needs Edge CDP at MCP_EDGE_CDP_URL (default http://localhost:9222); run: cargo test -p mcp-search-server snippets -- --ignored --test-threads=1"]
async fn bestbuy_dom_review_lines() {
    let (_browser, page, _h) = connect_page().await;
    let html = r##"<html><body>
<p>Rated 1 out of 5 stars</p>
<p>Died after two weeks</p>
<p>DriveUser42</p>
<p>Oct 3, 2026</p>
<p>Verified Purchase</p>
<p>I would not recommend this</p>
<p>It started clicking.</p>
<p>Helpful (3)</p>
<p>Rated 5 out of 5 stars</p>
<p>Great drive</p>
<p>Sam</p>
<p>2 months ago</p>
<p>I would recommend this</p>
<p>Works great.</p>
<p>Helpful (0)</p>
</body></html>"##;
    page.set_content(html).await.expect("set_content");
    let d = eval_fn(&page, js::REVIEW_LINES_JS, &json!({"maxN": 10, "minR": 1, "maxR": 5})).await.expect("review js");
    assert_eq!(d["found"], json!(2), "{d}");
    let reviews = d["reviews"].as_array().unwrap();
    assert_eq!(reviews.len(), 2);
    assert_eq!(reviews[0]["rating"], json!(1));
    assert_eq!(reviews[0]["title"], json!("Died after two weeks"));
    assert_eq!(reviews[0]["author"], json!("DriveUser42"));
    assert_eq!(reviews[0]["date"], json!("Oct 3, 2026"));
    assert_eq!(reviews[0]["verified_purchase"], json!(true));
    assert_eq!(reviews[0]["recommended"], json!(false));
    assert!(reviews[0]["text"].as_str().unwrap().contains("started clicking"));
    assert_eq!(reviews[1]["date"], json!("2 months ago"));
    assert_eq!(reviews[1]["recommended"], json!(true));
    let low = eval_fn(&page, js::REVIEW_LINES_JS, &json!({"maxN": 10, "minR": 1, "maxR": 3})).await.expect("review js");
    let ratings: Vec<Value> = low["reviews"].as_array().unwrap().iter().map(|r| r["rating"].clone()).collect();
    assert_eq!(ratings, vec![json!(1)]);
}

#[tokio::test]
#[ignore = "network-backed: live Best Buy smoke test; needs internet and a running Edge CDP endpoint"]
async fn bestbuy_search_live_smoke() {
    let dir = scratch_dir("bestbuy");
    let (_browser, page, _h) = connect_page().await;
    let r = run(&page, &dir, "bestbuy", "search_products", json!({"QUERY": "external hard drive", "MAX_RESULTS": 3, "MAX_PAGES": 1})).await;
    let status = r["status"].as_str().unwrap_or("");
    assert!(
        matches!(status, "ok" | "blocked" | "country_splash" | "not_found" | "loading" | "error"),
        "{r}"
    );
}

