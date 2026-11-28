//! Offline tests for the API plugin (no network, no real credentials).
//!
//! Port of server/test_api_plugin.py. HTTP is replaced by an injected transport
//! (`ApiClient::with_injected`), so every request is recorded and every response
//! is canned. Run with: cargo test -p mcp-search-server api_plugin

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value as Json};

use super::cli::{run_setup_for, save_to_env_file};
use super::client::{ApiClient, InjectedFn, RawResponse};
use super::config::{
    build_environment, check_base_url, is_env_name, load_config, load_config_text,
    parse_env_file, parse_env_text, ApiConfig, EnvView,
};
use super::plugin::{build_state_from, summarize, tool_description};

const CONFIG: &str = r#"version: 1
defaults:
  max_retries: 2
  backoff_seconds: 0
  max_response_chars: 200
apis:
  alpha:
    base_url: "https://alpha.example.com/v1"
    auth: {type: bearer, token: "${ALPHA_TOKEN}"}
  beta:
    base_url: "https://beta.example.com"
    auth: {type: query_param, name: apiKey, value: "${BETA_KEY}"}
  gamma:
    base_url: "https://gamma.example.com"
    allowed_methods: [GET, POST]
    auth:
      type: oauth2_authorization_code
      access_token: "${GAMMA_TOKEN}"
      client_id: "${GAMMA_ID}"
    optional_env: [GAMMA_ID]
  delta:
    enabled: false
    base_url: "https://delta.example.com"
    auth: {type: bearer, token: "${DELTA_TOKEN}"}
  broken:
    base_url: "http://insecure.example.com"
    auth: {type: nonsense}
  reddity:
    base_url: "https://oauth.example.com"
    auth:
      type: oauth2_password
      token_url: "https://www.example.com/token"
      client_id: "${R_ID}"
      client_secret: "${R_SECRET}"
      username: "${R_USER}"
      password: "${R_PASS}"
      scheme: bearer
plugin_bindings:
  alpha: [alpha]
  social: [gamma]
"#;

fn cfg_from(text: &str, pairs: &[(&str, &str)]) -> ApiConfig {
    load_config_text(text, Path::new("config.yaml"), EnvView::from_pairs(pairs))
        .expect("config should load")
}

fn cfg(pairs: &[(&str, &str)]) -> ApiConfig {
    cfg_from(CONFIG, pairs)
}

fn obj(value: Json) -> Option<Map<String, Json>> {
    match value {
        Json::Object(map) => Some(map),
        _ => None,
    }
}

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "mcp-api-test-{}-{}-{}",
        std::process::id(),
        tag,
        nanos
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

// --------------------------------------------------------------------------
// Transport double
// --------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Call {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

impl Call {
    fn header(&self, name: &str) -> String {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    fn body_text(&self) -> String {
        self.body
            .as_ref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    }
}

type Calls = Arc<Mutex<Vec<Call>>>;

fn resp(status: u16, content_type: &str, body: &str) -> Result<RawResponse, String> {
    Ok(RawResponse {
        status,
        headers: vec![("Content-Type".to_string(), content_type.to_string())],
        body: body.as_bytes().to_vec(),
    })
}

fn json_resp(body: &str) -> Result<RawResponse, String> {
    resp(200, "application/json", body)
}

/// Like the Python Recorder: pops responses in order, repeats the last one,
/// and answers 200 "{}" when none are given.
fn recorder(responses: Vec<Result<RawResponse, String>>) -> (InjectedFn, Calls) {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
    let calls_in = calls.clone();
    let f: InjectedFn = Arc::new(
        move |method: &str,
              url: &str,
              headers: &[(String, String)],
              body: Option<&[u8]>|
              -> Result<RawResponse, String> {
            calls_in.lock().expect("calls").push(Call {
                method: method.to_string(),
                url: url.to_string(),
                headers: headers.to_vec(),
                body: body.map(|b| b.to_vec()),
            });
            let mut q = queue.lock().expect("queue");
            let next = if q.len() > 1 {
                q.pop_front()
            } else {
                q.front().cloned()
            };
            next.unwrap_or_else(|| json_resp("{}"))
        },
    );
    (f, calls)
}

fn client(config: &ApiConfig, name: &str, f: InjectedFn) -> ApiClient {
    ApiClient::with_injected(&config.apis[name], &config.env, &config.defaults, f)
        .expect("client should build")
}

// --------------------------------------------------------------------------
// Availability rules
// --------------------------------------------------------------------------

#[test]
fn missing_env_means_unavailable() {
    let c = cfg(&[]);
    assert_eq!(c.apis["alpha"].status(), "missing_env");
    assert_eq!(c.apis["alpha"].missing_env, vec!["ALPHA_TOKEN".to_string()]);
    assert!(c.available().is_empty());
}

#[test]
fn all_vars_set_means_available() {
    let c = cfg(&[
        ("ALPHA_TOKEN", "a-token"),
        ("BETA_KEY", "b-key"),
        ("GAMMA_TOKEN", "g-token"),
    ]);
    let mut names: Vec<String> = c.available().iter().map(|s| s.name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["alpha", "beta", "gamma"]);
}

#[test]
fn optional_env_does_not_block() {
    let c = cfg(&[("GAMMA_TOKEN", "g-token")]);
    let gamma = &c.apis["gamma"];
    assert!(gamma.available());
    assert_eq!(gamma.optional_missing, vec!["GAMMA_ID".to_string()]);
}

#[test]
fn all_required_vars_needed() {
    let c = cfg(&[("R_ID", "x"), ("R_SECRET", "y"), ("R_USER", "z")]); // R_PASS missing
    assert_eq!(c.apis["reddity"].missing_env, vec!["R_PASS".to_string()]);
    assert!(!c.apis["reddity"].available());
}

#[test]
fn blank_and_whitespace_values_count_as_missing() {
    let c = cfg(&[("ALPHA_TOKEN", "   "), ("BETA_KEY", "")]);
    assert!(!c.apis["alpha"].available());
    assert!(!c.apis["beta"].available());
}

#[test]
fn disabled_and_invalid() {
    let c = cfg(&[("DELTA_TOKEN", "d")]);
    assert_eq!(c.apis["delta"].status(), "disabled");
    let broken = &c.apis["broken"];
    assert_eq!(broken.status(), "invalid");
    assert!(broken.errors.iter().any(|e| e.contains("https")));
    assert!(broken.errors.iter().any(|e| e.contains("auth.type")));
}

#[test]
fn aliases_resolve() {
    let c = cfg(&[]);
    assert_eq!(c.resolve("social").expect("social").name, "gamma");
    assert_eq!(c.resolve("API_alpha").expect("API_alpha").name, "alpha");
    assert_eq!(c.resolve("ALPHA").expect("ALPHA").name, "alpha");
    assert!(c.resolve("nope").is_none());
    assert!(c.suggestions("alpa", 3).contains(&"alpha".to_string()));
}

#[test]
fn status_never_contains_values() {
    let c = cfg(&[("ALPHA_TOKEN", "SUPERSECRET123")]);
    let text = summarize(&c).to_string();
    assert!(!text.contains("SUPERSECRET123"));
}

#[test]
fn summary_has_python_keys() {
    let c = cfg(&[("ALPHA_TOKEN", "a-token")]);
    let summary = summarize(&c);
    for key in [
        "config_file",
        "total",
        "available_count",
        "unavailable_count",
        "available",
        "unavailable",
    ] {
        assert!(summary.get(key).is_some(), "missing key {key}");
    }
    assert_eq!(summary["total"], json!(6));
    assert_eq!(summary["available_count"], json!(1));
    assert_eq!(summary["unavailable_count"], json!(5));
    let alpha = &summary["available"][0];
    for key in [
        "api",
        "tool",
        "status",
        "available",
        "enabled",
        "description",
        "required_env",
        "missing_env",
        "optional_env",
        "optional_missing",
        "errors",
        "aliases",
    ] {
        assert!(alpha.get(key).is_some(), "missing spec key {key}");
    }
    assert_eq!(alpha["tool"], json!("api_alpha"));
    // A binding that maps an API to itself is not an alias (Python: alias != target).
    assert_eq!(alpha["aliases"], json!([]));
}

#[test]
fn config_errors() {
    for text in ["", "- a\n- b\n", "apis: {}\n", "apis: [1]\n", "a: [unclosed\n"] {
        assert!(
            load_config_text(text, Path::new("c.yaml"), EnvView::default()).is_err(),
            "{text:?}"
        );
    }
    let missing = load_config(
        Some(Path::new("definitely/not/here.yaml")),
        Some(EnvView::default()),
    );
    assert!(missing.is_err());
}

#[test]
fn tool_description_matches_python_shape() {
    let c = cfg(&[]);
    let alpha = tool_description(&c.apis["alpha"]);
    assert!(alpha.starts_with("Calls the alpha API. Base URL: https://alpha.example.com/v1."));
    assert!(alpha.contains("Allowed HTTP methods: GET, HEAD."));
    assert!(!alpha.contains("For POST/PUT/PATCH"));
    let gamma = tool_description(&c.apis["gamma"]);
    assert!(gamma.contains("For POST/PUT/PATCH pass `body`"));
    assert!(gamma.contains("Allowed HTTP methods: GET, POST."));
}

// --------------------------------------------------------------------------
// .env handling
// --------------------------------------------------------------------------

#[test]
fn parse_and_precedence() {
    let dir = unique_dir("precedence");
    let file = dir.join(".env");
    fs::write(
        &file,
        "# comment\nA=1\nexport B=\"two words\"\nC='lit # x'\nD=val # trailing\n\
         E=\"quo\\\"te\\\\\"\nBAD LINE\n1X=no\n",
    )
    .expect("write env");
    let parsed = parse_env_file(&file);
    assert_eq!(parsed.get("A").map(String::as_str), Some("1"));
    assert_eq!(parsed.get("B").map(String::as_str), Some("two words"));
    assert_eq!(parsed.get("C").map(String::as_str), Some("lit # x"));
    assert_eq!(parsed.get("D").map(String::as_str), Some("val"));
    assert_eq!(parsed.get("E").map(String::as_str), Some("quo\"te\\"));
    assert_eq!(parsed.len(), 5);

    let view = build_environment(
        &file,
        vec![
            ("A".to_string(), "from-env".to_string()),
            ("B".to_string(), "  ".to_string()),
            ("Z".to_string(), "9".to_string()),
        ],
    );
    assert_eq!(view.get("A"), "from-env"); // process env wins
    assert_eq!(view.get("B"), "two words"); // blank env does not mask the file
    assert_eq!(view.source("A").as_deref(), Some("environment"));
    assert_eq!(view.source("D").as_deref(), Some(".env file"));
    assert_eq!(view.get("Z"), "9");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn missing_file_parses_empty() {
    assert!(parse_env_file(Path::new("definitely/not/here.env")).is_empty());
}

#[test]
fn env_file_encodings_comments_and_whitespace() {
    let dir = unique_dir("encodings");
    let file = dir.join(".env");

    // PowerShell-style UTF-16 LE with BOM.
    let mut bytes = vec![0xFF, 0xFE];
    for unit in "A=1\nB=2\n".encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(&file, &bytes).expect("write utf16");
    let parsed = parse_env_file(&file);
    assert_eq!(parsed.get("A").map(String::as_str), Some("1"));
    assert_eq!(parsed.get("B").map(String::as_str), Some("2"));

    // Invalid UTF-8 must not raise.
    fs::write(&file, b"A=ok\nBAD=\xff\xfe\xfd\nC=3\n").expect("write bad utf8");
    assert_eq!(parse_env_file(&file).get("C").map(String::as_str), Some("3"));

    let parsed = parse_env_text("X=   # just a comment\nY='q' # c\nZ=#nope\n");
    assert_eq!(parsed.get("X").map(String::as_str), Some(""));
    assert_eq!(parsed.get("Y").map(String::as_str), Some("q"));
    assert_eq!(parsed.get("Z").map(String::as_str), Some(""));
    assert!(!build_environment(&file, Vec::new()).is_set("X"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn windows_env_names_are_case_insensitive() {
    if !cfg!(windows) {
        return;
    }
    assert!(EnvView::from_pairs(&[("Alpha_Token", "x")]).is_set("ALPHA_TOKEN"));
}

#[test]
fn checked_value_equals_sent_value() {
    let c = cfg_from(CONFIG, &[("ALPHA_TOKEN", "  tok-123  ")]);
    assert_eq!(c.env.get("ALPHA_TOKEN"), "tok-123");
}

#[test]
fn save_to_env_file_replaces_every_duplicate() {
    let dir = unique_dir("save");
    let file = dir.join(".env");
    fs::write(&file, "# keep\nKEY=old1\nOTHER=1\nexport KEY=old2\nKEY=old3\n").expect("write");
    save_to_env_file(
        &file,
        &[
            ("KEY".to_string(), "new\"val".to_string()),
            ("ADDED".to_string(), "x y".to_string()),
        ],
    )
    .expect("save");
    let parsed = parse_env_file(&file);
    assert_eq!(parsed.get("KEY").map(String::as_str), Some("new\"val"));
    assert_eq!(parsed.get("OTHER").map(String::as_str), Some("1"));
    assert_eq!(parsed.get("ADDED").map(String::as_str), Some("x y"));
    assert_eq!(parsed.len(), 3);
    let text = fs::read_to_string(&file).expect("read");
    assert_eq!(text.matches("KEY=").count(), 1);
    assert!(text.contains("# keep"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn setup_refuses_disabled_and_invalid_apis() {
    let text = "apis:\n\
                \x20 offapi: {enabled: false, base_url: 'https://a.example.com', auth: {type: none}}\n\
                \x20 bad: {base_url: 'http://a.example.com', auth: {type: none}}\n";
    let config = cfg_from(text, &[]);
    let dir = unique_dir("setup");
    let env_file = dir.join(".env");
    for (name, needle) in [("offapi", "disabled"), ("bad", "invalid")] {
        let mut out: Vec<u8> = Vec::new();
        let code = run_setup_for(&config.apis[name], &config, &env_file, false, &mut out);
        assert_eq!(code, 1, "{name}");
        let shown = String::from_utf8_lossy(&out);
        assert!(shown.contains(needle), "{name}: {shown}");
    }
    let _ = fs::remove_dir_all(&dir);
}

// --------------------------------------------------------------------------
// Registration
// --------------------------------------------------------------------------

#[test]
fn only_available_apis_become_tools() {
    let state = build_state_from(Ok(cfg(&[("ALPHA_TOKEN", "a-token"), ("GAMMA_TOKEN", "g")])));
    let mut names: Vec<String> = state.tools.iter().map(|t| t.name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["api_alpha", "api_gamma"]);
    assert_eq!(state.summary["available_count"], json!(2));
    assert_eq!(state.summary["total"], json!(6));
    let unavailable = state.summary["unavailable"].as_array().expect("array");
    let beta = unavailable
        .iter()
        .find(|u| u["api"] == json!("beta"))
        .expect("beta listed");
    assert_eq!(beta["missing_env"], json!(["BETA_KEY"]));
}

#[test]
fn no_env_means_no_api_tools() {
    let state = build_state_from(Ok(cfg(&[])));
    assert!(state.tools.is_empty());
    assert_eq!(state.summary["available_count"], json!(0));
}

#[test]
fn bad_config_does_not_raise() {
    let error = load_config_text("nonsense", Path::new("c.yaml"), EnvView::default())
        .expect_err("scalar config must be rejected");
    let state = build_state_from(Err(error));
    assert!(state.tools.is_empty());
    assert!(state.summary.get("error").is_some());
    assert_eq!(state.summary["total"], json!(0));
}

#[test]
fn bad_entries_become_invalid_not_fatal() {
    let text = "apis:\n\
        \x20 good:\n\
        \x20   base_url: \"https://good.example.com\"\n\
        \x20   auth: {type: bearer, token: \"${G_TOKEN}\"}\n\
        \x20 meta-graph:\n\
        \x20   base_url: \"https://x.example.com\"\n\
        \x20   auth: {type: bearer, token: \"${X}\"}\n\
        \x20 listtype:\n\
        \x20   base_url: \"https://x.example.com\"\n\
        \x20   auth: {type: [bearer]}\n\
        \x20 numeric:\n\
        \x20   base_url: \"https://x.example.com\"\n\
        \x20   auth: {type: bearer, token: 12345}\n\
        \x20 plugin_status:\n\
        \x20   base_url: \"https://x.example.com\"\n\
        \x20   auth: {type: none}\n\
        \x20 noHost:\n\
        \x20   base_url: \"https://\"\n\
        \x20   auth: {type: none}\n\
        \x20 Good:\n\
        \x20   base_url: \"https://good2.example.com\"\n\
        \x20   auth: {type: none}\n";
    let c = cfg_from(text, &[("G_TOKEN", "t")]);
    assert!(c.apis["good"].available());
    for name in ["meta-graph", "listtype", "numeric", "plugin_status", "noHost", "Good"] {
        assert_eq!(c.apis[name].status(), "invalid", "{name}");
    }
    assert!(c.apis["Good"].errors.iter().any(|e| e.contains("clashes")));
}

#[test]
fn self_referencing_yaml_does_not_crash() {
    let text = "apis:\n  loop: &a\n    base_url: \"https://x.example.com\"\n    auth: {type: none}\n    headers: *a\n";
    // Deviation from Python: serde_yaml rejects the recursive alias as a whole
    // ("recursion limit exceeded"), so the entire config is a ConfigError rather than
    // one "invalid" API. The point of the test is that it never loops or panics.
    let result = load_config_text(text, Path::new("c.yaml"), EnvView::default());
    assert!(result.is_err());
}

#[test]
fn bad_defaults_are_rejected_loudly() {
    for bad in [
        "timeout_seconds: abc",
        "max_retries: -1",
        "retry_on_status: [a]",
        "user_agent: ''",
        "max_response_chars: 0",
    ] {
        let text = format!(
            "defaults:\n  {bad}\napis:\n  a: {{base_url: 'https://a.example.com', auth: {{type: none}}}}\n"
        );
        assert!(
            load_config_text(&text, Path::new("c.yaml"), EnvView::default()).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn base_url_shape_checks() {
    for url in [
        "https://user:pw@host.example.com",
        "https://",
        "https://exa mple.com",
        "https://h.example.com:99999",
    ] {
        let text = format!("apis:\n  a:\n    base_url: '{url}'\n    auth: {{type: none}}\n");
        let c = cfg_from(&text, &[]);
        assert_eq!(c.apis["a"].status(), "invalid", "{url}");
    }
    let mut errors = Vec::new();
    check_base_url("https://api.example.com:8443/v1", &mut errors);
    assert!(errors.is_empty());
}

#[test]
fn api_name_helpers() {
    assert!(is_env_name("ALPHA_1"));
    assert!(!is_env_name("1X"));
    assert!(!is_env_name("meta-graph"));
}

// --------------------------------------------------------------------------
// Client
// --------------------------------------------------------------------------

#[tokio::test]
async fn bearer_header_and_url() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "tok-123")]);
    let (f, calls) = recorder(vec![]);
    let c = client(&c_cfg, "alpha", f);
    let res = c
        .request(
            "get",
            "/users/x",
            obj(json!({"per_page": 5, "flag": true, "skip": null})),
            None,
        )
        .await;
    assert_eq!(res["ok"], json!(true));
    let call = calls.lock().expect("calls")[0].clone();
    assert_eq!(call.header("Authorization"), "Bearer tok-123");
    assert!(call.url.starts_with("https://alpha.example.com/v1/users/x?"));
    assert!(call.url.contains("per_page=5"));
    assert!(call.url.contains("flag=true"));
    assert!(!call.url.contains("skip"));
}

#[tokio::test]
async fn checked_value_is_sent_value() {
    let c_cfg = cfg_from(CONFIG, &[("ALPHA_TOKEN", "  tok-123  ")]);
    let (f, calls) = recorder(vec![]);
    let c = client(&c_cfg, "alpha", f);
    c.request("GET", "/x", None, None).await;
    assert_eq!(calls.lock().expect("calls")[0].header("Authorization"), "Bearer tok-123");
}

#[tokio::test]
async fn query_param_auth_is_redacted_everywhere() {
    let c_cfg = cfg(&[("BETA_KEY", "KEYVALUE99")]);
    let body = json!({"echo": "https://x/?apiKey=KEYVALUE99", "k": "KEYVALUE99"}).to_string();
    let (f, calls) = recorder(vec![json_resp(&body)]);
    let c = client(&c_cfg, "beta", f);
    let res = c
        .request("GET", "/products", obj(json!({"apiKey": "attacker-supplied"})), None)
        .await;
    let call = calls.lock().expect("calls")[0].clone();
    assert!(call.url.contains("apiKey=KEYVALUE99"));
    assert!(!call.url.contains("attacker-supplied"));
    assert!(!res.to_string().contains("KEYVALUE99"));
    assert!(res["url"].as_str().unwrap_or_default().contains("apiKey=REDACTED"));
}

#[tokio::test]
async fn method_allow_list() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "tok-123")]);
    let (f, calls) = recorder(vec![]);
    let c = client(&c_cfg, "alpha", f);
    let res = c.request("POST", "/x", None, obj(json!({"a": 1}))).await;
    assert_eq!(res["ok"], json!(false));
    assert!(res["error"].as_str().unwrap_or_default().contains("not allowed"));
    assert!(calls.lock().expect("calls").is_empty());

    let g_cfg = cfg(&[("GAMMA_TOKEN", "g-tok")]);
    let (g_f, g_calls) = recorder(vec![]);
    let g = client(&g_cfg, "gamma", g_f);
    let ok = g
        .request("POST", "", None, obj(json!({"query": "{ self { id } }"})))
        .await;
    assert_eq!(ok["ok"], json!(true));
    let sent = g_calls.lock().expect("calls")[0].clone();
    let body: Json = serde_json::from_slice(sent.body.as_deref().unwrap_or(b"null")).expect("json");
    assert_eq!(body, json!({"query": "{ self { id } }"}));
    assert_eq!(sent.header("Content-Type"), "application/json");
}

#[tokio::test]
async fn path_validation() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "tok-123")]);
    let (f, calls) = recorder(vec![]);
    let c = client(&c_cfg, "alpha", f);
    for bad in [
        "https://evil.example.com/x",
        "//evil.example.com/x",
        "/a/../b",
        "/a/%2e%2e/b",
        "/a\\b",
        "/a\r\nHost: evil",
        "/a#frag",
    ] {
        let res = c.request("GET", bad, None, None).await;
        assert_eq!(res["ok"], json!(false), "{bad:?}");
    }
    assert!(calls.lock().expect("calls").is_empty());
}

#[tokio::test]
async fn same_host_even_with_odd_path() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "tok-123")]);
    let (f, calls) = recorder(vec![]);
    let c = client(&c_cfg, "alpha", f);
    c.request("GET", "@evil.example.com/x", None, None).await;
    let url = calls.lock().expect("calls")[0].url.clone();
    assert_eq!(url.split('/').nth(2), Some("alpha.example.com"));
}

#[tokio::test]
async fn credential_with_newline_is_rejected() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "tok\r\nX-Evil: 1")]);
    let (f, calls) = recorder(vec![]);
    let c = client(&c_cfg, "alpha", f);
    let res = c.request("GET", "/x", None, None).await;
    assert_eq!(res["ok"], json!(false));
    assert!(calls.lock().expect("calls").is_empty());
}

#[tokio::test]
async fn retry_then_success_on_get_only() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "tok-123")]);
    let (f, calls) = recorder(vec![resp(503, "text/plain", ""), json_resp("[1]")]);
    let c = client(&c_cfg, "alpha", f);
    let res = c.request("GET", "/x", None, None).await;
    assert_eq!(res["ok"], json!(true));
    assert_eq!(calls.lock().expect("calls").len(), 2);

    let g_cfg = cfg(&[("GAMMA_TOKEN", "g-tok")]);
    let (g_f, g_calls) = recorder(vec![resp(503, "text/plain", "")]);
    let g = client(&g_cfg, "gamma", g_f);
    let res = g.request("POST", "", None, obj(json!({"q": 1}))).await;
    assert_eq!(res["status"], json!(503));
    assert_eq!(g_calls.lock().expect("calls").len(), 1); // POST is not retried on 5xx
}

#[tokio::test]
async fn transport_error_is_reported_not_raised() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "tok-123")]);
    let (f, _calls) = recorder(vec![Err("boom tok-123".to_string())]);
    let c = client(&c_cfg, "alpha", f);
    let res = c.request("GET", "/x", None, None).await;
    assert_eq!(res["ok"], json!(false));
    assert!(!res["error"].as_str().unwrap_or_default().contains("tok-123"));
}

#[tokio::test]
async fn truncation_flag() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "tok-123")]);
    let big = json!({"k": "v".repeat(500)}).to_string();
    let (f, _calls) = recorder(vec![json_resp(&big)]);
    let c = client(&c_cfg, "alpha", f);
    let res = c.request("GET", "/x", None, None).await;
    assert_eq!(res["truncated"], json!(true));
    assert_eq!(res["data_format"], json!("json-truncated-text"));
}

#[tokio::test]
async fn password_grant_fetches_and_caches_token() {
    let c_cfg = cfg(&[("R_ID", "cid"), ("R_SECRET", "csecret"), ("R_USER", "u"), ("R_PASS", "pw123")]);
    let (f, calls) = recorder(vec![
        json_resp(r#"{"access_token": "ACCESS-TOKEN-XYZ", "expires_in": 3600}"#),
        json_resp(r#"{"echo": "ACCESS-TOKEN-XYZ"}"#),
    ]);
    let c = client(&c_cfg, "reddity", f);
    let first = c.request("GET", "/api/v1/me", None, None).await;
    {
        let recorded = calls.lock().expect("calls");
        assert_eq!(recorded[0].method, "POST");
        assert!(recorded[0].header("Authorization").starts_with("Basic "));
        assert!(recorded[0].body_text().contains("grant_type=password"));
        assert_eq!(recorded[1].header("Authorization"), "bearer ACCESS-TOKEN-XYZ");
    }
    assert!(!first.to_string().contains("ACCESS-TOKEN-XYZ"));
    c.request("GET", "/api/v1/me", None, None).await;
    assert_eq!(calls.lock().expect("calls").len(), 3); // token request not repeated
}

#[tokio::test]
async fn password_grant_rejection_is_clean() {
    let c_cfg = cfg(&[("R_ID", "cid"), ("R_SECRET", "csecret"), ("R_USER", "u"), ("R_PASS", "pw123")]);
    let (f, _calls) = recorder(vec![resp(401, "application/json", r#"{"error": "invalid_grant"}"#)]);
    let c = client(&c_cfg, "reddity", f);
    let res = c.request("GET", "/api/v1/me", None, None).await;
    assert_eq!(res["ok"], json!(false));
    assert!(res["error"].as_str().unwrap_or_default().contains("rejected"));
    assert!(!res.to_string().contains("pw123"));
}

#[tokio::test]
async fn password_grant_refreshes_after_401() {
    let c_cfg = cfg(&[("R_ID", "cid"), ("R_SECRET", "csecret"), ("R_USER", "u"), ("R_PASS", "pw123")]);
    let (f, calls) = recorder(vec![
        json_resp(r#"{"access_token": "OLDTOKEN111", "expires_in": 3600}"#),
        resp(401, "application/json", "{}"),
        json_resp(r#"{"access_token": "NEWTOKEN222", "expires_in": 3600}"#),
        json_resp(r#"{"ok": true}"#),
    ]);
    let c = client(&c_cfg, "reddity", f);
    let res = c.request("GET", "/api/v1/me", None, None).await;
    assert_eq!(res["ok"], json!(true));
    let recorded = calls.lock().expect("calls").clone();
    assert_eq!(recorded.last().expect("call").header("Authorization"), "bearer NEWTOKEN222");
    let methods: Vec<&str> = recorded.iter().map(|c| c.method.as_str()).collect();
    assert_eq!(methods, vec!["POST", "GET", "POST", "GET"]);
}

#[tokio::test]
async fn base_url_placeholders_are_expanded_and_redacted() {
    let text = "version: 1\napis:\n  tenant:\n    base_url: \"https://${T_HOST}/${T_KEY}/v1\"\n    auth: {type: bearer, token: \"${T_TOKEN}\"}\n";
    let c_cfg = cfg_from(text, &[("T_HOST", "api.example.com"), ("T_KEY", "SECRETPATHKEY"), ("T_TOKEN", "tok-123")]);
    let (f, calls) = recorder(vec![]);
    let c = client(&c_cfg, "tenant", f);
    let res = c.request("GET", "/x", None, None).await;
    assert_eq!(
        calls.lock().expect("calls")[0].url,
        "https://api.example.com/SECRETPATHKEY/v1/x"
    );
    assert!(!res.to_string().contains("SECRETPATHKEY"));
}

#[test]
fn expanded_base_url_is_revalidated() {
    let text = "apis:\n\
        \x20 tenant:\n\
        \x20   base_url: \"https://${T_HOST}/v1\"\n\
        \x20   auth: {type: bearer, token: \"${T_TOKEN}\"}\n\
        \x20 fine:\n\
        \x20   base_url: \"https://fine.example.com\"\n\
        \x20   auth: {type: bearer, token: \"${F_TOKEN}\"}\n";
    let c_cfg = cfg_from(text, &[("T_HOST", "evil@host.example.com"), ("T_TOKEN", "t"), ("F_TOKEN", "f")]);
    let state = build_state_from(Ok(c_cfg));
    let names: Vec<&str> = state.tools.iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"api_fine"));
    assert!(!names.contains(&"api_tenant"));
    let unavailable = state.summary["unavailable"].as_array().expect("array");
    let tenant = unavailable
        .iter()
        .find(|u| u["api"] == json!("tenant"))
        .expect("tenant listed");
    let errors = tenant["errors"].to_string();
    assert!(errors.contains("credentials"), "{errors}");
}

#[tokio::test]
async fn method_override_params_are_blocked() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "tok-123")]);
    let (f, calls) = recorder(vec![]);
    let c = client(&c_cfg, "alpha", f);
    let attempts = [
        c.request("GET", "/x", obj(json!({"method": "delete"})), None).await,
        c.request("GET", "/x", obj(json!({"_METHOD": "delete"})), None).await,
        c.request("GET", "/x?method=delete", None, None).await,
        c.request("GET", "/x", obj(json!({"X-HTTP-Method-Override": "DELETE"})), None).await,
    ];
    for res in attempts {
        assert_eq!(res["ok"], json!(false));
        assert!(res["error"].as_str().unwrap_or_default().contains("blocked"));
    }
    assert!(calls.lock().expect("calls").is_empty());
}

#[tokio::test]
async fn redaction_covers_plus_encoding_json_escapes_and_overlaps() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "x\"y\\z")]);
    let body = json!({"a": "x\"y\\z", "b": "ab+cd+ef+gh", "long": "zzabcdyy-long-secret"}).to_string();
    let (f, _calls) = recorder(vec![resp(200, "text/plain", &body)]);
    let c = client(&c_cfg, "alpha", f);
    c.add_secret("ab cd ef gh");
    c.add_secret("abcd");
    c.add_secret("zzabcdyy-long-secret");
    let probe = format!(
        "u=ab+cd+ef+gh|ab%20cd%20ef%20gh|zzabcdyy-long-secret|{}",
        serde_json::to_string("x\"y\\z").unwrap_or_default()
    );
    let text = c.redact_str(&probe);
    for leaked in ["ab+cd", "ab%20cd", "long-secret", "x\\\"y"] {
        assert!(!text.contains(leaked), "leaked {leaked}: {text}");
    }
    let res = c.request("GET", "/x", None, None).await;
    assert!(!res.to_string().contains("long-secret"));
}

#[tokio::test]
async fn error_url_with_plus_encoded_key_is_clean() {
    let c_cfg = cfg(&[("BETA_KEY", "ab cd ef gh")]);
    let (f, _calls) = recorder(vec![Err(
        "cannot connect to https://beta.example.com/p?apiKey=ab+cd+ef+gh".to_string(),
    )]);
    let c = client(&c_cfg, "beta", f);
    let res = c.request("GET", "/p", None, None).await;
    assert!(!res["error"].as_str().unwrap_or_default().contains("ab+cd"));
}

#[tokio::test]
async fn redacted_url_hides_path_secrets() {
    let c_cfg = cfg(&[("BETA_KEY", "KEYVALUE99")]);
    let (f, _calls) = recorder(vec![]);
    let c = client(&c_cfg, "beta", f);
    let res = c.request("GET", "/products", None, None).await;
    assert_eq!(res["ok"], json!(true));
    assert!(!res.to_string().contains("KEYVALUE99"));
}

#[tokio::test]
async fn non_json_body_is_text_and_head_has_no_data() {
    let c_cfg = cfg(&[("ALPHA_TOKEN", "tok-123")]);
    let (f, _calls) = recorder(vec![resp(200, "text/plain", "hello world")]);
    let c = client(&c_cfg, "alpha", f);
    let res = c.request("GET", "/x", None, None).await;
    assert_eq!(res["data_format"], json!("text"));
    assert_eq!(res["data"], json!("hello world"));
    assert_eq!(res["truncated"], json!(false));
}

#[tokio::test]
async fn rate_limit_fields_are_read_without_panicking() {
    let text = "apis:\n  r:\n    base_url: 'https://r.example.com'\n    auth: {type: none}\n    rate_limit: {per_second: 1000}\n";
    let c_cfg = cfg_from(text, &[]);
    let (f, calls) = recorder(vec![]);
    let c = client(&c_cfg, "r", f);
    c.request("GET", "/a", None, None).await;
    c.request("GET", "/b", None, None).await;
    assert_eq!(calls.lock().expect("calls").len(), 2);
}
