//! Sample client for the MCP Search browser server (Rust port of client.py).
//!
//! Preserves the active session across invocations, talks to the server over
//! streamable HTTP, and logs MCP interactions under the git-ignored `sessions/`
//! folder.

mod commands;
mod mcp;
mod store;

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, BufReader};

const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8152/mcp";

#[derive(Parser)]
#[command(
    name = "mcp-search-client",
    version,
    about = "Sample client for the MCP Search browser MCP server",
    long_about = "Sample client for the MCP Search browser MCP server.\n\
                  With no subcommand, starts the interactive REPL."
)]
struct Cli {
    /// Server MCP endpoint URL (streamable HTTP). Defaults to $MCP_SERVER_URL,
    /// then http://127.0.0.1:8152/mcp.
    #[arg(long, global = true, value_name = "URL")]
    server: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Open a browser session
    Open {
        /// Optional custom session id
        #[arg(long)]
        session_id: Option<String>,
        /// Run Edge in headless mode (default: server decides, headful).
        /// If both --headless and --headful are given, the last one wins.
        #[arg(long, overrides_with = "headful")]
        headless: bool,
        /// Run Edge in headful mode (default: server decides, headful).
        /// If both --headless and --headful are given, the last one wins.
        #[arg(long, overrides_with = "headless")]
        headful: bool,
    },
    /// Run steps on the session page: a JSON steps array, or bare text as one evaluate step
    Interact {
        /// JSON steps array, a single JSON step object, or plain text (evaluated as JS)
        code: Option<String>,
        /// Read the payload from this file instead
        #[arg(short = 'f', long, value_name = "FILE")]
        file: Option<PathBuf>,
        /// Explicit session ID to target
        #[arg(long)]
        session_id: Option<String>,
    },
    /// Close the active session
    Close {
        /// Session ID to close (defaults to active)
        #[arg(long)]
        session_id: Option<String>,
    },
    /// Check active sessions status
    Status,
    /// List available generic/research/product-search snippets
    Snippets,
    /// Run a snippet, e.g. action research web_search --param QUERY="open source"
    Action {
        /// Snippet site (common, research, bestbuy)
        site: String,
        /// Snippet name (see `snippets`)
        name: String,
        /// KEY=VALUE param (repeatable; VALUE is JSON-decoded when possible)
        #[arg(long = "param", value_name = "KEY=VALUE")]
        param: Vec<String>,
        /// Explicit session ID to target
        #[arg(long)]
        session_id: Option<String>,
    },
    /// Start an interactive session REPL
    Repl,
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("Error: {err:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    let server = cli
        .server
        .or_else(|| std::env::var("MCP_SERVER_URL").ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| DEFAULT_SERVER_URL.to_string());

    match cli.command {
        None | Some(Command::Repl) => repl(&server).await,
        Some(Command::Open {
            session_id,
            headless,
            headful,
        }) => {
            let headless = match (headless, headful) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            };
            commands::open(&server, session_id.as_deref(), headless).await
        }
        Some(Command::Interact {
            code,
            file,
            session_id,
        }) => {
            let payload = match (file, code.filter(|c| !c.is_empty())) {
                (Some(path), _) => {
                    let bytes = std::fs::read(&path)
                        .with_context(|| format!("reading {}", path.display()))?;
                    commands::decode_text(&bytes)
                        .map_err(anyhow::Error::msg)
                        .with_context(|| format!("decoding {}", path.display()))?
                }
                (None, Some(code)) => code,
                (None, None) => bail!("Please provide code or --file"),
            };
            commands::interact(&server, &payload, session_id.as_deref()).await
        }
        Some(Command::Close { session_id }) => {
            commands::close(&server, session_id.as_deref()).await
        }
        Some(Command::Status) => commands::status(&server).await,
        Some(Command::Snippets) => commands::snippets(&server).await,
        Some(Command::Action {
            site,
            name,
            param,
            session_id,
        }) => {
            let mut params = Map::<String, Value>::new();
            for raw in &param {
                let (key, value) = commands::parse_kv_param(raw).map_err(anyhow::Error::msg)?;
                params.insert(key, value);
            }
            commands::action(&server, &site, &name, params, session_id.as_deref()).await
        }
    }
}

/// Interactive console: each line is sent as steps (see `interact`).
async fn repl(server: &str) -> Result<()> {
    println!("{}", "=".repeat(60));
    println!("MCP Search Browser Interactive REPL");
    println!("Type a JSON steps array or plain JavaScript. Type 'exit' to quit.");
    println!("Type 'close' to close the active session and quit.");
    println!("{}", "=".repeat(60));

    if store::load_saved_session_id().is_none() {
        println!("No active session found. Opening session...");
        commands::open(server, None, None).await?;
    }

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        print!("\nplaywright> ");
        std::io::Write::flush(&mut std::io::stdout()).ok();

        let line = tokio::select! {
            read = lines.next_line() => match read? {
                Some(line) => line,
                None => break,
            },
            _ = tokio::signal::ctrl_c() => {
                println!("\nExiting REPL.");
                break;
            }
        };

        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match line.to_lowercase().as_str() {
            "exit" | "quit" => break,
            "close" => {
                commands::close(server, None).await?;
                break;
            }
            "status" => commands::status(server).await?,
            _ => commands::interact(server, line, None).await?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Cli, Command};
    use clap::Parser;

    /// Returns (headless, headful) as parsed by `open`.
    fn open_flags(args: &[&str]) -> (bool, bool) {
        let mut argv = vec!["mcp-search-client", "open"];
        argv.extend_from_slice(args);
        match Cli::try_parse_from(argv).expect("open should parse").command {
            Some(Command::Open { headless, headful, .. }) => (headless, headful),
            _ => panic!("expected the open subcommand"),
        }
    }

    #[test]
    fn last_of_headless_or_headful_wins() {
        // Matches client.py: the flag given last is the one that applies.
        assert_eq!(open_flags(&["--headless", "--headful"]), (false, true));
        assert_eq!(open_flags(&["--headful", "--headless"]), (true, false));
        assert_eq!(open_flags(&["--headless"]), (true, false));
        assert_eq!(open_flags(&["--headful"]), (false, true));
        assert_eq!(open_flags(&[]), (false, false));
    }
}
