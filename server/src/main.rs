//! mcp-search-server: Rust port of server.py (Microsoft Edge MCP server).
//!
//! Transports: stdio (default; prints nothing to stdout), streamable-http at
//! /mcp (`http` is an alias). `sse` is rejected: rmcp 3.x has no legacy SSE
//! server transport. Subcommands `diagnostic` and `setup` forward to the API
//! plugin CLI.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};

use mcp_search_server::browser::{self, BrowserManager};
use mcp_search_server::tools::{McpSearch, Shared};
use mcp_search_server::{api_plugin, config};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Transport {
    /// Local MCP clients that launch this process directly (default).
    Stdio,
    /// Legacy SSE endpoint. Not supported by this build; reported as an error.
    Sse,
    /// Streamable HTTP at /mcp.
    #[value(name = "streamable-http", alias = "http")]
    StreamableHttp,
}

#[derive(Debug, Parser)]
#[command(
    name = "mcp-search-server",
    about = "Microsoft Edge MCP server (Rust port of server.py)"
)]
struct Cli {
    /// Transport: stdio (default), streamable-http (alias: http). `sse` is not supported.
    #[arg(long, value_enum, default_value_t = Transport::Stdio)]
    transport: Transport,

    /// Host to bind for the HTTP transport.
    #[arg(long, default_value = config::DEFAULT_HOST)]
    host: String,

    /// Port to bind for the HTTP transport.
    #[arg(long, default_value_t = config::DEFAULT_PORT)]
    port: u16,

    /// Copy your Edge Default profile to a folder and exit (no server).
    #[arg(long)]
    copy_profile: bool,

    /// Destination folder for --copy-profile.
    #[arg(long)]
    profile_dest: Option<PathBuf>,

    /// Source Edge 'User Data' folder for --copy-profile.
    #[arg(long)]
    profile_src: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// API plugin diagnostics. Flags: --verbose --json --strict.
    Diagnostic {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// API setup wizard. With no arguments, lists the APIs.
    Setup {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

fn exit_code(code: i32) -> ExitCode {
    ExitCode::from(code.clamp(0, 255) as u8)
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Diagnostic { args }) => {
            return exit_code(api_plugin::cli::run_diagnostic(args));
        }
        Some(Command::Setup { args }) => {
            return exit_code(api_plugin::cli::run_setup(args));
        }
        None => {}
    }

    if cli.copy_profile {
        return exit_code(browser::profile::run_copy_profile(cli.profile_src, cli.profile_dest));
    }

    if cli.transport == Transport::Sse {
        eprintln!(
            "error: --transport sse is not supported by the Rust server: the rmcp 3.x SDK \
             has no legacy SSE server transport. Use --transport streamable-http (endpoint /mcp) \
             or the default stdio."
        );
        return ExitCode::from(2);
    }

    if let Err(e) = std::fs::create_dir_all(config::base_network_dir()) {
        eprintln!("warning: cannot create {}: {e}", config::base_network_dir().display());
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start the async runtime: {e}");
            return ExitCode::from(1);
        }
    };

    let shared = Arc::new(Shared {
        manager: BrowserManager::new(),
        api: api_plugin::load_state(),
    });

    let result = runtime.block_on(async {
        match cli.transport {
            Transport::Stdio => run_stdio(shared).await,
            _ => run_http(shared, &cli.host, cli.port).await,
        }
    });

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(1)
        }
    }
}

/// Serves MCP over stdin/stdout. Nothing else may write to stdout in this mode.
async fn run_stdio(shared: Arc<Shared>) -> anyhow::Result<()> {
    use rmcp::ServiceExt;
    let service = McpSearch::new(shared)
        .serve(rmcp::transport::io::stdio())
        .await
        .map_err(|e| anyhow::anyhow!("stdio handshake failed: {e}"))?;
    service.waiting().await?;
    Ok(())
}

/// Serves MCP over streamable HTTP at /mcp.
async fn run_http(shared: Arc<Shared>, host: &str, port: u16) -> anyhow::Result<()> {
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
    use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

    let factory_state = shared.clone();
    let service = StreamableHttpService::new(
        move || Ok(McpSearch::new(factory_state.clone())),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );
    let router = axum::Router::new().nest_service("/mcp", service);

    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| anyhow::anyhow!("cannot bind {addr}: {e}"))?;
    eprintln!("mcp-search-server: streamable HTTP on http://{addr}/mcp");
    axum::serve(listener, router).await?;
    Ok(())
}
