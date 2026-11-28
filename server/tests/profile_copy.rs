//! Port of test_profile_copy.py: profile copying, copy-destination checks, and
//! several servers sharing one Edge profile. Everything uses throwaway
//! directories; the browser test is #[ignore]d.

#[allow(dead_code)]
mod common;

use std::path::{Path, PathBuf};

use common::{isolate_edge, unique_dir};
use mcp_search_server::browser::profile::{clone_edge_profile, pick_clone_dir, validate_copy_destination};
use mcp_search_server::browser::BrowserManager;

/// Builds a fake Edge "User Data" tree with caches, a lock file and settings.
fn make_fake_profile(root: &Path) {
    let default = root.join("Default");
    for dir in [
        default.join("Network"),
        default.join("Cache"),
        default.join("DawnGraphiteCache"),
        default.join("Local Storage").join("leveldb"),
    ] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    std::fs::write(root.join("Local State"), "{}").expect("write");
    std::fs::write(default.join("Preferences"), "{}").expect("write");
    std::fs::write(default.join("Network").join("Cookies"), b"cookie-db").expect("write");
    std::fs::write(default.join("Cache").join("data_0"), vec![b'x'; 100]).expect("write");
    std::fs::write(default.join("DawnGraphiteCache").join("data_0"), b"x").expect("write");
    let leveldb = default.join("Local Storage").join("leveldb");
    std::fs::write(leveldb.join("LOCK"), b"").expect("write");
    std::fs::write(leveldb.join("000003.log"), b"log").expect("write");
}

/// Relative, forward-slash paths of every file under `root`.
fn files_under(root: &Path) -> std::collections::BTreeSet<String> {
    fn walk(dir: &Path, base: &Path, out: &mut std::collections::BTreeSet<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, base, out);
            } else if let Ok(rel) = path.strip_prefix(base) {
                out.insert(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = std::collections::BTreeSet::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn clone_copies_settings_and_skips_caches_and_locks() {
    let root = unique_dir("profile-copy");
    let src = root.join("src1");
    let dst = root.join("dst1");
    make_fake_profile(&src);

    let stats = clone_edge_profile(&src, &dst);
    let expected: std::collections::BTreeSet<String> = [
        "Local State",
        "Default/Preferences",
        "Default/Network/Cookies",
        "Default/Local Storage/leveldb/000003.log",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(files_under(&dst), expected);
    assert_eq!(stats.copied, 4, "{stats:?}");
    assert_eq!(stats.failed, 0, "{stats:?}");
    assert!(stats.cookies_current);

    // Refreshing an existing copy works and stays consistent.
    assert_eq!(clone_edge_profile(&src, &dst).copied, 4);
}

#[cfg(windows)]
#[test]
fn unreadable_cookie_db_is_reported_not_hidden() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = unique_dir("profile-cookies");
    let src = root.join("src");
    make_fake_profile(&src);
    // Hold the source cookie DB with no sharing, as a running Edge does.
    let cookies = src.join("Default").join("Network").join("Cookies");
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&cookies)
        .expect("exclusive open of cookies");

    let stats = clone_edge_profile(&src, &root.join("dst"));
    drop(held);

    assert!(!stats.cookies_current, "{stats:?}");
    assert!(stats.failed >= 1, "{stats:?}");
}

#[test]
fn copy_destination_validation() {
    let root = unique_dir("profile-dest");
    let src = root.join("src2");
    make_fake_profile(&src);
    let unrelated = root.join("unrelated");
    std::fs::create_dir_all(&unrelated).expect("mkdir");
    std::fs::write(unrelated.join("docs.txt"), "keep me").expect("write");

    let bad: Vec<PathBuf> = vec![src.join("inner"), src.clone(), root.clone(), unrelated.clone()];
    for dst in &bad {
        assert!(
            validate_copy_destination(&src, dst).is_err(),
            "destination should have been refused: {}",
            dst.display()
        );
    }

    let empty = root.join("empty");
    std::fs::create_dir_all(&empty).expect("mkdir");
    for ok in [empty, root.join("does-not-exist-yet"), root.join("dst1")] {
        assert!(
            validate_copy_destination(&src, &ok).is_ok(),
            "destination should be accepted: {}",
            ok.display()
        );
    }
    assert_eq!(std::fs::read_to_string(unrelated.join("docs.txt")).expect("read"), "keep me");
}

#[test]
fn clone_slots_are_picked_and_freed() {
    let root = unique_dir("profile-slots");
    let base = root.join("clone");
    // Nothing is locked, so the first slot is the base folder.
    assert_eq!(pick_clone_dir(&base, 16).expect("slot"), base);
}

#[tokio::test]
#[ignore = "launches Edge (three browser managers on one profile)"]
async fn three_servers_share_one_profile() {
    let root = isolate_edge("profilecopy");
    let real = root.join("user-data");
    let clone_base = root.join("clone");
    make_fake_profile(&real);

    let managers: Vec<BrowserManager> = (0..3).map(|_| BrowserManager::new()).collect();
    let mut opened = Vec::new();
    for (i, m) in managers.iter().enumerate() {
        let sid = format!("s{i}");
        let sess = m
            .open_session(Some(&sid), Some(true))
            .await
            .unwrap_or_else(|e| panic!("open {sid}: {e}"));
        opened.push(sess);
    }

    let status: Vec<_> = {
        let mut v = Vec::new();
        for m in &managers {
            v.push(m.status().await);
        }
        v
    };
    let modes: Vec<&str> = status.iter().map(|s| s.profile_mode.as_str()).collect();
    assert_eq!(
        modes,
        ["direct_edge_profile", "cloned_edge_profile", "cloned_edge_profile"],
        "{modes:?}"
    );
    let dirs: Vec<PathBuf> = status
        .iter()
        .map(|s| PathBuf::from(s.profile_dir.clone().expect("profile dir")))
        .collect();
    assert_eq!(dirs[0], real);
    assert_eq!(dirs[1], clone_base);
    assert_eq!(dirs[2], clone_base.with_file_name("clone-2"));

    // Each server's browser really works and is independent.
    for (i, sess) in opened.iter().enumerate() {
        sess.page
            .goto(common::data_page(&format!("srv{i}"), "").as_str())
            .await
            .expect("goto");
        let title = sess.page.get_title().await.expect("title").unwrap_or_default();
        assert_eq!(title, format!("srv{i}"));
    }

    for (i, m) in managers.iter().enumerate() {
        m.close_session(Some(&format!("s{i}"))).await;
    }
    // After everything closes, the first clone slot is free again.
    assert_eq!(pick_clone_dir(&clone_base, 16).expect("slot"), clone_base);
}

#[test]
fn copy_profile_command_copies_a_fake_profile() {
    let root = unique_dir("copy-cli");
    let src = root.join("User Data");
    make_fake_profile(&src);
    let dst = root.join("copied");

    let status = std::process::Command::new(env!("CARGO_BIN_EXE_mcp-search-server"))
        .arg("--copy-profile")
        .arg("--profile-src")
        .arg(&src)
        .arg("--profile-dest")
        .arg(&dst)
        .status()
        .expect("run server binary");
    assert_eq!(status.code(), Some(0), "copy-profile exit code");
    assert!(dst.join("Default").join("Preferences").is_file());
    assert!(!dst.join("Default").join("Cache").exists(), "caches must be skipped");
}
