//! Network capture for a session tab (port of Session._on_request /
//! _on_response / _on_request_failed in server.py).
//!
//! Playwright's request/response/requestfailed events are mapped onto CDP's
//! Network.requestWillBeSent / responseReceived / loadingFinished /
//! loadingFailed. Response bodies are fetched with Network.getResponseBody once
//! loadingFinished arrives, for document/xhr/fetch traffic only.
//!
//! All four event streams are merged into one task. chromiumoxide gives each
//! listener its own channel, so the relative arrival order of different event
//! types is not fully recoverable; the handlers below therefore accept events in
//! any order (a response before its request, a loadingFinished before the
//! response) without losing the record or the body.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chromiumoxide::cdp::browser_protocol::network::{
    EnableParams, EventLoadingFailed, EventLoadingFinished, EventRequestWillBeSent,
    EventResponseReceived, GetResponseBodyParams, PostDataEntry, Request as CdpRequest,
    RequestId, Response as CdpResponse,
};
use chromiumoxide::Page;
use futures::stream::{self, BoxStream};
use futures::StreamExt;
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::task::JoinHandle;

/// Bodies larger than this (in characters) are cut, as in server.py.
const MAX_BODY_CHARS: usize = 500_000;

/// One request/response pair (serialized exactly like the Python records).
#[derive(Debug, Clone, Serialize)]
pub struct Record {
    /// CDP request id (Python used id(req)).
    pub id: String,
    pub interaction_index: u64,
    pub url: String,
    pub method: String,
    pub resource_type: String,
    pub request: RequestInfo,
    pub response: Option<ResponseInfo>,
    pub error: Option<String>,
    pub duration_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestInfo {
    pub timestamp: f64,
    pub iso_time: String,
    pub headers: Map<String, Value>,
    pub post_data: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResponseInfo {
    pub timestamp: f64,
    pub iso_time: String,
    pub status: i64,
    pub status_text: String,
    pub headers: Map<String, Value>,
    pub content_type: String,
    pub body: Option<String>,
}

/// What to do with the body once the response finishes loading.
#[derive(Debug, Clone)]
enum BodyPlan {
    /// Body already decided (placeholder text, or none).
    Done,
    /// Fetch with Network.getResponseBody on loadingFinished.
    Fetch { content_type: String },
}

#[derive(Debug, Clone)]
struct Active {
    /// Index of the record that this request id fills in.
    index: usize,
    request_ts: f64,
    plan: BodyPlan,
    /// The requestWillBeSent event has been recorded.
    request_seen: bool,
    /// The responseReceived event has been recorded.
    response_seen: bool,
    /// loadingFinished has arrived (in either order relative to the response).
    finished: bool,
}

/// A body fetch that is due now.
struct FetchJob {
    index: usize,
    content_type: String,
    request_id: RequestId,
}

#[derive(Default)]
struct State {
    records: Vec<Record>,
    /// request id -> the record it fills in.
    active: HashMap<String, Active>,
    /// loadingFinished seen before any record existed for the request id.
    early_finished: HashSet<String>,
    /// loadingFailed seen before any record existed, applied when one is created.
    early_failed: HashMap<String, String>,
}

struct Shared {
    state: Mutex<State>,
    interaction: Arc<std::sync::atomic::AtomicU64>,
    pending_bodies: AtomicUsize,
}

/// One event from any of the four CDP streams, in the order the task sees them.
enum NetEvent {
    Request(Arc<EventRequestWillBeSent>),
    Response(Arc<EventResponseReceived>),
    Failed(Arc<EventLoadingFailed>),
    Finished(Arc<EventLoadingFinished>),
}

/// Records every request of one page. Dropping it stops the listener task.
pub struct NetworkRecorder {
    shared: Arc<Shared>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for NetworkRecorder {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn iso_now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
}

/// Header map with lower-cased names (Playwright's dict(headers) shape).
fn headers_map<T: Serialize>(headers: &T) -> Map<String, Value> {
    let mut out = Map::new();
    if let Ok(Value::Object(obj)) = serde_json::to_value(headers) {
        for (k, v) in obj {
            let v = match v {
                Value::String(s) => Value::String(s),
                other => Value::String(other.to_string()),
            };
            out.insert(k.to_lowercase(), v);
        }
    }
    out
}

/// CDP resource type as Playwright names it ("Document" -> "document").
fn type_name<T: Serialize>(t: &T) -> String {
    match serde_json::to_value(t) {
        Ok(Value::String(s)) => s.to_lowercase(),
        _ => "other".to_string(),
    }
}

/// POST body as text, or a placeholder for binary bodies (server.py behavior).
fn post_data_of(request: &CdpRequest) -> Option<String> {
    let entries: &[PostDataEntry] = request.post_data_entries.as_deref()?;
    let mut bytes: Vec<u8> = Vec::new();
    for entry in entries {
        if let Some(b64) = &entry.bytes {
            let s: String = b64.clone().into();
            match base64::Engine::decode(&base64::engine::general_purpose::STANDARD, s.as_bytes()) {
                Ok(raw) => bytes.extend_from_slice(&raw),
                Err(_) => return None,
            }
        }
    }
    if bytes.is_empty() {
        return None;
    }
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(e) => Some(format!("<binary body: {} bytes>", e.as_bytes().len())),
    }
}

fn header_lookup(headers: &Map<String, Value>, name: &str) -> String {
    headers
        .get(name)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// Mirrors the text-type check in server.py.
fn is_text_type(ct: &str) -> bool {
    let ct = ct.to_lowercase();
    ["text/", "json", "javascript", "xml", "html", "css", "svg", "csv"]
        .iter()
        .any(|t| ct.contains(t))
}

fn build_response(resp: &CdpResponse, now: f64) -> (ResponseInfo, Map<String, Value>) {
    let headers = headers_map(&resp.headers);
    let content_type = header_lookup(&headers, "content-type");
    let info = ResponseInfo {
        timestamp: now,
        iso_time: iso_now(),
        status: resp.status,
        status_text: resp.status_text.clone(),
        headers: headers.clone(),
        content_type,
        body: None,
    };
    (info, headers)
}

/// The fetch job for `rid`, if its response is recorded, its loading finished,
/// and its body still has to be fetched. Takes the plan so it runs only once.
fn take_due_fetch(st: &mut State, rid: &str, request_id: &RequestId) -> Option<FetchJob> {
    let active = st.active.get_mut(rid)?;
    if !(active.response_seen && active.finished) {
        return None;
    }
    match std::mem::replace(&mut active.plan, BodyPlan::Done) {
        BodyPlan::Fetch { content_type } => Some(FetchJob {
            index: active.index,
            content_type,
            request_id: request_id.clone(),
        }),
        BodyPlan::Done => None,
    }
}

impl Shared {
    fn interaction_index(&self) -> u64 {
        self.interaction.load(Ordering::SeqCst)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn on_request(&self, ev: &EventRequestWillBeSent) {
        let now = now_secs();
        let rid = ev.request_id.inner().to_string();
        let rtype = match &ev.r#type {
            Some(t) => type_name(t),
            None => "other".to_string(),
        };
        let mut guard = self.lock();
        let st = &mut *guard;

        // A redirect hop: the previous request's response is the redirect itself.
        if let Some(redirect) = &ev.redirect_response {
            if let Some(active) = st.active.remove(&rid) {
                let (info, _) = build_response(redirect, now);
                if let Some(rec) = st.records.get_mut(active.index) {
                    rec.duration_ms = Some(round2((now - active.request_ts) * 1000.0));
                    rec.response = Some(info);
                }
            }
        }

        let request = RequestInfo {
            timestamp: now,
            iso_time: iso_now(),
            headers: headers_map(&ev.request.headers),
            post_data: post_data_of(&ev.request),
        };

        // The response for this id arrived first and already has a record: fill it in.
        if let Some(active) = st.active.get_mut(&rid) {
            if !active.request_seen {
                active.request_seen = true;
                if let Some(rec) = st.records.get_mut(active.index) {
                    rec.url = ev.request.url.clone();
                    rec.method = ev.request.method.clone();
                    rec.resource_type = rtype;
                    rec.request = request;
                }
                return;
            }
        }

        let error = st.early_failed.remove(&rid);
        let finished = st.early_finished.remove(&rid);
        st.records.push(Record {
            id: rid.clone(),
            interaction_index: self.interaction_index(),
            url: ev.request.url.clone(),
            method: ev.request.method.clone(),
            resource_type: rtype,
            request,
            response: None,
            error,
            duration_ms: None,
        });
        let index = st.records.len() - 1;
        st.active.insert(
            rid,
            Active {
                index,
                request_ts: now,
                plan: BodyPlan::Done,
                request_seen: true,
                response_seen: false,
                finished,
            },
        );
    }

    fn on_response(&self, ev: &EventResponseReceived) -> Option<FetchJob> {
        let now = now_secs();
        let rid = ev.request_id.inner().to_string();
        let rtype = type_name(&ev.r#type);
        let (mut info, _) = build_response(&ev.response, now);

        // Body decision, same rules as server.py _on_response.
        let body_worthy = matches!(rtype.as_str(), "xhr" | "fetch" | "document");
        let status = info.status;
        let plan = if body_worthy && !matches!(status, 204 | 301 | 302 | 303 | 307 | 308) {
            if is_text_type(&info.content_type) {
                BodyPlan::Fetch { content_type: info.content_type.clone() }
            } else {
                info.body = Some(format!("<binary data: {}>", info.content_type));
                BodyPlan::Done
            }
        } else if !body_worthy {
            // Body bytes are not captured for script/style/image/... traffic.
            info.body = Some(format!("<body skipped: resource_type={rtype}>"));
            BodyPlan::Done
        } else {
            BodyPlan::Done
        };

        let mut guard = self.lock();
        let st = &mut *guard;
        let finished_early = st.early_finished.remove(&rid);
        if let Some(active) = st.active.get_mut(&rid) {
            let duration = round2((now - active.request_ts) * 1000.0);
            if let Some(rec) = st.records.get_mut(active.index) {
                rec.response = Some(info);
                rec.duration_ms = Some(duration);
            }
            active.plan = plan;
            active.response_seen = true;
            active.finished |= finished_early;
        } else {
            // Response without a matching request (server.py's fallback record).
            // The request event may still arrive and fill this record in.
            let error = st.early_failed.remove(&rid);
            st.records.push(Record {
                id: rid.clone(),
                interaction_index: self.interaction_index(),
                url: ev.response.url.clone(),
                method: "UNKNOWN".to_string(),
                resource_type: "unknown".to_string(),
                request: RequestInfo {
                    timestamp: now,
                    iso_time: iso_now(),
                    headers: Map::new(),
                    post_data: None,
                },
                response: Some(info),
                error,
                duration_ms: Some(0.0),
            });
            let index = st.records.len() - 1;
            st.active.insert(
                rid.clone(),
                Active {
                    index,
                    request_ts: now,
                    plan,
                    request_seen: false,
                    response_seen: true,
                    finished: finished_early,
                },
            );
        }
        take_due_fetch(st, &rid, &ev.request_id)
    }

    fn on_failed(&self, ev: &EventLoadingFailed) {
        let rid = ev.request_id.inner().to_string();
        let mut guard = self.lock();
        let st = &mut *guard;
        match st.active.get(&rid).map(|a| a.index) {
            Some(index) => {
                if let Some(rec) = st.records.get_mut(index) {
                    rec.error = Some(ev.error_text.clone());
                }
            }
            None => {
                st.early_failed.insert(rid, ev.error_text.clone());
            }
        }
    }

    fn on_finished(&self, ev: &EventLoadingFinished) -> Option<FetchJob> {
        let rid = ev.request_id.inner().to_string();
        let mut guard = self.lock();
        let st = &mut *guard;
        match st.active.get_mut(&rid) {
            Some(active) => active.finished = true,
            None => {
                // Nothing recorded yet: the response (and its record) comes later.
                st.early_finished.insert(rid);
                return None;
            }
        }
        take_due_fetch(st, &rid, &ev.request_id)
    }

    fn set_body(&self, index: usize, body: String) {
        let mut st = self.lock();
        if let Some(rec) = st.records.get_mut(index) {
            if let Some(resp) = rec.response.as_mut() {
                resp.body = Some(body);
            }
        }
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Body text as server.py stores it (truncated past 500K characters).
fn format_body(text: &str) -> String {
    if text.chars().count() > MAX_BODY_CHARS {
        let cut: String = text.chars().take(MAX_BODY_CHARS).collect();
        format!("{cut}\n...[truncated: size > 500KB]")
    } else {
        text.to_string()
    }
}

/// Starts the body fetch for `job` in its own task, so the event loop keeps moving.
fn spawn_body_fetch(shared: &Arc<Shared>, page: &Page, job: FetchJob) {
    shared.pending_bodies.fetch_add(1, Ordering::SeqCst);
    let s = shared.clone();
    let p = page.clone();
    tokio::spawn(async move {
        let body = match p.execute(GetResponseBodyParams::new(job.request_id.clone())).await {
            Ok(resp) if resp.result.base64_encoded => {
                format!("<binary data: {}>", job.content_type)
            }
            Ok(resp) => format_body(&resp.result.body),
            Err(e) => format!("<body unavailable: {e}>"),
        };
        s.set_body(job.index, body);
        s.pending_bodies.fetch_sub(1, Ordering::SeqCst);
    });
}

impl NetworkRecorder {
    /// Enables the Network domain on `page` and starts the single listener task
    /// that handles all four event kinds. `interaction` is the session's
    /// interaction counter (shared, read at each event).
    pub async fn start(
        page: &Page,
        interaction: Arc<std::sync::atomic::AtomicU64>,
    ) -> Result<Self, String> {
        page.execute(EnableParams::default())
            .await
            .map_err(|e| format!("Network.enable failed: {e}"))?;

        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            interaction,
            pending_bodies: AtomicUsize::new(0),
        });

        let requests = page
            .event_listener::<EventRequestWillBeSent>()
            .await
            .map_err(|e| e.to_string())?;
        let responses = page
            .event_listener::<EventResponseReceived>()
            .await
            .map_err(|e| e.to_string())?;
        let failed = page
            .event_listener::<EventLoadingFailed>()
            .await
            .map_err(|e| e.to_string())?;
        let finished = page
            .event_listener::<EventLoadingFinished>()
            .await
            .map_err(|e| e.to_string())?;

        let streams: Vec<BoxStream<'static, NetEvent>> = vec![
            requests.map(NetEvent::Request).boxed(),
            responses.map(NetEvent::Response).boxed(),
            failed.map(NetEvent::Failed).boxed(),
            finished.map(NetEvent::Finished).boxed(),
        ];
        let mut events = stream::select_all(streams);

        let s = shared.clone();
        let fetch_page = page.clone();
        let task = tokio::spawn(async move {
            while let Some(event) = events.next().await {
                match event {
                    NetEvent::Request(ev) => s.on_request(&ev),
                    NetEvent::Response(ev) => {
                        if let Some(job) = s.on_response(&ev) {
                            spawn_body_fetch(&s, &fetch_page, job);
                        }
                    }
                    NetEvent::Failed(ev) => s.on_failed(&ev),
                    NetEvent::Finished(ev) => {
                        if let Some(job) = s.on_finished(&ev) {
                            spawn_body_fetch(&s, &fetch_page, job);
                        }
                    }
                }
            }
        });

        Ok(Self { shared, tasks: vec![task] })
    }

    /// Records whose interaction_index equals `index`, in capture order.
    pub fn records_for(&self, index: u64) -> Vec<Record> {
        let st = self.shared.lock();
        st.records
            .iter()
            .filter(|r| r.interaction_index == index)
            .cloned()
            .collect()
    }

    /// Waits (bounded) until in-flight body fetches have finished.
    pub async fn wait_bodies_settled(&self, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        while self.shared.pending_bodies.load(Ordering::SeqCst) > 0
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
