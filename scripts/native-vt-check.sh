#!/usr/bin/env bash
#
# Runs the native OpusDM compositor on the DRM backend (opusdm-compositor
# --drm) on a spare virtual terminal, with opusdm-hub inside it, and keeps
# a log folder (compositor log, hub log, a screen capture every 30 s) for
# the stage 4 checks. The live configuration is never written: the hub and
# the compositor get a COPY of ~/.config/opusdm (as run-native.sh does).
#
# ---------------------------------------------------------------------------
# OWNER INSTRUCTIONS
#
# 1. Save your work in the X11 session (it keeps running, but be safe).
# 2. Press Ctrl+Alt+F3: a text login appears on VT3 (any free VT works;
#    VT1 / VT2 hold the login screen and your X11 session).
# 3. Log in with your user name and password.
# 4. Run:
#        cd ~/dev/projects/opusdm && scripts/native-vt-check.sh
#    The first run builds the release binaries (a few minutes); then the
#    screen turns into the OpusDM desktop. The script prints the log
#    folder (~/opusdm-vt-check-<date>-<time>) before it starts.
# 5. While it runs:
#    - Ctrl+Alt+F1 / Ctrl+Alt+F2 go back to the X11 session, Ctrl+Alt+F3
#      comes back here (the desktop must come back as it was).
#    - Default mode only: the global hotkeys of the hub have Super added
#      (Ctrl+Shift+space is Ctrl+Shift+Super+space here); the window manager
#      keys are the Ctrl+Super ones printed at start.
#      With --session (the stage 4 exit check) NOTHING is remapped: the
#      real hotkeys and the real built-in keys (Alt+Tab, Alt+F4, Super+d...)
#      are used, nothing else grabs keys on the VT. Start it with
#          NATIVE_VT_TIMEOUT=2400 scripts/native-vt-check.sh --session
#      (run scripts/build-release.sh first); it ends by itself after 40
#      minutes.
# 6. End it with Ctrl+Alt+BackSpace. The text login of VT3 comes back and
#    the script prints the log folder again. Type `exit` to log out of VT3,
#    then Ctrl+Alt+F1 or F2 back to the X11 session.
#    If the screen stays black or nothing answers: Ctrl+Alt+F1 / F2 still
#    work in every state; if even they do not, wait: the script ends the
#    compositor after NATIVE_VT_TIMEOUT seconds (default 900, 15 minutes;
#    `NATIVE_VT_TIMEOUT=0` turns it off).
# 7. Send back the log folder path (or the folder itself).
# ---------------------------------------------------------------------------
#
# Refuses to run unless started from a text console of this machine
# (XDG_SESSION_TYPE=tty and XDG_VTNR set, no DISPLAY, no WAYLAND_DISPLAY):
# never inside a graphical session, never over ssh.
# Always on a private D-Bus session bus (the script runs itself again under
# dbus-run-session): the hub here must not take the names of the live hub.
#
# --session: the stage 4 exit check. Runs the real native session script
# (dist/opusdm-session-native, made by scripts/build-release.sh) instead of
# the bare compositor, with the real hotkey table and the real built-in
# bindings (no Super remapping: nothing else grabs keys on the VT). See
# SESSION MODE below.
#
# Usage: scripts/native-vt-check.sh [--session] [--dry-run]
#        --dry-run  print the environment and the command that would run,
#                   start nothing (no VT needed, no build, no DRM)
#
# SESSION MODE
# - Needs dist/opusdm-session-native and dist/bin/ built by
#   scripts/build-release.sh (run it before; this script never runs it) and
#   not older than target/release (checked by name, a clear message and exit
#   1 when something is missing or stale).
# - The session script touches the LIVE user (the X11 session keeps running):
#   systemctl --user try-restart (portals), dbus-update-activation-environment
#   --systemd and pkill of the wallet daemons. Stubs of these three commands
#   come FIRST on PATH: each appends its arguments to stub-calls.log in the
#   log folder and exits 0, nothing reaches the live systemd or processes.
# - HOME is the real one. XDG_CONFIG_HOME is the private copy of the
#   configuration (startup apps emptied in the copy, as --no-startup-apps in
#   the default mode), XDG_STATE_HOME is the log folder (the compositor log is
#   <log folder>/opusdm/compositor.log), XDG_RUNTIME_DIR is a private folder
#   (the hub, dock and applets sockets must not replace the live ones).
# - The private D-Bus session bus is kept.

set -euo pipefail

SESSION_MODE=0
DRY_RUN=0
for arg in "$@"; do
    case "$arg" in
        --session) SESSION_MODE=1 ;;
        --dry-run) DRY_RUN=1 ;;
        *) echo "native-vt-check: unknown argument '$arg' (usage: native-vt-check.sh [--session] [--dry-run])" >&2; exit 2 ;;
    esac
done

# Prints the message and ends the script; in a dry run it only reports what
# would end the real run.
_fail() {
    if [ "$DRY_RUN" = 1 ]; then
        echo "DRY-RUN would fail: $1" >&2
        return 0
    fi
    echo "$1" >&2
    exit 1
}

# Exit conditions up front: only from a text console (a dry run starts
# nothing and may run anywhere).
if [ "$DRY_RUN" = 1 ]; then
    :
elif [ "${XDG_SESSION_TYPE:-}" != "tty" ]; then
    echo "native-vt-check: XDG_SESSION_TYPE is '${XDG_SESSION_TYPE:-}', not 'tty': run it from a text console (Ctrl+Alt+F3, log in)" >&2
    exit 1
fi
if [ "$DRY_RUN" = 0 ] && [ -z "${XDG_VTNR:-}" ]; then
    echo "native-vt-check: XDG_VTNR is not set: run it from a text console on this machine (Ctrl+Alt+F3, log in), not over ssh" >&2
    exit 1
fi
if [ "$DRY_RUN" = 0 ] && { [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; }; then
    echo "native-vt-check: DISPLAY='${DISPLAY:-}' WAYLAND_DISPLAY='${WAYLAND_DISPLAY:-}': run it from a text console, not from a graphical session" >&2
    exit 1
fi
command -v cargo >/dev/null 2>&1 || { echo "native-vt-check: cargo not found (install Rust: https://rustup.rs)" >&2; exit 1; }
command -v jq >/dev/null 2>&1 || { echo "native-vt-check: jq not found (package: jq): it writes the sandbox hotkey table" >&2; exit 1; }
command -v dbus-run-session >/dev/null 2>&1 || { echo "native-vt-check: dbus-run-session not found (package: dbus-daemon or dbus-bin)" >&2; exit 1; }

# A private D-Bus session bus: run again under dbus-run-session (marker:
# OPUSDM_VT_CHECK_BUS).
if [ -z "${OPUSDM_VT_CHECK_BUS:-}" ]; then
    exec env OPUSDM_VT_CHECK_BUS=1 dbus-run-session -- bash "$0" "$@"
fi
unset OPUSDM_VT_CHECK_BUS

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO"

# Variables of a running OpusDM session that would point the hub at the live
# one. Same list as LIVE_SESSION_VARS in run-native.sh.
LIVE_SESSION_VARS=(OPUSDM_PICOM_BASE OPUSDM_HUB_SOCK OPUSDM_DOCK_SOCK OPUSDM_APPLETS_SOCK OPUSDM_LABWC_RC)
unset "${LIVE_SESSION_VARS[@]}"

# Seconds after which the compositor is ended (0: never).
TIMEOUT="${NATIVE_VT_TIMEOUT:-900}"
[[ "$TIMEOUT" =~ ^[0-9]+$ ]] || { echo "native-vt-check: NATIVE_VT_TIMEOUT must be a number of seconds, got '$TIMEOUT'" >&2; exit 1; }

# Seconds between two screen captures.
CAPTURE_EVERY=30

# How long to wait for the compositor to print its socket name.
SOCKET_WAIT=30

if [ "$DRY_RUN" = 1 ]; then
    LOG_DIR="$(mktemp -d /tmp/opusdm-vt-dry-XXXXXX)"
else
    LOG_DIR="$HOME/opusdm-vt-check-$(date +%Y%m%d-%H%M%S)"
    mkdir -p "$LOG_DIR"
fi
echo "================================================================"
echo "Log folder: $LOG_DIR"
echo "================================================================"

if [ "$DRY_RUN" = 1 ]; then
    echo "DRY-RUN: no cargo build"
else
    echo "Building opusdm (release) and the capture example"
    cargo build --release --workspace
    cargo build --release -p opusdm-compositor --example capture
fi

BIN_DIR="$REPO/target/release"
HUB_BIN="$BIN_DIR/opusdm-hub"
COMPOSITOR_BIN="$BIN_DIR/opusdm-compositor"
CAPTURE_BIN="$BIN_DIR/examples/capture"
for bin in "$HUB_BIN" "$COMPOSITOR_BIN" "$CAPTURE_BIN"; do
    [ -x "$bin" ] || _fail "native-vt-check: $bin not built"
done

# Session mode: the packaged session (made by scripts/build-release.sh) must
# be there and not older than the build it is checked against.
DIST_DIR="$REPO/dist"
SESSION_BIN="$DIST_DIR/opusdm-session-native"
if [ "$SESSION_MODE" = 1 ]; then
    [ -x "$SESSION_BIN" ] || _fail "native-vt-check: $SESSION_BIN missing: run scripts/build-release.sh first"
    [ -d "$DIST_DIR/bin" ] || _fail "native-vt-check: $DIST_DIR/bin missing: run scripts/build-release.sh first"
    [ -f "$DIST_DIR/config/opusdm-portals.conf" ] || _fail "native-vt-check: $DIST_DIR/config/opusdm-portals.conf missing: run scripts/build-release.sh first"
    [ -f "$DIST_DIR/config/opusdmnative-portals.conf" ] || _fail "native-vt-check: $DIST_DIR/config/opusdmnative-portals.conf missing: run scripts/build-release.sh first"
    [ -x "$DIST_DIR/bin/opusdm-hub" ] || _fail "native-vt-check: $DIST_DIR/bin/opusdm-hub missing: run scripts/build-release.sh first"
    if [ -x "$DIST_DIR/bin/opusdm-hub" ] && [ "$DIST_DIR/bin/opusdm-hub" -ot "$HUB_BIN" ]; then
        _fail "native-vt-check: $DIST_DIR/bin/opusdm-hub is older than $HUB_BIN: dist/ is stale, run scripts/build-release.sh first"
    fi
    # The session script runs `opusdm-compositor` by name from PATH. When
    # dist/bin does not hold it, target/release goes after the stubs and
    # dist/bin on PATH (the same binary the build made).
    if [ ! -x "$DIST_DIR/bin/opusdm-compositor" ]; then
        echo "native-vt-check: NOTE: $DIST_DIR/bin has no opusdm-compositor (build-release.sh does not ship it): using $COMPOSITOR_BIN from PATH"
        COMPOSITOR_FALLBACK_DIR="$BIN_DIR"
    fi
    # The session script must call the three live-touching commands by bare
    # name, or the stubs would not catch them.
    if grep -qE '/(systemctl|dbus-update-activation-environment|pkill)' "$SESSION_BIN"; then
        echo "native-vt-check: $SESSION_BIN calls systemctl, dbus-update-activation-environment or pkill by a path: the stubs would not catch it" >&2
        exit 1
    fi
fi
COMPOSITOR_FALLBACK_DIR="${COMPOSITOR_FALLBACK_DIR:-}"

# Where the live configuration is read from (never written).
LIVE_CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"

# The sandbox built-ins (SANDBOX_BUILTINS) and the functions that make the
# private configuration, shared with run-native.sh.
# shellcheck source=scripts/lib/sandbox-config.sh
source "$REPO/scripts/lib/sandbox-config.sh"

# Temp folders, removed by the EXIT trap (set before the first mktemp,
# copes with empty names).
CONFIG_DIR=""
HUB_RUNTIME_DIR=""
PRIVATE_CONFIG_HOME=""
COMPOSITOR_PID=""
CAPTURE_PID=""
TIMER_PID=""
_cleanup() {
    [ -n "$CAPTURE_PID" ] && kill "$CAPTURE_PID" 2>/dev/null
    [ -n "$TIMER_PID" ] && kill "$TIMER_PID" 2>/dev/null
    [ "$DRY_RUN" = 1 ] && rm -rf "$LOG_DIR"
    rm -rf ${CONFIG_DIR:+"$CONFIG_DIR"} ${HUB_RUNTIME_DIR:+"$HUB_RUNTIME_DIR"} ${PRIVATE_CONFIG_HOME:+"$PRIVATE_CONFIG_HOME"}
    true
}
trap _cleanup EXIT

CONFIG_DIR="$(mktemp -d /tmp/opusdm-vt-XXXXXX)"
HUB_RUNTIME_DIR="$(mktemp -d /tmp/opusdm-vt-run-XXXXXX)"
PRIVATE_CONFIG_HOME="$(mktemp -d /tmp/opusdm-cfg-XXXXXX)"
_make_private_config "$PRIVATE_CONFIG_HOME"
export XDG_CONFIG_HOME="$PRIVATE_CONFIG_HOME"
# Where the compositor's stdout goes (and where its socket name is read).
COMPOSITOR_LOG="$LOG_DIR/compositor.log"
if [ "$SESSION_MODE" = 1 ]; then
    # The real tables: no Super remapping, no sandbox compositor.json (a
    # compositor.json of the copy, if any, is the owner's own).
    unset OPUSDM_COMPOSITOR_CONFIG
    {
        echo "Session mode: the real hotkey table and built-in bindings (nothing remapped)"
        if [ -f "$PRIVATE_CONFIG_HOME/opusdm/hotkeys.json" ]; then
            jq -r '.[] | select(.global == true) | "  \(.key)  \(.function)"' "$PRIVATE_CONFIG_HOME/opusdm/hotkeys.json" \
                || echo "  (jq failed on hotkeys.json)"
        else
            echo "  no hotkeys.json in the copy: the hub writes its defaults"
        fi
        echo "  Ctrl+Alt+F1..F12         switch VT (always, not configurable)"
    } | tee "$LOG_DIR/tables.txt"
    # The packaged session starts the hub WITHOUT --no-startup-apps: empty the
    # startup apps in the COPY so the owner's apps do not start on the VT.
    # The portal config the session script may write (the first time) must
    # land in a private directory, never through a symlink into the live one.
    PORTAL_DIR="$PRIVATE_CONFIG_HOME/xdg-desktop-portal"
    if [ -L "$PORTAL_DIR" ]; then
        rm "$PORTAL_DIR"
        if [ -d "$LIVE_CONFIG_HOME/xdg-desktop-portal" ]; then
            cp -RL --preserve=mode,timestamps "$LIVE_CONFIG_HOME/xdg-desktop-portal" "$PORTAL_DIR" \
                || _fail "native-vt-check: cannot copy $LIVE_CONFIG_HOME/xdg-desktop-portal"
        else
            mkdir "$PORTAL_DIR"
        fi
    elif [ ! -d "$PORTAL_DIR" ]; then
        mkdir "$PORTAL_DIR"
    fi
    [ ! -L "$PORTAL_DIR" ] || { echo "native-vt-check: $PORTAL_DIR is still a symlink: the session script could write the live portal config" >&2; exit 1; }
    echo "Portal config: private copy $PORTAL_DIR (not a symlink)"
    # Every other entry of the copy is a symlink into the live config home (by
    # design of _make_private_config, as in the default mode): the session
    # script itself writes only the portal config above.
    echo "Other entries of the private config: $(find "$PRIVATE_CONFIG_HOME" -maxdepth 1 -type l | wc -l) symlinks into the live config home (apps may write through them, as in the default mode)"
    DESKTOP_JSON="$PRIVATE_CONFIG_HOME/opusdm/desktop.json"
    if [ -f "$DESKTOP_JSON" ]; then
        jq '.startup_apps = []' "$DESKTOP_JSON" >"$DESKTOP_JSON.new" \
            && mv "$DESKTOP_JSON.new" "$DESKTOP_JSON" \
            || _fail "native-vt-check: jq failed emptying startup_apps in the copy $DESKTOP_JSON"
    fi
    # Stubs of the commands that would reach the live user systemd, the live
    # D-Bus activation environment and the live wallet daemons.
    STUB_DIR="$LOG_DIR/stubs"
    STUB_LOG="$LOG_DIR/stub-calls.log"
    mkdir -p "$STUB_DIR"
    : >"$STUB_LOG"
    for stub in systemctl dbus-update-activation-environment pkill; do
        printf '#!/bin/sh\n# Stub of %s (native-vt-check --session): logs its arguments, does nothing.\nprintf "%%s %s %%s\\n" "$(date +%%H:%%M:%%S)" "$*" >>"%s"\nexit 0\n' \
            "$stub" "$stub" "$STUB_LOG" >"$STUB_DIR/$stub"
        chmod +x "$STUB_DIR/$stub"
    done
    export PATH="$STUB_DIR${COMPOSITOR_FALLBACK_DIR:+:$COMPOSITOR_FALLBACK_DIR}:$PATH"
    # The stubs must be what the session script finds, or the live user would be touched.
    for stub in systemctl dbus-update-activation-environment pkill; do
        if [ "$(command -v "$stub")" != "$STUB_DIR/$stub" ]; then
            # Always exit, also in a dry run: the dry-run stub test and the
            # session would otherwise run the REAL command on the live user.
            echo "native-vt-check: '$stub' resolves to '$(command -v "$stub")', not the stub $STUB_DIR/$stub: refusing to go on" >&2
            exit 1
        fi
    done
    # The session script writes its log under XDG_STATE_HOME/opusdm.
    export XDG_STATE_HOME="$LOG_DIR"
    COMPOSITOR_LOG="$LOG_DIR/opusdm/compositor.log"
    # A private runtime folder: the hub, dock and applets sockets live in
    # XDG_RUNTIME_DIR/opusdm and must not replace the live ones (the
    # compositor clears OPUSDM_HUB_SOCK and friends for its children).
    export XDG_RUNTIME_DIR="$HUB_RUNTIME_DIR"
    export OPUSDM_DEBUG=1
    echo "Configuration: a copy in $PRIVATE_CONFIG_HOME/opusdm (removed at exit); startup apps emptied in the copy"
    echo "Stubs first on PATH: $STUB_DIR (calls logged in $STUB_LOG)"
else
    _make_sandbox_hotkeys "$PRIVATE_CONFIG_HOME/opusdm" | tee "$LOG_DIR/tables.txt"
    {
        _make_sandbox_compositor_config "$CONFIG_DIR/compositor.json"
        echo "  Ctrl+Alt+F1..F12         switch VT (always, not configurable)"
    } | tee -a "$LOG_DIR/tables.txt"
    _warn_hotkey_clashes "$PRIVATE_CONFIG_HOME/opusdm/hotkeys.json" "$CONFIG_DIR/compositor.json"
    export OPUSDM_COMPOSITOR_CONFIG="$CONFIG_DIR/compositor.json"
    echo "Configuration: a copy in $PRIVATE_CONFIG_HOME/opusdm (removed at exit)"
fi

{
    echo "date: $(date -Is)"
    echo "git: $(git -C "$REPO" rev-parse HEAD 2>/dev/null || echo unknown) $(git -C "$REPO" status --porcelain 2>/dev/null | wc -l) changed files"
    echo "tty: $(tty 2>/dev/null || echo unknown) XDG_VTNR=${XDG_VTNR:-} XDG_SESSION_ID=${XDG_SESSION_ID:-} XDG_SEAT=${XDG_SEAT:-}"
    echo "kernel: $(uname -r)"
    echo "timeout: $TIMEOUT s, capture every $CAPTURE_EVERY s"
    echo "mode: $([ "$SESSION_MODE" = 1 ] && echo "session ($SESSION_BIN)" || echo "bare compositor")"
} >"$LOG_DIR/info.txt"

[ "$SESSION_MODE" = 1 ] || {
    echo '# WAYLAND_DISPLAY must be a full path once XDG_RUNTIME_DIR changes.'
    echo 'export WAYLAND_DISPLAY="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"'
    echo "export XDG_RUNTIME_DIR=\"$HUB_RUNTIME_DIR\""
    echo 'unset GDK_BACKEND'
    echo "export PATH=\"$BIN_DIR:\$PATH\""
    echo 'export OPUSDM_DEBUG=1'
    # Never the user's Startup Apps a second time (as run-native.sh).
    echo "\"$HUB_BIN\" --no-startup-apps >\"$LOG_DIR/hub.log\" 2>&1 &"
} >"$CONFIG_DIR/autostart"

# Captures every CAPTURE_EVERY seconds while the compositor of the socket
# $1 runs; a failed capture is logged in capture.log, never fatal.
_capture_loop() {
    local socket="$1" status
    while kill -0 "$COMPOSITOR_PID" 2>/dev/null; do
        sleep "$CAPTURE_EVERY"
        kill -0 "$COMPOSITOR_PID" 2>/dev/null || break
        status=0
        WAYLAND_DISPLAY="$socket" "$CAPTURE_BIN" "$LOG_DIR" >>"$LOG_DIR/capture.log" 2>&1 || status=$?
        [ "$status" = 0 ] || echo "$(date +%H:%M:%S) capture failed with exit code $status" >>"$LOG_DIR/capture.log"
    done
}

# The socket name the compositor prints first on its stdout (in
# compositor.log); empty after SOCKET_WAIT seconds or when it exited.
_wait_socket() {
    local i name
    for ((i = 0; i < SOCKET_WAIT * 10; i++)); do
        name="$(sed -n 's/^WAYLAND_DISPLAY=//p' "$COMPOSITOR_LOG" 2>/dev/null | head -n 1)"
        [ -n "$name" ] && { echo "$name"; return 0; }
        kill -0 "$COMPOSITOR_PID" 2>/dev/null || return 0
        sleep 0.1
    done
}

export OPUSDM_DEBUG=1
if [ "$SESSION_MODE" = 1 ]; then
    # The session script execs the compositor (same PID) and redirects its
    # output to XDG_STATE_HOME/opusdm/compositor.log itself.
    START_CMD=("$SESSION_BIN")
else
    START_CMD=("$COMPOSITOR_BIN" --drm --startup "sh $CONFIG_DIR/autostart")
fi

if [ "$DRY_RUN" = 1 ]; then
    echo "DRY-RUN: mode $([ "$SESSION_MODE" = 1 ] && echo session || echo default)"
    echo "DRY-RUN: command: ${START_CMD[*]}$([ "$SESSION_MODE" = 1 ] || echo " > $COMPOSITOR_LOG")"
    echo "DRY-RUN: compositor log: $COMPOSITOR_LOG"
    for var in HOME XDG_CONFIG_HOME XDG_STATE_HOME XDG_RUNTIME_DIR OPUSDM_COMPOSITOR_CONFIG OPUSDM_DEBUG DBUS_SESSION_BUS_ADDRESS PATH; do
        echo "DRY-RUN: $var=${!var-<unset>}"
    done
    if [ "$SESSION_MODE" = 1 ]; then
        for name in systemctl dbus-update-activation-environment pkill; do
            echo "DRY-RUN: command -v $name -> $(command -v "$name")"
        done
        # What the session script would put on PATH: dist/bin first, then ours.
        echo "DRY-RUN: PATH inside the session script: $DIST_DIR/bin:$PATH"
        echo "DRY-RUN: session script: $SESSION_BIN ($(sha256sum "$SESSION_BIN" | cut -c1-16))"
        echo "DRY-RUN: opusdm-compositor would resolve to: $(PATH="$DIST_DIR/bin:$PATH" command -v opusdm-compositor || echo NOT-FOUND)"
        echo "DRY-RUN: opusdm-hub would resolve to: $(PATH="$DIST_DIR/bin:$PATH" command -v opusdm-hub || echo NOT-FOUND)"
        echo "DRY-RUN: private config opusdm: $(ls "$PRIVATE_CONFIG_HOME/opusdm" | tr '\n' ' ')"
        echo "DRY-RUN: startup_apps in the copy: $(jq -c '.startup_apps' "$PRIVATE_CONFIG_HOME/opusdm/desktop.json" 2>/dev/null || echo n/a)"
        for name in systemctl dbus-update-activation-environment pkill; do
            [ "$(command -v "$name")" = "$STUB_DIR/$name" ] || { echo "native-vt-check: '$name' is not the stub: no stub test" >&2; exit 1; }
        done
        echo "DRY-RUN: stub test:"
        systemctl --user try-restart xdg-desktop-portal-gtk.service xdg-desktop-portal.service
        dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY
        pkill -u "$(id -u)" -x 'ksecretd|kwalletd5|kwalletd6'
        sed 's/^/DRY-RUN:   /' "$STUB_LOG"
    fi
    rm -rf "$LOG_DIR"
    exit 0
fi

echo "Starting $([ "$SESSION_MODE" = 1 ] && echo "$SESSION_BIN" || echo "opusdm-compositor --drm") (end it with Ctrl+Alt+BackSpace)"
# A process group of its own, as run-native.sh: the cleanup below reaches
# everything left in it.
set -m
if [ "$SESSION_MODE" = 1 ]; then
    mkdir -p "$LOG_DIR/opusdm"
    "${START_CMD[@]}" >>"$LOG_DIR/session.out" 2>&1 &
else
    "${START_CMD[@]}" >"$COMPOSITOR_LOG" 2>&1 &
fi
COMPOSITOR_PID=$!
set +m
trap 'kill -TERM "$COMPOSITOR_PID" 2>/dev/null; true' TERM INT HUP

SOCKET="$(_wait_socket)"
if [ -n "$SOCKET" ]; then
    echo "$(date +%H:%M:%S) compositor socket $SOCKET" >>"$LOG_DIR/capture.log"
    _capture_loop "$SOCKET" &
    CAPTURE_PID=$!
else
    echo "$(date +%H:%M:%S) no socket name from the compositor in $SOCKET_WAIT s: no captures" >>"$LOG_DIR/capture.log"
fi
if [ "$TIMEOUT" != "0" ]; then
    ( sleep "$TIMEOUT"; echo "$(date +%H:%M:%S) timeout of $TIMEOUT s: SIGTERM to the compositor" >>"$LOG_DIR/info.txt"; kill -TERM "$COMPOSITOR_PID" 2>/dev/null; sleep 5; kill -KILL "$COMPOSITOR_PID" 2>/dev/null ) &
    TIMER_PID=$!
fi

STATUS=0
wait "$COMPOSITOR_PID" || STATUS=$?
# A trapped signal ends `wait` early: wait again until the compositor is gone.
while kill -0 "$COMPOSITOR_PID" 2>/dev/null; do
    STATUS=0
    wait "$COMPOSITOR_PID" || STATUS=$?
done
echo "$(date +%H:%M:%S) compositor exited with status $STATUS" >>"$LOG_DIR/info.txt"
# What is left in the compositor's process group (the hub has its own,
# which the compositor ends itself).
kill -TERM -- "-$COMPOSITOR_PID" 2>/dev/null || true

echo "================================================================"
echo "opusdm-compositor exited with status $STATUS"
echo "Log folder: $LOG_DIR"
ls -1 "$LOG_DIR"
echo "================================================================"
exit "$STATUS"
