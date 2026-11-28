#!/usr/bin/env sh
# Runs the Rust MCP client (client/generic/target/release/mcp-search-client).
# Builds the binary only when it is missing. After changing client/generic/src,
# run ./build.sh to rebuild; this script does not notice a stale binary.
# All arguments are forwarded unchanged ("$@").
#
# A JSON array given to interact is run as steps ([] runs zero steps). Plain
# JavaScript is sent as one evaluate step. The session log under
# client/generic/sessions/ records full arguments and results; review it before sharing.
#
# Examples:
#   ./client.sh --server http://127.0.0.1:8152/mcp open
#   ./client.sh --server http://127.0.0.1:8152/mcp snippets
#   ./client.sh --server http://127.0.0.1:8152/mcp repl
set -eu

ROOT_DIR=$(cd "$(dirname "$0")" && pwd)

case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) EXE_SUFFIX=".exe" ;;
    *) EXE_SUFFIX="" ;;
esac

BIN="$ROOT_DIR/client/generic/target/release/mcp-search-client$EXE_SUFFIX"

if [ ! -f "$BIN" ]; then
    if ! command -v cargo >/dev/null 2>&1; then
        echo "[client] ERROR: cargo not found on PATH. Install Rust from https://rustup.rs/" >&2
        exit 1
    fi
    echo "[client] Release binary not found, running cargo build --release in client/generic/" >&2
    if ! (cd "$ROOT_DIR/client/generic" && cargo build --release); then
        echo "[client] ERROR: build failed" >&2
        exit 1
    fi
fi

exec "$BIN" "$@"
