# mcp-search

An MCP server that drives Microsoft Edge for browser-backed search and recommendation, plus a small client. The server is a Rust port (`server/`); the client is a Rust CLI and REPL (`client/generic/`).

The project keeps browser automation, generic page interaction, read-only research snippets, read-only Best Buy product-search snippets, and optional read-only API integrations. It intentionally excludes platform-specific social automation, bulk friending/following/connecting tools, private data, credentials, and automation-evasion browser code.

The Python files from the earlier implementation (`server/server.py`, `server/run.bat`, `server/requirements.txt`, `client/generic/client.py`, `client/generic/requirements.txt`) are kept only for reference. The Rust binaries are the supported path, and no document describes the Python setup.

## Layout

```text
build.bat / build.sh       build the server and client in release mode
server.bat / server.sh     run the MCP server (builds it if missing)
client.bat / client.sh     run the client CLI/REPL (builds it if missing)

server/                    Rust MCP server (Microsoft Edge over the Chrome DevTools Protocol)
  src/                     server source (tools, browser manager, interact, snippets, api_plugin)
  snippets/                Python snippet sources that src/snippets/ was ported from (reference)
  config.yaml              API definitions with ${ENV_VAR} placeholders only
  run.cdp.attach.bat       optional launcher that attaches to a debugging-enabled Edge
  README.md                server details

client/
  generic/                 Rust CLI/REPL client (see client/generic/README.md)
  devin/                   Devin MCP config examples
  claude code/             Claude Code MCP config example
  codex/                   Codex MCP config examples
  vscode/                  VS Code / Copilot MCP config examples
```

## Requirements

- Windows with Microsoft Edge installed (the server launches or attaches to Edge).
- Rust 1.88 or newer with `cargo` on `PATH` (https://rustup.rs/). Only needed to build.
- Git Bash, macOS or Linux can use the `.sh` scripts. Edge must still be installed for the server to open a browser.

## Quick start

### 1. Build

```powershell
.\build.bat          # Windows
```

```sh
./build.sh           # Git Bash / macOS / Linux
```

This runs `cargo build --release` in `server/` and `client/generic/`. The binaries are:

- `server/target/release/mcp-search-server.exe` (no `.exe` on Unix)
- `client/generic/target/release/mcp-search-client.exe` (no `.exe` on Unix)

`server.bat` and `client.bat` (and their `.sh` twins) build a binary only when it is missing. They do not detect a stale binary. After changing source under `server/src` or `client/generic/src`, run `build.bat` or `build.sh` to rebuild.

### 2. Start the server

```powershell
.\server.bat                     # streamable HTTP on http://127.0.0.1:8152/mcp (default)
.\server.bat streamable-http     # same; aliases: http, streamable
.\server.bat stdio               # stdio, for MCP clients that launch the server themselves
```

```sh
./server.sh
```

| Transport | Client endpoint | Notes |
| --- | --- | --- |
| streamable HTTP | `http://127.0.0.1:8152/mcp` | Start the server first. Bound to 127.0.0.1 by default. |
| stdio | launched by the MCP client | The client runs the binary with `--transport stdio`. |
| SSE | not supported | The rmcp 3.x SDK has no legacy SSE server transport. `server.bat sse` reports an error. Use streamable HTTP. |

Other server commands (all through `server.bat`):

- `server.bat copy-profile [--profile-src DIR] [--profile-dest DIR]` copies your Edge `Default` profile to a folder and exits. Use it only when the real profile is locked.
- `server.bat diagnostic [--verbose] [--json] [--strict]` reports which configured APIs are usable.
- `server.bat setup [API]` guides credential setup for an API (lists the APIs when no name is given).

### 3. Use the client

```powershell
.\client.bat --server http://127.0.0.1:8152/mcp open
.\client.bat --server http://127.0.0.1:8152/mcp snippets
.\client.bat --server http://127.0.0.1:8152/mcp action research web_search --param "QUERY=model context protocol"
.\client.bat --server http://127.0.0.1:8152/mcp interact "document.title"
.\client.bat --server http://127.0.0.1:8152/mcp close
.\client.bat --server http://127.0.0.1:8152/mcp repl
```

Set `MCP_SERVER_URL` to omit `--server`. The client keeps the active session id in `client/generic/sessions/` (git-ignored).

Arguments are forwarded unchanged. On Windows, quote any argument that contains `&`, `^`, `|`, `<` or `>`, because `cmd.exe` treats them as operators.

## The interact contract

`interact` runs steps on the session's page, in order. Send a JSON array of steps:

```json
[
  {"op": "goto", "url": "https://example.com", "wait_until": "domcontentloaded"},
  {"op": "wait_for_selector", "selector": "h1", "state": "visible"},
  {"op": "title"}
]
```

A JSON object is one step. Any other text is one `evaluate` step that runs as JavaScript. `[]` runs zero steps. The client sends the payload as-is, so a JavaScript snippet that is valid JSON must be sent as an explicit evaluate step.

| Op | Fields | Result |
| --- | --- | --- |
| `goto` | `url`, `wait_until` (`load`, `domcontentloaded`, `networkidle`), `timeout_ms` | Navigates. Default `domcontentloaded`, 30000 ms. |
| `wait_for_selector` | `selector`, `state` (`attached`, `detached`, `visible`, `hidden`), `timeout_ms` | Waits. Default `visible`, 30000 ms. |
| `wait_ms` | `ms` | Sleeps. |
| `click` | `selector` | Clicks. |
| `fill` | `selector`, `value` | Sets an input, textarea or contenteditable value. |
| `type` | `selector`, `text` | Clicks, then types at the caret. |
| `press` | `key` | Presses a key on the focused element, e.g. `Enter`. |
| `select` | `selector`, `value` | Selects an option by value, label or text. |
| `hover` | `selector` | Hovers. |
| `scroll` | `by_y` | Scrolls vertically by pixels. |
| `evaluate` | `script`, `arg` (optional) | Runs JavaScript; returns the JSON value. |
| `content` | none | Returns the page HTML. |
| `title` | none | Returns the page title. |
| `url` | none | Returns the page URL. |
| `text` | `selector` (optional) | Returns the innerText of a selector, or of the body. |
| `screenshot` | `name` (optional) | Saves a full-page PNG in the step folder; returns its path. |

A failing step stops the program and returns `status: "error"`. Each run writes page HTML and network captures to the step folder under `%TEMP%/mcp-network/<session_id>/step_NNN/` (or the platform temp directory).

## Curated snippets

Run with `run_snippet` (MCP) or `client.bat action <site> <name> --param KEY=VALUE`. List them with `list_snippets` or `client.bat snippets`.

| Site / name | Purpose |
| --- | --- |
| `common/navigate` | Navigate to a URL; returns URL, title and visible text. |
| `common/page_text` | Bounded visible text of the current page. |
| `common/scrape_links` | Links matching a regex, collected while scrolling. |
| `research/web_search` | Bing or DuckDuckGo HTML results (title, URL, snippet). Status `blocked` on a challenge or consent wall. |
| `research/extract_page` | Title, headings, bounded main text, links, keyword sentences. |
| `research/find_documents` | Document links (PDF, Office, EPUB, ZIP and so on). |
| `research/find_links` | Links whose URL or text match keywords, optionally same-site. |
| `research/download_file` | Downloads an http(s) file into the artifacts folder with a size cap and SHA-256. |
| `research/book_search` | Queries the public Open Library search API. |
| `bestbuy/search_products` | Product cards: name, SKU, price, rating, review count, URL. |
| `bestbuy/product_details` | Product page details, JSON-LD, specs and availability text. |
| `bestbuy/check_availability` | Read-only shipping and store-pickup data for a SKU. No cart or store change. |
| `bestbuy/get_reviews` | Customer reviews with star filter, sort and pagination. |

The snippets do not submit forms, add items to a cart, register, post, like, follow, message or sign in. When a site shows a block, consent or login wall, the snippet returns a blocked or login-style status. It does not try to get past it.

## Configuration

- `server/config.yaml` defines optional HTTP APIs. It holds only `${ENV_VAR}` placeholders. API calls are GET and HEAD only by default. An API is registered only when every variable it needs is set.
- Secrets go in the process environment or in `server/.env`, which is git-ignored. Never paste a real token into `config.yaml`.
- Browser and runtime settings are environment variables:

| Variable | Default | Purpose |
| --- | --- | --- |
| `MCP_EDGE_CDP_URL` | `http://localhost:9222` | Debugging endpoint for attach mode. |
| `MCP_EDGE_EXE` | standard Edge install path | Path to `msedge.exe`. |
| `MCP_EDGE_USER_DATA_DIR` | your Edge "User Data" folder | Profile to reuse directly. |
| `MCP_EDGE_CLONE_DIR` | a temp folder | Base folder for profile copies. |
| `MCP_HEADLESS` | headful | `1`, `true`, `yes` or `on` makes sessions headless by default. |
| `MCP_SNIPPET_TIMEOUT` | `300` (seconds) | Time limit for one snippet or interact run. |
| `MCP_API_CONFIG`, `MCP_API_ENV_FILE` | `server/config.yaml`, `server/.env` | Alternate API config and env file. |

`server/run.cdp.attach.bat` starts or attaches to an Edge with remote debugging on port 9222, then starts the server. Since Edge 136 the debugging port is ignored for the default profile, so the script can fall back to a copy of your profile. Treat that copy as private: it can contain cookies and sign-ins.

## MCP client configuration

Examples are under `client/`. Each one needs the absolute path of this checkout in place of `<MCP_SEARCH_DIR>`, or the `${CLAUDE_PROJECT_DIR}` or `${workspaceFolder}` variable that the tool provides. Build first with `build.bat`.

- stdio entries launch `server/target/release/mcp-search-server.exe` with `--transport stdio`. Files: `client/devin/mcp.json`, `client/claude code/mcp.json`, `client/codex/config.toml`, `client/vscode/mcp.json`, `client/vscode/copilot-mcp-config.json`.
- HTTP entries connect to a server you started with `server.bat`. Files: `client/devin/mcp.streamable-http.json`, `client/codex/config.streamable-http.toml`, `client/vscode/mcp.streamable-http.json`.
- Claude Code: copy `client/claude code/mcp.json` to `.mcp.json` at the checkout root, or merge it into an existing one.

No example contains credentials.

## Safety notes

- The server drives a local Edge browser profile or a copy of it. Cookies and sign-ins may be present. Never commit profile copies, `%TEMP%` artifacts, `.env` files, or session logs.
- HTML and network captures under the temp `mcp-network` folder can contain sensitive data. The client's `sessions/interactions.jsonl` records full arguments and results. Review it before sharing.
- The `interact` tool runs arbitrary JavaScript and browser automation in the session. Review any code you send. Keep the server bound to localhost unless it is otherwise protected.
- The snippets are read-only by design. They do not submit forms, register, post, like, follow, message, add to cart, or sign in.
- Some sites refuse automated browsers. This project does not bypass those controls.

See `server/README.md` for server details and `client/generic/README.md` for client commands.
