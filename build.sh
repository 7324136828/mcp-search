#!/usr/bin/env sh
# Builds the Rust server and client in release mode.
# Usage: ./build.sh
set -eu

ROOT_DIR=$(cd "$(dirname "$0")" && pwd)

case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) EXE_SUFFIX=".exe" ;;
    *) EXE_SUFFIX="" ;;
esac

if ! command -v cargo >/dev/null 2>&1; then
    echo "[build] ERROR: cargo not found on PATH. Install Rust from https://rustup.rs/" >&2
    exit 1
fi

build_crate() {
    dir="$1"
    bin="$2"
    echo "[build] cargo build --release in $dir"
    if ! (cd "$ROOT_DIR/$dir" && cargo build --release); then
        echo "[build] ERROR: cargo build failed in $dir" >&2
        exit 1
    fi
    echo "[build] Built $dir/target/release/$bin$EXE_SUFFIX"
}

build_crate "server" "mcp-search-server"
build_crate "client/generic" "mcp-search-client"

echo "[build] All builds succeeded."
