//! Local client state: the active session id (`sessions/state.json`) and the
//! append-only MCP interaction log (`sessions/interactions.jsonl`).
//!
//! Both live under `sessions/` next to the crate, which is git-ignored.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};

const STATE_FILE_NAME: &str = "state.json";
const INTERACTIONS_LOG_NAME: &str = "interactions.jsonl";
const LEGACY_STATE_FILE_NAME: &str = ".session_state.json";

/// Directory holding `state.json` and `interactions.jsonl`.
///
/// Resolution order:
/// 1. `MCP_CLIENT_SESSION_DIR` environment variable (used as-is).
/// 2. `<crate>/sessions` when the executable lives in `<crate>/target/<profile>/`.
/// 3. `./sessions` relative to the current directory.
pub fn session_dir() -> PathBuf {
    if let Some(dir) = env::var_os("MCP_CLIENT_SESSION_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    crate_dir().join("sessions")
}

/// Crate root (the folder that holds Cargo.toml) when running from `target/`,
/// otherwise the current directory.
fn crate_dir() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        // ancestors: [exe, profile dir, target dir, crate dir]
        if let Some(candidate) = exe.ancestors().nth(3) {
            if candidate.join("Cargo.toml").is_file() {
                return candidate.to_path_buf();
            }
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn state_file() -> PathBuf {
    session_dir().join(STATE_FILE_NAME)
}

fn interactions_log() -> PathBuf {
    session_dir().join(INTERACTIONS_LOG_NAME)
}

/// Moves a pre-existing `.session_state.json` into the sessions folder.
fn migrate_legacy_state() {
    let dir = session_dir();
    let legacy = dir
        .parent()
        .map(|p| p.join(LEGACY_STATE_FILE_NAME))
        .unwrap_or_else(|| PathBuf::from(LEGACY_STATE_FILE_NAME));
    if !legacy.exists() || state_file().exists() {
        return;
    }
    if fs::create_dir_all(&dir).is_ok() {
        let _ = fs::rename(&legacy, state_file());
    }
}

/// Returns the saved session id, if any. Unreadable state yields `None`.
pub fn load_saved_session_id() -> Option<String> {
    migrate_legacy_state();
    let text = fs::read_to_string(state_file()).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    data.get("session_id")?.as_str().map(str::to_owned)
}

/// Persists the active session id. `None` (or an empty id) clears the saved state.
pub fn save_session_id(session_id: Option<&str>) -> Result<()> {
    match session_id.filter(|id| !id.is_empty()) {
        Some(id) => {
            fs::create_dir_all(session_dir()).context("creating sessions directory")?;
            let body = json!({ "session_id": id, "updated_at": utc_now_iso() });
            fs::write(state_file(), serde_json::to_string_pretty(&body)?)
                .context("writing sessions/state.json")?;
        }
        None => {
            let path = state_file();
            if path.exists() {
                let _ = fs::remove_file(path);
            }
        }
    }
    Ok(())
}

/// Appends one record to the interaction log. Logging failures are ignored,
/// matching the Python client.
pub fn log_interaction(event: Map<String, Value>) {
    let _ = try_log_interaction(event);
}

fn try_log_interaction(event: Map<String, Value>) -> Result<()> {
    fs::create_dir_all(session_dir())?;
    let mut entry = Map::new();
    entry.insert("ts".to_string(), Value::String(utc_now_iso()));
    entry.extend(event);
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(interactions_log())?;
    writeln!(file, "{}", serde_json::to_string(&Value::Object(entry))?)?;
    Ok(())
}

/// Current UTC time as ISO 8601 with microseconds and a `+00:00` offset,
/// the same shape as Python's `datetime.now(timezone.utc).isoformat()`.
pub fn utc_now_iso() -> String {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = since_epoch.as_secs() as i64;
    let micros = since_epoch.subsec_micros();
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{micros:06}+00:00",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// Converts days since 1970-01-01 into a (year, month, day) civil date.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::civil_from_days;

    #[test]
    fn civil_date_from_days_since_epoch() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19723), (2024, 1, 1));
    }
}
