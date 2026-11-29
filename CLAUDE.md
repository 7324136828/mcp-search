# CLAUDE.md

## Multi-client behavior: shared browser, per-connection default session

When the server runs with the streamable HTTP transport, multiple MCP clients
can connect at the same time. They all share one `BrowserManager` — and
therefore one Edge browser — with each browser session being a tab in it.

What is isolated and what is not:

- **Each connection has its own default session.** A connection tracks the
  sessions it opened with `open_session` (id given or generated); the newest
  one that is still open is its default. A tool call that omits `session_id`
  uses that session, never one that another client opened. When the default
  is closed (by this client, by another, or because its tab died), the
  connection falls back to the newest session it still owns, and when it owns
  none, omitted-id calls fail with "No active browser session found" instead
  of landing on someone else's tab. Sessions are matched by a per-tab `uid`,
  so an id that another client later reuses (for example `default`) is not
  mistaken for this connection's session. Implemented by `ConnectionDefault`
  in `server/src/tools.rs`; `McpSearch` is built once per connection, so the
  state lives and dies with the connection.
- **A connection that has not opened a session** follows the shared default
  (`default_session_id` in `BrowserManager`: the most recently opened
  session; when it closes, the manager promotes the oldest remaining one).
  This is deliberate: a fresh client, such as a new CLI process, can pick up a
  tab an agent opened. Such a client steers whatever tab is the shared default
  at that moment. If it closes the shared default it is left with no default
  rather than inheriting the tab the manager promotes next.
- **Explicit session ids are not owned.** Any connected client can drive any
  session if it knows the id. There is still no per-connection ownership and
  no authentication boundary between clients.
- Calls on the same tab are serialized by a per-session lock (they run one
  after another, never interleaved), but that does not make sharing a tab
  meaningful for independent work — the clients still overwrite each other's
  page state.
- `list_sessions` reports `default_session_id` from the calling connection's
  point of view, and `shared_default_session_id` for the manager-wide one.

**For independent concurrent work: each client should call `open_session`
(preferably with its own explicit `session_id`) and pass that id on every
tool call.** Passing the id keeps working even if a client reconnects.

Notes:

- This only applies to the streamable HTTP transport. In stdio mode each
  client launches its own server process, so nothing is shared (two such
  servers instead contend for the same Edge profile, and the second falls
  back to a cloned profile slot).
- The server binds to 127.0.0.1 by default. Keep it that way unless it is
  otherwise protected, given the lack of any client isolation beyond the
  default session.
- Not implemented (by choice): session ownership enforcement and
  authentication on `/mcp`. Both would break clients that deliberately share a
  session id across connections, such as the CLI, which opens a session in one
  process and uses it from the next.
