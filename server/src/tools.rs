//! MCP tool surface (port of the @mcp.tool functions in server.py).
//!
//! Tool names and argument names match the Python server, except `interact`,
//! which takes `steps` (a JSON array of step objects) instead of Playwright code.
//! Every tool returns a structured JSON object; failures are reported as
//! `{"status": "error", "error": ...}` like the Python version.

use std::sync::Arc;

use rmcp::handler::server::router::tool::{ToolRoute, ToolRouter};
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResponse, CallToolResult, ErrorData, JsonObject, Tool};
use rmcp::schemars::JsonSchema;
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::api_plugin::{ApiClient, ApiPluginState, ApiToolDef};
use crate::artifacts;
use crate::browser::{not_found, BrowserManager, NO_ACTIVE_SESSION};
use crate::interact::{self, Program, Step};
use crate::snippets;

/// State shared by every MCP connection: one browser manager and the loaded API plugin.
pub struct Shared {
    pub manager: BrowserManager,
    pub api: ApiPluginState,
}

/// A session this connection opened. The uid tells it apart from a later session
/// that reuses the same id after this one was closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owned {
    pub id: String,
    pub uid: u64,
}

/// What a connection's calls target when they omit `session_id`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DefaultSession {
    /// The connection has not opened a session, and has not closed the shared
    /// default, so it falls back to the manager's shared default (see
    /// `BrowserManager`). This keeps a fresh client, such as one CLI process, able
    /// to pick up a tab another client opened.
    #[default]
    Shared,
    /// The connection owns its default: the sessions it opened and that are still
    /// open, oldest first; the last one is the default. Empty means none. An
    /// omitted `session_id` never reaches a tab this connection did not open,
    /// however many sessions other clients open, close or re-create.
    Own(Vec<Owned>),
}

/// How an omitted or explicit `session_id` resolves for one call.
#[derive(Debug, PartialEq, Eq)]
pub enum Pick {
    /// The caller named a session.
    Explicit(String),
    /// Use the manager's shared default.
    Shared,
    /// The connection's own default, to be checked for liveness.
    Own(Owned),
    /// The connection has no default.
    Nothing,
}

/// Per-connection default-session bookkeeping. One manager and one browser are
/// shared by every HTTP client, but each connection tracks its own default so
/// that two clients that both omit `session_id` do not steer the same tab.
/// Explicit session ids are unaffected and stay usable from any connection.
#[derive(Debug, Default)]
pub struct ConnectionDefault {
    state: std::sync::Mutex<DefaultSession>,
}

impl ConnectionDefault {
    fn lock(&self) -> std::sync::MutexGuard<'_, DefaultSession> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Current state (a snapshot).
    pub fn current(&self) -> DefaultSession {
        self.lock().clone()
    }

    /// Which session a call targets.
    pub fn pick(&self, explicit: Option<&str>) -> Pick {
        if let Some(id) = explicit.filter(|s| !s.is_empty()) {
            return Pick::Explicit(id.to_string());
        }
        match &*self.lock() {
            DefaultSession::Shared => Pick::Shared,
            DefaultSession::Own(list) => match list.last() {
                Some(own) => Pick::Own(own.clone()),
                None => Pick::Nothing,
            },
        }
    }

    /// This connection just opened (or re-opened) session `id`: it becomes the default.
    pub fn opened(&self, id: &str, uid: u64) {
        let mut state = self.lock();
        let mut list = match std::mem::take(&mut *state) {
            DefaultSession::Own(list) => list,
            DefaultSession::Shared => Vec::new(),
        };
        list.retain(|o| o.id != id);
        list.push(Owned { id: id.to_string(), uid });
        *state = DefaultSession::Own(list);
    }

    /// Session `id` is gone (closed here, closed by another client, or its tab died).
    /// A connection that owned it falls back to the newest session it still owns,
    /// or to none. `shared_default` is the manager's shared default from before the
    /// close: a connection that was following it has lost it too, and is left with
    /// none rather than inheriting whichever tab the manager picks next.
    pub fn closed(&self, id: &str, shared_default: Option<&str>) {
        let mut state = self.lock();
        match &mut *state {
            DefaultSession::Own(list) => list.retain(|o| o.id != id),
            DefaultSession::Shared => {
                if shared_default == Some(id) {
                    *state = DefaultSession::Own(Vec::new());
                }
            }
        }
    }

    /// The default to report to the client: its own, or `shared` while it follows that.
    pub fn effective(&self, shared: Option<&str>) -> Option<String> {
        match &*self.lock() {
            DefaultSession::Shared => shared.map(str::to_string),
            DefaultSession::Own(list) => list.last().map(|o| o.id.clone()),
        }
    }
}

/// The MCP handler. A new instance is built per connection (HTTP) or per process (stdio).
pub struct McpSearch {
    shared: Arc<Shared>,
    default: ConnectionDefault,
    tool_router: ToolRouter<Self>,
}

fn respond(value: Value) -> Result<CallToolResponse, ErrorData> {
    Ok(CallToolResult::structured(value).into())
}

fn error_value(message: impl Into<String>, session_id: Option<&str>) -> Value {
    json!({"status": "error", "error": message.into(), "session_id": session_id, "blocked": null})
}

// --- argument types -----------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
pub struct OpenSessionArgs {
    /// Optional session id; omitted = a generated id. The opened session becomes
    /// this connection's default. Pass your own id when several clients share the server.
    pub session_id: Option<String>,
    /// Run Edge headless. Default: MCP_HEADLESS env (false = visible window).
    pub headless: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SessionArgs {
    /// Session id; omitted = this connection's default session (the one it last opened).
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct InteractArgs {
    /// Session id; omitted = this connection's default session (the one it last opened).
    pub session_id: Option<String>,
    /// Steps run in order. Each has an "op": goto, wait_for_selector, wait_ms,
    /// click, fill, type, press, select, hover, scroll, evaluate, content,
    /// title, url, text, screenshot.
    pub steps: Vec<Step>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListArtifactsArgs {
    pub session_id: Option<String>,
    /// Show at most this many newest steps (default 50).
    pub max_steps: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RunSnippetArgs {
    /// Snippet site folder, e.g. "common", "research", "bestbuy".
    pub site: String,
    /// Snippet name, e.g. "navigate", "web_search".
    pub name: String,
    /// Parameters keyed by UPPER_SNAKE names shown by list_snippets.
    pub params: Option<Map<String, Value>>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BrowserNavigateArgs {
    pub url: String,
    /// Wait after navigation in ms (default 4000).
    pub wait_ms: Option<u64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PageTextArgs {
    /// Maximum characters returned (default 8000).
    pub max_chars: Option<u64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScrapeLinksArgs {
    /// Regex matched against anchor hrefs.
    pub pattern: String,
    /// Scroll iterations (default 8).
    pub max_scrolls: Option<u64>,
    /// Maximum links returned (default 200).
    pub max_links: Option<u64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BestbuySearchArgs {
    pub query: String,
    /// Default 20.
    pub max_results: Option<u64>,
    /// Default 3.
    pub max_pages: Option<u64>,
    /// Default true.
    pub include_sponsored: Option<bool>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BestbuyProductArgs {
    /// Best Buy SKU or product URL.
    pub sku: String,
    pub spec_keys: Option<Vec<String>>,
    /// Default 150.
    pub max_specs: Option<u64>,
    /// Default true.
    pub use_api: Option<bool>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BestbuyAvailabilityArgs {
    pub sku: String,
    /// Default "".
    pub zip_code: Option<String>,
    /// Default "".
    pub store_id: Option<String>,
    /// Default true.
    pub show_nearby: Option<bool>,
    /// Default false.
    pub include_raw: Option<bool>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BestbuyReviewsArgs {
    pub sku: String,
    /// Default 20.
    pub max_reviews: Option<u64>,
    /// Default 1.
    pub min_rating: Option<i64>,
    /// Default 5.
    pub max_rating: Option<i64>,
    /// MOST_RELEVANT | MOST_RECENT | MOST_HELPFUL | HIGHEST_RATED | LOWEST_RATED (default MOST_RELEVANT).
    pub sort: Option<String>,
    /// Also write the reviews to the step's artifacts folder (default false).
    pub save_json: Option<bool>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResearchSearchArgs {
    pub query: String,
    /// Default 10.
    pub max_results: Option<u64>,
    /// "bing" (default) or "duckduckgo".
    pub engine: Option<String>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResearchExtractArgs {
    /// Page to render; empty = current tab.
    pub url: Option<String>,
    /// Default 12000.
    pub max_chars: Option<u64>,
    /// Default 100.
    pub max_links: Option<u64>,
    pub keywords: Option<Vec<String>>,
    /// Default 2000.
    pub wait_ms: Option<u64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResearchDocumentsArgs {
    /// Page to scan; empty = current tab.
    pub url: Option<String>,
    /// Extensions without dots; omit for pdf, doc(x), ppt(x), xls(x), epub, zip.
    pub extensions: Option<Vec<String>>,
    /// Default 100.
    pub max_links: Option<u64>,
    /// Default 2000.
    pub wait_ms: Option<u64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResearchLinksArgs {
    /// Page to scan; empty = current tab.
    pub url: Option<String>,
    pub keywords: Option<Vec<String>>,
    /// Default 50.
    pub max_links: Option<u64>,
    /// Default false.
    pub same_site: Option<bool>,
    /// Default 2000.
    pub wait_ms: Option<u64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResearchDownloadArgs {
    pub url: String,
    /// Size cap in MB (default 50).
    pub max_mb: Option<f64>,
    /// Optional filename (sanitized).
    pub filename: Option<String>,
    /// Default 120000.
    pub timeout_ms: Option<u64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResearchBooksArgs {
    pub query: String,
    /// Default 10.
    pub limit: Option<u64>,
    /// Optional author filter.
    pub author: Option<String>,
    pub session_id: Option<String>,
}

// --- helpers ------------------------------------------------------------------

/// Input schema for every API plugin tool.
fn api_tool_schema() -> JsonObject {
    let schema = json!({
        "type": "object",
        "properties": {
            "method": {"type": "string", "description": "HTTP method (default GET; read-only methods unless the API allows more)."},
            "path": {"type": "string", "description": "Path appended to the API base URL.", "default": ""},
            "params": {"type": "object", "description": "Query-string parameters."},
            "body": {"type": "object", "description": "JSON request body."}
        }
    });
    schema.as_object().cloned().unwrap_or_default()
}

/// Route for one API plugin tool: calls ApiClient::request with the arguments.
fn api_route(def: &ApiToolDef) -> ToolRoute<McpSearch> {
    let tool = Tool::new(def.name.clone(), def.description.clone(), api_tool_schema());
    let client = def.client.clone();
    ToolRoute::new_dyn(tool, move |ctx: ToolCallContext<'_, McpSearch>| {
        let client = client.clone();
        let args = ctx.arguments.clone().unwrap_or_default();
        Box::pin(async move { api_call(&client, args).await })
    })
}

/// Name of a JSON value's type, for error messages (never the value itself).
fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Optional string argument. Absent or null gives None; any other type is an
/// error rather than being silently dropped.
fn string_arg(args: &JsonObject, key: &str) -> Result<Option<String>, ErrorData> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(ErrorData::invalid_params(
            format!("'{key}' must be a string, got {}", json_type_name(other)),
            None,
        )),
    }
}

/// Optional JSON-object argument (`params`, `body`). Absent or null gives None;
/// any other type is an error rather than being silently dropped.
fn object_arg(args: &JsonObject, key: &str) -> Result<Option<JsonObject>, ErrorData> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map.clone())),
        Some(other) => Err(ErrorData::invalid_params(
            format!("'{key}' must be a JSON object, got {}", json_type_name(other)),
            None,
        )),
    }
}

async fn api_call(client: &ApiClient, args: JsonObject) -> Result<CallToolResponse, ErrorData> {
    let method = string_arg(&args, "method")?.unwrap_or_else(|| "GET".to_string());
    let path = string_arg(&args, "path")?.unwrap_or_default();
    let params = object_arg(&args, "params")?;
    let body = object_arg(&args, "body")?;
    respond(client.request(&method, &path, params, body).await)
}

impl McpSearch {
    pub fn new(shared: Arc<Shared>) -> Self {
        let mut tool_router = Self::tool_router();
        for def in &shared.api.tools {
            tool_router.add_route(api_route(def));
        }
        Self {
            shared,
            default: ConnectionDefault::default(),
            tool_router,
        }
    }

    /// The `session_id` to hand to the browser manager for a call: the explicit id,
    /// this connection's newest session that is still open, or `None` to use the
    /// manager's shared default. Stale defaults (closed here, closed by another
    /// client, or an id since reused by a different tab) are dropped on the way.
    async fn target_for(&self, explicit: Option<&str>) -> Result<Option<String>, String> {
        loop {
            match self.default.pick(explicit) {
                Pick::Explicit(id) => return Ok(Some(id)),
                Pick::Shared => return Ok(None),
                Pick::Nothing => return Err(NO_ACTIVE_SESSION.to_string()),
                Pick::Own(own) => {
                    if self.shared.manager.has_session(&own.id, own.uid).await {
                        return Ok(Some(own.id));
                    }
                    self.default.closed(&own.id, None);
                }
            }
        }
    }

    /// Resolves `session_id` against this connection's default, then fetches the session.
    async fn session_for(
        &self,
        session_id: Option<&str>,
    ) -> Result<Arc<crate::browser::Session>, String> {
        let target = self.target_for(session_id).await?;
        self.shared.manager.get_session(target.as_deref()).await
    }

    /// run_snippet semantics shared by run_snippet and the site-action wrappers.
    async fn run_snippet_impl(
        &self,
        site: &str,
        name: &str,
        params: Map<String, Value>,
        session_id: Option<&str>,
    ) -> Value {
        if let Err(err) = snippets::validate(site, name, &params) {
            return json!({
                "status": "error",
                "error": err,
                "blocked": null,
                "snippet": {"site": site, "name": name},
            });
        }
        let session = match self.session_for(session_id).await {
            Ok(s) => s,
            Err(err) => return error_value(err, session_id),
        };
        let mut response = interact::execute(
            &session,
            Program::Snippet {
                site: site.to_string(),
                name: name.to_string(),
                params: params.clone(),
            },
        )
        .await;
        if let Some(obj) = response.as_object_mut() {
            obj.insert(
                "snippet".to_string(),
                json!({"site": site, "name": name, "params": params}),
            );
        }
        response
    }
}

fn opt_str(v: &Option<String>) -> String {
    v.clone().unwrap_or_default()
}

// --- tools --------------------------------------------------------------------

#[tool_router]
impl McpSearch {
    #[tool(description = "Opens a Microsoft Edge session (profile reuse: CDP attach, direct profile, or verified clone). The tab starts at about:blank.")]
    async fn open_session(
        &self,
        Parameters(args): Parameters<OpenSessionArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let m = &self.shared.manager;
        let session = match m.open_session(args.session_id.as_deref(), args.headless).await {
            Ok(s) => s,
            Err(err) => return respond(error_value(err, args.session_id.as_deref())),
        };
        self.default.opened(&session.session_id, session.uid);
        let st = m.status().await;
        let url = session.page.url().await.ok().flatten().unwrap_or_default();
        respond(json!({
            "status": "opened",
            "session_id": session.session_id,
            "url": url,
            "profile_mode": st.profile_mode,
            "profile_dir": st.profile_dir,
            "headless": st.headless,
            // The session this connection's calls use when they omit session_id.
            "is_default_session": true,
            "storage_dir": session.session_dir.display().to_string(),
        }))
    }

    #[tool(description = "Runs steps on the session page in order (see the step ops), captures page HTML and network traffic into %TEMP%/mcp-network/<session_id>/step_NNN/. Returns status, per-step results, page url/title, file paths and network counters.")]
    async fn interact(
        &self,
        Parameters(args): Parameters<InteractArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let session = match self.session_for(args.session_id.as_deref()).await {
            Ok(s) => s,
            Err(err) => return respond(error_value(err, args.session_id.as_deref())),
        };
        respond(interact::execute(&session, Program::Steps(args.steps)).await)
    }

    #[tool(description = "Closes the session's tab. When no sessions remain, the browser is shut down (attached browsers are only detached).")]
    async fn close_session(
        &self,
        Parameters(args): Parameters<SessionArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        // No id and no default of this connection's own: nothing to close.
        let Ok(target) = self.target_for(args.session_id.as_deref()).await else {
            return respond(not_found(None));
        };
        let shared_before = self.shared.manager.status().await.default_session_id;
        let mut out = self.shared.manager.close_session(target.as_deref()).await;
        if out["status"] == "closed" {
            if let Some(closed) = out["session_id"].as_str() {
                self.default.closed(closed, shared_before.as_deref());
            }
            let shared = out["default_session_id"].as_str().map(str::to_string);
            out["default_session_id"] = json!(self.default.effective(shared.as_deref()));
        }
        respond(out)
    }

    #[tool(description = "Lists active browser sessions with URL, interaction count and profile mode.")]
    async fn list_sessions(&self) -> Result<CallToolResponse, ErrorData> {
        let st = self.shared.manager.status().await;
        // This connection's default; the shared one while it has none of its own.
        let default_id = self.default.effective(st.default_session_id.as_deref());
        let mut active = Vec::new();
        for sess in &st.sessions {
            let is_closed = sess.is_closed().await;
            let url = if is_closed {
                "closed".to_string()
            } else {
                sess.page.url().await.ok().flatten().unwrap_or_default()
            };
            active.push(json!({
                "session_id": sess.session_id,
                "url": url,
                "is_closed": is_closed,
                "interaction_count": sess.interactions(),
                "is_default": default_id.as_deref() == Some(sess.session_id.as_str()),
                "storage_dir": sess.session_dir.display().to_string(),
            }));
        }
        respond(json!({
            "active_sessions": active,
            "default_session_id": default_id,
            "shared_default_session_id": st.default_session_id,
            "profile_mode": st.profile_mode,
            "headless": st.headless,
            "total_active": st.sessions.len(),
        }))
    }

    #[tool(description = "Lists a session's saved step folders (newest max_steps) with file names and sizes. Works for closed sessions whose folder still exists.")]
    async fn list_artifacts(
        &self,
        Parameters(args): Parameters<ListArtifactsArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let target = match self.target_for(args.session_id.as_deref()).await {
            Ok(t) => t,
            Err(err) => return respond(json!({"status": "error", "error": err, "session_id": null})),
        };
        respond(
            artifacts::list_artifacts(
                &self.shared.manager,
                target.as_deref(),
                args.max_steps.unwrap_or(50),
            )
            .await,
        )
    }

    #[tool(description = "Zips a session's artifact folder into %TEMP%/mcp-network/<session_id>_<timestamp>.zip.")]
    async fn export_artifacts(
        &self,
        Parameters(args): Parameters<SessionArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let target = match self.target_for(args.session_id.as_deref()).await {
            Ok(t) => t,
            Err(err) => return respond(json!({"status": "error", "error": err, "session_id": null})),
        };
        respond(artifacts::export_artifacts(&self.shared.manager, target.as_deref()).await)
    }

    #[tool(description = "Lists the reusable site-action snippets with their parameters and defaults.")]
    async fn list_snippets(&self) -> Result<CallToolResponse, ErrorData> {
        let items = snippets::list();
        let count = items.len();
        respond(json!({"snippets": items, "count": count}))
    }

    #[tool(description = "Runs a named site-action snippet (see list_snippets) on a session. Same shape as interact, plus a snippet block.")]
    async fn run_snippet(
        &self,
        Parameters(args): Parameters<RunSnippetArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = args.params.unwrap_or_default();
        respond(
            self.run_snippet_impl(&args.site, &args.name, params, args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Navigates the session page to a URL and returns url, title and visible text.")]
    async fn browser_navigate(
        &self,
        Parameters(args): Parameters<BrowserNavigateArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({"URL": args.url, "WAIT_MS": args.wait_ms.unwrap_or(4000)});
        respond(
            self.run_snippet_impl("common", "navigate", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Returns the current page's visible text (bounded by max_chars).")]
    async fn get_page_text(
        &self,
        Parameters(args): Parameters<PageTextArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({"MAX_CHARS": args.max_chars.unwrap_or(8000)});
        respond(
            self.run_snippet_impl("common", "page_text", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Collects anchor hrefs matching a regex while scrolling the current page.")]
    async fn scrape_links(
        &self,
        Parameters(args): Parameters<ScrapeLinksArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({
            "PATTERN": args.pattern,
            "MAX_SCROLLS": args.max_scrolls.unwrap_or(8),
            "MAX_LINKS": args.max_links.unwrap_or(200),
        });
        respond(
            self.run_snippet_impl("common", "scrape_links", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Search Best Buy and return product cards (name, sku, price, was price, rating, review count, url, sponsored flag); read-only.")]
    async fn bestbuy_search_products(
        &self,
        Parameters(args): Parameters<BestbuySearchArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({
            "QUERY": args.query,
            "MAX_RESULTS": args.max_results.unwrap_or(20),
            "MAX_PAGES": args.max_pages.unwrap_or(3),
            "INCLUDE_SPONSORED": args.include_sponsored.unwrap_or(true),
        });
        respond(
            self.run_snippet_impl("bestbuy", "search_products", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Read a Best Buy product page by SKU or URL: title, price, model, rating, JSON-LD, spec rows and availability text; read-only.")]
    async fn bestbuy_product_details(
        &self,
        Parameters(args): Parameters<BestbuyProductArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({
            "SKU": args.sku,
            "SPEC_KEYS": args.spec_keys.unwrap_or_default(),
            "MAX_SPECS": args.max_specs.unwrap_or(150),
            "USE_API": args.use_api.unwrap_or(true),
        });
        respond(
            self.run_snippet_impl("bestbuy", "product_details", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Check Best Buy shipping and store-pickup availability for a SKU via the page's read-only fulfillment endpoint (no cart, no store change).")]
    async fn bestbuy_check_availability(
        &self,
        Parameters(args): Parameters<BestbuyAvailabilityArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({
            "SKU": args.sku,
            "ZIP": opt_str(&args.zip_code),
            "STORE_ID": opt_str(&args.store_id),
            "SHOW_NEARBY": args.show_nearby.unwrap_or(true),
            "INCLUDE_RAW": args.include_raw.unwrap_or(false),
        });
        respond(
            self.run_snippet_impl("bestbuy", "check_availability", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Get Best Buy customer reviews for a SKU (rating, title, text, author, date), with star filter, sort and pagination; read-only.")]
    async fn bestbuy_get_reviews(
        &self,
        Parameters(args): Parameters<BestbuyReviewsArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({
            "SKU": args.sku,
            "MAX_REVIEWS": args.max_reviews.unwrap_or(20),
            "MIN_RATING": args.min_rating.unwrap_or(1),
            "MAX_RATING": args.max_rating.unwrap_or(5),
            "SORT": args.sort.unwrap_or_else(|| "MOST_RELEVANT".to_string()),
            "SAVE_JSON": args.save_json.unwrap_or(false),
        });
        respond(
            self.run_snippet_impl("bestbuy", "get_reviews", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Runs a web search in the browser (Bing or DuckDuckGo HTML) and returns title/url/snippet results; status 'blocked' on a challenge or consent wall.")]
    async fn research_web_search(
        &self,
        Parameters(args): Parameters<ResearchSearchArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({
            "QUERY": args.query,
            "MAX_RESULTS": args.max_results.unwrap_or(10),
            "ENGINE": args.engine.unwrap_or_else(|| "bing".to_string()),
        });
        respond(
            self.run_snippet_impl("research", "web_search", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Renders a page (or the current tab if url is empty) and returns title, headings outline, bounded main text, bounded links and optional keyword-matching sentences.")]
    async fn research_extract_page(
        &self,
        Parameters(args): Parameters<ResearchExtractArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({
            "URL": opt_str(&args.url),
            "MAX_CHARS": args.max_chars.unwrap_or(12000),
            "MAX_LINKS": args.max_links.unwrap_or(100),
            "KEYWORDS": args.keywords.unwrap_or_default(),
            "WAIT_MS": args.wait_ms.unwrap_or(2000),
        });
        respond(
            self.run_snippet_impl("research", "extract_page", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Lists document links (PDF, Office, EPUB, ZIP, ...) on a page as absolute URLs with link text, including embeds and URLs found in raw HTML.")]
    async fn research_find_documents(
        &self,
        Parameters(args): Parameters<ResearchDocumentsArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let mut params = json!({
            "URL": opt_str(&args.url),
            "MAX_LINKS": args.max_links.unwrap_or(100),
            "WAIT_MS": args.wait_ms.unwrap_or(2000),
        });
        if let Some(ext) = args.extensions {
            params["EXTENSIONS"] = json!(ext);
        }
        respond(
            self.run_snippet_impl("research", "find_documents", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Lists links on a page whose URL or text contains any of the given keywords, optionally same-site only. Empty keywords returns all links (bounded by max_links).")]
    async fn research_find_links(
        &self,
        Parameters(args): Parameters<ResearchLinksArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({
            "URL": opt_str(&args.url),
            "KEYWORDS": args.keywords.unwrap_or_default(),
            "MAX_LINKS": args.max_links.unwrap_or(50),
            "SAME_SITE": args.same_site.unwrap_or(false),
            "WAIT_MS": args.wait_ms.unwrap_or(2000),
        });
        respond(
            self.run_snippet_impl("research", "find_links", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Downloads an http(s) file into the current step's artifacts folder with a sanitized filename and size cap; returns path, size, content_type and sha256.")]
    async fn research_download_file(
        &self,
        Parameters(args): Parameters<ResearchDownloadArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({
            "URL": args.url,
            "MAX_MB": args.max_mb.unwrap_or(50.0),
            "FILENAME": opt_str(&args.filename),
            "TIMEOUT_MS": args.timeout_ms.unwrap_or(120_000),
        });
        respond(
            self.run_snippet_impl("research", "download_file", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Searches books via the public Open Library API and returns title, authors, year, publishers, ISBNs and links.")]
    async fn research_book_search(
        &self,
        Parameters(args): Parameters<ResearchBooksArgs>,
    ) -> Result<CallToolResponse, ErrorData> {
        let params = json!({
            "QUERY": args.query,
            "LIMIT": args.limit.unwrap_or(10),
            "AUTHOR": opt_str(&args.author),
        });
        respond(
            self.run_snippet_impl("research", "book_search", to_map(params), args.session_id.as_deref())
                .await,
        )
    }

    #[tool(description = "Status of the API plugin: which APIs are configured/available and why others are not.")]
    async fn api_plugin_status(&self) -> Result<CallToolResponse, ErrorData> {
        respond(self.shared.api.summary.clone())
    }
}

fn to_map(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

#[tool_handler(
    router = self.tool_router,
    name = "MCP Search Browser Controller",
    instructions = "MCP server that drives Microsoft Edge with the user profile, runs step programs (interact) and read-only research/product-search snippets, and records HTML and network traffic to %TEMP%/mcp-network."
)]
impl ServerHandler for McpSearch {}

#[cfg(test)]
mod tests {
    use super::*;

    fn own(id: &str, uid: u64) -> Owned {
        Owned { id: id.to_string(), uid }
    }

    #[test]
    fn explicit_id_always_wins() {
        let d = ConnectionDefault::default();
        assert_eq!(d.pick(Some("x")), Pick::Explicit("x".to_string()));
        d.opened("mine", 1);
        assert_eq!(d.pick(Some("x")), Pick::Explicit("x".to_string()));
        d.closed("mine", None);
        assert_eq!(d.pick(Some("x")), Pick::Explicit("x".to_string()));
    }

    #[test]
    fn fresh_connection_uses_the_shared_default() {
        let d = ConnectionDefault::default();
        assert_eq!(d.current(), DefaultSession::Shared);
        assert_eq!(d.pick(None), Pick::Shared);
        assert_eq!(d.pick(Some("")), Pick::Shared, "an empty id means omitted");
        assert_eq!(d.effective(Some("shared")), Some("shared".to_string()));
        assert_eq!(d.effective(None), None);
    }

    #[test]
    fn opening_makes_a_connection_default_that_ignores_other_clients() {
        let a = ConnectionDefault::default();
        let b = ConnectionDefault::default();
        a.opened("a", 1);
        b.opened("b", 2);
        assert_eq!(a.pick(None), Pick::Own(own("a", 1)));
        assert_eq!(b.pick(None), Pick::Own(own("b", 2)));
        // The shared default is whatever opened last; neither connection follows it.
        assert_eq!(a.effective(Some("b")), Some("a".to_string()));
        assert_eq!(b.effective(Some("a")), Some("b".to_string()));
        a.opened("a2", 3);
        assert_eq!(a.pick(None), Pick::Own(own("a2", 3)));
        assert_eq!(b.pick(None), Pick::Own(own("b", 2)));
    }

    #[test]
    fn closing_the_default_falls_back_to_a_session_it_still_owns() {
        let d = ConnectionDefault::default();
        d.opened("a", 1);
        d.opened("b", 2);
        d.closed("b", Some("b"));
        assert_eq!(d.pick(None), Pick::Own(own("a", 1)));
        // Closing the last one leaves none, never another client's tab.
        d.closed("a", Some("c"));
        assert_eq!(d.current(), DefaultSession::Own(vec![]));
        assert_eq!(d.pick(None), Pick::Nothing);
        assert_eq!(d.effective(Some("someone-elses")), None);
        d.opened("a3", 4);
        assert_eq!(d.pick(None), Pick::Own(own("a3", 4)));
    }

    #[test]
    fn closing_a_non_default_session_keeps_the_default() {
        let d = ConnectionDefault::default();
        d.opened("a", 1);
        d.opened("b", 2);
        d.closed("a", None);
        assert_eq!(d.pick(None), Pick::Own(own("b", 2)));
        d.closed("other", None);
        assert_eq!(d.pick(None), Pick::Own(own("b", 2)));
    }

    #[test]
    fn reopening_an_id_replaces_its_uid() {
        let d = ConnectionDefault::default();
        d.opened("x", 1);
        d.opened("y", 2);
        d.opened("x", 3);
        assert_eq!(d.pick(None), Pick::Own(own("x", 3)));
        d.closed("x", None);
        assert_eq!(d.pick(None), Pick::Own(own("y", 2)));
    }

    #[test]
    fn shared_connection_loses_the_shared_default_when_it_closes_it() {
        // Closing the shared default must not hand the connection whichever tab the
        // manager promotes next.
        let d = ConnectionDefault::default();
        d.closed("b", Some("b"));
        assert_eq!(d.pick(None), Pick::Nothing);
        // Closing some other session leaves a fresh connection on the shared default.
        let fresh = ConnectionDefault::default();
        fresh.closed("anything", Some("b"));
        assert_eq!(fresh.current(), DefaultSession::Shared);
    }
}
