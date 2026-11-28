# MCP Search Generic Client (Rust)

A small CLI and REPL for the MCP Search Browser server. It keeps the active browser session between invocations and logs MCP interactions locally under the git-ignored `sessions/` folder.

This is the Rust port of the former `client.py`. It connects to the server over streamable HTTP (`/mcp`) and uses rmcp's client API. Legacy SSE is not supported.

## Build

From the repository root, the scripts build everything:

```powershell
.\build.bat          # Windows
./build.sh           # Git Bash / macOS / Linux
```

To build only this client:

```powershell
cd client\generic
cargo build --release
```

The binary is `client/generic/target/release/mcp-search-client.exe` (no `.exe` on Unix).

`client.bat` and `client.sh` build the binary only when it is missing. After you change `client/generic/src`, run `build.bat` or `build.sh` to rebuild; the wrappers do not detect a stale binary.

## Run

From the repository root, `client.bat` and `client.sh` run the binary with every argument forwarded:

```powershell
.\client.bat --server http://127.0.0.1:8152/mcp open
```

```sh
./client.sh --server http://127.0.0.1:8152/mcp open
```

The binary can also be run directly: `client/generic/target/release/mcp-search-client.exe --help`.

### Quoting on Windows

`cmd.exe` treats `&`, `^`, `|`, `<` and `>` as operators, so an argument that contains one of them must be quoted, even when it is passed through `client.bat`:

```powershell
.\client.bat --server http://127.0.0.1:8152/mcp action research web_search --param "QUERY=a & b"
.\client.bat interact "document.querySelector('a[href]').href"
```

Quote the whole argument (`"..."`) and keep any inner double quotes escaped or replaced with single quotes. An unquoted `&` splits the command line, and an unquoted `^` is stripped.

## Start the server

Start the server with streamable HTTP, then use the `/mcp` endpoint:

```powershell
.\server.bat streamable-http
```

The endpoint is `http://127.0.0.1:8152/mcp`. Pass it with `--server`, or set the `MCP_SERVER_URL` environment variable so you can omit the flag.

The client does not support the legacy `/sse` endpoint. Passing an `/sse` URL fails with a message that points to `/mcp`.

## Commands

### Open a browser session

```powershell
.\client.bat --server http://127.0.0.1:8152/mcp open
.\client.bat --server http://127.0.0.1:8152/mcp open --headless
.\client.bat --server http://127.0.0.1:8152/mcp open --headful
```

If both `--headless` and `--headful` are given, the one given last wins, as in the Python client.

### Run steps on the session page

`interact` accepts three forms of payload:

| Payload | What runs |
| --- | --- |
| A JSON array | Each element is a step, in order. `[]` runs zero steps. |
| A JSON object | One step, equivalent to a one-element array. |
| Anything else | One `evaluate` step whose script is the raw text (JavaScript). |

Because a JSON array or object is always read as steps, JavaScript that happens to be valid JSON (for example `[document.title]` is not, but `["a"]` is) is not run as JavaScript. To run JavaScript unambiguously, send it as an explicit evaluate step:

```powershell
.\client.bat interact "document.title"
.\client.bat interact '{"op":"evaluate","script":"document.title"}'
.\client.bat interact '[{"op":"goto","url":"https://example.com"},{"op":"title"}]'
.\client.bat interact -f steps.json
```

A leading UTF-8 byte-order mark is ignored in both the command line and the file. `-f` also accepts UTF-16 files with a byte-order mark, which is what Windows PowerShell 5.1 `Out-File` and `>` write.

#### Step operations

Each step is an object with an `op` field. Fields are shown after the op name.

| Op | Fields | Notes |
| --- | --- | --- |
| `goto` | `url`, `wait_until` (`load`, `domcontentloaded`, `networkidle`), `timeout_ms` | Default `wait_until` is `domcontentloaded`; default timeout 30000 ms. |
| `wait_for_selector` | `selector`, `state` (`attached`, `detached`, `visible`, `hidden`), `timeout_ms` | Default state `visible`; default timeout 30000 ms. |
| `wait_ms` | `ms` | Sleep. |
| `click` | `selector` | |
| `fill` | `selector`, `value` | Sets the value of an input, textarea or contenteditable element. |
| `type` | `selector`, `text` | Clicks the element, then types at the caret. |
| `press` | `key` | Key on the focused element, e.g. `Enter`, `Tab`, `a`. An unknown key name fails the step with `Key not found`. |
| `select` | `selector`, `value` | Selects an `<option>` by value, label or text. |
| `hover` | `selector` | |
| `scroll` | `by_y` | Vertical scroll in pixels. |
| `evaluate` | `script`, `arg` (optional) | Expression, or a function body with `return`. Result is the JSON-serialized value. |
| `content` | | Result: the page HTML. |
| `title` | | Result: the page title. |
| `url` | | Result: the page URL. |
| `text` | `selector` (optional) | Result: innerText of the selector, or of the body. |
| `screenshot` | `name` (optional) | Saves a full-page PNG in the step folder. Result: its path. |

A failing step stops the program. The response reports `status: "error"` and the error text, with the results of the steps that completed.

### Session recovery

If the server reports that the session is gone (its id is unknown, or no session is open, or its page was closed), `interact` opens a new session and sends the steps once more. This happens only for those session-level errors, which the server returns before any step runs. A step-level failure (for example an unknown key or a missing selector) is printed as-is and the steps are never re-run.

### List and run curated snippets

```powershell
.\client.bat --server http://127.0.0.1:8152/mcp snippets
.\client.bat --server http://127.0.0.1:8152/mcp action research web_search --param QUERY="open source"
.\client.bat --server http://127.0.0.1:8152/mcp action bestbuy search_products --param QUERY="external hard drive"
.\client.bat --server http://127.0.0.1:8152/mcp action research extract_page --param URL="https://example.com"
```

`--param` takes `KEY=VALUE` and can be repeated. VALUE is decoded as JSON when possible, so use quotes for strings with spaces. Values such as `true`, `10`, or `["a","b"]` keep their JSON type.

### Inspect and close sessions

```powershell
.\client.bat --server http://127.0.0.1:8152/mcp status
.\client.bat --server http://127.0.0.1:8152/mcp close
```

### Interactive REPL

```powershell
.\client.bat --server http://127.0.0.1:8152/mcp repl
```

Running `client.bat` with no subcommand also starts the REPL. Each line is sent as `interact`. Type `status`, `close` (closes the session and exits), or `exit`.

### Options

- `--server <URL>`: server MCP endpoint. Defaults to `$MCP_SERVER_URL`, then `http://127.0.0.1:8152/mcp`.
- `--session-id <ID>`: target a specific session on `open`, `interact`, `close` and `action`.
- `interact -f <FILE>`: read the payload from a file instead of the command line. The file wins if a payload is also given.

## Local state and logs

- `client/generic/sessions/state.json` stores the active session id.
- `client/generic/sessions/interactions.jsonl` is an append-only log of every tool call. Each entry records the full arguments (including the code or steps you sent) and the full result (page content, script output and file paths).
- A legacy `.session_state.json` next to the crate is migrated into `sessions/` on first use.
- Both are excluded by `.gitignore`, but they may contain sensitive page content, cookies in results, and private data. Review them before sharing or attaching them anywhere.

The session folder is `<crate>/sessions` when the binary runs from `target/`. Set `MCP_CLIENT_SESSION_DIR` to use a different folder.
