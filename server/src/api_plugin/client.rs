//! HTTP client for one configured API: auth, retries, throttling, redaction.
//!
//! Port of server/api_plugin/client.py on reqwest. Requests only ever go to the
//! API's own https base URL, redirects are never followed (credentials cannot
//! leak to another host), and every secret value is scrubbed from results and
//! error messages. Secrets are never logged.

use std::collections::BTreeSet;
use std::fmt;
#[cfg(test)]
use std::sync::Arc;
use std::sync::{Mutex as StdMutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine as _;
use indexmap::IndexMap;
use serde_json::{Map, Value as Json};
use serde_yaml::{Mapping, Value};
use tokio::sync::Mutex;

use super::config::{
    check_base_url, expand_str, expand_value, py_str, py_truthy, secret_values, ApiSpec, Defaults,
    EnvView,
};

/// Largest response body that is read at all (the rest is discarded and flagged).
pub const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
const REDACTED: &str = "***";

/// Response headers worth returning to the model (rate-limit info etc.).
const KEPT_HEADERS: [&str; 5] = ["content-type", "retry-after", "link", "location", "etag"];
const KEPT_HEADER_PREFIXES: [&str; 3] = ["x-ratelimit", "x-rate-limit", "ratelimit"];

/// Characters Python's `urllib.parse.quote` keeps for URL paths (plus unreserved).
const PATH_SAFE: &str = "/:@!$&'()*+,;=-._~%";

/// A request could not be made; the message is already redacted and safe to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError(pub String);

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ApiError {}

/// A raw HTTP response as seen by the client (status, headers, body bytes).
#[derive(Debug, Clone)]
pub struct RawResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Test hook: (method, url, headers, body) -> response, called synchronously.
#[cfg(test)]
pub type InjectedFn = Arc<
    dyn Fn(&str, &str, &[(String, String)], Option<&[u8]>) -> Result<RawResponse, String>
        + Send
        + Sync,
>;

enum Transport {
    Http(reqwest::Client),
    #[cfg(test)]
    Injected(InjectedFn),
}

impl Transport {
    async fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<RawResponse, String> {
        match self {
            Transport::Http(client) => {
                send_http(client, method, url, headers, body, timeout).await
            }
            #[cfg(test)]
            Transport::Injected(f) => f(method, url, headers, body),
        }
    }
}

async fn send_http(
    client: &reqwest::Client,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<RawResponse, String> {
    let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let mut request = client.request(method, url).timeout(timeout);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    if let Some(bytes) = body {
        request = request.body(bytes.to_vec());
    }
    let mut response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let resp_headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|v| (k.as_str().to_string(), v.to_string()))
        })
        .collect();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BODY_BYTES {
            break; // one byte over the limit is enough to flag truncation
        }
    }
    body.truncate(MAX_BODY_BYTES + 1);
    Ok(RawResponse {
        status,
        headers: resp_headers,
        body,
    })
}

// --------------------------------------------------------------------------
// Redaction
// --------------------------------------------------------------------------

/// Every spelling of every secret (raw, %-encoded, +-encoded, JSON-escaped).
#[derive(Default)]
struct Redactor {
    secrets: Vec<String>,
    terms: Vec<String>,
}

impl Redactor {
    fn new(secrets: Vec<String>) -> Self {
        let mut redactor = Redactor {
            secrets,
            terms: Vec::new(),
        };
        redactor.rebuild();
        redactor
    }

    fn add(&mut self, secret: &str) {
        if !secret.is_empty() && !self.secrets.iter().any(|s| s == secret) {
            self.secrets.push(secret.to_string());
            self.rebuild();
        }
    }

    fn rebuild(&mut self) {
        let mut terms: BTreeSet<String> = BTreeSet::new();
        for secret in &self.secrets {
            terms.insert(secret.clone());
            terms.insert(percent_quote(secret, "", false));
            terms.insert(percent_quote(secret, "", true));
            terms.insert(json_escape(secret, true));
            terms.insert(json_escape(secret, false));
        }
        terms.remove("");
        // Longest first so a short secret cannot mangle a longer one containing it.
        let mut list: Vec<String> = terms.into_iter().collect();
        list.sort_by(|a, b| b.len().cmp(&a.len()));
        self.terms = list;
    }

    fn redact(&self, text: &str) -> String {
        let mut out = text.to_string();
        for term in &self.terms {
            if out.contains(term.as_str()) {
                out = out.replace(term.as_str(), REDACTED);
            }
        }
        out
    }
}

/// JSON string-body escaping (Python `json.dumps(s)[1:-1]`, optionally ASCII-only).
fn json_escape(text: &str, ensure_ascii: bool) -> String {
    let quoted = serde_json::to_string(text).unwrap_or_default();
    let inner = &quoted[1..quoted.len() - 1];
    if !ensure_ascii {
        return inner.to_string();
    }
    let mut out = String::new();
    for ch in inner.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            let mut units = [0u16; 2];
            for unit in ch.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{:04x}", unit));
            }
        }
    }
    out
}

// --------------------------------------------------------------------------
// Percent-encoding helpers (Python urllib.parse equivalents)
// --------------------------------------------------------------------------

/// Python `quote(text, safe=...)`, or `quote_plus` when `plus_space` is set.
fn percent_quote(text: &str, safe: &str, plus_space: bool) -> String {
    let mut out = String::new();
    for &b in text.as_bytes() {
        let c = b as char;
        if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) || (b < 128 && safe.contains(c)) {
            out.push(c);
        } else if b == b' ' && plus_space {
            out.push('+');
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Python `unquote` (or `unquote_plus` when `plus` is set).
fn unquote(text: &str, plus: bool) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(if plus && b == b'+' { b' ' } else { b });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Python `parse_qsl(query, keep_blank_values=True)`.
fn parse_qsl(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            (unquote(name, true), unquote(value, true))
        })
        .collect()
}

/// Python `urlencode(pairs)`.
fn encode_form(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", percent_quote(k, "", true), percent_quote(v, "", true)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Host part of an `https://...` URL (up to the first '/', '?' or '#').
fn authority_of(url: &str) -> &str {
    let rest = url.strip_prefix("https://").unwrap_or(url);
    let end = rest
        .find(|c| c == '/' || c == '?' || c == '#')
        .unwrap_or(rest.len());
    &rest[..end]
}

/// Split an already-validated base URL into (authority, path, query).
fn split_base(base: &str) -> (String, String, String) {
    let rest = base.get(8..).unwrap_or("");
    let auth_end = rest
        .find(|c| c == '/' || c == '?' || c == '#')
        .unwrap_or(rest.len());
    let authority = rest[..auth_end].to_string();
    let after = &rest[auth_end..];
    let before_fragment = after.split_once('#').map(|(a, _)| a).unwrap_or(after);
    let (path, query) = before_fragment
        .split_once('?')
        .unwrap_or((before_fragment, ""));
    (authority, path.to_string(), query.to_string())
}

// --------------------------------------------------------------------------
// Small helpers
// --------------------------------------------------------------------------

fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
}

fn check_header_value(value: &str, what: &str) -> Result<(), ApiError> {
    if value.contains('\r') || value.contains('\n') {
        return Err(ApiError(format!(
            "{what} contains a line break; fix the environment variable"
        )));
    }
    Ok(())
}

/// Duration from seconds: non-finite or non-positive -> zero, capped at `max`.
fn bounded_secs(secs: f64, max: f64) -> Duration {
    if secs.is_finite() && secs > 0.0 {
        Duration::from_secs_f64(secs.min(max))
    } else {
        Duration::ZERO
    }
}

/// Python `float(value or 0)` style read of a rate-limit number.
/// Err when the value cannot be read as a number (the whole rate limit is then ignored).
fn rate_value(value: Option<&Value>) -> Result<f64, ()> {
    match value {
        None => Ok(0.0),
        Some(v) if !py_truthy(v) => Ok(0.0),
        Some(Value::Number(n)) => Ok(n.as_f64().unwrap_or(0.0)),
        Some(Value::Bool(true)) => Ok(1.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().map_err(|_| ()),
        Some(_) => Err(()),
    }
}

/// Minimum spacing between calls from per_second / per_minute.
fn min_interval_for(rate_limit: &Mapping) -> Duration {
    let (per_second, per_minute) = match (
        rate_value(rate_limit.get("per_second")),
        rate_value(rate_limit.get("per_minute")),
    ) {
        (Ok(a), Ok(b)) => (a, b),
        _ => return Duration::ZERO,
    };
    let mut interval = 0.0f64;
    if per_second > 0.0 && per_second.is_finite() {
        interval = interval.max(1.0 / per_second);
    }
    if per_minute > 0.0 && per_minute.is_finite() {
        interval = interval.max(60.0 / per_minute);
    }
    bounded_secs(interval, 3600.0)
}

/// Python truthiness of a JSON value.
fn json_truthy(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::Bool(b) => *b,
        Json::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Json::String(s) => !s.is_empty(),
        Json::Array(a) => !a.is_empty(),
        Json::Object(o) => !o.is_empty(),
    }
}

/// Text of a JSON value as Python's `str()` would show it (strings unquoted).
fn json_text(value: &Json) -> String {
    match value {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Text used for one query-string value (Python `str()`, bools as true/false).
fn param_text(value: &Json) -> String {
    match value {
        Json::Null => "None".to_string(),
        Json::Bool(true) => "true".to_string(),
        Json::Bool(false) => "false".to_string(),
        Json::String(s) => s.clone(),
        Json::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn take_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

// --------------------------------------------------------------------------
// The client
// --------------------------------------------------------------------------

#[derive(Default)]
struct TokenCache {
    token: Option<String>,
    expiry: Option<Instant>,
}

/// HTTP client for one configured API.
pub struct ApiClient {
    name: String,
    allowed_methods: Vec<String>,
    defaults: Defaults,
    /// Auth block with ${VAR} already expanded.
    auth: Mapping,
    /// Configured headers with ${VAR} already expanded.
    headers_cfg: IndexMap<String, String>,
    redactor: StdMutex<Redactor>,
    base_authority: String,
    base_path: String,
    base_query: String,
    /// Lower-cased blocked query-parameter names.
    blocked: Vec<String>,
    min_interval: Duration,
    last_call: Mutex<Option<Instant>>,
    token: Mutex<TokenCache>,
    transport: Transport,
}

impl ApiClient {
    /// Build a client for one spec. Fails when the expanded base URL is unsafe.
    pub fn new(spec: &ApiSpec, env: &EnvView, defaults: &Defaults) -> Result<Self, ApiError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ApiError(format!("cannot create the HTTP client: {e}")))?;
        Self::build(spec, env, defaults, Transport::Http(http))
    }

    /// Test constructor: every request goes through `f` instead of the network.
    #[cfg(test)]
    pub fn with_injected(
        spec: &ApiSpec,
        env: &EnvView,
        defaults: &Defaults,
        f: InjectedFn,
    ) -> Result<Self, ApiError> {
        Self::build(spec, env, defaults, Transport::Injected(f))
    }

    fn build(
        spec: &ApiSpec,
        env: &EnvView,
        defaults: &Defaults,
        transport: Transport,
    ) -> Result<Self, ApiError> {
        let auth = match expand_value(&Value::Mapping(spec.auth.clone()), env, 0) {
            Value::Mapping(m) => m,
            _ => Mapping::new(),
        };
        let headers_cfg: IndexMap<String, String> = spec
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), expand_str(v, env)))
            .collect();
        // base_url may reference ${VARS}; expand, then re-validate the final value.
        let base = expand_str(&spec.base_url, env).trim().to_string();
        let mut problems = Vec::new();
        check_base_url(&base, &mut problems);
        if !problems.is_empty() {
            return Err(ApiError(format!("{}: {}", spec.name, problems.join("; "))));
        }
        let (base_authority, base_path, base_query) = split_base(&base);
        Ok(ApiClient {
            name: spec.name.clone(),
            allowed_methods: spec.allowed_methods.clone(),
            defaults: defaults.clone(),
            auth,
            headers_cfg,
            redactor: StdMutex::new(Redactor::new(secret_values(spec, env))),
            base_authority,
            base_path,
            base_query,
            blocked: defaults
                .blocked_query_params
                .iter()
                .map(|s| s.to_lowercase())
                .collect(),
            min_interval: min_interval_for(&spec.rate_limit),
            last_call: Mutex::new(None),
            token: Mutex::new(TokenCache::default()),
            transport,
        })
    }

    fn redactor(&self) -> MutexGuard<'_, Redactor> {
        match self.redactor.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Register one more secret value (e.g. an OAuth access token) for redaction.
    pub fn add_secret(&self, secret: &str) {
        self.redactor().add(secret);
    }

    /// Replace every known secret inside a string.
    pub fn redact_str(&self, text: &str) -> String {
        self.redactor().redact(text)
    }

    fn redact_value(&self, value: Json) -> Json {
        match value {
            Json::String(s) => Json::String(self.redact_str(&s)),
            Json::Array(items) => Json::Array(items.into_iter().map(|v| self.redact_value(v)).collect()),
            Json::Object(map) => Json::Object(
                map.into_iter()
                    .map(|(k, v)| (self.redact_str(&k), self.redact_value(v)))
                    .collect(),
            ),
            other => other,
        }
    }

    fn auth_str(&self, key: &str) -> String {
        self.auth.get(key).map(py_str).unwrap_or_default()
    }

    fn auth_type(&self) -> String {
        self.auth
            .get("type")
            .map(py_str)
            .unwrap_or_else(|| "none".to_string())
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs_f64(self.defaults.timeout_seconds.clamp(0.1, 3600.0))
    }

    fn reject_blocked(&self, key: &str) -> Result<(), ApiError> {
        if self.blocked.contains(&key.trim().to_lowercase()) {
            return Err(ApiError(format!(
                "query parameter '{key}' is blocked (it can override the HTTP method); \
                 see defaults.blocked_query_params in config.yaml"
            )));
        }
        Ok(())
    }

    fn assemble(&self, full_path: &str, pairs: &[(String, String)]) -> String {
        let path = if full_path.is_empty() { "/" } else { full_path };
        let mut url = format!("https://{}{}", self.base_authority, path);
        let query = encode_form(pairs);
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query);
        }
        url
    }

    /// Returns (real_url, display_url). The display URL has auth params masked.
    fn build_url(
        &self,
        path: &str,
        params: Option<&Map<String, Json>>,
    ) -> Result<(String, String), ApiError> {
        let path = path.trim();
        if path.chars().any(|c| (c as u32) < 32) || path.contains('\\') || path.contains('#') {
            return Err(ApiError(
                "path contains control characters, backslashes or '#'".to_string(),
            ));
        }
        if path.contains("://") || path.starts_with("//") {
            return Err(ApiError(
                "path must be relative to the API's base URL, not a full URL".to_string(),
            ));
        }

        let (rel_path, rel_query) = path.split_once('?').unwrap_or((path, ""));
        for (key, _) in parse_qsl(rel_query) {
            self.reject_blocked(&key)?;
        }
        if unquote(rel_path, false).split('/').any(|seg| seg == "..") {
            return Err(ApiError(
                "path must not contain '..' segments".to_string(),
            ));
        }

        let base_path = self.base_path.trim_end_matches('/');
        let full_path = if rel_path.trim_matches('/').is_empty() {
            base_path.to_string()
        } else {
            format!(
                "{}/{}",
                base_path,
                percent_quote(rel_path.trim_start_matches('/'), PATH_SAFE, false)
            )
        };

        let mut pairs = parse_qsl(rel_query);
        pairs.extend(parse_qsl(&self.base_query));
        if let Some(params) = params {
            for (key, value) in params {
                self.reject_blocked(key)?;
                match value {
                    Json::Null => continue,
                    Json::Array(items) => {
                        for item in items {
                            pairs.push((key.clone(), param_text(item)));
                        }
                    }
                    other => pairs.push((key.clone(), param_text(other))),
                }
            }
        }

        let mut display_pairs = pairs.clone();
        if self.auth_type() == "query_param" {
            let name = self
                .auth
                .get("name")
                .map(py_str)
                .unwrap_or_else(|| "None".to_string());
            let value = self.auth.get("value").map(py_str).unwrap_or_default();
            pairs.retain(|(k, _)| *k != name);
            pairs.push((name.clone(), value));
            display_pairs.retain(|(k, _)| *k != name);
            display_pairs.push((name, "REDACTED".to_string()));
        }

        let url = self.assemble(&full_path, &pairs);
        let display = self.assemble(&full_path, &display_pairs);
        if authority_of(&url) != self.base_authority {
            return Err(ApiError("request would leave the API's host".to_string()));
        }
        Ok((url, display))
    }

    async fn auth_headers(&self) -> Result<Vec<(String, String)>, ApiError> {
        let kind = self.auth_type();
        let scheme = match self.auth.get("scheme") {
            Some(v) if py_truthy(v) => py_str(v),
            _ => "Bearer".to_string(),
        };
        match kind.as_str() {
            "bearer" => {
                let token = self.auth_str("token");
                check_header_value(&token, "token")?;
                Ok(vec![("Authorization".to_string(), format!("{scheme} {token}"))])
            }
            "oauth2_authorization_code" => {
                let token = self.auth_str("access_token");
                check_header_value(&token, "access token")?;
                Ok(vec![("Authorization".to_string(), format!("{scheme} {token}"))])
            }
            "header" => {
                let name = self.auth_str("name");
                check_header_value(&name, "header name")?;
                let value = self.auth_str("value");
                check_header_value(&value, "header value")?;
                let prefix = match self.auth.get("scheme") {
                    Some(v) if py_truthy(v) => format!("{} ", py_str(v)),
                    _ => String::new(),
                };
                Ok(vec![(name, format!("{prefix}{value}"))])
            }
            "oauth2_password" => {
                let token = self.password_token().await?;
                Ok(vec![("Authorization".to_string(), format!("{scheme} {token}"))])
            }
            // "none" and "query_param" add nothing to the headers.
            _ => Ok(Vec::new()),
        }
    }

    /// OAuth2 resource-owner password grant, cached until shortly before expiry.
    async fn password_token(&self) -> Result<String, ApiError> {
        let mut cache = self.token.lock().await;
        if let (Some(token), Some(expiry)) = (&cache.token, cache.expiry) {
            if Instant::now() < expiry {
                return Ok(token.clone());
            }
        }

        let basic = base64::engine::general_purpose::STANDARD.encode(format!(
            "{}:{}",
            self.auth_str("client_id"),
            self.auth_str("client_secret")
        ));
        let form = encode_form(&[
            ("grant_type".to_string(), "password".to_string()),
            ("username".to_string(), self.auth_str("username")),
            ("password".to_string(), self.auth_str("password")),
        ]);
        let headers = vec![
            ("Authorization".to_string(), format!("Basic {basic}")),
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
            ("Accept".to_string(), "application/json".to_string()),
            ("User-Agent".to_string(), self.defaults.user_agent.clone()),
        ];
        let token_url = self.auth_str("token_url");
        let response = self
            .transport
            .send(
                "POST",
                &token_url,
                &headers,
                Some(form.as_bytes()),
                self.timeout(),
            )
            .await
            .map_err(|e| ApiError(format!("token request failed: {}", self.redact_str(&e))))?;

        let data: Json = serde_json::from_str(&String::from_utf8_lossy(&response.body))
            .unwrap_or_else(|_| Json::Object(Map::new()));
        let token = match &data {
            Json::Object(m) => match m.get("access_token") {
                Some(Json::String(s)) if !s.is_empty() => Some(s.clone()),
                Some(Json::Number(n)) => Some(n.to_string()),
                _ => None,
            },
            _ => None,
        };
        let token = match token {
            Some(t) if response.status == 200 => t,
            _ => {
                let detail = match &data {
                    Json::Object(m) => m
                        .get("error")
                        .filter(|v| json_truthy(v))
                        .map(|v| self.redact_str(&json_text(v))),
                    _ => None,
                };
                let suffix = detail
                    .map(|d| format!(", error: {d}"))
                    .unwrap_or_default();
                return Err(ApiError(format!(
                    "token request was rejected (HTTP {}{suffix}); check the credentials",
                    response.status
                )));
            }
        };

        let lifetime = match &data {
            Json::Object(m) => match m.get("expires_in") {
                Some(Json::Number(n)) => n.as_f64().unwrap_or(3600.0),
                Some(Json::String(s)) => s.trim().parse::<f64>().unwrap_or(3600.0),
                _ => 3600.0,
            },
            _ => 3600.0,
        };
        let lifetime = if lifetime.is_finite() { lifetime } else { 3600.0 };
        // Refresh a little early, but never so early that short-lived tokens are useless.
        let margin = 60f64.min(lifetime * 0.1);
        let usable = bounded_secs((lifetime - margin).max(0.0), 1e9);
        cache.token = Some(token.clone());
        cache.expiry = Some(Instant::now() + usable);
        self.add_secret(&token);
        Ok(token)
    }

    async fn throttle(&self) {
        if self.min_interval.is_zero() {
            return;
        }
        let mut last = self.last_call.lock().await;
        if let Some(previous) = *last {
            let next = previous + self.min_interval;
            let now = Instant::now();
            if next > now {
                tokio::time::sleep(next - now).await;
            }
        }
        *last = Some(Instant::now());
    }

    async fn send_with_retries(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
    ) -> Result<RawResponse, ApiError> {
        let timeout = self.timeout();
        let retries = self.defaults.max_retries.max(0);
        let backoff = self.defaults.backoff_seconds;
        let idempotent = method == "GET" || method == "HEAD";
        let mut attempt: i64 = 0;
        loop {
            self.throttle().await;
            match self
                .transport
                .send(method, url, headers, body, timeout)
                .await
            {
                Err(err) => {
                    if idempotent && attempt < retries {
                        let delay = backoff * 2f64.powi(attempt as i32);
                        tokio::time::sleep(bounded_secs(delay, 3600.0)).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(ApiError(format!(
                        "request failed: {}",
                        self.redact_str(&err)
                    )));
                }
                Ok(response) => {
                    let retryable = self
                        .defaults
                        .retry_on_status
                        .contains(&i64::from(response.status))
                        && (idempotent || response.status == 429);
                    if retryable && attempt < retries {
                        let mut delay = backoff * 2f64.powi(attempt as i32);
                        if let Some(retry_after) = header_value(&response.headers, "retry-after") {
                            let trimmed = retry_after.trim();
                            if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
                                if let Ok(seconds) = trimmed.parse::<f64>() {
                                    delay = delay.max(seconds);
                                }
                            }
                        }
                        tokio::time::sleep(bounded_secs(delay.min(30.0), 3600.0)).await;
                        attempt += 1;
                        continue;
                    }
                    return Ok(response);
                }
            }
        }
    }

    fn shape_response(&self, response: RawResponse, method: &str) -> Map<String, Json> {
        let limit = self.defaults.max_response_chars.max(1) as usize;

        let mut kept = Map::new();
        for (name, value) in &response.headers {
            let lower = name.to_lowercase();
            if KEPT_HEADERS.contains(&lower.as_str())
                || KEPT_HEADER_PREFIXES.iter().any(|p| lower.starts_with(p))
            {
                kept.insert(lower, Json::String(self.redact_str(value)));
            }
        }

        let mut raw = response.body;
        let mut truncated = raw.len() > MAX_BODY_BYTES;
        raw.truncate(MAX_BODY_BYTES);
        let body_bytes = raw.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&raw[..]);
        let text = String::from_utf8_lossy(body_bytes).into_owned();
        let ctype = header_value(&response.headers, "content-type")
            .unwrap_or_default()
            .to_lowercase();

        let mut data = Json::Null;
        let mut data_format = "empty";
        if method != "HEAD" && !text.is_empty() {
            let looks_json = ctype.contains("json")
                || matches!(text.trim_start().chars().next(), Some('{') | Some('['));
            let parsed: Option<Json> = if looks_json {
                serde_json::from_str::<Json>(&text).ok()
            } else {
                None
            };
            match parsed {
                Some(parsed) => {
                    let parsed = self.redact_value(parsed);
                    let serialized = serde_json::to_string(&parsed).unwrap_or_default();
                    if serialized.chars().count() > limit {
                        data = Json::String(take_chars(&serialized, limit));
                        data_format = "json-truncated-text";
                        truncated = true;
                    } else {
                        data = parsed;
                        data_format = "json";
                    }
                }
                None => {
                    let redacted = self.redact_str(&text);
                    let text_out = if redacted.chars().count() > limit {
                        truncated = true;
                        take_chars(&redacted, limit)
                    } else {
                        redacted
                    };
                    data = Json::String(text_out);
                    data_format = "text";
                }
            }
        }

        let mut out = Map::new();
        out.insert(
            "ok".to_string(),
            Json::Bool((200..300).contains(&response.status)),
        );
        out.insert("status".to_string(), Json::from(response.status));
        out.insert("headers".to_string(), Json::Object(kept));
        out.insert("data_format".to_string(), Json::String(data_format.to_string()));
        out.insert("data".to_string(), data);
        out.insert("truncated".to_string(), Json::Bool(truncated));
        out
    }

    async fn request_inner(
        &self,
        out: &mut Map<String, Json>,
        method: &str,
        path: &str,
        params: Option<Map<String, Json>>,
        body: Option<Map<String, Json>>,
    ) -> Result<(), ApiError> {
        if !self.allowed_methods.iter().any(|m| m == method) {
            return Err(ApiError(format!(
                "method {method} is not allowed for {}; allowed: {}",
                self.name,
                self.allowed_methods.join(", ")
            )));
        }
        if body.is_some() && (method == "GET" || method == "HEAD") {
            return Err(ApiError(format!("{method} requests cannot have a body")));
        }
        let (url, display_url) = self.build_url(path, params.as_ref())?;
        out.insert("url".to_string(), Json::String(self.redact_str(&display_url)));

        let mut headers: IndexMap<String, String> = IndexMap::new();
        headers.insert("User-Agent".to_string(), self.defaults.user_agent.clone());
        headers.insert("Accept".to_string(), "application/json".to_string());
        for (key, value) in &self.headers_cfg {
            check_header_value(value, &format!("header {key}"))?;
            headers.insert(key.clone(), value.clone());
        }
        for (key, value) in self.auth_headers().await? {
            headers.insert(key, value);
        }

        let payload: Option<Vec<u8>> = match body {
            None => None,
            Some(map) => {
                headers.insert("Content-Type".to_string(), "application/json".to_string());
                Some(serde_json::to_vec(&Json::Object(map)).unwrap_or_default())
            }
        };

        let mut header_list: Vec<(String, String)> =
            headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let mut response = self
            .send_with_retries(method, &url, &header_list, payload.as_deref())
            .await?;
        if response.status == 401 && self.auth_type() == "oauth2_password" {
            // The cached token may have been revoked or expired early: fetch a new one once.
            self.token.lock().await.token = None;
            for (key, value) in self.auth_headers().await? {
                headers.insert(key, value);
            }
            header_list = headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            response = self
                .send_with_retries(method, &url, &header_list, payload.as_deref())
                .await?;
        }

        out.extend(self.shape_response(response, method));
        Ok(())
    }

    /// Perform one API call. Returns the response dict:
    /// {api, method, url, ok, status, headers, data_format, data, truncated}
    /// or {api, method, ok: false, error}. Never returns or logs a secret value.
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        params: Option<Map<String, Json>>,
        body: Option<Map<String, Json>>,
    ) -> Json {
        let method = if method.is_empty() {
            "GET".to_string()
        } else {
            method.to_uppercase()
        };
        let mut result = Map::new();
        result.insert("api".to_string(), Json::String(self.name.clone()));
        result.insert("method".to_string(), Json::String(method.clone()));
        if let Err(err) = self
            .request_inner(&mut result, &method, path, params, body)
            .await
        {
            result.insert("ok".to_string(), Json::Bool(false));
            result.insert("error".to_string(), Json::String(self.redact_str(&err.0)));
        }
        Json::Object(result)
    }
}

impl fmt::Debug for ApiClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print auth or header values: only the API name.
        f.debug_struct("ApiClient").field("name", &self.name).finish_non_exhaustive()
    }
}
