//! API plugin: exposes config.yaml APIs as MCP tools when their credentials exist.
//!
//! Port of server/api_plugin/ (config.py, client.py, plugin.py) plus
//! server/api_setup.py and server/diagnostic.py (see `cli`). Submodules:
//! - `config`: config.yaml loading, ${ENV_VAR} expansion, availability rules.
//! - `client`: reqwest-based `ApiClient::request` (retries, rate limits, redaction).
//! - `plugin`: builds the tool list and the status summary.
//! - `cli`: `diagnostic` and `setup` subcommands.

pub mod cli;
pub mod client;
pub mod config;
pub mod plugin;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use serde_json::Value;

pub use client::ApiClient;

/// Loaded API plugin state: one tool per available API, plus a status summary.
pub struct ApiPluginState {
    pub tools: Vec<ApiToolDef>,
    pub summary: Value,
}

/// One dynamically registered MCP tool that calls an API.
pub struct ApiToolDef {
    pub name: String,
    pub description: String,
    pub client: Arc<ApiClient>,
}

/// Reads config.yaml and the environment (server/config.yaml, server/.env,
/// MCP_API_CONFIG / MCP_API_ENV_FILE overrides). Never panics: a broken config
/// yields no tools and an error summary.
pub fn load_state() -> ApiPluginState {
    plugin::build_state(None, None)
}
