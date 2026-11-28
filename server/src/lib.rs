//! mcp-search-server library: the Rust port of server.py, split into modules so
//! the binary (`src/main.rs`) and the integration tests in `tests/` share one
//! implementation.

pub mod api_plugin;
pub mod artifacts;
pub mod browser;
pub mod capture;
pub mod config;
pub mod interact;
pub mod snippets;
pub mod tools;
