//! Artifact listing and export for session folders under %TEMP%/mcp-network
//! (port of the artifact section of server.py).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::browser::BrowserManager;
use crate::config::{base_network_dir, is_valid_session_id, resolve_path};

/// True for symlinks and Windows junctions/reparse points (never followed).
fn is_link(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return true;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return true;
                }
            }
            false
        }
        Err(_) => true,
    }
}

/// Regular files under `root`, never following links or leaving `root`.
/// Directory and file names are visited in sorted order.
fn walk_files(root: &Path) -> Vec<PathBuf> {
    let root_r = resolve_path(root);
    let mut out = Vec::new();
    let mut stack = vec![root_r.clone()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<PathBuf> = match fs::read_dir(&dir) {
            Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
            Err(_) => continue,
        };
        entries.sort();
        let mut subdirs = Vec::new();
        for p in entries {
            if is_link(&p) {
                continue;
            }
            if p.is_dir() {
                subdirs.push(p);
            } else if p.is_file() && p.starts_with(&root_r) {
                out.push(p);
            }
        }
        // Push in reverse so the sorted order is preserved when popping.
        for d in subdirs.into_iter().rev() {
            stack.push(d);
        }
    }
    out
}

/// `step_NNN` -> NNN; anything else -> -1 (server.py `_step_number`).
fn step_number(name: &str) -> i64 {
    match name.strip_prefix("step_") {
        Some(digits) if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) => {
            digits.parse::<i64>().unwrap_or(-1)
        }
        _ => -1,
    }
}

fn rel_name(file: &Path, base: &Path) -> String {
    file.strip_prefix(base)
        .unwrap_or(file)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Session folder for an active session, or for a closed session whose folder
/// still exists under the network root. Returns (session_id, folder).
pub async fn resolve_session_dir(
    manager: &BrowserManager,
    session_id: Option<&str>,
) -> Result<(String, PathBuf), String> {
    let requested = session_id.filter(|s| !s.is_empty());
    match manager.get_session(requested).await {
        Ok(session) => {
            let resolved = resolve_path(&session.session_dir);
            let base = resolve_path(&base_network_dir());
            if resolved.parent() != Some(base.as_path()) {
                return Err(format!(
                    "Session '{}' storage dir is outside {}.",
                    session.session_id,
                    base.display()
                ));
            }
            Ok((session.session_id.clone(), resolved))
        }
        Err(err) => {
            let Some(sid) = requested else {
                return Err(err);
            };
            if !is_valid_session_id(sid) {
                return Err(format!("Invalid session id '{sid}'."));
            }
            let base = resolve_path(&base_network_dir());
            let candidate = resolve_path(&base.join(sid));
            if candidate.parent() != Some(base.as_path()) || !candidate.is_dir() {
                return Err(err);
            }
            Ok((sid.to_string(), candidate))
        }
    }
}

fn list_artifacts_sync(session_id: &str, session_dir: &Path, max_steps: i64) -> Value {
    let root = resolve_path(session_dir);
    let mut step_dirs: Vec<(i64, PathBuf)> = match fs::read_dir(&root) {
        Ok(rd) => rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                let n = step_number(&name);
                (n >= 0 && p.is_dir() && !is_link(&p)).then_some((n, p))
            })
            .collect(),
        Err(e) => return json!({"status": "error", "error": e.to_string(), "session_id": session_id}),
    };
    step_dirs.sort_by_key(|(n, _)| *n);
    let total_steps = step_dirs.len();
    let shown: Vec<(i64, PathBuf)> = if max_steps > 0 {
        let skip = total_steps.saturating_sub(max_steps as usize);
        step_dirs.into_iter().skip(skip).collect()
    } else {
        Vec::new()
    };

    let steps: Vec<Value> = shown
        .iter()
        .map(|(n, d)| {
            let mut files = Vec::new();
            let mut total: u64 = 0;
            for f in walk_files(d) {
                if let Ok(m) = fs::metadata(&f) {
                    total += m.len();
                    files.push(json!({"name": rel_name(&f, d), "size": m.len()}));
                }
            }
            json!({
                "step": d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                "index": n,
                "path": d.display().to_string(),
                "files": files,
                "total_bytes": total,
            })
        })
        .collect();

    let mut top: Vec<(String, u64)> = Vec::new();
    if let Ok(rd) = fs::read_dir(&root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_file() && !is_link(&p) {
                if let Ok(m) = fs::metadata(&p) {
                    top.push((e.file_name().to_string_lossy().into_owned(), m.len()));
                }
            }
        }
    }
    top.sort();
    let session_files: Vec<Value> = top
        .into_iter()
        .map(|(name, size)| json!({"name": name, "size": size}))
        .collect();

    json!({
        "status": "ok",
        "session_id": session_id,
        "storage_dir": root.display().to_string(),
        "total_steps": total_steps,
        "shown_steps": steps.len(),
        "steps": steps,
        "session_files": session_files,
    })
}

fn export_artifacts_sync(session_id: &str, session_dir: &Path) -> Value {
    use zip::write::SimpleFileOptions;
    use zip::CompressionMethod;

    let root = resolve_path(session_dir);
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    let safe_id: String = session_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '_' })
        .collect();
    let safe_id = {
        let trimmed = safe_id.trim_matches('.').to_string();
        if trimmed.is_empty() { "session".to_string() } else { trimmed }
    };
    let base = base_network_dir();
    let mut zip_path = base.join(format!("{safe_id}_{stamp}.zip"));
    let mut n = 2;
    while zip_path.exists() {
        zip_path = base.join(format!("{safe_id}_{stamp}_{n}.zip"));
        n += 1;
    }
    let tmp_path = PathBuf::from(format!("{}.partial", zip_path.display()));

    let mut file_count: u64 = 0;
    let mut skipped: Vec<String> = Vec::new();
    let write_result = (|| -> io::Result<()> {
        let file = fs::File::create(&tmp_path)?;
        let mut zw = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for f in walk_files(&root) {
            if f == tmp_path || f == zip_path {
                continue;
            }
            let arcname = format!("{safe_id}/{}", rel_name(&f, &root));
            let attempt = (|| -> io::Result<()> {
                let data = fs::read(&f)?;
                zw.start_file(arcname.clone(), opts).map_err(io::Error::other)?;
                zw.write_all(&data)?;
                Ok(())
            })();
            match attempt {
                Ok(()) => file_count += 1,
                Err(exc) => {
                    if skipped.len() < 20 {
                        skipped.push(format!("{arcname}: {exc}"));
                    }
                }
            }
        }
        zw.finish().map_err(io::Error::other)?;
        Ok(())
    })();
    let outcome = write_result.and_then(|_| fs::rename(&tmp_path, &zip_path));
    let _ = fs::remove_file(&tmp_path);
    if let Err(e) = outcome {
        return json!({"status": "error", "error": e.to_string(), "session_id": session_id});
    }
    let size = fs::metadata(&zip_path).map(|m| m.len()).unwrap_or(0);
    json!({
        "status": "ok",
        "session_id": session_id,
        "storage_dir": root.display().to_string(),
        "zip_path": zip_path.display().to_string(),
        "size_bytes": size,
        "file_count": file_count,
        "skipped": skipped,
    })
}

/// `list_artifacts`: per-step file listing (newest `max_steps` steps).
pub async fn list_artifacts(manager: &BrowserManager, session_id: Option<&str>, max_steps: i64) -> Value {
    let (sid, dir) = match resolve_session_dir(manager, session_id).await {
        Ok(v) => v,
        Err(err) => return json!({"status": "error", "error": err, "session_id": session_id}),
    };
    tokio::task::spawn_blocking(move || list_artifacts_sync(&sid, &dir, max_steps))
        .await
        .unwrap_or_else(|e| json!({"status": "error", "error": e.to_string()}))
}

/// `export_artifacts`: zips the session folder into the network root.
pub async fn export_artifacts(manager: &BrowserManager, session_id: Option<&str>) -> Value {
    let (sid, dir) = match resolve_session_dir(manager, session_id).await {
        Ok(v) => v,
        Err(err) => return json!({"status": "error", "error": err, "session_id": session_id}),
    };
    tokio::task::spawn_blocking(move || export_artifacts_sync(&sid, &dir))
        .await
        .unwrap_or_else(|e| json!({"status": "error", "error": e.to_string()}))
}
