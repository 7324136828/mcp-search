//! Edge profile helpers: lock detection, verified copies, clone of the user's
//! profile (used when the real profile is locked by a running Edge), and the
//! `--copy-profile` command. Port of the profile section of server.py.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{edge_user_data_dir, profile_clone_dir, resolve_path};

/// Stats returned by `clone_edge_profile` (same fields as the Python dict).
#[derive(Debug, Clone, Default)]
pub struct CloneStats {
    pub copied: u64,
    pub copied_bytes: u64,
    pub failed: u64,
    pub failed_examples: Vec<String>,
    pub cookies_current: bool,
}

/// Windows error codes that Python maps to PermissionError (EACCES):
/// ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33).
fn is_permission_like(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(5) | Some(32) | Some(33))
}

/// True when another Edge process currently owns this user-data directory.
///
/// Launching msedge.exe against a profile that a running Edge owns hands off to
/// the running instance (a stray window appears) and then exits. Detect that up
/// front. Edge keeps `<user-data-dir>/lockfile` open exclusively while it runs,
/// so opening it fails with a permission/sharing error on Windows.
pub fn edge_profile_in_use(user_data_dir: &Path) -> bool {
    if cfg!(windows) {
        let lock = user_data_dir.join("lockfile");
        if !lock.exists() {
            return false;
        }
        match fs::File::open(&lock) {
            Ok(_) => false,
            Err(e) => is_permission_like(&e),
        }
    } else {
        // POSIX: Chromium drops a SingletonLock symlink into the profile dir.
        fs::symlink_metadata(user_data_dir.join("SingletonLock"))
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    }
}

/// Copies `src` to `dst` only when the copy matches the source size. A running
/// Edge keeps profile DBs open, so a blind copy can be truncated; retries
/// briefly, and on failure keeps the previous destination file.
pub fn verified_copy(src: &Path, dst: &Path, attempts: u32) -> bool {
    let src_size = match fs::metadata(src) {
        Ok(m) => m.len(),
        Err(_) => return false,
    };
    let mut tmp_name = dst.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".mcp-tmp");
    let tmp = dst.with_file_name(tmp_name);
    for _ in 0..attempts {
        if fs::copy(src, &tmp).is_ok() {
            if let Ok(m) = fs::metadata(&tmp) {
                if m.len() == src_size && fs::rename(&tmp, dst).is_ok() {
                    return true;
                }
            }
        }
        let _ = fs::remove_file(&tmp);
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Profile directories this process has launched a browser on. Headless Edge
/// may not leave a lock file behind, so these claims keep two managers in one
/// process from sharing a profile (see also `profile_busy`).
static CLAIMED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn claimed() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    CLAIMED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Marks `dir` as owned by a browser this process started.
pub fn claim_profile_dir(dir: &Path) {
    let mut c = claimed();
    if !c.iter().any(|p| p == dir) {
        c.push(dir.to_path_buf());
    }
}

/// Releases a claim made by `claim_profile_dir` (the browser has closed).
pub fn release_profile_dir(dir: &Path) {
    claimed().retain(|p| p != dir);
}

/// True when this process or another running Edge may own `dir`.
pub fn profile_busy(dir: &Path) -> bool {
    claimed().iter().any(|p| p == dir) || edge_profile_in_use(dir)
}

/// Clone folder number `index` (1-based): `base` itself for 1, then `<base>-2`,
/// `<base>-3`, ... next to it.
pub fn clone_slot(base: &Path, index: u32) -> PathBuf {
    if index <= 1 {
        return base.to_path_buf();
    }
    let base_name = base
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mcp-edge-profile".to_string());
    let parent = base.parent().map(Path::to_path_buf).unwrap_or_default();
    parent.join(format!("{base_name}-{index}"))
}

/// A clone directory no running Edge currently owns. The first server uses
/// `base`; others get `<base>-2`, `<base>-3`, ... (up to `max_slots`).
pub fn pick_clone_dir(base: &Path, max_slots: u32) -> Result<PathBuf, String> {
    for i in 1..=max_slots {
        let candidate = clone_slot(base, i);
        if !profile_busy(&candidate) {
            return Ok(candidate);
        }
    }
    Err(format!(
        "All {max_slots} Edge profile clone slots next to {} are in use by running browsers.",
        base.display()
    ))
}

fn same_size(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.len() == y.len(),
        _ => false,
    }
}

const SKIP_DIRS: &[&str] = &[
    "cache",
    "code cache",
    "dawncache",
    "gpucache",
    "shadercache",
    "grshadercache",
    "cachestorage",
    "scriptcache",
    "dawngraphitecache",
    "dawnwebgpucache",
];

const SKIP_FILES: &[&str] = &[
    "lockfile",
    "lock",
    "singletonlock",
    "singletoncookie",
    "singletonsocket",
];

/// Clones settings, cookies and logins from `src_dir` (an Edge "User Data"
/// folder) into `dst_dir`, skipping caches and lock files. Files that cannot be
/// copied completely keep their previously cloned version.
pub fn clone_edge_profile(src_dir: &Path, dst_dir: &Path) -> CloneStats {
    let mut stats = CloneStats {
        cookies_current: true,
        ..Default::default()
    };
    let _ = fs::create_dir_all(dst_dir);

    let copy_one = |src_file: &Path, dest_file: &Path, rel: String, stats: &mut CloneStats| {
        if verified_copy(src_file, dest_file, 3) {
            stats.copied += 1;
            if let Ok(m) = fs::metadata(dest_file) {
                stats.copied_bytes += m.len();
            }
        } else {
            stats.failed += 1;
            if stats.failed_examples.len() < 10 {
                stats.failed_examples.push(rel);
            }
        }
    };

    // Local State holds the DPAPI cookie-encryption key.
    let local_state = src_dir.join("Local State");
    if local_state.exists() {
        copy_one(&local_state, &dst_dir.join("Local State"), "Local State".into(), &mut stats);
    }

    let src_default = src_dir.join("Default");
    let dst_default = dst_dir.join("Default");
    if !src_default.exists() {
        return stats;
    }

    // Iterative walk (never follows symlinks/junctions).
    let mut stack: Vec<PathBuf> = vec![src_default.clone()];
    while let Some(dir) = stack.pop() {
        let rel_dir = dir.strip_prefix(&src_default).unwrap_or(Path::new("")).to_path_buf();
        let dest_root = dst_default.join(&rel_dir);
        let _ = fs::create_dir_all(&dest_root);
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ft = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if SKIP_DIRS.contains(&name.to_lowercase().as_str()) {
                    continue;
                }
                stack.push(entry.path());
            } else if ft.is_file() {
                if SKIP_FILES.contains(&name.to_lowercase().as_str()) {
                    continue;
                }
                let rel = rel_dir.join(&name).to_string_lossy().into_owned();
                let rel = format!("Default/{}", rel.replace('\\', "/"));
                copy_one(&entry.path(), &dest_root.join(&name), rel, &mut stats);
            }
        }
    }

    // A running Edge holds the cookie DB exclusively; without it the copy keeps
    // settings/passwords but most sites will be signed out.
    let src_cookies = src_default.join("Network").join("Cookies");
    stats.cookies_current = !src_cookies.exists()
        || same_size(&src_cookies, &dst_default.join("Network").join("Cookies"));

    stats
}

/// Errors unless `dst` is a safe place to copy a profile into.
pub fn validate_copy_destination(src: &Path, dst: &Path) -> Result<(), String> {
    let src_r = resolve_path(src);
    let dst_r = resolve_path(dst);
    if dst_r == src_r || src_r.starts_with(&dst_r) || dst_r.starts_with(&src_r) {
        return Err(format!(
            "Destination {} overlaps the source profile {}.",
            dst_r.display(),
            src_r.display()
        ));
    }
    if dst_r.exists() {
        if !dst_r.is_dir() {
            return Err(format!("Destination {} exists and is not a directory.", dst_r.display()));
        }
        let non_empty = fs::read_dir(&dst_r).map(|mut d| d.next().is_some()).unwrap_or(false);
        if non_empty && !dst_r.join("Local State").exists() {
            return Err(format!(
                "Destination {} is not empty and is not an Edge profile folder; \
                 pick a new or empty directory.",
                dst_r.display()
            ));
        }
    }
    if edge_profile_in_use(&dst_r) {
        return Err(format!(
            "Destination {} is currently in use by a running Edge; close it or pick another directory.",
            dst_r.display()
        ));
    }
    Ok(())
}

/// `--copy-profile`: copies the Edge Default profile and prints a report.
/// Returns the process exit code (0 copied, 1 nothing copied, 2 refused).
pub fn run_copy_profile(src: Option<PathBuf>, dst: Option<PathBuf>) -> i32 {
    let src = src.unwrap_or_else(edge_user_data_dir);
    let dst = dst.unwrap_or_else(profile_clone_dir);
    if !src.join("Default").is_dir() {
        eprintln!("ERROR: No 'Default' profile found in {}.", src.display());
        return 2;
    }
    if let Err(err) = validate_copy_destination(&src, &dst) {
        eprintln!("ERROR: {err}");
        return 2;
    }
    let mut out = io::stdout();
    let _ = writeln!(out, "Copying Edge Default profile\n  from: {}\n    to: {}", src.display(), dst.display());
    if edge_profile_in_use(&src) {
        let _ = writeln!(out, "  (Edge is running: files it holds open keep their previous copy, if any.)");
    }
    let stats = clone_edge_profile(&src, &dst);
    let _ = writeln!(
        out,
        "Done: {} files copied ({:.1} MB), {} could not be copied.",
        stats.copied,
        stats.copied_bytes as f64 / 1_048_576.0,
        stats.failed
    );
    for rel in &stats.failed_examples {
        let _ = writeln!(out, "  not copied: {rel}");
    }
    if !stats.cookies_current {
        let _ = writeln!(
            out,
            "\nWARNING: your cookies were NOT copied (or are out of date) because Edge \
             locks them while it runs, so most sites will be signed out in the copy.\n  \
             Close Edge completely - including background processes (Settings > System > \
             'Continue running background extensions and apps when Microsoft Edge is closed' \
             OFF, or end 'msedge.exe' in Task Manager) - and run --copy-profile again."
        );
    }
    let _ = writeln!(
        out,
        "\nTo use this copy as the browser profile, set:\n  MCP_EDGE_USER_DATA_DIR={}\n\
         Note: the copy contains your logins and cookies (encrypted for this Windows \
         user only) - keep it private.",
        dst.display()
    );
    let _ = out.flush();
    if stats.copied > 0 {
        0
    } else {
        1
    }
}
