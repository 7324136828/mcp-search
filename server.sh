#!/usr/bin/env sh
# Runs the Rust MCP server (server/target/release/mcp-search-server).
# Builds the binary only when it is missing. After changing server/src, run
# ./build.sh to rebuild; this script does not notice a stale binary.
# All arguments are forwarded unchanged ("$@").
#
# Usage:
#   ./server.sh                    streamable HTTP on http://127.0.0.1:8152/mcp (default)
#   ./server.sh streamable-http    same endpoint; aliases: http, streamable
#   ./server.sh stdio              --transport stdio (for clients that launch the server)
#   ./server.sh sse                passed as --transport sse; the server refuses it (SSE is unsupported)
#   ./server.sh copy-profile       --copy-profile, plus its flags
#   ./server.sh diagnostic|setup   pass-through subcommands
#   ./server.sh ...                anything else is passed through unchanged, e.g. ./server.sh --help
set -eu

ROOT_DIR=$(cd "$(dirname "$0")" && pwd)

case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) EXE_SUFFIX=".exe" ;;
    *) EXE_SUFFIX="" ;;
esac

BIN="$ROOT_DIR/server/target/release/mcp-search-server$EXE_SUFFIX"

if [ ! -f "$BIN" ]; then
    if ! command -v cargo >/dev/null 2>&1; then
        echo "[server] ERROR: cargo not found on PATH. Install Rust from https://rustup.rs/" >&2
        exit 1
    fi
    echo "[server] Release binary not found, running cargo build --release in server/" >&2
    if ! (cd "$ROOT_DIR/server" && cargo build --release); then
        echo "[server] ERROR: build failed" >&2
        exit 1
    fi
fi

if [ $# -eq 0 ]; then
    echo "[server] Starting MCP server: streamable HTTP on http://127.0.0.1:8152/mcp" >&2
    exec "$BIN" --transport streamable-http --host 127.0.0.1 --port 8152
fi

FIRST_LOWER=$(printf '%s' "$1" | tr 'A-Z' 'a-z')

case "$FIRST_LOWER" in
    sse)
        shift
        exec "$BIN" --transport sse "$@"
        ;;
    stdio)
        shift
        exec "$BIN" --transport stdio "$@"
        ;;
    http|streamable|streamable-http)
        shift
        echo "[server] Starting MCP server: streamable HTTP on http://127.0.0.1:8152/mcp" >&2
        exec "$BIN" --transport streamable-http "$@"
        ;;
    copy-profile)
        shift
        exec "$BIN" --copy-profile "$@"
        ;;
    *)
        exec "$BIN" "$@"
        ;;
esac
