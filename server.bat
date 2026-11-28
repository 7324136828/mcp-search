@echo off
rem Runs the Rust MCP server (server\target\release\mcp-search-server.exe).
rem Builds the binary only when it is missing. This script does NOT notice a
rem stale binary: after changing server\src, run build.bat to rebuild.
rem
rem Usage:
rem   server.bat                    streamable HTTP on http://127.0.0.1:8152/mcp (default)
rem   server.bat streamable-http    same endpoint; aliases: http, streamable
rem   server.bat stdio              --transport stdio (for clients that launch the server)
rem   server.bat sse                passed as --transport sse; the server refuses it (SSE is unsupported)
rem   server.bat copy-profile       --copy-profile, plus its flags
rem   server.bat diagnostic | setup pass-through subcommands
rem   server.bat ...                anything else is passed through unchanged, e.g. server.bat --help
rem
rem Arguments are forwarded as typed. Quote any argument that contains an
rem ampersand, caret, pipe, less-than or greater-than sign, for example:
rem   server.bat setup "name with & sign"
rem The alias forms (sse, stdio, http, streamable, streamable-http, copy-profile)
rem forward up to 8 arguments after the alias. With more, the script refuses
rem instead of dropping any; run mcp-search-server.exe directly for more.

setlocal EnableExtensions DisableDelayedExpansion

set "SERVER_DIR=%~dp0server"
set "BIN=%SERVER_DIR%\target\release\mcp-search-server.exe"

if exist "%BIN%" goto :have_binary
call :build_server
if errorlevel 1 exit /b 1
:have_binary

if "%~1"=="" goto :run_default

rem Map the first argument to an alias. Anything else goes to the binary untouched.
set "ALIAS_MODE="
if /i "%~1"=="sse" set "ALIAS_MODE=sse"
if /i "%~1"=="stdio" set "ALIAS_MODE=stdio"
if /i "%~1"=="http" set "ALIAS_MODE=http"
if /i "%~1"=="streamable" set "ALIAS_MODE=http"
if /i "%~1"=="streamable-http" set "ALIAS_MODE=http"
if /i "%~1"=="copy-profile" set "ALIAS_MODE=copy-profile"
if not defined ALIAS_MODE goto :run_passthrough

rem Aliases forward %2 to %9 as written (quotes are kept). Refuse rather than drop arguments.
set "ARGC=0"
for %%A in (%*) do set /a ARGC+=1
if %ARGC% GTR 9 (
    echo [server] ERROR: the alias forwards at most 8 arguments; run mcp-search-server.exe directly for more. 1>&2
    exit /b 2
)

if "%ALIAS_MODE%"=="sse" goto :run_sse
if "%ALIAS_MODE%"=="stdio" goto :run_stdio
if "%ALIAS_MODE%"=="http" goto :run_http
goto :run_copy_profile

:run_default
echo [server] Starting MCP server: streamable HTTP on http://127.0.0.1:8152/mcp 1>&2
"%BIN%" --transport streamable-http --host 127.0.0.1 --port 8152
exit /b %errorlevel%

:run_passthrough
"%BIN%" %*
exit /b %errorlevel%

:run_sse
"%BIN%" --transport sse %2 %3 %4 %5 %6 %7 %8 %9
exit /b %errorlevel%

:run_stdio
"%BIN%" --transport stdio %2 %3 %4 %5 %6 %7 %8 %9
exit /b %errorlevel%

:run_http
echo [server] Starting MCP server: streamable HTTP on http://127.0.0.1:8152/mcp 1>&2
"%BIN%" --transport streamable-http %2 %3 %4 %5 %6 %7 %8 %9
exit /b %errorlevel%

:run_copy_profile
"%BIN%" --copy-profile %2 %3 %4 %5 %6 %7 %8 %9
exit /b %errorlevel%

:build_server
where /q cargo
if errorlevel 1 (
    echo [server] ERROR: cargo not found on PATH. Install Rust from https://rustup.rs/ 1>&2
    exit /b 1
)
echo [server] Release binary not found, running cargo build --release in server\ 1>&2
pushd "%SERVER_DIR%"
if errorlevel 1 (
    echo [server] ERROR: directory %SERVER_DIR% not found 1>&2
    exit /b 1
)
cargo build --release
set "BUILD_RC=%errorlevel%"
popd
if not "%BUILD_RC%"=="0" (
    echo [server] ERROR: build failed ^(exit code %BUILD_RC%^) 1>&2
    exit /b %BUILD_RC%
)
exit /b 0
