//! Turn every *available* API in config.yaml into a tool definition.
//!
//! Port of server/api_plugin/plugin.py (`summarize`, `_tool_description`,
//! `register_api_tools`). An API is available only when all of the environment
//! variables it needs are set. Unavailable APIs get no tool at all. Nothing here
//! panics on a broken config: the error is reported in the summary instead.

use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value as Json};

use super::client::ApiClient;
use super::config::{load_config, ApiConfig, ApiSpec, ConfigError, EnvView, STATUS_DISABLED, STATUS_INVALID};
use super::{ApiPluginState, ApiToolDef};

/// Credential-free status report (variable NAMES only).
pub fn summarize(config: &ApiConfig) -> Json {
    let available = config.available();
    let unavailable = config.unavailable();
    json!({
        "config_file": config.path.display().to_string(),
        "total": config.apis.len(),
        "available_count": available.len(),
        "unavailable_count": config.apis.len() - available.len(),
        "available": available.iter().map(|s| s.to_json()).collect::<Vec<Json>>(),
        "unavailable": unavailable.iter().map(|s| s.to_json()).collect::<Vec<Json>>(),
    })
}

/// Description shown to the model for one API tool.
pub fn tool_description(spec: &ApiSpec) -> String {
    let mut parts: Vec<String> = Vec::new();
    if spec.description.is_empty() {
        parts.push(format!("Calls the {} API.", spec.name));
    } else {
        parts.push(spec.description.clone());
    }
    parts.push(format!(
        "Base URL: {}. Authentication is added automatically.",
        spec.base_url
    ));
    parts.push(format!(
        "Allowed HTTP methods: {}.",
        spec.allowed_methods.join(", ")
    ));
    if spec
        .allowed_methods
        .iter()
        .any(|m| m != "GET" && m != "HEAD")
    {
        parts.push(
            "For POST/PUT/PATCH pass `body` as a JSON object \
             (e.g. a GraphQL call is body={\"query\": \"...\", \"variables\": {}})."
                .to_string(),
        );
    }
    if !spec.notes.is_empty() {
        parts.push(spec.notes.clone());
    }
    parts.push(
        "Args: method (HTTP verb), path (relative to the base URL, e.g. '/users/octocat'), \
         params (query-string mapping), body (JSON object). \
         Returns {ok, status, url, headers, data, data_format, truncated} or {ok: false, error}."
            .to_string(),
    );
    parts.join(" ")
}

/// Summary used when config.yaml cannot be loaded (same keys as `summarize`).
fn error_summary(error: &ConfigError) -> Json {
    json!({
        "error": error.to_string(),
        "total": 0,
        "available_count": 0,
        "unavailable_count": 0,
        "available": [],
        "unavailable": [],
    })
}

/// Build the plugin state from an already-loaded (or failed) config.
///
/// A broken config yields no tools and an error summary; it never panics. An
/// available API whose client cannot be built (for example a base URL that only
/// becomes unsafe after `${VAR}` expansion) is marked invalid and skipped.
pub fn build_state_from(loaded: Result<ApiConfig, ConfigError>) -> ApiPluginState {
    let mut config = match loaded {
        Ok(config) => config,
        Err(error) => {
            eprintln!("[api_plugin] no API tools registered: {error}");
            return ApiPluginState {
                tools: Vec::new(),
                summary: error_summary(&error),
            };
        }
    };

    let names: Vec<String> = config
        .apis
        .iter()
        .filter(|(_, spec)| spec.available())
        .map(|(name, _)| name.clone())
        .collect();

    let mut tools: Vec<ApiToolDef> = Vec::new();
    let mut registered: Vec<String> = Vec::new();
    for name in names {
        let created = ApiClient::new(&config.apis[&name], &config.env, &config.defaults);
        match created {
            Ok(client) => {
                let spec = &config.apis[&name];
                let tool = ApiToolDef {
                    name: spec.tool_name(),
                    description: tool_description(spec),
                    client: Arc::new(client),
                };
                registered.push(tool.name.clone());
                tools.push(tool);
            }
            Err(error) => {
                if let Some(spec) = config.apis.get_mut(&name) {
                    spec.errors
                        .push(format!("could not create tool (ApiError: {})", error.0));
                }
            }
        }
    }

    let summary = summarize(&config);
    let total = config.apis.len();
    let listing = if registered.is_empty() {
        String::new()
    } else {
        format!(": {}", registered.join(", "))
    };
    eprintln!(
        "[api_plugin] {}/{} API tools registered{}",
        registered.len(),
        total,
        listing
    );
    for spec in config.apis.values().filter(|s| !s.available()) {
        let why = if spec.status() == STATUS_DISABLED {
            "disabled".to_string()
        } else if spec.status() == STATUS_INVALID {
            format!("invalid config: {}", spec.errors.join("; "))
        } else {
            format!("missing env: {}", spec.missing_env.join(", "))
        };
        eprintln!("[api_plugin]   skipped {} ({why})", spec.name);
    }

    ApiPluginState { tools, summary }
}

/// Load config.yaml (from `path`, or the default location) and build the state.
pub fn build_state(path: Option<&Path>, env: Option<EnvView>) -> ApiPluginState {
    build_state_from(load_config(path, env))
}
