@echo off
setlocal EnableDelayedExpansion

:: ===========================================================================
:: run.cdp.attach.bat - Start the MCP Edge server attached to a real browser.
:: Usage: run.cdp.attach.bat [streamable-http/http/stdio]
::        (default: streamable-http; the root server.bat runs the server)
::
:: Instead of Playwright launching its own Edge, this script makes sure an Edge
:: is running with --remote-debugging-port and then starts the MCP server,
:: which attaches to it via CDP ("cdp_attached" profile mode). Playwright
:: sessions then run as tabs inside a browser you can also drive by hand -
:: e.g. to do a Google sign-in yourself so automation inherits the session.
::
:: Flow:
::   1. If something already answers on the debugging port -> just run server.
::   2. Otherwise launch Edge with the debugging port. The flag is ignored if
::      Edge is already running (the launch hands off to the old process), so
::      you are asked to close Edge - or skip straight to the fallback.
::   3. Since Edge 136, the debugging port is IGNORED on the default profile.
::      If the port never opens, we fall back to a second Edge that runs on a
::      COPY of your profile (server.bat copy-profile) - a separate profile
::      directory, but with your logins/cookies/settings copied in.
::
:: Env:  MCP_EDGE_CDP_URL  - CDP endpoint the server attaches to. Keep it on
::                           port 9222 or update CDP_PORT below to match.
::       MCP_EDGE_CLONE_DIR- where --copy-profile puts the profile copy.
:: ===========================================================================

cd /d "%~dp0"

set "CDP_PORT=9222"
set "CDP_URL=http://localhost:%CDP_PORT%"
set "MCP_TRANSPORT=%~1"
if not defined MCP_TRANSPORT set "MCP_TRANSPORT=streamable-http"
set "ROOT_SERVER=%~dp0..\server.bat"

echo ======================================================================
echo  Edge CDP attach launcher
echo  MCP server will attach to %CDP_URL% (mode: cdp_attached)
echo  MCP transport: %MCP_TRANSPORT% (use streamable-http, http, or stdio)
echo ======================================================================
echo.

:: --- Step 1: is a debugging-enabled Edge already up? -----------------------
curl -s -m 2 "%CDP_URL%/json/version" 2>nul | find "webSocketDebuggerUrl" >nul
if not errorlevel 1 (
    echo [cdp] Remote debugging is already live on %CDP_URL% - nothing to launch.
    goto :start_server
)

:: --- Step 2: locate msedge.exe ---------------------------------------------
set "EDGE_EXE="
set "PF86=%ProgramFiles(x86)%"
if exist "%PF86%\Microsoft\Edge\Application\msedge.exe" set "EDGE_EXE=%PF86%\Microsoft\Edge\Application\msedge.exe"
if not defined EDGE_EXE if exist "%ProgramFiles%\Microsoft\Edge\Application\msedge.exe" set "EDGE_EXE=%ProgramFiles%\Microsoft\Edge\Application\msedge.exe"
if not defined EDGE_EXE set "EDGE_EXE=msedge"

:: --- Step 3: is Edge already running (without debugging)? ------------------
tasklist /FI "IMAGENAME eq msedge.exe" /NH 2>nul | find /I "msedge.exe" >nul
if errorlevel 1 goto :launch_real_edge

echo [cdp] Edge is currently running WITHOUT remote debugging.
echo       The flag only applies to a freshly started Edge - relaunching now
echo       would just open a window in the already-running browser.
echo.
choice /c SQ /n /m "[cdp] Keep Edge open and use a profile COPY (S), or quit so you can close Edge manually and retry (Q)? "
if errorlevel 2 exit /b 1
goto :clone_fallback

:launch_real_edge
echo [cdp] Launching your normal Edge with remote debugging on port %CDP_PORT% ...
start "" "%EDGE_EXE%" --remote-debugging-port=%CDP_PORT% --restore-last-session

call :wait_for_cdp 20
if not errorlevel 1 goto :start_server

:: --- Step 4: Edge >= 136 ignores the debugging port on the default profile --
echo.
echo [cdp] The debugging port did not open on your normal Edge.
echo       Since Edge 136, Microsoft ignores --remote-debugging-port when the
echo       browser uses the default profile. Falling back to a debugging-enabled
echo       Edge on a COPY of your profile (logins, cookies, settings).

:clone_fallback
echo.
echo [cdp] Copying your Edge Default profile for the debugging instance ...
call "%ROOT_SERVER%" copy-profile
if errorlevel 1 (
    echo [cdp] ERROR: profile copy failed - aborting.
    exit /b 1
)

if defined MCP_EDGE_CLONE_DIR (set "CLONE_DIR=%MCP_EDGE_CLONE_DIR%") else (set "CLONE_DIR=%TEMP%\mcp-edge-profile")
echo [cdp] Launching Edge with debugging on the copied profile ...
start "" "%EDGE_EXE%" --remote-debugging-port=%CDP_PORT% --user-data-dir="%CLONE_DIR%" --profile-directory=Default

call :wait_for_cdp 20
if not errorlevel 1 goto :start_server

echo [cdp] ERROR: remote debugging never came up on %CDP_URL%.
exit /b 1

:start_server
echo.
echo [cdp] Debugging endpoint is live at %CDP_URL%
echo [cdp] Starting the MCP server - sessions will open as tabs in that Edge.
echo [cdp] Keep the Edge window open for the duration of the session.
echo.
call "%ROOT_SERVER%" %MCP_TRANSPORT%
exit /b %errorlevel%

:: --- Subroutine: wait up to %1 seconds for the CDP endpoint -----------------
:wait_for_cdp
set /a _tries=%~1
:wait_loop
timeout /t 1 /nobreak >nul 2>&1
curl -s -m 2 "%CDP_URL%/json/version" 2>nul | find "webSocketDebuggerUrl" >nul
if not errorlevel 1 exit /b 0
set /a _tries-=1
if !_tries! gtr 0 goto wait_loop
exit /b 1
