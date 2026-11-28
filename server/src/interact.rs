//! Interaction executor (port of `_execute_on_session` / `_execute_on_session_locked`
//! in server.py) plus the step language that replaces raw Playwright Python.
//!
//! Every program runs under the session's exec lock, gets a `step_NNN` folder,
//! and produces the same response dict as the Python version: page HTML and
//! network files, plus network counters.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chromiumoxide::cdp::browser_protocol::input::{
    DispatchKeyEventParams, DispatchKeyEventType, InsertTextParams,
};
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use chromiumoxide::keys;
use chromiumoxide::page::ScreenshotParams;
use chromiumoxide::Page;
use rmcp::schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::browser::Session;
use crate::capture::Record;
use crate::config::snippet_timeout;
use crate::snippets;

/// `wait_until` for goto.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WaitUntil {
    Load,
    Domcontentloaded,
    Networkidle,
}

/// `state` for wait_for_selector.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SelectorState {
    Attached,
    Detached,
    Visible,
    Hidden,
}

/// One step of an `interact` program, tagged by `"op"`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Step {
    /// Navigate the tab. Default wait_until: domcontentloaded; timeout 30000 ms.
    Goto {
        url: String,
        #[serde(default)]
        wait_until: Option<WaitUntil>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    /// Wait for a selector. Default state: visible; timeout 30000 ms.
    WaitForSelector {
        selector: String,
        #[serde(default)]
        timeout_ms: Option<u64>,
        #[serde(default)]
        state: Option<SelectorState>,
    },
    WaitMs {
        ms: u64,
    },
    Click {
        selector: String,
    },
    /// Sets the value of an input/textarea (or text of a contenteditable) and fires input/change.
    Fill {
        selector: String,
        value: String,
    },
    /// Clicks the element, then types the text at the focused caret.
    Type {
        selector: String,
        text: String,
    },
    /// Presses a key on the focused element, e.g. "Enter", "Tab", "a".
    Press {
        key: String,
    },
    /// Selects an <option> by value, label or text.
    Select {
        selector: String,
        value: String,
    },
    Hover {
        selector: String,
    },
    /// Scrolls the window vertically by `by_y` pixels.
    Scroll {
        by_y: i64,
    },
    /// Runs JavaScript in the page. `script` is an expression, or a function body
    /// (with `return`) when it is not a valid expression. `arg` is passed as `arg`.
    /// Result: the JSON-serialized return value.
    Evaluate {
        script: String,
        #[serde(default)]
        arg: Option<Value>,
    },
    /// Result: the page HTML.
    Content,
    /// Result: the page title.
    Title,
    /// Result: the page URL.
    Url,
    /// Result: innerText of the selector (or of the body when omitted).
    Text {
        #[serde(default)]
        selector: Option<String>,
    },
    /// Saves a full-page PNG into the step folder. Result: the file path.
    Screenshot {
        #[serde(default)]
        name: Option<String>,
    },
}

/// What to run on the session page.
pub enum Program {
    Steps(Vec<Step>),
    Snippet {
        site: String,
        name: String,
        params: Map<String, Value>,
    },
}

const WAIT_JS: &str = r#"(sel, state) => {
  const el = document.querySelector(sel);
  if (state === 'detached') return !el;
  if (state === 'attached') return !!el;
  let visible = false;
  if (el) {
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    visible = (r.width > 0 || r.height > 0) && st.visibility !== 'hidden' && st.display !== 'none';
  }
  return state === 'hidden' ? !visible : visible;
}"#;

const FILL_JS: &str = r#"(sel, value) => {
  const el = document.querySelector(sel);
  if (!el) throw new Error('No element matches selector: ' + sel);
  el.focus();
  if (el.isContentEditable) {
    el.textContent = value;
  } else {
    const desc = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el), 'value');
    if (desc && desc.set) desc.set.call(el, value); else el.value = value;
  }
  el.dispatchEvent(new Event('input', { bubbles: true }));
  el.dispatchEvent(new Event('change', { bubbles: true }));
  return true;
}"#;

const SELECT_JS: &str = r#"(sel, value) => {
  const el = document.querySelector(sel);
  if (!el) throw new Error('No element matches selector: ' + sel);
  if (el.tagName !== 'SELECT') throw new Error('Element is not a <select>: ' + sel);
  const opt = Array.from(el.options).find(o => o.value === value || o.label === value || o.text === value);
  if (!opt) throw new Error('No option matches: ' + value);
  el.value = opt.value;
  el.dispatchEvent(new Event('input', { bubbles: true }));
  el.dispatchEvent(new Event('change', { bubbles: true }));
  return opt.value;
}"#;

const TEXT_JS: &str = r#"(sel) => {
  const el = sel ? document.querySelector(sel) : document.body;
  if (!el) throw new Error('No element matches selector: ' + sel);
  return el.innerText;
}"#;

/// Evaluates an expression (awaiting promises) and returns its value.
async fn eval_expr(page: &Page, expression: String) -> Result<Value, String> {
    let params = EvaluateParams::builder()
        .expression(expression)
        .await_promise(true)
        .return_by_value(true)
        .build()
        .map_err(|e| e.to_string())?;
    let res = page.evaluate(params).await.map_err(|e| e.to_string())?;
    Ok(res.value().cloned().unwrap_or(Value::Null))
}

/// Calls a JS function source with JSON arguments.
async fn call_js(page: &Page, func: &str, args: &[Value]) -> Result<Value, String> {
    let args_src = args
        .iter()
        .map(|a| serde_json::to_string(a).unwrap_or_else(|_| "null".to_string()))
        .collect::<Vec<_>>()
        .join(", ");
    eval_expr(page, format!("({func})({args_src})")).await
}

/// Runs user JS: first as an expression, then as a function body if it does not parse.
async fn eval_script(page: &Page, script: &str, arg: Value) -> Result<Value, String> {
    let arg_json = serde_json::to_string(&arg).map_err(|e| e.to_string())?;
    let trimmed = script.trim().trim_end_matches(';');
    let expr_form = format!("(async (arg) => (\n{trimmed}\n))({arg_json})");
    match eval_expr(page, expr_form).await {
        Err(e) if e.contains("SyntaxError") => {
            let body_form = format!("(async (arg) => {{\n{script}\n}})({arg_json})");
            eval_expr(page, body_form).await
        }
        other => other,
    }
}

async fn wait_ready_state(page: &Page, want: WaitUntil, timeout: Duration) -> Result<(), String> {
    let start = Instant::now();
    // Give a just-issued navigation a moment to replace the old document.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut stable_since: Option<Instant> = None;
    loop {
        let state = eval_expr(page, "document.readyState".to_string())
            .await
            .unwrap_or(Value::Null);
        let state = state.as_str().unwrap_or("");
        let ok = match want {
            WaitUntil::Domcontentloaded => state != "loading" && !state.is_empty(),
            WaitUntil::Load | WaitUntil::Networkidle => state == "complete",
        };
        if ok {
            if want == WaitUntil::Networkidle {
                // Approximate network idle: complete and quiet for 500 ms.
                let since = *stable_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(500) {
                    return Ok(());
                }
            } else {
                return Ok(());
            }
        } else {
            stable_since = None;
        }
        if start.elapsed() >= timeout {
            return Err(format!(
                "Timeout {}ms waiting for navigation (wait_until: {:?})",
                timeout.as_millis(),
                want
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn press_key(page: &Page, key: &str) -> Result<(), String> {
    let def = keys::get_key_definition(key).ok_or_else(|| format!("Key not found: {key}"))?;
    let down_type = if def.text.is_some() || def.key.len() == 1 {
        DispatchKeyEventType::KeyDown
    } else {
        DispatchKeyEventType::RawKeyDown
    };
    let build = |t: DispatchKeyEventType| -> Result<DispatchKeyEventParams, String> {
        let mut b = DispatchKeyEventParams::builder()
            .r#type(t)
            .key(def.key)
            .code(def.code)
            .windows_virtual_key_code(def.key_code)
            .native_virtual_key_code(def.key_code);
        if let Some(txt) = def.text {
            b = b.text(txt);
        } else if def.key.len() == 1 {
            b = b.text(def.key);
        }
        b.build()
    };
    page.execute(build(down_type)?).await.map_err(|e| e.to_string())?;
    page.execute(build(DispatchKeyEventType::KeyUp)?)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn screenshot_file_name(name: Option<&str>) -> String {
    let raw = name.unwrap_or("screenshot");
    let clean: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .take(64)
        .collect();
    let clean = if clean.is_empty() { "screenshot".to_string() } else { clean };
    format!("{clean}.png")
}

async fn element(page: &Page, selector: &str) -> Result<chromiumoxide::Element, String> {
    page.find_element(selector)
        .await
        .map_err(|e| format!("No element matches selector '{selector}': {e}"))
}

/// Runs one step; returns its output (Null when the step has none).
async fn run_step(page: &Page, step_dir: &Path, step: Step) -> Result<Value, String> {
    match step {
        Step::Goto { url, wait_until, timeout_ms } => {
            page.goto(url.as_str())
                .await
                .map_err(|e| format!("goto '{url}' failed: {e}"))?;
            let want = wait_until.unwrap_or(WaitUntil::Domcontentloaded);
            let timeout = Duration::from_millis(timeout_ms.unwrap_or(30_000));
            wait_ready_state(page, want, timeout).await?;
            Ok(Value::Null)
        }
        Step::WaitForSelector { selector, timeout_ms, state } => {
            let state = state.unwrap_or(SelectorState::Visible);
            let state_str = match state {
                SelectorState::Attached => "attached",
                SelectorState::Detached => "detached",
                SelectorState::Visible => "visible",
                SelectorState::Hidden => "hidden",
            };
            let timeout = Duration::from_millis(timeout_ms.unwrap_or(30_000));
            let start = Instant::now();
            loop {
                let ok = call_js(page, WAIT_JS, &[json!(selector), json!(state_str)]).await?;
                if ok.as_bool() == Some(true) {
                    return Ok(Value::Null);
                }
                if start.elapsed() >= timeout {
                    return Err(format!(
                        "Timeout {}ms waiting for selector '{selector}' (state: {state_str})",
                        timeout.as_millis()
                    ));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        Step::WaitMs { ms } => {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            Ok(Value::Null)
        }
        Step::Click { selector } => {
            element(page, &selector).await?.click().await.map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }
        Step::Fill { selector, value } => {
            call_js(page, FILL_JS, &[json!(selector), json!(value)]).await?;
            Ok(Value::Null)
        }
        Step::Type { selector, text } => {
            let el = element(page, &selector).await?;
            el.click().await.map_err(|e| e.to_string())?;
            page.execute(InsertTextParams::new(text))
                .await
                .map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }
        Step::Press { key } => {
            press_key(page, &key).await?;
            Ok(Value::Null)
        }
        Step::Select { selector, value } => {
            call_js(page, SELECT_JS, &[json!(selector), json!(value)]).await
        }
        Step::Hover { selector } => {
            element(page, &selector).await?.hover().await.map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }
        Step::Scroll { by_y } => {
            call_js(
                page,
                "(dy) => { window.scrollBy(0, dy); return window.scrollY; }",
                &[json!(by_y)],
            )
            .await?;
            Ok(Value::Null)
        }
        Step::Evaluate { script, arg } => eval_script(page, &script, arg.unwrap_or(Value::Null)).await,
        Step::Content => page
            .content()
            .await
            .map(Value::String)
            .map_err(|e| format!("content failed: {e}")),
        Step::Title => Ok(Value::String(
            page.get_title().await.map_err(|e| e.to_string())?.unwrap_or_default(),
        )),
        Step::Url => Ok(Value::String(
            page.url().await.map_err(|e| e.to_string())?.unwrap_or_default(),
        )),
        Step::Text { selector } => {
            let sel = selector.map(Value::String).unwrap_or(Value::Null);
            call_js(page, TEXT_JS, &[sel]).await
        }
        Step::Screenshot { name } => {
            let path = step_dir.join(screenshot_file_name(name.as_deref()));
            let params = ScreenshotParams::builder().full_page(true).build();
            page.save_screenshot(params, &path)
                .await
                .map_err(|e| format!("screenshot failed: {e}"))?;
            Ok(Value::String(path.display().to_string()))
        }
    }
}

/// Runs steps in order. On failure, `results` holds the outputs of the steps
/// that completed before the failing one.
async fn run_steps(
    page: &Page,
    step_dir: &Path,
    steps: Vec<Step>,
    results: &mut Vec<Value>,
) -> Result<(), String> {
    for (i, step) in steps.into_iter().enumerate() {
        let out = run_step(page, step_dir, step)
            .await
            .map_err(|e| format!("step {} failed: {e}", i + 1))?;
        results.push(out);
    }
    Ok(())
}

/// Runs a program on `session` and returns the server.py-shaped response dict.
pub async fn execute(session: &Arc<Session>, program: Program) -> Value {
    let _guard = session.exec_lock.lock().await;
    let idx = session.interaction_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let step_dir = session.session_dir.join(format!("step_{idx:03}"));
    if let Err(e) = std::fs::create_dir_all(&step_dir) {
        return error_response(session, format!("cannot create {}: {e}", step_dir.display()));
    }

    let timeout = snippet_timeout();
    let mut results: Vec<Value> = Vec::new();
    let mut snippet_result: Option<Value> = None;
    let mut error: Option<String> = None;

    let is_steps = matches!(program, Program::Steps(_));
    match program {
        Program::Steps(steps) => {
            match tokio::time::timeout(
                timeout,
                run_steps(&session.page, &step_dir, steps, &mut results),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(e)) => error = Some(e),
                Err(_) => error = Some(format!("timed out after {}s", timeout.as_secs_f64())),
            }
        }
        Program::Snippet { site, name, params } => {
            match tokio::time::timeout(
                timeout,
                snippets::run_by_name(&session.page, &step_dir, &site, &name, &params),
            )
            .await
            {
                Ok(Ok(v)) => snippet_result = Some(v),
                Ok(Err(e)) => error = Some(e),
                Err(_) => error = Some(format!("timed out after {}s", timeout.as_secs_f64())),
            }
        }
    }
    // Steps: the outputs of the completed steps. Snippet: the snippet's value.
    let result = match snippet_result {
        Some(v) => v,
        None if is_steps => Value::Array(results.clone()),
        None => Value::Null,
    };

    // Give pending network responses and the DOM a brief moment to settle.
    if !session.is_closed().await {
        let _ = wait_ready_state(&session.page, WaitUntil::Domcontentloaded, Duration::from_secs(4)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    // 1. Page HTML, URL and title.
    let mut page_html = String::new();
    let mut page_url = "closed".to_string();
    let mut page_title = String::new();
    if !session.is_closed().await {
        // URL and title belong to any live page, so they are read even when the
        // HTML fetch below fails.
        page_url = session.page.url().await.ok().flatten().unwrap_or_default();
        page_title = tokio::time::timeout(Duration::from_secs(10), session.page.get_title())
            .await
            .ok()
            .and_then(|r| r.ok())
            .flatten()
            .unwrap_or_default();
        match tokio::time::timeout(Duration::from_secs(20), session.page.content()).await {
            Ok(Ok(html)) => page_html = html,
            Ok(Err(e)) => page_html = format!("<!-- Failed to retrieve page HTML: {e} -->"),
            Err(_) => page_html = "<!-- Failed to retrieve page HTML: timed out -->".to_string(),
        }
    }

    let html_file = step_dir.join("page.html");
    let _ = std::fs::write(&html_file, &page_html);
    let latest_html_file = session.session_dir.join("latest_page.html");
    let _ = std::fs::copy(&html_file, &latest_html_file);

    // 2. Network capture for this interaction.
    session.recorder.wait_bodies_settled(Duration::from_secs(5)).await;
    let records: Vec<Record> = session.recorder.records_for(idx);
    let requests_only: Vec<Value> = records
        .iter()
        .map(|r| serde_json::to_value(&r.request).unwrap_or(Value::Null))
        .collect();
    let responses_only: Vec<Value> = records
        .iter()
        .filter_map(|r| r.response.as_ref())
        .map(|resp| serde_json::to_value(resp).unwrap_or(Value::Null))
        .collect();
    let all_records: Vec<Value> = records
        .iter()
        .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
        .collect();

    let network_file = step_dir.join("network.json");
    let requests_file = step_dir.join("requests.json");
    let responses_file = step_dir.join("responses.json");
    let _ = std::fs::write(&network_file, pretty(&all_records));
    let _ = std::fs::write(&requests_file, pretty(&requests_only));
    let _ = std::fs::write(&responses_file, pretty(&responses_only));
    let latest_network_file = session.session_dir.join("latest_network.json");
    let _ = std::fs::copy(&network_file, &latest_network_file);

    let failed_requests = records.iter().filter(|r| r.error.is_some()).count();

    json!({
        "status": if error.is_some() { "error" } else { "success" },
        "session_id": session.session_id,
        "page_url": page_url,
        "page_title": page_title,
        "result": result,
        "stdout": "",
        "stderr": "",
        "error": error,
        "traceback": Value::Null,
        "blocked": Value::Null,
        "files": {
            "html_file": html_file.display().to_string(),
            "network_file": network_file.display().to_string(),
            "requests_file": requests_file.display().to_string(),
            "responses_file": responses_file.display().to_string(),
            "latest_html_file": latest_html_file.display().to_string(),
            "latest_network_file": latest_network_file.display().to_string(),
        },
        "network_summary": {
            "interaction_step": idx,
            "requests_captured": records.len(),
            "responses_captured": responses_only.len(),
            "failed_requests": failed_requests,
        },
    })
}

fn pretty(values: &[Value]) -> String {
    serde_json::to_string_pretty(&values).unwrap_or_else(|_| "[]".to_string())
}

fn error_response(session: &Session, message: String) -> Value {
    json!({
        "status": "error",
        "session_id": session.session_id,
        "page_url": "closed",
        "page_title": "",
        "result": Value::Null,
        "stdout": "",
        "stderr": "",
        "error": message,
        "traceback": Value::Null,
        "blocked": Value::Null,
    })
}
