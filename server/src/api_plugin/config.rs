//! Load config.yaml and work out which APIs are usable.
//!
//! Port of server/api_plugin/config.py. An API is *available* when it is
//! enabled, its config is valid, and every `${ENV_VAR}` it references is set to
//! a non-empty value (variables named in `optional_env` are exempt). Values come
//! from the process environment first and then from the git-ignored
//! `server/.env` file.
//!
//! Nothing in this module prints or returns credential *values*, only names.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use indexmap::IndexMap;
use regex::{Captures, Regex};
use serde_json::{json, Value as Json};
use serde_yaml::{Mapping, Value};

pub const STATUS_AVAILABLE: &str = "available";
pub const STATUS_MISSING_ENV: &str = "missing_env";
pub const STATUS_DISABLED: &str = "disabled";
pub const STATUS_INVALID: &str = "invalid";

pub const HTTP_METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];

/// Names that would collide with tools this plugin registers itself.
pub const RESERVED_API_NAMES: [&str; 1] = ["plugin_status"];

/// auth type -> keys that must be present in the `auth` block.
const AUTH_REQUIRED_KEYS: [(&str, &[&str]); 6] = [
    ("none", &[]),
    ("bearer", &["token"]),
    ("header", &["name", "value"]),
    ("query_param", &["name", "value"]),
    (
        "oauth2_password",
        &["token_url", "client_id", "client_secret", "username", "password"],
    ),
    ("oauth2_authorization_code", &["access_token"]),
];

/// Env var that names the directory holding config.yaml and .env.
pub const SERVER_DIR_ENV: &str = "MCP_SEARCH_SERVER_DIR";

/// Nearest directory at or above `start` that contains config.yaml.
fn find_config_dir(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join("config.yaml").is_file())
        .map(Path::to_path_buf)
}

/// Directory holding config.yaml and the git-ignored .env. Resolution order:
/// 1. `MCP_SEARCH_SERVER_DIR` when set,
/// 2. the nearest directory above the executable that contains config.yaml,
/// 3. the nearest directory above the current working directory with config.yaml,
/// 4. the compile-time crate directory (last resort).
pub fn server_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(SERVER_DIR_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .and_then(|exe_dir| find_config_dir(&exe_dir))
    {
        return dir;
    }
    if let Some(dir) = std::env::current_dir().ok().and_then(|cwd| find_config_dir(&cwd)) {
        return dir;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn default_config_path() -> PathBuf {
    server_dir().join("config.yaml")
}

pub fn default_env_file() -> PathBuf {
    server_dir().join(".env")
}

/// Error for config.yaml that is missing, unreadable, or structurally invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

fn env_ref_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}").expect("static regex"))
}

/// True for `[A-Za-z_][A-Za-z0-9_]*`.
pub fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

// --------------------------------------------------------------------------
// Python-compatible helpers over serde_yaml values
// --------------------------------------------------------------------------

/// Python `str(value)` for the YAML scalar/containers we can meet in config.yaml.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Tagged(t) => py_str(&t.value),
        other => serde_json::to_string(&yaml_to_json(other)).unwrap_or_default(),
    }
}

/// Python truthiness of a YAML value.
pub fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Sequence(s) => !s.is_empty(),
        Value::Mapping(m) => !m.is_empty(),
        Value::Tagged(t) => py_truthy(&t.value),
    }
}

/// Convert a YAML value to JSON (non-string mapping keys are stringified).
pub fn yaml_to_json(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                json!(i)
            } else if let Some(u) = n.as_u64() {
                json!(u)
            } else {
                n.as_f64()
                    .and_then(|f| serde_json::Number::from_f64(f))
                    .map(Json::Number)
                    .unwrap_or(Json::Null)
            }
        }
        Value::String(s) => Json::String(s.clone()),
        Value::Sequence(seq) => Json::Array(seq.iter().map(yaml_to_json).collect()),
        Value::Mapping(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map.iter() {
                out.insert(py_str(k), yaml_to_json(v));
            }
            Json::Object(out)
        }
        Value::Tagged(t) => yaml_to_json(&t.value),
    }
}

/// Python `section = data.get(key) or {}` that must then be a mapping.
/// Returns None when the value is present, truthy and not a mapping.
fn section_mapping(value: Option<&Value>) -> Option<Mapping> {
    match value {
        None => Some(Mapping::new()),
        Some(v) if !py_truthy(v) => Some(Mapping::new()),
        Some(Value::Mapping(m)) => Some(m.clone()),
        Some(_) => None,
    }
}

/// Python `_as_str_list`: None -> [], str -> [str], list of str -> list, else error.
fn as_str_list(value: Option<&Value>, what: &str, errors: &mut Vec<String>) -> Vec<String> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Sequence(seq)) => {
            let items: Option<Vec<String>> = seq
                .iter()
                .map(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect();
            match items {
                Some(items) => items,
                None => {
                    errors.push(format!("{what} must be a list of strings"));
                    Vec::new()
                }
            }
        }
        Some(_) => {
            errors.push(format!("{what} must be a list of strings"));
            Vec::new()
        }
    }
}

/// Every `${VAR}` name referenced inside a string, first-seen order.
fn refs_in_str(s: &str, found: &mut Vec<String>) {
    for caps in env_ref_re().captures_iter(s) {
        let name = caps[1].to_string();
        if !found.contains(&name) {
            found.push(name);
        }
    }
}

fn refs_in_value(value: &Value, depth: usize, found: &mut Vec<String>) {
    if depth > 12 {
        return; // self-referencing YAML anchors must not recurse forever
    }
    match value {
        Value::String(s) => refs_in_str(s, found),
        Value::Mapping(m) => {
            for v in m.values() {
                refs_in_value(v, depth + 1, found);
            }
        }
        Value::Sequence(seq) => {
            for v in seq {
                refs_in_value(v, depth + 1, found);
            }
        }
        _ => {}
    }
}

/// Replace every `${VAR}` in a string with its value ('' when unset).
pub fn expand_str(text: &str, env: &EnvView) -> String {
    env_ref_re()
        .replace_all(text, |caps: &Captures| env.get(&caps[1]))
        .into_owned()
}

/// Expand `${VAR}` placeholders in every string of a YAML value.
pub fn expand_value(value: &Value, env: &EnvView, depth: usize) -> Value {
    if depth > 12 {
        return value.clone();
    }
    match value {
        Value::String(s) => Value::String(expand_str(s, env)),
        Value::Mapping(m) => {
            let mut out = Mapping::new();
            for (k, v) in m.iter() {
                out.insert(k.clone(), expand_value(v, env, depth + 1));
            }
            Value::Mapping(out)
        }
        Value::Sequence(seq) => Value::Sequence(
            seq.iter().map(|v| expand_value(v, env, depth + 1)).collect(),
        ),
        other => other.clone(),
    }
}

// --------------------------------------------------------------------------
// Environment handling
// --------------------------------------------------------------------------

/// Read a .env file tolerantly (UTF-8/UTF-16 BOMs, bad bytes -> U+FFFD). Missing -> "".
pub fn read_env_text(path: &Path) -> String {
    let raw = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return String::new(),
    };
    if raw.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&raw[2..], false);
    }
    if raw.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&raw[2..], true);
    }
    let body = raw.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&raw[..]);
    String::from_utf8_lossy(body).into_owned()
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks(2)
        .map(|c| {
            if c.len() == 2 {
                if big_endian {
                    u16::from_be_bytes([c[0], c[1]])
                } else {
                    u16::from_le_bytes([c[0], c[1]])
                }
            } else {
                0xFFFD
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

/// Parse a simple KEY=VALUE .env text. Later duplicates win.
pub fn parse_env_text(text: &str) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for raw in text.split(|c| c == '\n' || c == '\r') {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = match line.strip_prefix("export ") {
            Some(rest) => rest.trim_start(),
            None => line,
        };
        let Some((key, rest)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if !is_env_name(key) {
            continue;
        }
        values.insert(key.to_string(), parse_env_value(rest.trim()));
    }
    values
}

fn parse_env_value(rest: &str) -> String {
    let chars: Vec<char> = rest.chars().collect();
    if chars.len() >= 2 && chars[0] == '"' {
        // Double-quoted: find the closing quote, honouring \" and \\ escapes.
        let mut out = String::new();
        let mut i = 1;
        let mut closed = false;
        while i < chars.len() {
            let ch = chars[i];
            if ch == '\\' && i + 1 < chars.len() && (chars[i + 1] == '"' || chars[i + 1] == '\\') {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if ch == '"' {
                closed = true;
                break;
            }
            out.push(ch);
            i += 1;
        }
        return if closed { out } else { rest.to_string() };
    }
    if chars.len() >= 2 && chars[0] == '\'' {
        if let Some(pos) = chars[1..].iter().position(|&c| c == '\'') {
            return chars[1..pos + 1].iter().collect();
        }
    }
    // Unquoted: a '#' at the start, or after whitespace, begins a comment.
    let mut cut = chars.len();
    for (idx, &c) in chars.iter().enumerate() {
        if c == '#' && (idx == 0 || chars[idx - 1].is_whitespace()) {
            cut = idx;
            break;
        }
    }
    chars[..cut].iter().collect::<String>().trim().to_string()
}

/// Parse a .env file from disk. Missing or unreadable file -> empty map.
pub fn parse_env_file(path: &Path) -> HashMap<String, String> {
    parse_env_text(&read_env_text(path))
}

/// Resolved environment: values plus where each one came from.
#[derive(Debug, Clone, Default)]
pub struct EnvView {
    values: HashMap<String, String>,
    sources: HashMap<String, String>,
}

impl EnvView {
    /// Build from (name, value) pairs; every value is reported as "environment".
    #[cfg(test)]
    pub fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        let mut view = EnvView::default();
        for (k, v) in pairs {
            view.values.insert((*k).to_string(), v.trim().to_string());
            view.sources.insert((*k).to_string(), "environment".to_string());
        }
        view
    }

    /// Actual key for `name`; Windows variable names are case-insensitive.
    fn key_for(&self, name: &str) -> String {
        if self.values.contains_key(name) || !cfg!(windows) {
            return name.to_string();
        }
        let lowered = name.to_lowercase();
        self.values
            .keys()
            .find(|k| k.to_lowercase() == lowered)
            .cloned()
            .unwrap_or_else(|| name.to_string())
    }

    /// Stripped value ('' when unset). The checked value is exactly the sent value.
    pub fn get(&self, name: &str) -> String {
        self.values
            .get(&self.key_for(name))
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    }

    pub fn is_set(&self, name: &str) -> bool {
        !self.get(name).is_empty()
    }

    /// Where a set variable came from (".env file" or "environment").
    pub fn source(&self, name: &str) -> Option<String> {
        if !self.is_set(name) {
            return None;
        }
        self.sources.get(&self.key_for(name)).cloned()
    }
}

/// Merge the .env file (lowest priority) with the given process environment.
pub fn build_environment(
    env_file: &Path,
    environ: impl IntoIterator<Item = (String, String)>,
) -> EnvView {
    let mut view = EnvView::default();
    let file_label = format!(
        "{} file",
        env_file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".env".to_string())
    );
    for (key, value) in parse_env_file(env_file) {
        view.values.insert(key.clone(), value.trim().to_string());
        view.sources.insert(key, file_label.clone());
    }
    for (key, value) in environ {
        let value = value.trim().to_string();
        // An empty process variable must not mask a real value in the .env file.
        if !value.is_empty() || !view.values.contains_key(&key) {
            view.values.insert(key.clone(), value);
            view.sources.insert(key, "environment".to_string());
        }
    }
    view
}

/// The current process environment as (name, value) pairs (lossy, no `=C:` entries).
pub fn process_environment() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| {
            let k = k.to_string_lossy().into_owned();
            if k.starts_with('=') {
                None
            } else {
                Some((k, v.to_string_lossy().into_owned()))
            }
        })
        .collect()
}

/// Environment for a default run: MCP_API_ENV_FILE or server/.env, plus the process env.
pub fn default_environment() -> EnvView {
    let env_file = std::env::var_os("MCP_API_ENV_FILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_env_file);
    build_environment(&env_file, process_environment())
}

// --------------------------------------------------------------------------
// Defaults
// --------------------------------------------------------------------------

/// Validated global `defaults` section (merged over the built-in defaults).
#[derive(Debug, Clone, PartialEq)]
pub struct Defaults {
    pub timeout_seconds: f64,
    pub max_retries: i64,
    pub retry_on_status: Vec<i64>,
    pub backoff_seconds: f64,
    pub user_agent: String,
    pub allowed_methods: Vec<String>,
    pub max_response_chars: i64,
    /// Query keys many APIs treat as an HTTP-verb override (e.g. Graph `?method=delete`).
    pub blocked_query_params: Vec<String>,
}

impl Default for Defaults {
    fn default() -> Self {
        Defaults {
            timeout_seconds: 30.0,
            max_retries: 3,
            retry_on_status: vec![429, 500, 502, 503, 504],
            backoff_seconds: 2.0,
            user_agent: "mcp-api-client/1.0".to_string(),
            allowed_methods: vec!["GET".to_string(), "HEAD".to_string()],
            max_response_chars: 60000,
            blocked_query_params: [
                "method",
                "_method",
                "http_method",
                "httpmethod",
                "x-http-method",
                "x-http-method-override",
                "x-method-override",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        }
    }
}

fn as_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) if n.is_i64() => n.as_i64(),
        Value::Number(n) if n.is_u64() => n.as_u64().and_then(|u| i64::try_from(u).ok()),
        _ => None,
    }
}

fn as_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

fn number_default(key: &str, value: &Value, minimum: f64) -> Result<f64, ConfigError> {
    match as_float(value) {
        Some(f) if f >= minimum => Ok(f),
        _ => Err(ConfigError(format!(
            "defaults.{key} must be a number >= {minimum} (got {})",
            py_str(value)
        ))),
    }
}

fn integer_default(key: &str, value: &Value, minimum: i64) -> Result<i64, ConfigError> {
    match as_int(value) {
        Some(i) if i >= minimum => Ok(i),
        _ => Err(ConfigError(format!(
            "defaults.{key} must be an integer >= {minimum} (got {})",
            py_str(value)
        ))),
    }
}

fn string_list_default(key: &str, value: &Value) -> Result<Vec<String>, ConfigError> {
    let items = match value {
        Value::Sequence(seq) => seq,
        _ => return Err(ConfigError(format!("defaults.{key} must be a list of strings"))),
    };
    items
        .iter()
        .map(|v| match v {
            Value::String(s) => Ok(s.clone()),
            _ => Err(ConfigError(format!("defaults.{key} must be a list of strings"))),
        })
        .collect()
}

fn parse_defaults(user: &Mapping) -> Result<Defaults, ConfigError> {
    let mut d = Defaults::default();
    let get = |key: &str| user.get(key);
    if let Some(v) = get("timeout_seconds") {
        d.timeout_seconds = number_default("timeout_seconds", v, 0.1)?;
    }
    if let Some(v) = get("max_retries") {
        d.max_retries = integer_default("max_retries", v, 0)?;
    }
    if let Some(v) = get("backoff_seconds") {
        d.backoff_seconds = number_default("backoff_seconds", v, 0.0)?;
    }
    if let Some(v) = get("max_response_chars") {
        d.max_response_chars = integer_default("max_response_chars", v, 1)?;
    }
    if let Some(v) = get("retry_on_status") {
        let statuses = match v {
            Value::Sequence(seq) => seq
                .iter()
                .map(as_int)
                .collect::<Option<Vec<i64>>>(),
            _ => None,
        };
        d.retry_on_status = statuses.ok_or_else(|| {
            ConfigError("defaults.retry_on_status must be a list of integers".to_string())
        })?;
    }
    if let Some(v) = get("user_agent") {
        match v {
            Value::String(s) if !s.trim().is_empty() && !s.contains('\r') && !s.contains('\n') => {
                d.user_agent = s.clone();
            }
            _ => {
                return Err(ConfigError(
                    "defaults.user_agent must be a single-line, non-empty string".to_string(),
                ))
            }
        }
    }
    if let Some(v) = get("blocked_query_params") {
        d.blocked_query_params = string_list_default("blocked_query_params", v).map_err(|_| {
            ConfigError("defaults.blocked_query_params must be a list of strings".to_string())
        })?;
    }
    if let Some(v) = get("allowed_methods") {
        d.allowed_methods = string_list_default("allowed_methods", v).map_err(|_| {
            ConfigError("defaults.allowed_methods must be a list of strings".to_string())
        })?;
    }
    Ok(d)
}

// --------------------------------------------------------------------------
// Specs
// --------------------------------------------------------------------------

/// One API entry from config.yaml, evaluated against the environment.
#[derive(Debug, Clone)]
pub struct ApiSpec {
    pub name: String,
    pub enabled: bool,
    pub description: String,
    pub base_url: String,
    /// Raw (unexpanded) auth mapping; the client expands `${VAR}` at build time.
    pub auth: Mapping,
    pub headers: IndexMap<String, String>,
    pub allowed_methods: Vec<String>,
    pub rate_limit: Mapping,
    pub setup: Mapping,
    pub notes: String,
    pub verify: bool,
    /// Every `${VAR}` referenced, minus optional_env.
    pub required_env: Vec<String>,
    /// Referenced variables that are listed in optional_env.
    pub optional_env_refs: Vec<String>,
    /// Required variables that are not set.
    pub missing_env: Vec<String>,
    /// Optional variables that are not set.
    pub optional_missing: Vec<String>,
    pub errors: Vec<String>,
    pub aliases: Vec<String>,
}

impl ApiSpec {
    pub fn tool_name(&self) -> String {
        format!("api_{}", self.name)
    }

    pub fn status(&self) -> &'static str {
        if !self.enabled {
            STATUS_DISABLED
        } else if !self.errors.is_empty() {
            STATUS_INVALID
        } else if !self.missing_env.is_empty() {
            STATUS_MISSING_ENV
        } else {
            STATUS_AVAILABLE
        }
    }

    pub fn available(&self) -> bool {
        self.status() == STATUS_AVAILABLE
    }

    /// Credential-free summary (variable NAMES only, never values).
    pub fn to_json(&self) -> Json {
        json!({
            "api": self.name,
            "tool": self.tool_name(),
            "status": self.status(),
            "available": self.available(),
            "enabled": self.enabled,
            "description": self.description,
            "required_env": self.required_env,
            "missing_env": self.missing_env,
            "optional_env": self.optional_env_refs,
            "optional_missing": self.optional_missing,
            "errors": self.errors,
            "aliases": self.aliases,
        })
    }

    /// Setup-guide `setup.urls` entries as (label, url) pairs.
    pub fn setup_urls(&self) -> Vec<(String, String)> {
        match self.setup.get("urls") {
            Some(Value::Sequence(seq)) => seq
                .iter()
                .map(|entry| match entry {
                    Value::Mapping(m) => (
                        m.get("label").map(py_str).unwrap_or_else(|| "Link".to_string()),
                        m.get("url").map(py_str).unwrap_or_default(),
                    ),
                    _ => ("Link".to_string(), String::new()),
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

fn invalid_spec(name: &str, aliases: Vec<String>, error: &str) -> ApiSpec {
    ApiSpec {
        name: name.to_string(),
        enabled: true,
        description: String::new(),
        base_url: String::new(),
        auth: Mapping::new(),
        headers: IndexMap::new(),
        allowed_methods: Vec::new(),
        rate_limit: Mapping::new(),
        setup: Mapping::new(),
        notes: String::new(),
        verify: false,
        required_env: Vec::new(),
        optional_env_refs: Vec::new(),
        missing_env: Vec::new(),
        optional_missing: Vec::new(),
        errors: vec![error.to_string()],
        aliases,
    }
}

/// Check a base URL (already expanded and stripped). Pushes problems into `errors`.
pub fn check_base_url(base: &str, errors: &mut Vec<String>) {
    if !base.to_lowercase().starts_with("https://") {
        errors.push("base_url must start with https://".to_string());
        return;
    }
    if base.chars().any(char::is_whitespace) {
        errors.push("base_url must not contain whitespace".to_string());
        return;
    }
    let rest = base.get(8..).unwrap_or("");
    let authority_end = rest
        .find(|c| c == '/' || c == '?' || c == '#')
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let hostport = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    let (host, port) = split_host_port(hostport);
    if let Some(port) = port {
        let valid = !port.is_empty()
            && port.chars().all(|c| c.is_ascii_digit())
            && port.parse::<u32>().map(|p| p <= 65535).unwrap_or(false);
        if !valid {
            errors.push("base_url is not a valid URL".to_string());
            return;
        }
    }
    if host.is_empty() {
        errors.push("base_url has no host name".to_string());
    }
    if authority.contains('@') {
        errors.push("base_url must not contain credentials (user:password@)".to_string());
    }
}

/// Python urllib-style split of `host[:port]`, IPv6 bracket aware.
fn split_host_port(hostport: &str) -> (&str, Option<&str>) {
    if hostport.starts_with('[') {
        return match hostport.find(']') {
            Some(end) => {
                let host = &hostport[..=end];
                let after = &hostport[end + 1..];
                (host, after.strip_prefix(':'))
            }
            None => (hostport, Some("invalid")),
        };
    }
    match hostport.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (hostport, None),
    }
}

fn build_spec(
    name: &str,
    raw: &Value,
    defaults: &Defaults,
    env: &EnvView,
    aliases: Vec<String>,
) -> ApiSpec {
    let raw = match raw {
        Value::Mapping(m) => m,
        _ => return invalid_spec(name, aliases, "API entry must be a mapping"),
    };
    let mut errors: Vec<String> = Vec::new();

    let enabled = match raw.get("enabled") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            errors.push("enabled must be true or false".to_string());
            true
        }
    };

    let base_url = match raw.get("base_url") {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            let base = s.trim().to_string();
            check_base_url(&base, &mut errors);
            base
        }
        _ => {
            errors.push("base_url is required".to_string());
            String::new()
        }
    };

    let auth: Mapping = match raw.get("auth") {
        None => {
            let mut m = Mapping::new();
            m.insert(Value::String("type".into()), Value::String("none".into()));
            m
        }
        Some(Value::Mapping(m)) => m.clone(),
        Some(_) => {
            errors.push("auth must be a mapping".to_string());
            Mapping::new()
        }
    };
    let auth_type = match auth.get("type") {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    };
    match auth_type
        .as_deref()
        .and_then(|t| AUTH_REQUIRED_KEYS.iter().find(|(k, _)| *k == t))
    {
        Some((kind, required)) => {
            for key in required.iter() {
                match auth.get(*key) {
                    Some(Value::String(v)) if !v.trim().is_empty() => {}
                    _ => errors.push(format!(
                        "auth.{key} is required (as text) for auth type '{kind}'"
                    )),
                }
            }
            if auth.contains_key("scheme") && !matches!(auth.get("scheme"), Some(Value::String(_))) {
                errors.push("auth.scheme must be text".to_string());
            }
            if *kind == "oauth2_password" {
                if let Some(Value::String(token_url)) = auth.get("token_url") {
                    if !token_url.is_empty() && !token_url.to_lowercase().starts_with("https://") {
                        errors.push("auth.token_url must start with https://".to_string());
                    }
                }
            }
        }
        None => {
            let mut sorted: Vec<&str> = AUTH_REQUIRED_KEYS.iter().map(|(k, _)| *k).collect();
            sorted.sort_unstable();
            let got = match auth.get("type") {
                Some(Value::String(s)) => format!("'{s}'"),
                Some(other) => py_str(other),
                None => "None".to_string(),
            };
            errors.push(format!(
                "auth.type must be one of: {} (got {got})",
                sorted.join(", ")
            ));
        }
    }

    // headers: `raw.get("headers", {}) or {}` must be a mapping of strings.
    let mut headers: IndexMap<String, String> = IndexMap::new();
    match section_mapping(raw.get("headers")) {
        Some(map) => {
            let all_strings = map.values().all(|v| matches!(v, Value::String(_)));
            if all_strings {
                for (k, v) in map.iter() {
                    if let Value::String(s) = v {
                        headers.insert(py_str(k), s.clone());
                    }
                }
            } else {
                errors.push("headers must be a mapping of strings".to_string());
            }
        }
        None => errors.push("headers must be a mapping of strings".to_string()),
    }

    // Python: raw.get("allowed_methods", defaults["allowed_methods"]) (no `or`).
    let default_methods: Value = Value::Sequence(
        defaults
            .allowed_methods
            .iter()
            .map(|m| Value::String(m.clone()))
            .collect(),
    );
    let methods_value = raw.get("allowed_methods").unwrap_or(&default_methods);
    let methods: Vec<String> = as_str_list(Some(methods_value), "allowed_methods", &mut errors)
        .into_iter()
        .map(|m| m.to_uppercase())
        .collect();
    let bad: Vec<&str> = methods
        .iter()
        .filter(|m| !HTTP_METHODS.contains(&m.as_str()))
        .map(|m| m.as_str())
        .collect();
    if !bad.is_empty() {
        errors.push(format!(
            "allowed_methods has unsupported values: {}",
            bad.join(", ")
        ));
    }
    if methods.is_empty() {
        errors.push("allowed_methods must not be empty".to_string());
    }

    let rate_limit = match section_mapping(raw.get("rate_limit")) {
        Some(m) => m,
        None => {
            errors.push("rate_limit must be a mapping".to_string());
            Mapping::new()
        }
    };

    let optional_env = as_str_list(raw.get("optional_env"), "optional_env", &mut errors);
    for var in &optional_env {
        if !is_env_name(var) {
            errors.push(format!("optional_env entry '{var}' is not a valid variable name"));
        }
    }

    let setup = match section_mapping(raw.get("setup")) {
        Some(m) => m,
        None => {
            errors.push("setup must be a mapping".to_string());
            Mapping::new()
        }
    };

    let text_field = |key: &str| -> String {
        match raw.get(key) {
            None => String::new(),
            Some(v) if !py_truthy(v) => String::new(),
            Some(v) => py_str(v),
        }
    };

    // Only the parts that are actually sent over the wire can require variables.
    let mut refs: Vec<String> = Vec::new();
    refs_in_str(&base_url, &mut refs);
    for v in auth.values() {
        refs_in_value(v, 0, &mut refs);
    }
    for v in headers.values() {
        refs_in_str(v, &mut refs);
    }
    let required: Vec<String> = refs
        .iter()
        .filter(|v| !optional_env.contains(v))
        .cloned()
        .collect();
    let optional_refs: Vec<String> = refs
        .iter()
        .filter(|v| optional_env.contains(v))
        .cloned()
        .collect();
    let missing: Vec<String> = required.iter().filter(|v| !env.is_set(v)).cloned().collect();
    let optional_missing: Vec<String> = optional_refs
        .iter()
        .filter(|v| !env.is_set(v))
        .cloned()
        .collect();

    ApiSpec {
        name: name.to_string(),
        enabled,
        description: text_field("description"),
        base_url,
        auth,
        headers,
        allowed_methods: methods,
        rate_limit,
        setup,
        notes: text_field("notes"),
        verify: raw.get("verify").map(py_truthy).unwrap_or(false),
        required_env: required,
        optional_env_refs: optional_refs,
        missing_env: missing,
        optional_missing,
        errors,
        aliases,
    }
}

/// Parsed and evaluated config.yaml.
#[derive(Debug, Clone)]
pub struct ApiConfig {
    pub path: PathBuf,
    pub defaults: Defaults,
    pub apis: IndexMap<String, ApiSpec>,
    pub bindings: IndexMap<String, Vec<String>>,
    pub env: EnvView,
}

impl ApiConfig {
    pub fn available(&self) -> Vec<&ApiSpec> {
        self.apis.values().filter(|s| s.available()).collect()
    }

    pub fn unavailable(&self) -> Vec<&ApiSpec> {
        self.apis.values().filter(|s| !s.available()).collect()
    }

    /// Find an API by its name, a plugin alias (e.g. 'bestbuy'), or tool name.
    pub fn resolve(&self, name: &str) -> Option<&ApiSpec> {
        let mut key = name.trim().to_lowercase();
        if let Some(rest) = key.strip_prefix("api_") {
            key = rest.to_string();
        }
        if let Some(spec) = self.apis.values().find(|s| s.name.to_lowercase() == key) {
            return Some(spec);
        }
        for (alias, targets) in &self.bindings {
            if alias.to_lowercase() == key {
                for target in targets {
                    if let Some(spec) = self.apis.get(target) {
                        return Some(spec);
                    }
                }
            }
        }
        None
    }

    /// Close matches for a mistyped name (difflib-style, cutoff 0.5).
    pub fn suggestions(&self, name: &str, limit: usize) -> Vec<String> {
        let word = name.to_lowercase();
        let mut names: Vec<String> = self.apis.keys().cloned().collect();
        for alias in self.bindings.keys() {
            if !self.apis.contains_key(alias) {
                names.push(alias.clone());
            }
        }
        let mut scored: Vec<(f64, String)> = names
            .into_iter()
            .map(|n| (sequence_ratio(&n, &word), n))
            .filter(|(score, _)| *score >= 0.5)
            .collect();
        // Same order as heapq.nlargest over (score, name) tuples.
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.cmp(&a.1))
        });
        scored.into_iter().take(limit).map(|(_, n)| n).collect()
    }
}

/// difflib.SequenceMatcher(None, a, b).ratio() without junk heuristics.
fn sequence_ratio(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let total = a.len() + b.len();
    if total == 0 {
        return 1.0;
    }
    2.0 * matching_chars(&a, &b) as f64 / total as f64
}

fn matching_chars(a: &[char], b: &[char]) -> usize {
    let (ai, bj, k) = longest_match(a, b);
    if k == 0 {
        return 0;
    }
    k + matching_chars(&a[..ai], &b[..bj]) + matching_chars(&a[ai + k..], &b[bj + k..])
}

fn longest_match(a: &[char], b: &[char]) -> (usize, usize, usize) {
    let (mut best, mut best_i, mut best_j) = (0usize, 0usize, 0usize);
    let mut prev = vec![0usize; b.len() + 1];
    for i in 0..a.len() {
        let mut cur = vec![0usize; b.len() + 1];
        for j in 0..b.len() {
            if a[i] == b[j] {
                let k = prev[j] + 1;
                cur[j + 1] = k;
                if k > best {
                    best = k;
                    best_i = i + 1 - k;
                    best_j = j + 1 - k;
                }
            }
        }
        prev = cur;
    }
    (best_i, best_j, best)
}

/// Parse config.yaml text and evaluate every API against `env`.
pub fn load_config_text(text: &str, path: &Path, env: EnvView) -> Result<ApiConfig, ConfigError> {
    let doc: Value = serde_yaml::from_str(text)
        .map_err(|e| ConfigError(format!("invalid YAML in {}: {e}", path.display())))?;
    let top = match doc {
        Value::Mapping(m) => m,
        _ => {
            return Err(ConfigError(format!(
                "{} must contain a mapping at the top level",
                path.display()
            )))
        }
    };

    let user_defaults = section_mapping(top.get("defaults"))
        .ok_or_else(|| ConfigError("'defaults' must be a mapping".to_string()))?;
    let defaults = parse_defaults(&user_defaults)?;

    let apis_raw = match top.get("apis") {
        Some(Value::Mapping(m)) if !m.is_empty() => m.clone(),
        _ => {
            return Err(ConfigError(
                "'apis' must be a non-empty mapping".to_string(),
            ))
        }
    };

    let bindings_raw = section_mapping(top.get("plugin_bindings"))
        .ok_or_else(|| ConfigError("'plugin_bindings' must be a mapping".to_string()))?;
    let mut bindings: IndexMap<String, Vec<String>> = IndexMap::new();
    for (alias, targets) in bindings_raw.iter() {
        let list = match targets {
            Value::String(s) => vec![s.clone()],
            Value::Sequence(seq) => seq.iter().map(py_str).collect(),
            _ => continue,
        };
        bindings.insert(py_str(alias), list);
    }

    let mut aliases_for: HashMap<String, Vec<String>> = HashMap::new();
    for (alias, targets) in &bindings {
        for target in targets {
            if alias != target {
                aliases_for
                    .entry(target.clone())
                    .or_default()
                    .push(alias.clone());
            }
        }
    }

    let mut apis: IndexMap<String, ApiSpec> = IndexMap::new();
    let mut seen_tools: HashMap<String, String> = HashMap::new();
    for (raw_name, raw) in apis_raw.iter() {
        let name = py_str(raw_name);
        let aliases = aliases_for.get(&name).cloned().unwrap_or_default();
        let mut spec = build_spec(&name, raw, &defaults, &env, aliases);
        if !is_env_name(&name) {
            spec.errors
                .push("API name must be letters, digits and underscores only".to_string());
        }
        if RESERVED_API_NAMES.contains(&name.to_lowercase().as_str()) {
            spec.errors
                .push(format!("API name '{name}' is reserved by the plugin"));
        }
        let tool_key = spec.tool_name().to_lowercase();
        match seen_tools.get(&tool_key) {
            Some(other) => spec.errors.push(format!(
                "tool name clashes with API '{other}' (names are case-insensitive)"
            )),
            None => {
                seen_tools.insert(tool_key, name.clone());
            }
        }
        apis.insert(name, spec);
    }

    Ok(ApiConfig {
        path: path.to_path_buf(),
        defaults,
        apis,
        bindings,
        env,
    })
}

/// Read config.yaml from disk and evaluate it.
///
/// `path` defaults to MCP_API_CONFIG, then server/config.yaml. `env` defaults to
/// the .env file (MCP_API_ENV_FILE or server/.env) merged with the process env.
pub fn load_config(path: Option<&Path>, env: Option<EnvView>) -> Result<ApiConfig, ConfigError> {
    let path = match path {
        Some(p) => p.to_path_buf(),
        None => std::env::var_os("MCP_API_CONFIG")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_config_path),
    };
    let env = env.unwrap_or_else(default_environment);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ConfigError(format!("config file not found: {}", path.display())))
        }
        Err(e) => {
            return Err(ConfigError(format!(
                "cannot read config file {}: {e}",
                path.display()
            )))
        }
    };
    load_config_text(&text, &path, env)
}

/// Resolved values of every variable an API references (for redaction).
pub fn secret_values(spec: &ApiSpec, env: &EnvView) -> Vec<String> {
    // Policy (inherited from server.py): values shorter than 4 characters are not
    // redacted, so a trivial value like "1" cannot mangle ordinary output.
    let mut values: Vec<String> = Vec::new();
    for var in spec.required_env.iter().chain(spec.optional_env_refs.iter()) {
        let value = env.get(var);
        if value.chars().count() >= 4 && !values.contains(&value) {
            values.push(value);
        }
    }
    values
}

#[cfg(test)]
mod server_dir_tests {
    use super::*;

    #[test]
    fn config_dir_is_nearest_ancestor_with_config_yaml() {
        let root = std::env::temp_dir().join(format!("mcp-search-cfgdir-{}", std::process::id()));
        let nested = root.join("a").join("b");
        std::fs::create_dir_all(&nested).expect("create nested dirs");
        std::fs::write(root.join("config.yaml"), "version: 1\n").expect("write config");
        assert_eq!(find_config_dir(&nested), Some(root.clone()));
        let _ = std::fs::remove_dir_all(&root);
    }
}
