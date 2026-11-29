//! Browser lifecycle and session management (port of BrowserManager and
//! Session in server.py).
//!
//! Profile modes, tried in order when a browser is needed:
//!   1. `cdp_attached`        - attach to a running Edge at MCP_EDGE_CDP_URL.
//!   2. `direct_edge_profile` - launch Edge on the real user-data dir, if no
//!                              running Edge holds it.
//!   3. `cloned_edge_profile` - clone the profile into a free slot and launch it.

pub mod profile;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chromiumoxide::browser::BrowserConfig;
use chromiumoxide::cdp::browser_protocol::browser::CloseParams;
use chromiumoxide::error::CdpError;
use chromiumoxide::cdp::browser_protocol::target::{GetTargetsParams, TargetId, TargetInfo};
use chromiumoxide::{Browser, Handler, Page};
use futures::StreamExt;
use indexmap::IndexMap;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::capture::NetworkRecorder;
use crate::config::{
    base_network_dir, cdp_endpoint, default_headless, edge_executable, edge_user_data_dir,
    is_valid_session_id, profile_clone_dir,
};
use profile::{
    clone_edge_profile, claim_profile_dir, clone_slot, profile_busy, release_profile_dir,
};

/// Clone folders tried before giving up on a profile copy.
const CLONE_SLOTS: u32 = 16;

/// Process-unique id source for `Session::uid`.
static NEXT_SESSION_UID: AtomicU64 = AtomicU64::new(1);

/// One tab driven on behalf of a session id.
pub struct Session {
    pub session_id: String,
    /// Unique per opened tab. A session id can be reused after a close; the uid cannot,
    /// so a connection can tell its own session from a later one that took the same id.
    pub uid: u64,
    pub session_dir: PathBuf,
    pub page: Page,
    /// Serializes interactions on this tab.
    pub exec_lock: Mutex<()>,
    /// Number of interactions started so far (step_NNN numbering).
    pub interaction_count: Arc<AtomicU64>,
    pub recorder: NetworkRecorder,
}

impl Session {
    /// Creates the session folder and starts network capture on `page`.
    pub async fn create(session_id: &str, page: Page) -> Result<Arc<Session>, String> {
        let session_dir = base_network_dir().join(session_id);
        std::fs::create_dir_all(&session_dir)
            .map_err(|e| format!("cannot create {}: {e}", session_dir.display()))?;
        let counter = Arc::new(AtomicU64::new(0));
        let recorder = NetworkRecorder::start(&page, counter.clone()).await?;
        Ok(Arc::new(Session {
            session_id: session_id.to_string(),
            uid: NEXT_SESSION_UID.fetch_add(1, Ordering::Relaxed),
            session_dir,
            page,
            exec_lock: Mutex::new(()),
            interaction_count: counter,
            recorder,
        }))
    }

    /// True only when the tab is definitely gone (closed by the user or the browser
    /// died). A probe that times out or fails for another reason means the page is
    /// still alive: a busy tab must not get its live session evicted.
    pub async fn is_closed(&self) -> bool {
        match tokio::time::timeout(Duration::from_secs(3), self.page.evaluate("1")).await {
            Err(_) => false,
            Ok(Ok(_)) => false,
            Ok(Err(err)) => error_means_gone(&err),
        }
    }

    pub fn interactions(&self) -> u64 {
        self.interaction_count.load(Ordering::SeqCst)
    }
}

/// Mutable manager state; guarded by `BrowserManager::state`.
#[derive(Default)]
pub struct ManagerState {
    pub browser: Option<Arc<Browser>>,
    pump: Option<JoinHandle<()>>,
    pub sessions: IndexMap<String, Arc<Session>>,
    pub default_session_id: Option<String>,
    pub profile_mode: String,
    pub profile_dir: Option<String>,
    /// Whether the current browser runs headless (None = no browser).
    pub headless: Option<bool>,
}

/// Snapshot used by the status tools.
pub struct Status {
    pub sessions: Vec<Arc<Session>>,
    pub default_session_id: Option<String>,
    pub profile_mode: String,
    pub profile_dir: Option<String>,
    pub headless: Option<bool>,
}

pub struct BrowserManager {
    /// Serializes open/close (server.py `_lock`).
    lifecycle: Mutex<()>,
    state: Mutex<ManagerState>,
    http: reqwest::Client,
}

impl Default for BrowserManager {
    fn default() -> Self {
        Self::new()
    }
}

/// True when a CDP error says the target, session or connection is gone.
/// Transient errors (navigation in progress, timeouts, bad replies) are not gone.
fn error_means_gone(err: &CdpError) -> bool {
    match err {
        CdpError::ChannelSendError(_) | CdpError::NoResponse | CdpError::Ws(_) => true,
        CdpError::Chrome(e) => message_means_gone(&e.message),
        CdpError::ChromeMessage(m) => message_means_gone(m),
        _ => false,
    }
}

/// Explicit "the target is gone" wordings from the DevTools protocol.
fn message_means_gone(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    [
        "no target with given id",
        "no such target",
        "target closed",
        "target crashed",
        "session with given id not found",
        "not attached to an active page",
    ]
    .iter()
    .any(|needle| m.contains(needle))
}

/// Tabs whose URL is an empty placeholder: same pattern as server.py
/// `_BLANK_PAGE_RE`, `^(?:|about:blank/?|(?:edge|chrome)://(?:newtab|new-tab-page)/?(?:[?#].*)?|chrome-search://local-ntp/.*)$`
/// (case-insensitive). Covers Edge's new-tab page, which a fresh profile opens at startup.
pub fn is_blank_url(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    if u.is_empty() || u == "about:blank" || u == "about:blank/" {
        return true;
    }
    for scheme in ["edge://", "chrome://"] {
        if let Some(rest) = u.strip_prefix(scheme) {
            let end = rest.find(['?', '#']).unwrap_or(rest.len());
            if matches!(&rest[..end], "newtab" | "newtab/" | "new-tab-page" | "new-tab-page/") {
                return true;
            }
        }
    }
    u.starts_with("chrome-search://local-ntp/")
}

fn spawn_pump(mut handler: Handler) -> JoinHandle<()> {
    tokio::spawn(async move { while handler.next().await.is_some() {} })
}

/// Message returned when a call omits `session_id` and there is no default session.
pub const NO_ACTIVE_SESSION: &str = "No active browser session found. Please call open_session first.";

/// Response for closing a session that does not exist.
pub fn not_found(session_id: Option<String>) -> Value {
    json!({
        "status": "not_found",
        "session_id": session_id,
        "message": "Session not found or already closed.",
    })
}

impl BrowserManager {
    pub fn new() -> Self {
        Self {
            lifecycle: Mutex::new(()),
            state: Mutex::new(ManagerState {
                profile_mode: "none".to_string(),
                ..Default::default()
            }),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap_or_default(),
        }
    }

    /// Returns a snapshot of sessions and profile state.
    pub async fn status(&self) -> Status {
        let st = self.state.lock().await;
        Status {
            sessions: st.sessions.values().cloned().collect(),
            default_session_id: st.default_session_id.clone(),
            profile_mode: st.profile_mode.clone(),
            profile_dir: st.profile_dir.clone(),
            headless: st.headless,
        }
    }

    /// Opens (or re-uses) a session; the tab is navigated to about:blank.
    pub async fn open_session(
        &self,
        session_id: Option<&str>,
        headless: Option<bool>,
    ) -> Result<Arc<Session>, String> {
        let requested = session_id.filter(|s| !s.trim().is_empty());
        if let Some(id) = requested {
            if !is_valid_session_id(id) {
                return Err(format!(
                    "Invalid session id '{id}': use 1-128 characters from A-Z a-z 0-9 _ . - \
                     (not '.' or '..')."
                ));
            }
        }
        let headless = headless.unwrap_or_else(default_headless);

        let _life = self.lifecycle.lock().await;
        let browser = self.ensure_browser(headless).await?;

        let sid = match requested {
            Some(s) => s.to_string(),
            None => {
                let st = self.state.lock().await;
                if st.sessions.is_empty() && st.default_session_id.is_none() {
                    "default".to_string()
                } else {
                    let hex = uuid::Uuid::new_v4().simple().to_string();
                    format!("session_{}", &hex[..8])
                }
            }
        };

        // Existing live session: send it back to about:blank and reuse it.
        let existing = self.state.lock().await.sessions.get(&sid).cloned();
        if let Some(sess) = existing {
            if !sess.is_closed().await {
                sess.page
                    .goto("about:blank")
                    .await
                    .map_err(|e| format!("navigate to about:blank failed: {e}"))?;
                self.state.lock().await.default_session_id = Some(sid);
                return Ok(sess);
            }
            self.state.lock().await.sessions.shift_remove(&sid);
        }

        let (mode, owned) = {
            let st = self.state.lock().await;
            let owned: Vec<TargetId> =
                st.sessions.values().map(|s| s.page.target_id().clone()).collect();
            (st.profile_mode.clone(), owned)
        };

        // Reuse a blank placeholder tab instead of opening another beside it.
        // Never in cdp_attached mode: those are the user's own tabs.
        let mut page: Option<Page> = None;
        if mode != "cdp_attached" {
            let spare: Vec<TargetId> = list_page_targets(&browser)
                .await
                .into_iter()
                .filter(|t| !owned.contains(&t.target_id) && is_blank_url(&t.url))
                .map(|t| t.target_id)
                .collect();
            let mut attached = Vec::new();
            for tid in spare {
                // The handler learns about a startup tab a moment after the
                // target appears, so retry briefly before giving up on it.
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                loop {
                    if let Ok(p) = browser.get_page(tid.clone()).await {
                        attached.push(p);
                        break;
                    }
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
            let mut attached = attached.into_iter();
            page = attached.next();
            for extra in attached {
                let _ = tokio::time::timeout(Duration::from_secs(5), extra.close()).await;
            }
        }
        let page = match page {
            Some(p) => p,
            None => browser
                .new_page("about:blank")
                .await
                .map_err(|e| format!("new_page failed: {e}"))?,
        };

        if page.url().await.ok().flatten().as_deref() != Some("about:blank") {
            page.goto("about:blank")
                .await
                .map_err(|e| format!("navigate to about:blank failed: {e}"))?;
        }

        let session = Session::create(&sid, page).await?;
        let mut st = self.state.lock().await;
        st.sessions.insert(sid.clone(), session.clone());
        st.default_session_id = Some(sid);
        Ok(session)
    }

    /// True when `session_id` is registered and still the same tab (`uid`).
    pub async fn has_session(&self, session_id: &str, uid: u64) -> bool {
        self.state
            .lock()
            .await
            .sessions
            .get(session_id)
            .is_some_and(|s| s.uid == uid)
    }

    /// The running browser handle, if one is up (used by diagnostics and tests).
    pub async fn browser(&self) -> Option<Arc<Browser>> {
        self.state.lock().await.browser.clone()
    }

    /// Returns the requested session or the shared default session (the one
    /// most recently opened). Connection-aware callers resolve their own
    /// default first (see `tools::ConnectionDefault`) and pass it explicitly.
    pub async fn get_session(&self, session_id: Option<&str>) -> Result<Arc<Session>, String> {
        let (target, sess, ids) = {
            let st = self.state.lock().await;
            let target = match session_id.filter(|s| !s.is_empty()) {
                Some(s) => s.to_string(),
                None => st
                    .default_session_id
                    .clone()
                    .ok_or_else(|| NO_ACTIVE_SESSION.to_string())?,
            };
            let sess = st.sessions.get(&target).cloned();
            let ids: Vec<String> = st.sessions.keys().cloned().collect();
            (target, sess, ids)
        };
        let sess = sess.ok_or_else(|| {
            let listed: Vec<String> = ids.iter().map(|i| format!("'{i}'")).collect();
            format!(
                "Session '{target}' not found. Available sessions: [{}]",
                listed.join(", ")
            )
        })?;
        if sess.is_closed().await {
            let mut st = self.state.lock().await;
            st.sessions.shift_remove(&target);
            if st.default_session_id.as_deref() == Some(target.as_str()) {
                st.default_session_id = st.sessions.keys().next().cloned();
            }
            return Err(format!(
                "The browser page for session '{target}' was closed. Please call open_session to start a new session."
            ));
        }
        Ok(sess)
    }

    /// Closes one session's tab; shuts the browser down when none remain.
    pub async fn close_session(&self, session_id: Option<&str>) -> Value {
        let _life = self.lifecycle.lock().await;
        let mut st = self.state.lock().await;
        let target = match session_id.filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None => match st.default_session_id.clone() {
                Some(d) => d,
                None => return not_found(None),
            },
        };
        let session = match st.sessions.shift_remove(&target) {
            Some(s) => s,
            None => return not_found(Some(target)),
        };
        if st.default_session_id.as_deref() == Some(target.as_str()) {
            st.default_session_id = st.sessions.keys().next().cloned();
        }

        let mut browser_to_close: Option<Arc<Browser>> = None;
        let mut pump_to_stop: Option<JoinHandle<()>> = None;
        if st.sessions.is_empty() && st.browser.is_some() {
            let attached = st.profile_mode == "cdp_attached";
            let browser = st.browser.take();
            pump_to_stop = st.pump.take();
            st.headless = None;
            if !attached {
                if let Some(d) = st.profile_dir.as_deref() {
                    release_profile_dir(Path::new(d));
                }
                browser_to_close = browser.clone();
            }
            // Attached: drop our handle only (the user's browser keeps running).
        }
        let remaining: Vec<String> = st.sessions.keys().cloned().collect();
        let default_now = st.default_session_id.clone();
        drop(st);

        let _ = session.page.clone().close().await;
        if let Some(b) = browser_to_close {
            let _ = b.execute(CloseParams::default()).await;
        }
        if let Some(p) = pump_to_stop {
            p.abort();
        }

        json!({
            "status": "closed",
            "session_id": target,
            "remaining_sessions": remaining,
            "default_session_id": default_now,
        })
    }

    /// Makes sure a live browser exists and returns it. Caller holds `lifecycle`,
    /// which serializes launches. The state lock is taken only for the short
    /// reads and writes below and never held across an await, so status and
    /// session lookups for other sessions keep working during a slow launch.
    async fn ensure_browser(&self, headless: bool) -> Result<Arc<Browser>, String> {
        let current = self.state.lock().await.browser.clone();
        if let Some(b) = current {
            if tokio::time::timeout(Duration::from_secs(5), b.version()).await.map(|r| r.is_ok()).unwrap_or(false) {
                return Ok(b);
            }
            // The browser was closed out from under us: forget it and relaunch.
            let mut st = self.state.lock().await;
            if let Some(d) = st.profile_dir.as_deref() {
                release_profile_dir(Path::new(d));
            }
            st.browser = None;
            if let Some(p) = st.pump.take() {
                p.abort();
            }
            st.headless = None;
        }

        // Attempt 1: attach to an already-running Edge started with --remote-debugging-port.
        if let Some(ws) = self.cdp_websocket_url(&cdp_endpoint()).await {
            match Browser::connect(ws).await {
                Ok((browser, handler)) => {
                    let browser = Arc::new(browser);
                    let mut st = self.state.lock().await;
                    st.pump = Some(spawn_pump(handler));
                    st.browser = Some(browser.clone());
                    st.profile_mode = "cdp_attached".into();
                    st.profile_dir = None;
                    st.headless = Some(false);
                    return Ok(browser);
                }
                Err(_) => {}
            }
        }

        let user_data = edge_user_data_dir();
        let exe = edge_executable().ok_or_else(|| {
            "Microsoft Edge (msedge.exe) was not found; set MCP_EDGE_EXE to its path.".to_string()
        })?;

        // Attempt 2: launch on the real profile, unless a running Edge owns it.
        let direct = if profile_busy(&user_data) {
            Err("Edge profile is in use by a running browser".to_string())
        } else {
            launch_edge(&exe, &user_data, headless).await
        };
        let (browser, handler, mode, dir) = match direct {
            Ok((b, h)) => {
                claim_profile_dir(&user_data);
                (b, h, "direct_edge_profile", user_data.clone())
            }
            Err(direct_err) => {
                // Attempt 3: clone the profile into a slot nothing owns. A slot
                // can look free yet still belong to a running Edge, so a failed
                // launch moves on to the next slot.
                let base = profile_clone_dir();
                let mut last_err = direct_err;
                let mut launched = None;
                for index in 1..=CLONE_SLOTS {
                    let candidate = clone_slot(&base, index);
                    if profile_busy(&candidate) {
                        continue;
                    }
                    let (src, dst) = (user_data.clone(), candidate.clone());
                    tokio::task::spawn_blocking(move || {
                        let _stats = clone_edge_profile(&src, &dst);
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                    match launch_edge(&exe, &candidate, headless).await {
                        Ok((b, h)) => {
                            launched = Some((b, h, candidate));
                            break;
                        }
                        Err(e) => last_err = e,
                    }
                }
                let (b, h, dir) = launched.ok_or_else(|| {
                    format!("No Edge profile copy could be started: {last_err}")
                })?;
                claim_profile_dir(&dir);
                (b, h, "cloned_edge_profile", dir)
            }
        };
        let browser = Arc::new(browser);
        let mut st = self.state.lock().await;
        st.pump = Some(spawn_pump(handler));
        st.browser = Some(browser.clone());
        st.profile_mode = mode.into();
        st.profile_dir = Some(dir.display().to_string());
        st.headless = Some(headless);
        Ok(browser)
    }

    /// Resolves the CDP websocket URL of a running browser, or None.
    async fn cdp_websocket_url(&self, endpoint: &str) -> Option<String> {
        let endpoint = endpoint.trim();
        if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
            return Some(endpoint.to_string());
        }
        let url = if endpoint.ends_with("/json/version") {
            endpoint.to_string()
        } else {
            format!("{}/json/version", endpoint.trim_end_matches('/'))
        };
        let resp = self.http.get(url).send().await.ok()?;
        let body: Value = resp.json().await.ok()?;
        body.get("webSocketDebuggerUrl")?.as_str().map(str::to_string)
    }
}

/// Page targets Edge reports, from the CDP target list (no tab has to be
/// attached first). Empty when the browser does not answer in time.
async fn list_page_targets(browser: &Browser) -> Vec<TargetInfo> {
    match tokio::time::timeout(Duration::from_secs(5), browser.execute(GetTargetsParams::default()))
        .await
    {
        Ok(Ok(resp)) => resp
            .result
            .target_infos
            .into_iter()
            .filter(|t| t.r#type == "page")
            .collect(),
        _ => Vec::new(),
    }
}

/// Launches msedge on `user_data` with chromiumoxide's standard argument set
/// (the same kind of defaults Playwright applies) plus the profile selection.
async fn launch_edge(
    exe: &Path,
    user_data: &Path,
    headless: bool,
) -> Result<(Browser, Handler), String> {
    let builder = BrowserConfig::builder()
        .chrome_executable(exe)
        .user_data_dir(user_data)
        .arg("--profile-directory=Default");
    let builder = if headless {
        builder.new_headless_mode()
    } else {
        builder.with_head()
    };
    let config = builder.build()?;
    let (browser, handler) = Browser::launch(config).await.map_err(|e| e.to_string())?;
    // Edge opens its startup tab a moment after the DevTools endpoint is up.
    // Wait for it so the first session reuses it instead of adding a tab.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !list_page_targets(&browser).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok((browser, handler))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_tabs_are_blank() {
        for url in [
            "",
            "about:blank",
            "ABOUT:BLANK/",
            "edge://newtab/",
            "chrome://new-tab-page?x",
            "chrome-search://local-ntp/local-ntp.html",
        ] {
            assert!(is_blank_url(url), "{url} should be blank");
        }
    }

    #[test]
    fn real_pages_are_not_blank() {
        for url in [
            "https://ntp.msn.com/edge/ntp",
            "https://example.com/",
            "about:blankx",
            "edge://newtab/x",
            "edge://settings",
        ] {
            assert!(!is_blank_url(url), "{url} should not be blank");
        }
    }

    #[test]
    fn only_explicit_target_loss_counts_as_closed() {
        assert!(error_means_gone(&CdpError::NoResponse));
        assert!(error_means_gone(&CdpError::msg("No target with given id found")));
        assert!(error_means_gone(&CdpError::msg("Session with given id not found.")));
        assert!(!error_means_gone(&CdpError::Timeout));
        assert!(!error_means_gone(&CdpError::msg("Inspected target navigated or closed")));
        assert!(!error_means_gone(&CdpError::msg("Cannot find context with specified id")));
    }
}
