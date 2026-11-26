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
#    - The global hotkeys of the hub have Super added (as in run-native.sh:
#      Ctrl+Shift+space is Ctrl+Shift+Super+space here); the window manager
#      keys are the Ctrl+Super ones printed at start.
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
# Refuses to run unless started from a text console (XDG_SESSION_TYPE=tty,
# no DISPLAY, no WAYLAND_DISPLAY): never inside a graphical session.
# Always on a private D-Bus session bus (the script runs itself again under
# dbus-run-session): the hub here must not take the names of the live hub.
#
# Usage: scripts/native-vt-check.sh

set -euo pipefail

# Exit conditions up front: only from a text console.
if [ "${XDG_SESSION_TYPE:-}" != "tty" ]; then
    echo "native-vt-check: XDG_SESSION_TYPE is '${XDG_SESSION_TYPE:-}', not 'tty': run it from a text console (Ctrl+Alt+F3, log in)" >&2
    exit 1
fi
if [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; then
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

LOG_DIR="$HOME/opusdm-vt-check-$(date +%Y%m%d-%H%M%S)"
mkdir -p "$LOG_DIR"
echo "================================================================"
echo "Log folder: $LOG_DIR"
echo "================================================================"

echo "Building opusdm (release) and the capture example"
cargo build --release --workspace
cargo build --release -p opusdm-compositor --example capture

BIN_DIR="$REPO/target/release"
HUB_BIN="$BIN_DIR/opusdm-hub"
COMPOSITOR_BIN="$BIN_DIR/opusdm-compositor"
CAPTURE_BIN="$BIN_DIR/examples/capture"
for bin in "$HUB_BIN" "$COMPOSITOR_BIN" "$CAPTURE_BIN"; do
    [ -x "$bin" ] || { echo "native-vt-check: $bin not built" >&2; exit 1; }
done

# Where the live configuration is read from (never written).
LIVE_CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"

# Built-in bindings of the sandbox compositor.json, as "name key" pairs.
# Same table as SANDBOX_BUILTINS in run-native.sh.
SANDBOX_BUILTINS=(
    "switcher_next Ctrl+Super+Tab"
    "switcher_prev Ctrl+Shift+Super+Tab"
    "switcher_all Ctrl+Alt+Super+Tab"
    "close Ctrl+Super+F4"
    "desktop_left Ctrl+Super+Left"
    "desktop_right Ctrl+Super+Right"
    "desktop_1 Ctrl+Shift+Super+F1"
    "desktop_2 Ctrl+Shift+Super+F2"
    "desktop_3 Ctrl+Shift+Super+F3"
    "desktop_4 Ctrl+Shift+Super+F4"
    "send_left Ctrl+Shift+Super+Left"
    "send_right Ctrl+Shift+Super+Right"
    "show_desktop Ctrl+Super+d"
    "lower Ctrl+Super+Escape"
    "focus_left Ctrl+Alt+Super+Left"
    "focus_right Ctrl+Alt+Super+Right"
    "focus_up Ctrl+Alt+Super+Up"
    "focus_down Ctrl+Alt+Super+Down"
    "window_menu Super+Alt+space"
)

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
    rm -rf ${CONFIG_DIR:+"$CONFIG_DIR"} ${HUB_RUNTIME_DIR:+"$HUB_RUNTIME_DIR"} ${PRIVATE_CONFIG_HOME:+"$PRIVATE_CONFIG_HOME"}
    true
}
trap _cleanup EXIT

# Fills the folder $1 as a private XDG_CONFIG_HOME: `opusdm` is a copy of
# the live one (cp -RL, refused when a symlink is left), every other entry
# of the live config home is a symlink to it. As run-native.sh.
_make_private_config() {
    local dest="$1" entry name links
    if [ -d "$LIVE_CONFIG_HOME/opusdm" ]; then
        cp -RL --preserve=mode,timestamps "$LIVE_CONFIG_HOME/opusdm" "$dest/opusdm" \
            || { echo "Cannot copy $LIVE_CONFIG_HOME/opusdm (a dangling symlink in it?): the check needs a full copy" >&2; exit 1; }
        [ ! -L "$dest/opusdm" ] || { echo "The copy $dest/opusdm is a symlink: the check would write the live configuration" >&2; exit 1; }
        links="$(find "$dest/opusdm" -type l)"
        [ -z "$links" ] || { echo "The copy of the configuration still holds symlinks, the check would write through them:" >&2; echo "$links" >&2; exit 1; }
    else
        echo "No $LIVE_CONFIG_HOME/opusdm: the hub starts from an empty configuration" >&2
        mkdir "$dest/opusdm"
    fi
    for entry in "$LIVE_CONFIG_HOME"/* "$LIVE_CONFIG_HOME"/.[!.]*; do
        [ -e "$entry" ] || [ -L "$entry" ] || continue
        name="$(basename "$entry")"
        [ "$name" = "opusdm" ] && continue
        ln -s "$entry" "$dest/$name"
    done
}

# Rewrites the hotkeys.json of the copy in $1: every global entry without
# Super gets `Super+` before its key name. As run-native.sh.
_make_sandbox_hotkeys() {
    local file="$1/hotkeys.json"
    if [ ! -f "$file" ]; then
        echo "No hotkeys.json in the configuration: the hub writes its defaults" >&2
        return 0
    fi
    jq 'map(if .global == true and ((.key | split("+") | .[:-1] | map(ascii_downcase) | any(. == "super")) | not)
            then .key |= (split("+") | .[:-1] + ["Super"] + .[-1:] | join("+"))
            else . end)' "$file" >"$file.new" \
        || { echo "jq failed writing the sandbox hotkey table from $file" >&2; return 1; }
    mv "$file.new" "$file"
    echo "Global hotkeys (Super+ added):"
    jq -r '.[] | select(.global == true) | "  \(.key)  \(.function)"' "$file"
}

# Writes the sandbox compositor.json to $1 from SANDBOX_BUILTINS and prints
# it. As run-native.sh.
_make_sandbox_compositor_config() {
    local file="$1" entry
    printf '%s\n' "${SANDBOX_BUILTINS[@]}" \
        | jq -R -s 'split("\n") | map(select(length > 0) | split(" ") | {(.[0]): .[1]}) | add' >"$file" \
        || { echo "jq failed writing the sandbox compositor.json $file" >&2; return 1; }
    echo "Built-in bindings (compositor.json):"
    for entry in "${SANDBOX_BUILTINS[@]}"; do
        printf '  %-24s %s\n' "${entry#* }" "${entry%% *}"
    done
    echo "  Ctrl+Alt+BackSpace       quit"
    echo "  Ctrl+Alt+F1..F12         switch VT (always, not configurable)"
}

CONFIG_DIR="$(mktemp -d /tmp/opusdm-vt-XXXXXX)"
HUB_RUNTIME_DIR="$(mktemp -d /tmp/opusdm-vt-run-XXXXXX)"
PRIVATE_CONFIG_HOME="$(mktemp -d /tmp/opusdm-cfg-XXXXXX)"
_make_private_config "$PRIVATE_CONFIG_HOME"
_make_sandbox_hotkeys "$PRIVATE_CONFIG_HOME/opusdm" | tee "$LOG_DIR/tables.txt"
export XDG_CONFIG_HOME="$PRIVATE_CONFIG_HOME"
_make_sandbox_compositor_config "$CONFIG_DIR/compositor.json" | tee -a "$LOG_DIR/tables.txt"
export OPUSDM_COMPOSITOR_CONFIG="$CONFIG_DIR/compositor.json"
echo "Configuration: a copy in $PRIVATE_CONFIG_HOME/opusdm (removed at exit)"

{
    echo "date: $(date -Is)"
    echo "git: $(git -C "$REPO" rev-parse HEAD 2>/dev/null || echo unknown) $(git -C "$REPO" status --porcelain 2>/dev/null | wc -l) changed files"
    echo "tty: $(tty 2>/dev/null || echo unknown) XDG_VTNR=${XDG_VTNR:-} XDG_SESSION_ID=${XDG_SESSION_ID:-} XDG_SEAT=${XDG_SEAT:-}"
    echo "kernel: $(uname -r)"
    echo "timeout: $TIMEOUT s, capture every $CAPTURE_EVERY s"
} >"$LOG_DIR/info.txt"

{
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
        name="$(sed -n 's/^WAYLAND_DISPLAY=//p' "$LOG_DIR/compositor.log" 2>/dev/null | head -n 1)"
        [ -n "$name" ] && { echo "$name"; return 0; }
        kill -0 "$COMPOSITOR_PID" 2>/dev/null || return 0
        sleep 0.1
    done
}

echo "Starting opusdm-compositor --drm (end it with Ctrl+Alt+BackSpace)"
export OPUSDM_DEBUG=1
# A process group of its own, as run-native.sh: the cleanup below reaches
# everything left in it.
set -m
"$COMPOSITOR_BIN" --drm --startup "sh $CONFIG_DIR/autostart" >"$LOG_DIR/compositor.log" 2>&1 &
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
