//! Port of test_blank_tab.py: starting a session must not leave stray blank
//! tabs, `is_blank_url` matches the placeholder URLs, and the Edge profile
//! lock detection reads an exclusively-held lockfile as "in use".
//!
//! The pure checks run everywhere; the browser test is #[ignore]d.

#[allow(dead_code)]
mod common;

use common::{isolate_edge, unique_dir};
use mcp_search_server::browser::profile::edge_profile_in_use;
use mcp_search_server::browser::{is_blank_url, BrowserManager};

#[test]
fn is_blank_url_matches_placeholders_only() {
    for url in [
        "",
        "about:blank",
        "about:blank/",
        "edge://newtab/",
        "edge://newtab",
        "chrome://newtab/",
        "edge://newtab/?foo=1",
        "chrome://new-tab-page/",
        "chrome-search://local-ntp/local-ntp.html",
        "  ABOUT:BLANK  ",
    ] {
        assert!(is_blank_url(url), "should be blank: {url:?}");
    }
    for url in [
        "https://example.com",
        "edge://settings",
        "about:srcdoc",
        "https://example.com/about:blank",
    ] {
        assert!(!is_blank_url(url), "should not be blank: {url:?}");
    }
}

#[test]
fn empty_dir_is_not_in_use() {
    let d = unique_dir("lock-empty");
    assert!(!edge_profile_in_use(&d), "empty dir must not look in use");
}

#[cfg(windows)]
#[test]
fn exclusively_held_lockfile_reads_as_in_use() {
    use std::os::windows::fs::OpenOptionsExt;

    let d = unique_dir("lock");
    let lock = d.join("lockfile");
    // Share mode 0: no other process may open the file, which is how Edge
    // holds its lockfile while it runs.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .share_mode(0)
        .open(&lock)
        .expect("create exclusive lockfile");
    assert!(edge_profile_in_use(&d), "exclusively-held lockfile must read as in use");
    drop(held);
    assert!(!edge_profile_in_use(&d), "released lockfile must read as free");
}

#[tokio::test]
#[ignore = "launches Edge"]
async fn no_stray_blank_tabs() {
    let _root = isolate_edge("blank");
    let manager = BrowserManager::new();

    let a = manager
        .open_session(Some("a"), Some(true))
        .await
        .expect("open a");
    let browser = manager.browser().await.expect("browser running");
    let pages = browser.pages().await.expect("pages");
    assert_eq!(pages.len(), 1, "first session should reuse the startup tab");
    assert_eq!(a.page.target_id(), pages[0].target_id());

    let b = manager
        .open_session(Some("b"), Some(true))
        .await
        .expect("open b");
    assert_ne!(b.page.target_id(), a.page.target_id(), "second session must not steal the first tab");
    assert_eq!(browser.pages().await.expect("pages").len(), 2, "one tab per session");

    // Spare blank placeholder tabs: one is reused, extra ones are closed.
    let spare1 = browser.new_page("about:blank").await.expect("spare 1");
    let spare2 = browser.new_page("about:blank").await.expect("spare 2");
    let c = manager
        .open_session(Some("c"), Some(true))
        .await
        .expect("open c");
    let remaining = browser.pages().await.expect("pages");
    assert_eq!(remaining.len(), 3, "spare blank tabs should be reused or closed");
    let c_id = c.page.target_id();
    assert!(
        c_id == spare1.target_id() || c_id == spare2.target_id(),
        "session c should reuse a spare blank tab"
    );

    for sid in ["c", "b", "a"] {
        manager.close_session(Some(sid)).await;
    }
    assert!(manager.browser().await.is_none());
}
