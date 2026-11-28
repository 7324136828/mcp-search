//! `mcp-search-server diagnostic ...` and `mcp-search-server setup ...`.
//!
//! Ports of server/diagnostic.py and server/api_setup.py. Only environment
//! variable NAMES are ever printed, never their values. Secrets typed at the
//! setup prompt are read with echo off (Windows console) and written straight
//! to the destination; they are never echoed back.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Parser;
use serde_yaml::{Mapping, Value};

use super::config::{
    build_environment, default_env_file, load_config, py_str, py_truthy, process_environment,
    ApiConfig, ApiSpec, STATUS_AVAILABLE, STATUS_DISABLED, STATUS_INVALID,
    STATUS_MISSING_ENV,
};
use super::plugin::summarize;

/// Width of the setup guide's rules and text wrapping (Python WRAP = 78).
const WRAP: usize = 78;

/// Print one line to `out`, ignoring write errors (the terminal may be closed).
macro_rules! outln {
    ($out:expr) => {
        let _ = writeln!($out);
    };
    ($out:expr, $($arg:tt)*) => {
        let _ = writeln!($out, $($arg)*);
    };
}

#[derive(Parser, Debug)]
#[command(
    name = "diagnostic",
    no_binary_name = true,
    about = "Show which config.yaml APIs are available as MCP tools."
)]
struct DiagnosticArgs {
    /// Also show every environment variable and where it was found.
    #[arg(long, short)]
    verbose: bool,
    /// Machine-readable output.
    #[arg(long)]
    json: bool,
    /// Exit with code 1 if any API is unavailable.
    #[arg(long)]
    strict: bool,
    /// Path to config.yaml (default: server/config.yaml).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Path to the .env fallback file (default: server/.env).
    #[arg(long = "env-file")]
    env_file: Option<PathBuf>,
}

#[derive(Parser, Debug)]
#[command(
    name = "setup",
    no_binary_name = true,
    about = "Guide you through getting credentials for one API from config.yaml."
)]
struct SetupArgs {
    /// API name or alias (e.g. github, bestbuy). Omit to list the APIs.
    name: Option<String>,
    /// Path to config.yaml (default: server/config.yaml).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Where the .env fallback file lives (default: server/.env).
    #[arg(long = "env-file")]
    env_file: Option<PathBuf>,
    /// Do not offer to open the browser.
    #[arg(long = "no-open")]
    no_open: bool,
}

/// Parse a subcommand's trailing arguments. Err carries the exit code to return.
fn parse_args<T: Parser>(args: &[String]) -> Result<T, i32> {
    T::try_parse_from(args.iter().map(String::as_str)).map_err(|e| {
        let code = e.exit_code();
        let _ = e.print();
        code
    })
}

fn status_label(status: &str) -> &'static str {
    match status {
        STATUS_AVAILABLE => "AVAILABLE",
        STATUS_MISSING_ENV => "NOT AVAILABLE",
        STATUS_DISABLED => "DISABLED",
        _ => "INVALID CONFIG",
    }
}

fn render_row(cells: &[String], widths: &[usize]) -> String {
    let parts: Vec<String> = cells
        .iter()
        .zip(widths)
        .map(|(cell, width)| format!("{:<width$}", cell, width = *width))
        .collect();
    parts.join("  ").trim_end().to_string()
}

// --------------------------------------------------------------------------
// diagnostic
// --------------------------------------------------------------------------

/// `mcp-search-server diagnostic [--verbose] [--json] [--strict] [--config P] [--env-file P]`.
/// Returns the process exit code.
pub fn run_diagnostic(args: Vec<String>) -> i32 {
    let opts: DiagnosticArgs = match parse_args(&args) {
        Ok(opts) => opts,
        Err(code) => return code,
    };
    let env = opts
        .env_file
        .as_deref()
        .map(|path| build_environment(path, process_environment()));
    let config = match load_config(opts.config.as_deref(), env) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("ERROR: {error}");
            return 2;
        }
    };

    let summary = summarize(&config);
    let unavailable = summary["unavailable_count"].as_u64().unwrap_or(0);
    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).unwrap_or_default()
        );
        return if opts.strict && unavailable > 0 { 1 } else { 0 };
    }

    let stdout = io::stdout();
    let mut out = stdout.lock();
    outln!(out, "API plugin diagnostic  (config: {})", config.path.display());
    outln!(out);

    let headers: Vec<String> = ["API", "TOOL", "STATUS", "DETAIL"]
        .iter()
        .map(|h| h.to_string())
        .collect();
    let mut rows: Vec<Vec<String>> = Vec::new();
    for spec in config.apis.values() {
        let status = spec.status();
        let detail = match status {
            STATUS_AVAILABLE => {
                let mut detail = "all required variables set".to_string();
                if !spec.optional_missing.is_empty() {
                    detail.push_str(&format!(
                        " (optional unset: {})",
                        spec.optional_missing.join(", ")
                    ));
                }
                detail
            }
            STATUS_MISSING_ENV => format!("missing: {}", spec.missing_env.join(", ")),
            STATUS_DISABLED => "enabled: false in config.yaml".to_string(),
            _ => spec.errors.join("; "),
        };
        let tool = if spec.available() {
            spec.tool_name()
        } else {
            "-".to_string()
        };
        rows.push(vec![
            spec.name.clone(),
            tool,
            status_label(status).to_string(),
            detail,
        ]);
    }
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    outln!(out, "{}", render_row(&headers, &widths));
    let rule: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();
    outln!(out, "{}", render_row(&rule, &widths));
    for row in &rows {
        outln!(out, "{}", render_row(row, &widths));
    }

    let total = summary["total"].as_u64().unwrap_or(0);
    let count = summary["available_count"].as_u64().unwrap_or(0);
    outln!(out);
    outln!(out, "{count} of {total} API tools available.");

    if opts.verbose {
        outln!(out);
        outln!(out, "Environment variables (values are never shown):");
        for spec in config.apis.values() {
            outln!(out, "  {}", spec.name);
            for var in &spec.required_env {
                let source = config.env.source(var);
                let tag = if source.is_some() { "set" } else { "MISSING" };
                let suffix = source.map(|s| format!(" - from {s}")).unwrap_or_default();
                outln!(out, "    [{:>7}] {var} (required){suffix}", tag);
            }
            for var in &spec.optional_env_refs {
                let source = config.env.source(var);
                let tag = if source.is_some() { "set" } else { "unset" };
                let suffix = source.map(|s| format!(" - from {s}")).unwrap_or_default();
                outln!(out, "    [{:>7}] {var} (optional){suffix}", tag);
            }
        }
    }

    let fixable: Vec<&ApiSpec> = config
        .apis
        .values()
        .filter(|s| s.status() == STATUS_MISSING_ENV)
        .collect();
    if !fixable.is_empty() {
        let names: Vec<&str> = fixable.iter().map(|s| s.name.as_str()).collect();
        outln!(out);
        outln!(
            out,
            "To enable a missing API, run:  server.bat setup <name>   (names: {})",
            names.join(", ")
        );
        let mut aliases: Vec<String> = fixable
            .iter()
            .flat_map(|s| s.aliases.iter().cloned())
            .collect();
        aliases.sort();
        aliases.dedup();
        if !aliases.is_empty() {
            outln!(out, "Aliases also accepted: {}", aliases.join(", "));
        }
    }
    outln!(out, "Restart the MCP server after changing environment variables.");

    if opts.strict && unavailable > 0 {
        1
    } else {
        0
    }
}

// --------------------------------------------------------------------------
// setup
// --------------------------------------------------------------------------

/// `mcp-search-server setup [name] [--config P] [--env-file P] [--no-open]`.
/// With no name, lists the APIs. Returns the process exit code.
pub fn run_setup(args: Vec<String>) -> i32 {
    let opts: SetupArgs = match parse_args(&args) {
        Ok(opts) => opts,
        Err(code) => return code,
    };
    let env_file = opts
        .env_file
        .clone()
        .or_else(|| {
            std::env::var_os("MCP_API_ENV_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(default_env_file);
    let env = build_environment(&env_file, process_environment());
    let config = match load_config(opts.config.as_deref(), Some(env)) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("ERROR: {error}");
            return 2;
        }
    };

    let stdout = io::stdout();
    let mut out = stdout.lock();
    let name = match opts.name.as_deref() {
        Some(name) => name,
        None => {
            list_apis(&config, &mut out);
            return 0;
        }
    };
    let spec = match config.resolve(name) {
        Some(spec) => spec,
        None => {
            eprintln!("Unknown API '{name}'.");
            let hints = config.suggestions(name, 3);
            if !hints.is_empty() {
                eprintln!("Did you mean: {}?", hints.join(", "));
            }
            list_apis(&config, &mut out);
            return 1;
        }
    };
    let lowered = name.to_lowercase();
    if lowered != spec.name.to_lowercase() && !lowered.starts_with("api_") {
        outln!(out, "('{name}' uses the '{}' API.)", spec.name);
        outln!(out);
    }
    run_setup_for(spec, &config, &env_file, !opts.no_open, &mut out)
}

fn list_apis(config: &ApiConfig, out: &mut dyn Write) {
    outln!(out, "Usage: server.bat setup <name>");
    outln!(out);
    outln!(out, "Available names:");
    for spec in config.apis.values() {
        let alias = if spec.aliases.is_empty() {
            String::new()
        } else {
            format!("  (also: {})", spec.aliases.join(", "))
        };
        outln!(out, "  {:<12} {:<12}{}", spec.name, spec.status(), alias);
    }
    outln!(out);
    outln!(out, "Tip: run server.bat diagnostic to see exactly what is missing.");
}

/// Word-wrap `text` to WRAP columns with `indent` on every line (Python `_wrap`).
fn wrap(text: &str, indent: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut current = indent.to_string();
    for word in text.split_whitespace() {
        if current.chars().count() + word.chars().count() + 1 > WRAP && !current.trim().is_empty() {
            lines.push(current.trim_end().to_string());
            current = indent.to_string();
        }
        current.push_str(word);
        current.push(' ');
    }
    lines.push(current.trim_end().to_string());
    lines.join("\n")
}

fn setup_steps(spec: &ApiSpec) -> Vec<String> {
    match spec.setup.get("steps") {
        Some(Value::Sequence(seq)) => seq.iter().map(py_str).collect(),
        _ => Vec::new(),
    }
}

fn show_guide(spec: &ApiSpec, config: &ApiConfig, out: &mut dyn Write) {
    let rule = "=".repeat(WRAP);
    outln!(out, "{rule}");
    outln!(out, " {}  -  {}", spec.name, spec.description);
    outln!(out, "{rule}");
    if spec.verify {
        outln!(
            out,
            "{}",
            wrap(
                "Note: portal URLs and steps below were written from memory - if a page has \
                 moved, check the provider's developer documentation.",
                ""
            )
        );
        outln!(out);
    }
    let urls = spec.setup_urls();
    if !urls.is_empty() {
        outln!(out, "Where to go:");
        for (label, url) in &urls {
            outln!(out, "  - {label}");
            outln!(out, "    {url}");
        }
        outln!(out);
    }
    let steps = setup_steps(spec);
    if !steps.is_empty() {
        outln!(out, "Steps:");
        for (i, step) in steps.iter().enumerate() {
            let text = wrap(&format!("{}. {step}", i + 1), "  ");
            outln!(out, "{}", text.replace('\n', "\n     "));
        }
        outln!(out);
    }
    if !spec.notes.is_empty() {
        outln!(out, "Notes:");
        outln!(out, "{}", wrap(&spec.notes, "  "));
        outln!(out);
    }
    let help: Mapping = match spec.setup.get("env") {
        Some(Value::Mapping(m)) => m.clone(),
        _ => Mapping::new(),
    };
    outln!(out, "Environment variables:");
    let vars = spec
        .required_env
        .iter()
        .map(|v| (v, true))
        .chain(spec.optional_env_refs.iter().map(|v| (v, false)));
    for (var, required) in vars {
        let state = if config.env.is_set(var) {
            "set"
        } else if required {
            "MISSING"
        } else {
            "unset"
        };
        let kind = if required { "required" } else { "optional" };
        outln!(out, "  [{:>7}] {var} ({kind})", state);
        if let Some(text) = help.get(var.as_str()) {
            if py_truthy(text) {
                outln!(out, "{}", wrap(&py_str(text), "              "));
            }
        }
    }
    outln!(out);
}

/// Read one line from stdin. None at end of input.
fn read_line_raw() -> Option<String> {
    let mut line = String::new();
    match io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line),
    }
}

/// Prompt with a default that is used on an empty answer or end of input.
fn ask(out: &mut dyn Write, prompt: &str, default: &str) -> String {
    let _ = write!(out, "{prompt}");
    let _ = out.flush();
    match read_line_raw() {
        Some(line) => {
            let answer = line.trim();
            if answer.is_empty() {
                default.to_string()
            } else {
                answer.to_string()
            }
        }
        None => default.to_string(),
    }
}

fn is_secret_name(var: &str) -> bool {
    let upper = var.to_uppercase();
    ["TOKEN", "SECRET", "PASSWORD", "KEY"]
        .iter()
        .any(|hint| upper.contains(hint))
}

/// Read a secret line without echo where the platform allows it.
#[cfg(windows)]
fn read_hidden_line() -> Option<String> {
    mod console {
        use std::ffi::c_void;

        type Handle = *mut c_void;
        const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
        const ENABLE_ECHO_INPUT: u32 = 0x0004;

        extern "system" {
            fn GetStdHandle(n_std_handle: u32) -> Handle;
            fn GetConsoleMode(handle: Handle, mode: *mut u32) -> i32;
            fn SetConsoleMode(handle: Handle, mode: u32) -> i32;
        }

        /// Turn echo off on the console input, read a line, restore the mode.
        pub fn read_with_echo_off(read: impl FnOnce() -> Option<String>) -> Option<String> {
            // SAFETY: plain Win32 console calls on the process's own stdin handle.
            // A failed call just means there is no console to change.
            unsafe {
                let handle = GetStdHandle(STD_INPUT_HANDLE);
                let mut mode: u32 = 0;
                let have_mode = GetConsoleMode(handle, &mut mode) != 0;
                if have_mode {
                    SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT);
                }
                let line = read();
                if have_mode {
                    SetConsoleMode(handle, mode);
                }
                line
            }
        }
    }
    console::read_with_echo_off(read_line_raw)
}

#[cfg(not(windows))]
fn read_hidden_line() -> Option<String> {
    // No portable echo-off here; the value is read like any other line.
    read_line_raw()
}

fn ask_value(out: &mut dyn Write, var: &str) -> String {
    if is_secret_name(var) {
        let _ = write!(out, "  {var}: (hidden) ");
        let _ = out.flush();
        let line = read_hidden_line();
        outln!(out);
        line.map(|l| l.trim().to_string()).unwrap_or_default()
    } else {
        let _ = write!(out, "  {var}: ");
        let _ = out.flush();
        read_line_raw()
            .map(|l| l.trim().to_string())
            .unwrap_or_default()
    }
}

/// Ask for every variable the API needs; blank answers are skipped.
fn collect_values(spec: &ApiSpec, config: &ApiConfig, out: &mut dyn Write) -> Vec<(String, String)> {
    outln!(out, "Paste each value and press Enter. Press Enter alone to skip a variable.");
    let mut values: Vec<(String, String)> = Vec::new();
    let vars: Vec<&String> = spec
        .required_env
        .iter()
        .chain(spec.optional_env_refs.iter())
        .collect();
    for var in vars {
        if config.env.is_set(var) {
            let answer = ask(
                out,
                &format!("  {var} is already set - replace it? [y/N]: "),
                "n",
            )
            .to_lowercase();
            if answer != "y" && answer != "yes" {
                continue;
            }
        }
        let value = ask_value(out, var);
        if value.is_empty() {
            continue;
        }
        if value.contains('\r') || value.contains('\n') {
            outln!(out, "  Skipped {var}: value contains a line break.");
            continue;
        }
        values.push((var.clone(), value));
    }
    values
}

fn choose_destination(env_file: &Path, out: &mut dyn Write) -> String {
    let windows = cfg!(windows);
    outln!(out);
    outln!(out, "Where should these be saved?");
    if windows {
        outln!(out, "  1) Windows user environment variables (persistent; new programs only)");
    }
    outln!(
        out,
        "  2) {}  (plain text, git-ignored; used by the server immediately)",
        env_file.display()
    );
    outln!(out, "  3) Don't save - just show me how to set them myself");
    let default = if windows { "1" } else { "2" };
    let choice = ask(out, &format!("Choose [{default}]: "), default);
    if matches!(choice.as_str(), "1" | "2" | "3") {
        choice
    } else {
        default.to_string()
    }
}

fn open_in_browser(url: &str) -> bool {
    if !url.to_lowercase().starts_with("https://") {
        return false;
    }
    spawn_browser(url)
}

#[cfg(windows)]
fn spawn_browser(url: &str) -> bool {
    // explorer.exe takes the URL as a single argument: no shell parsing of '&'.
    Command::new("explorer.exe").arg(url).spawn().is_ok()
}

#[cfg(target_os = "macos")]
fn spawn_browser(url: &str) -> bool {
    Command::new("open").arg(url).spawn().is_ok()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn spawn_browser(url: &str) -> bool {
    Command::new("xdg-open").arg(url).spawn().is_ok()
}

fn quote_env_value(value: &str) -> String {
    format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

/// Insert or replace KEY="value" lines, keeping everything else untouched.
/// The file is replaced atomically (temp file in the same folder, then rename).
pub fn save_to_env_file(path: &Path, updates: &[(String, String)]) -> io::Result<()> {
    let existing = super::config::read_env_text(path)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let update_map: HashMap<&str, &str> = updates
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut written: HashSet<String> = HashSet::new();
    let mut kept: Vec<String> = Vec::new();
    for line in existing.lines() {
        let stripped = line.trim();
        let mut key = String::new();
        if !stripped.is_empty() && !stripped.starts_with('#') && stripped.contains('=') {
            let body = stripped
                .strip_prefix("export ")
                .map(str::trim_start)
                .unwrap_or(stripped);
            key = body
                .split_once('=')
                .map(|(k, _)| k.trim().to_string())
                .unwrap_or_default();
        }
        if let Some(value) = update_map.get(key.as_str()) {
            // First occurrence is replaced; later duplicates are dropped.
            if !written.contains(&key) {
                kept.push(format!("{key}={}", quote_env_value(value)));
                written.insert(key);
            }
            continue;
        }
        kept.push(line.to_string());
    }
    for (key, value) in updates {
        if !written.contains(key) {
            kept.push(format!("{key}={}", quote_env_value(value)));
            written.insert(key.clone());
        }
    }
    let mut text = kept.join("\n");
    text.push('\n');

    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(".env.{}.{}.tmp", std::process::id(), nanos));
    let result = write_and_rename(&tmp, path, text.as_bytes());
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_and_rename(tmp: &Path, dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, dest)
}

/// Persist one variable for the current Windows user. The value goes through
/// stdin, never the command line, so it does not show up in process listings.
#[cfg(windows)]
fn save_windows_user_env(updates: &[(String, String)]) -> Result<(), String> {
    for (name, value) in updates {
        let script = format!(
            "$v = New-Object IO.StreamReader([Console]::OpenStandardInput(), \
             [Text.Encoding]::UTF8).ReadToEnd(); \
             [Environment]::SetEnvironmentVariable('{name}', $v.TrimEnd([char]13, [char]10), 'User')"
        );
        let mut child = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script.as_str()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start PowerShell: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(value.as_bytes())
                .map_err(|e| format!("cannot send the value to PowerShell: {e}"))?;
        }
        let status = child.wait().map_err(|e| format!("PowerShell failed: {e}"))?;
        if !status.success() {
            return Err(format!("PowerShell exited with {status}"));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn save_windows_user_env(_updates: &[(String, String)]) -> Result<(), String> {
    Err("Windows user environment variables are only available on Windows".to_string())
}

/// Interactive setup for one API (or a non-interactive guide). Returns the exit code.
/// `out` receives all guide and prompt text.
pub fn run_setup_for(
    spec: &ApiSpec,
    config: &ApiConfig,
    env_file: &Path,
    open_browser: bool,
    out: &mut dyn Write,
) -> i32 {
    show_guide(spec, config, out);

    let status = spec.status();
    if status == STATUS_DISABLED {
        outln!(
            out,
            "'{}' is disabled in config.yaml (enabled: false). Enable it there first.",
            spec.name
        );
        return 1;
    }
    if status == STATUS_INVALID {
        outln!(out, "'{}' has an invalid configuration; fix config.yaml first:", spec.name);
        for error in &spec.errors {
            outln!(out, "  - {error}");
        }
        return 1;
    }

    if !io::stdin().is_terminal() {
        outln!(out, "(Not an interactive terminal: showing the guide only.)");
        return 0;
    }

    let urls = spec.setup_urls();
    if open_browser && !urls.is_empty() {
        let (label, url) = &urls[0];
        let answer = ask(
            out,
            &format!("Open '{label}' in your browser now? [Y/n]: "),
            "y",
        )
        .to_lowercase();
        if answer == "y" || answer == "yes" {
            if !open_in_browser(url) {
                outln!(out, "  Could not open a browser - use the URL above.");
            }
        }
        outln!(out);
    }

    let answer = ask(out, "Ready to enter the values you obtained? [Y/n]: ", "y").to_lowercase();
    if answer != "y" && answer != "yes" {
        outln!(out, "Run server.bat setup {} again when you have them.", spec.name);
        return 0;
    }

    let values = collect_values(spec, config, out);
    if values.is_empty() {
        outln!(out, "Nothing entered - nothing saved.");
        return 0;
    }

    let mut destination = choose_destination(env_file, out);
    if destination == "1" && cfg!(windows) {
        match save_windows_user_env(&values) {
            Ok(()) => {
                outln!(
                    out,
                    "Saved {} variable(s) to your Windows user environment.",
                    values.len()
                );
                outln!(
                    out,
                    "Open a NEW terminal (and restart the MCP server / its host app) to pick them up."
                );
            }
            Err(error) => {
                outln!(
                    out,
                    "Could not write the Windows environment ({error}); falling back to the .env file."
                );
                destination = "2".to_string();
            }
        }
    }
    if destination == "2" {
        match save_to_env_file(env_file, &values) {
            Ok(()) => {
                outln!(
                    out,
                    "Saved {} variable(s) to {}",
                    values.len(),
                    env_file.display()
                );
                outln!(out, "Keep this file private; it is listed in .gitignore.");
            }
            Err(error) => {
                outln!(out, "Could not write {}: {error}", env_file.display());
                return 1;
            }
        }
    } else if destination == "3" {
        outln!(out, "\nSet these variables yourself (values not shown):");
        for (var, _) in &values {
            outln!(out, "  PowerShell:  setx {var} \"<value>\"");
            outln!(out, "  cmd:         setx {var} \"<value>\"");
        }
        return 0;
    }

    // Re-check exactly as a fresh process would see things.
    let mut environ = process_environment();
    if destination == "1" {
        environ.extend(values.iter().cloned());
    }
    let shadowed: Vec<String> = if destination == "2" {
        values
            .iter()
            .filter(|(var, _)| config.env.source(var).as_deref() == Some("environment"))
            .map(|(var, _)| var.clone())
            .collect()
    } else {
        Vec::new()
    };
    let new_env = build_environment(env_file, environ);
    let refreshed = match load_config(Some(&config.path), Some(new_env)) {
        Ok(config) => config,
        Err(error) => {
            outln!(out, "ERROR: {error}");
            return 2;
        }
    };
    outln!(out);
    for var in &shadowed {
        outln!(
            out,
            "WARNING: {var} is already set in your Windows/process environment. That value takes"
        );
        outln!(
            out,
            "         precedence over the .env file, so the server will NOT use the one you just entered."
        );
        outln!(
            out,
            "         Remove it with:  [Environment]::SetEnvironmentVariable('{var}', $null, 'User')"
        );
        outln!(
            out,
            "         (then open a new terminal), or re-run setup and choose option 1."
        );
    }
    let Some(updated) = refreshed.apis.get(spec.name.as_str()) else {
        return 0;
    };
    let updated_status = updated.status();
    if updated_status == STATUS_AVAILABLE && shadowed.is_empty() {
        outln!(
            out,
            "OK: {} is now AVAILABLE as tool '{}'. Restart the MCP server to load it.",
            spec.name,
            updated.tool_name()
        );
    } else if updated_status == STATUS_AVAILABLE {
        outln!(
            out,
            "{} counts as available, but only through the older environment value (see warning).",
            spec.name
        );
    } else if updated_status == STATUS_MISSING_ENV {
        outln!(
            out,
            "{} is still NOT available. Missing: {}",
            spec.name,
            updated.missing_env.join(", ")
        );
        outln!(out, "Run server.bat setup {} again to enter the rest.", spec.name);
    } else {
        outln!(
            out,
            "{} is {updated_status}: {}",
            spec.name,
            updated.errors.join("; ")
        );
    }
    0
}
