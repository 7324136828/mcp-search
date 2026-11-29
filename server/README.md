# MCP Search Browser Server (Rust)

A Rust MCP server that controls Microsoft Edge over the Chrome DevTools Protocol. It covers browser control, generic page interaction, read-only web research, and read-only product-search workflows.

It is the Rust port of the earlier Python `server.py`. This README covers the Rust server only. The Python files are kept for reference.

It intentionally does not include social-platform, event-registration, resume-database, or other bulk or account-action tools. It does not include server-side challenge handling or detection-evasion browser arguments. Browser automation is left as Edge reports it. Sites that refuse automated browsers are not bypassed.

## Build and run

Build from the repository root with `build.bat` (Windows) or `./build.sh` (Git Bash, macOS, Linux). The binary is `server/target/release/mcp-search-server.exe` (no `.exe` on Unix). Requires Rust 1.88 or newer.

Run through the root launchers, which build the binary only when it is missing:

```powershell
.\server.bat                    # streamable HTTP on http://127.0.0.1:8152/mcp (default)
.\server.bat streamable-http    # same; aliases: http, streamable
.\server.bat stdio              # --transport stdio
```

To rebuild after changing `server/src`, run `build.bat`. `server.bat` does not detect a stale binary.

The binary itself defaults to stdio when run without arguments. The launcher defaults to streamable HTTP.

| `server.bat` form | Runs | Notes |
| --- | --- | --- |
| `server.bat` | `--transport streamable-http --host 127.0.0.1 --port 8152` | Default. |
| `server.bat streamable-http` / `http` / `streamable` | `--transport streamable-http` | Same endpoint, `/mcp`. |
| `server.bat stdio` | `--transport stdio` | For MCP clients that launch the binary. Prints nothing to stdout except the protocol. |
| `server.bat sse` | `--transport sse` | Refused by this build. SSE is not in the rmcp 3.x SDK. |
| `server.bat copy-profile [--profile-src DIR] [--profile-dest DIR]` | `--copy-profile` | Copies the Edge `Default` profile and exits. |
| `server.bat diagnostic [--verbose] [--json] [--strict]` | `diagnostic` | Reports which configured APIs are usable. |
| `server.bat setup [API]` | `setup` | Credential setup for an API. With no argument, lists the APIs. |
| anything else | passed through | For example `server.bat --help`. |

Arguments are forwarded unchanged. Quote any argument that contains `&`, `^`, `|`, `<` or `>`. The aliases forward up to 8 arguments after the alias name. With more, the launcher refuses instead of dropping any.

`server/run.cdp.attach.bat` starts or attaches to an Edge with remote debugging, then starts the server through `server.bat`. Use it when you want the server's sessions to run as tabs in a browser you also drive by hand. Keep that Edge window open while the session is in use.

## Transports

| Transport | Endpoint | Notes |
| --- | --- | --- |
| streamable HTTP | `http://127.0.0.1:8152/mcp` | Bound to 127.0.0.1 by default (`--host`, `--port` change it). |
| stdio | launched by the MCP client | `--transport stdio`. |
| SSE | none | Not supported. |

Bind network transports to localhost unless you add protection. The tools control a browser, and `interact` runs JavaScript in pages.

### Several clients on one HTTP server

All HTTP clients share one Edge; each session is a tab. Each connection has its own default session: the one it last opened. A call that omits `session_id` uses that session and never another client's tab. If that session is closed, the connection falls back to the newest session it still owns, and with none left, omitted-id calls fail until it opens another. A connection that has not opened a session yet follows the shared default (the most recently opened session at that moment); it loses that default if it closes it. Explicit session ids are not owned: any client that knows an id can drive that tab, and there is no authentication. For independent work, open a session with your own `session_id` and pass it on every call. `list_sessions` returns `default_session_id` for the calling connection and `shared_default_session_id` for the server-wide one.

## Profile modes

The browser manager tries these modes in order when it needs a browser:

1. `cdp_attached`: attach to a running Edge at `MCP_EDGE_CDP_URL` (default `http://localhost:9222`).
2. `direct_edge_profile`: launch Edge on the real user-data folder, when no running Edge holds it.
3. `cloned_edge_profile`: copy the profile to a free slot under `MCP_EDGE_CLONE_DIR` (default a folder in `%TEMP%`) and launch Edge on the copy.

Since Edge 136, a remote-debugging port is ignored on the default profile. This is why attach mode and the profile copy exist. Profile copies and their cookies are private data. Do not place them inside the repository.

## Core MCP tools

| Tool | Purpose |
| --- | --- |
| `open_session` | Open a session (tab), optionally with a `session_id` and `headless` flag. The tab starts at about:blank. The session becomes this connection's default. |
| `interact` | Run a steps array on the session page. See the step table in the root README. |
| `close_session` | Close a session's tab. The browser closes when no sessions remain; an attached browser is only detached. |
| `list_sessions` | Active sessions with URL, interaction count and profile mode. |
| `list_artifacts` | Saved step folders for a session, newest first. |
| `export_artifacts` | Zip a session's artifact folder. |
| `list_snippets` | Snippets with their parameters and defaults. |
| `run_snippet` | Run a named snippet on a session. |
| `api_plugin_status` | Which configured APIs are available, and why others are not. |

Session errors come back as `status: "error"` with the message in `error`. The `interact` tool reports session loss (`Session '<id>' not found...`, `The browser page for session '<id>' was closed...`, or `No active browser session found...`) before any step runs. The client uses those messages to reopen a session.

## Curated tools

| Group | Tools |
| --- | --- |
| Generic browsing | `browser_navigate`, `get_page_text`, `scrape_links` |
| Read-only research | `research_web_search`, `research_extract_page`, `research_find_documents`, `research_find_links`, `research_download_file`, `research_book_search` |
| Read-only Best Buy | `bestbuy_search_products`, `bestbuy_product_details`, `bestbuy_check_availability`, `bestbuy_get_reviews` |

The snippet tools navigate, scroll, read the DOM, or call read-only endpoints that a page already uses. They do not submit forms, add to a cart, register, post, like, follow, message, or sign in. A block, consent or login wall produces a blocked or login-style status. It is not bypassed.

`research_download_file` and the artifact tools write to the session's artifacts folder. The downloads are capped in size and recorded with a SHA-256 hash.

## Artifact layout

Artifacts are written to the temp folder under `mcp-network/<session_id>/`:

```text
latest_page.html
latest_network.json
step_001/
  page.html
  network.json
  requests.json
  responses.json
  <files written by a step, e.g. a screenshot or a download>
step_002/
  ...
```

Treat these as sensitive. HTML and network captures can include personal data, tokens in URLs or headers, and downloaded content.

## API plugin

`server/config.yaml` defines optional HTTP APIs (Open Library, Best Buy, GitHub metadata). Each API's requests are limited to `GET` and `HEAD` by default, with response size limits and retries on transient statuses. An API is registered only when every environment variable it needs is set. Values come from the process environment or the git-ignored `server/.env`.

`config.yaml` must keep `${ENV_VAR}` placeholders. Never put a real token in it. Use `server.bat setup <api>` to see where a credential is issued and to store it in `server/.env`, and `server.bat diagnostic` to see which APIs are active.

## Environment variables

| Variable | Default | Purpose |
| --- | --- | --- |
| `MCP_EDGE_CDP_URL` | `http://localhost:9222` | Attach-mode debugging endpoint. |
| `MCP_EDGE_EXE` | standard Edge install path | Path to `msedge.exe`. |
| `MCP_EDGE_USER_DATA_DIR` | your Edge "User Data" folder | Profile to use directly. |
| `MCP_EDGE_CLONE_DIR` | a folder in `%TEMP%` | Base folder for profile copies. |
| `MCP_HEADLESS` | unset (headful) | `1`, `true`, `yes` or `on` makes sessions headless by default. |
| `MCP_SNIPPET_TIMEOUT` | `300` | Seconds allowed for one snippet or interact run. |
| `MCP_API_CONFIG` | `server/config.yaml` | Alternate API config. |
| `MCP_API_ENV_FILE` | `server/.env` | Alternate env file for API credentials. |

## Tests

From `server/`:

```powershell
cargo test
```

Several integration tests in `server/tests/` start Edge, so they need Edge installed.

## Safety

- The server can read and write the browser profile it is given. Its artifacts, page HTML and network captures are sensitive.
- Keep transports on localhost. The `interact` tool runs arbitrary JavaScript in the page.
- Do not commit `server/.env`, profile copies, artifacts, or `server/target/`.
