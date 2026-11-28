//! Environment-driven configuration. Mirrors the module-level constants of
//! server.py (paths, CDP endpoint, headless default, snippet timeout).

use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 8152;
pub const DEFAULT_CDP_ENDPOINT: &str = "http://localhost:9222";
pub const DEFAULT_SNIPPET_TIMEOUT_SECS: f64 = 300.0;
/// Upper bound for MCP_SNIPPET_TIMEOUT (one day); larger values would make
/// `Duration::from_secs_f64` panic.
pub const MAX_SNIPPET_TIMEOUT_SECS: f64 = 86_400.0;

/// Value of an environment variable, treating an empty value as unset
/// (Python's `os.environ.get(...) or default` semantics).
fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Python's `tempfile.gettempdir()` on Windows: TEMP, then TMP, then the OS default.
pub fn temp_dir() -> PathBuf {
    env_nonempty("TEMP")
        .or_else(|| env_nonempty("TMP"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// `%TEMP%/mcp-network`: root of every session's artifact folder.
pub fn base_network_dir() -> PathBuf {
    temp_dir().join("mcp-network")
}

/// Edge "User Data" folder (MCP_EDGE_USER_DATA_DIR overrides).
pub fn edge_user_data_dir() -> PathBuf {
    if let Some(p) = env_nonempty("MCP_EDGE_USER_DATA_DIR") {
        return PathBuf::from(p);
    }
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    PathBuf::from(local).join("Microsoft").join("Edge").join("User Data")
}

/// Base folder for the fallback profile copy (MCP_EDGE_CLONE_DIR overrides).
pub fn profile_clone_dir() -> PathBuf {
    if let Some(p) = env_nonempty("MCP_EDGE_CLONE_DIR") {
        return PathBuf::from(p);
    }
    temp_dir().join("mcp-edge-profile")
}

/// CDP endpoint of a running Edge (MCP_EDGE_CDP_URL overrides).
pub fn cdp_endpoint() -> String {
    std::env::var("MCP_EDGE_CDP_URL").unwrap_or_else(|_| DEFAULT_CDP_ENDPOINT.to_string())
}

/// MCP_HEADLESS: 1/true/yes/on (case-insensitive) means headless by default.
pub fn default_headless() -> bool {
    matches!(
        std::env::var("MCP_HEADLESS")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// MCP_SNIPPET_TIMEOUT in seconds (default 300, clamped to one day).
pub fn snippet_timeout() -> Duration {
    snippet_timeout_from(std::env::var("MCP_SNIPPET_TIMEOUT").ok().as_deref())
}

/// Parses a raw MCP_SNIPPET_TIMEOUT value: non-numeric, non-finite or
/// non-positive input gives the default, and large values are clamped.
fn snippet_timeout_from(raw: Option<&str>) -> Duration {
    let secs = raw
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(DEFAULT_SNIPPET_TIMEOUT_SECS)
        .min(MAX_SNIPPET_TIMEOUT_SECS);
    Duration::from_secs_f64(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_timeout_defaults_and_clamps() {
        assert_eq!(snippet_timeout_from(None), Duration::from_secs(300));
        assert_eq!(snippet_timeout_from(Some("abc")), Duration::from_secs(300));
        assert_eq!(snippet_timeout_from(Some("-5")), Duration::from_secs(300));
        assert_eq!(snippet_timeout_from(Some("nan")), Duration::from_secs(300));
        assert_eq!(snippet_timeout_from(Some("1e30")), Duration::from_secs(86_400));
        assert_eq!(snippet_timeout_from(Some(" 12.5 ")), Duration::from_secs_f64(12.5));
    }
}

/// Locates msedge.exe. MCP_EDGE_EXE overrides; otherwise the standard install
/// locations are tried in order. Returns the first candidate that exists.
pub fn edge_executable() -> Option<PathBuf> {
    if let Some(p) = env_nonempty("MCP_EDGE_EXE") {
        return Some(PathBuf::from(p));
    }
    let mut candidates = vec![PathBuf::from(
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    )];
    candidates.push(PathBuf::from(
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ));
    if let Some(local) = env_nonempty("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local)
                .join("Microsoft")
                .join("Edge")
                .join("Application")
                .join("msedge.exe"),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Session ids become folder names: 1-128 chars from A-Z a-z 0-9 _ . - and not
/// '.' or '..' (same rule as server.py's _SESSION_ID_RE).
pub fn is_valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// Strips the `\\?\` verbatim prefix Windows canonicalization adds, so paths
/// compare the way Python's Path.resolve() results do.
pub fn strip_verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    p.to_path_buf()
}

/// Absolute, symlink-resolved path where possible (falls back to the joined
/// absolute path when the target does not exist yet).
pub fn resolve_path(p: &Path) -> PathBuf {
    match std::fs::canonicalize(p) {
        Ok(c) => strip_verbatim(&c),
        Err(_) => {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::env::current_dir().map(|d| d.join(p)).unwrap_or_else(|_| p.to_path_buf())
            }
        }
    }
}
