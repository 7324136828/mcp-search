# Devin MCP configuration examples

These examples connect Devin to the MCP Search Browser server. The server is the Rust binary built from `server/`.

## Transport choices

| Transport | Example file | When to use it |
| --- | --- | --- |
| stdio | `mcp.json` | Devin CLI runs on the same Windows machine and should launch the server binary directly |
| Streamable HTTP | `mcp.streamable-http.json` | One long-lived server shared by clients; start it first with `server.bat streamable-http` from the repository root |

Legacy SSE is not supported by the Rust server, so there is no SSE example.

Build the server first (from the repository root, `build.bat` on Windows or `./build.sh` on Git Bash, macOS and Linux). That produces `server/target/release/mcp-search-server.exe`.

The stdio example contains the placeholder `<MCP_SEARCH_DIR>`. Replace it with the absolute path to this `mcp-search` checkout, then merge the `mcp-search` entry into one of Devin's MCP config files:

- project-local, not committed: `.devin/mcp_config.local.json`
- project-shared: `.devin/mcp_config.json`
- user-global on Windows: `%APPDATA%\devin\mcp_config.json`

For a machine-specific absolute path, prefer `.devin/mcp_config.local.json` or the user-global file.

Equivalent CLI forms after replacing `<MCP_SEARCH_DIR>`:

```powershell
devin mcp add mcp-search -- "<MCP_SEARCH_DIR>\server\target\release\mcp-search-server.exe" --transport stdio
devin mcp add mcp-search --url http://127.0.0.1:8152/mcp --transport http
```

The HTTP command requires the server to already be running (`server.bat streamable-http`). Keep the server bound to localhost unless it is otherwise protected: the tools control a browser and the `interact` tool runs page-side automation code, so do not expose it to a network.
