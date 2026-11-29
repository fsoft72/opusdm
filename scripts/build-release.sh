#!/bin/sh
# Build OpusDM in release mode and stage everything needed to deploy it in ./dist.
#
# Layout of dist/:
#   bin/      opusdm-hub, opusdm-lister, opusdm-settings, opusdm-dock, opusdm-run,
#             opusdm-shot, opusdm-terminal, opusdm-player, opusdm-viewer, opusdm-input-config, opusdm-screen, opusdm-apps-editor,
#             opusdm-network-manager, opusdm-printer-manager, opusdm-bluetooth-manager, opusdm-polkit, opusdm-notify, opusdm-keyring-watch,
#             opusdm-applets, opusdm-applet-browser, opusdm-share-chooser,
#             opusdm-compositor
#             (the hub finds opusdm-lister next to itself, keep them together)
#   config/   openbox-rc.xml, picom.conf, labwc-rc.xml, wayfire.ini,
#             opusdm-portals.conf, opusdmnative-portals.conf,
#             xdg-desktop-portal-wlr-opusdm.conf, pipewire-screencast.conf
#             (native session screen sharing)
#   themes/   <slug>.zip theme packages
#   share/    themes/OpusDMTheme, the Openbox window theme (installed in /usr/share/themes)
#   opusdm-session            X11 session script (Openbox + picom + opusdm-hub)
#   opusdm-session-wayland    Wayland session script (labwc|wayfire as its
#                             argument, + opusdm-hub)
#   opusdm-session-native     native session script (opusdm-compositor --drm, started
#                             on a VT, + opusdm-hub as its startup command)
#   opusdm.desktop            "OpusDM (X11)" xsession entry template
#   opusdm-wayland.desktop    "OpusDM (<compositor>)" wayland-session entry
#                             template (prefix and compositor set by install.sh)
#   opusdm-native.desktop     "OpusDM (native)" wayland-session entry template
#                             (install.sh installs it, with opusdm-session-native,
#                             only when bin/opusdm-compositor is present)
#   install.sh                copies dist to a prefix and registers the
#                             session(s): install.sh --x11 | --wayland labwc|wayfire [prefix]
set -eu
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
DIST="$REPO_ROOT/dist"
BINARIES="opusdm-hub opusdm-lister opusdm-settings opusdm-dock opusdm-run opusdm-shot opusdm-terminal opusdm-player opusdm-viewer opusdm-input-config opusdm-screen opusdm-apps-editor opusdm-network-manager opusdm-printer-manager opusdm-bluetooth-manager opusdm-polkit opusdm-notify opusdm-keyring-watch opusdm-applets opusdm-applet-browser opusdm-share-chooser"

cd "$REPO_ROOT"

echo "Building workspace (release)"
cargo build --release --workspace

echo "Packaging themes"
cargo run --release -p xtask -- package-themes

# Start from a clean dist so removed files do not linger
rm -rf "$DIST"
mkdir -p "$DIST/bin" "$DIST/config" "$DIST/themes"

for b in $BINARIES; do
    src="$REPO_ROOT/target/release/$b"
    if [ ! -x "$src" ]; then
        echo "build-release: missing binary $src" >&2
        exit 1
    fi
    cp "$src" "$DIST/bin/$b"
done

# The native compositor: it ships in its own package (opusdm-compositor), so
# build-deb.sh keeps it out of the opusdm one
src="$REPO_ROOT/target/release/opusdm-compositor"
if [ ! -x "$src" ]; then
    echo "build-release: missing binary $src" >&2
    exit 1
fi
cp "$src" "$DIST/bin/opusdm-compositor"

# Folder opener behind the opusdm-lister.desktop entry (inode/directory)
cp "$REPO_ROOT/scripts/opusdm-open-folder" "$DIST/bin/opusdm-open-folder"
cp "$REPO_ROOT/assets/desktop/opusdm-lister.desktop" "$DIST/opusdm-lister.desktop"

# Shared window icon (hicolor "opusdm") and one desktop entry per app,
# named after its application id: Wayland compositors find the icon through it
mkdir -p "$DIST/share/icons/hicolor/512x512/apps" "$DIST/share/applications"
cp "$REPO_ROOT/assets/ball.png" "$DIST/share/icons/hicolor/512x512/apps/opusdm.png"
# Per-app icons: assets/apps/maps.txt lists "org.opusdm.<Id>.desktop:<file>.svg".
# The SVG is installed as hicolor "org.opusdm.<Id>" and named by the entry; an
# app with no SVG in the map keeps the shared "opusdm" icon.
mkdir -p "$DIST/share/icons/hicolor/scalable/apps"
app_icon() {
    svg=$(grep "^org\.opusdm\.$1\.desktop:" "$REPO_ROOT/assets/apps/maps.txt" | cut -d: -f2)
    if [ -z "$svg" ]; then echo opusdm; return; fi
    if [ ! -f "$REPO_ROOT/assets/apps/icons/$svg" ]; then
        echo "build-release: missing icon assets/apps/icons/$svg for $1" >&2
        exit 1
    fi
    cp "$REPO_ROOT/assets/apps/icons/$svg" "$DIST/share/icons/hicolor/scalable/apps/org.opusdm.$1.svg"
    echo "org.opusdm.$1"
}
# Hidden entries: session components, not meant to be launched by hand
for pair in Hub:hub Lister:lister Dock:dock PolkitAgent:polkit Notify:notify Applets:applets; do
    id="${pair%%:*}"
    bin="opusdm-${pair#*:}"
    icon=$(app_icon "$id")
    printf '[Desktop Entry]\nType=Application\nName=OpusDM %s\nExec=%s\nIcon=%s\nTerminal=false\nNoDisplay=true\n' "$id" "$bin" "$icon" > "$DIST/share/applications/org.opusdm.$id.desktop"
done
# Visible entries: stand-alone apps, shown in menus and launchers.
# Format: Id|binary|Name|Comment|Categories
while IFS='|' read -r id bin name comment cats; do
    [ -n "$id" ] || continue
    icon=$(app_icon "$id")
    printf '[Desktop Entry]\nType=Application\nName=%s\nComment=%s\nExec=%s\nIcon=%s\nTerminal=false\nCategories=%s\nStartupWMClass=org.opusdm.%s\n' "$name" "$comment" "$bin" "$icon" "$cats" "$id" > "$DIST/share/applications/org.opusdm.$id.desktop"
done <<'APPS'
Terminal|opusdm-terminal|OpusDM Terminal|Terminal emulator|System;TerminalEmulator;
Run|opusdm-run|OpusDM Run|Run a command or open a file|Utility;
Shot|opusdm-shot|OpusDM Shot|Take screenshots|Graphics;
Player|opusdm-player|OpusDM Player|Play audio and video|AudioVideo;Player;
Viewer|opusdm-viewer|OpusDM Viewer|View images and documents|Graphics;Viewer;
Settings|opusdm-settings|OpusDM Settings|Configure the desktop|Settings;
InputConfig|opusdm-input-config|OpusDM Input|Keyboard, mouse and touchpad settings|Settings;HardwareSettings;
Screen|opusdm-screen|OpusDM Screen|Monitors and resolution settings|Settings;HardwareSettings;
AppsEditor|opusdm-apps-editor|OpusDM Apps Editor|Edit the applications list|Settings;
NetworkManager|opusdm-network-manager|OpusDM Network|Network connections|Settings;
PrinterManager|opusdm-printer-manager|OpusDM Printers|Printers and print jobs|Settings;HardwareSettings;
BluetoothManager|opusdm-bluetooth-manager|OpusDM Bluetooth|Bluetooth devices|Settings;HardwareSettings;
AppletBrowser|opusdm-applet-browser|OpusDM Applets|Browse and add panel applets|Settings;
APPS

cp "$REPO_ROOT/openbox-rc.xml" "$REPO_ROOT/picom.conf" "$REPO_ROOT/labwc-rc.xml" "$REPO_ROOT/wayfire.ini" "$REPO_ROOT/opusdm-portals.conf" "$DIST/config/"
# Native session only: the portals file with the wlr screen sharing backend and
# the portal-wlr settings template (install.sh and the opusdm-compositor package
# put the template in /etc/xdg/xdg-desktop-portal-wlr/OpusDMNative) and the
# PipeWire client rule that keeps screen-cast streams off a returning webcam
cp "$REPO_ROOT/opusdmnative-portals.conf" "$REPO_ROOT/xdg-desktop-portal-wlr-opusdm.conf" "$REPO_ROOT/pipewire-screencast.conf" "$DIST/config/"
cp "$REPO_ROOT"/target/themes/*.zip "$DIST/themes/"
# Openbox theme (OpusDMTheme): install.sh puts it in /usr/share/themes so root sees it too
cp -r "$REPO_ROOT/assets/openbox-share/." "$DIST/share/"

# X11 session script: resolves its own location, so dist can live anywhere
cat > "$DIST/opusdm-session" <<'SESSION'
#!/bin/sh
# OpusDM X11 session: compositor, hub and Openbox as the window manager.
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

# Hotkeys such as exec:opusdm-run find the OpusDM binaries by name.
export PATH="$HERE/bin:$PATH"

# The login also starts KDE's wallet daemons (pam_kwallet5), which compete with
# gnome-keyring for org.freedesktop.secrets. OpusDM keeps its secrets in
# gnome-keyring: stop them so only one Secret Service answers.
pkill -u "$(id -u)" -x 'ksecretd|kwalletd5|kwalletd6' || true

# Name the desktop (the portals and apps such as Brave read it) and hand it to
# D-Bus and systemd, so apps started by activation (portals, keyring prompts)
# see the same environment as the session.
export XDG_CURRENT_DESKTOP=OpusDM
export XDG_SESSION_TYPE=x11
dbus-update-activation-environment --systemd DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE \
    || echo "opusdm-session: cannot update the D-Bus activation environment" >&2

# picom runs on a per-user copy of its config: the hub rewrites the opacity
# keys of that copy (Settings, Windows tab) and signals picom to reload it.
export OPUSDM_PICOM_BASE="$HERE/config/picom.conf"
PICOM_USER_CONF="${XDG_CONFIG_HOME:-$HOME/.config}/opusdm/picom.conf"
if command -v picom >/dev/null 2>&1; then
    mkdir -p "$(dirname "$PICOM_USER_CONF")"
    [ -f "$PICOM_USER_CONF" ] || cp "$OPUSDM_PICOM_BASE" "$PICOM_USER_CONF"
    picom --config "$PICOM_USER_CONF" &
fi
"$HERE/bin/opusdm-hub" &
exec openbox --config-file "$HERE/config/openbox-rc.xml"
SESSION
chmod +x "$DIST/opusdm-session"

# Wayland session script: Wayfire or labwc as the compositor, the hub
# started by it.
cat > "$DIST/opusdm-session-wayland" <<'SESSION'
#!/bin/sh
# OpusDM Wayland session: opusdm-hub started by the compositor.
# Usage: opusdm-session-wayland labwc|wayfire
# The login entry written by install.sh names the compositor. Without the
# argument, OPUSDM_COMPOSITOR=wayfire|labwc is used, else Wayfire when it is
# installed (its IPC gives the pager the window positions), else labwc.
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

# "--hub": run by Wayfire's autostart, inside the compositor. Wayfire, unlike
# labwc, does not hand its WAYLAND_DISPLAY to D-Bus and systemd, so the
# portal backends could not open a display and every GTK app (the hub too)
# waited 25 s for the Settings portal before showing a window. Hand the
# environment over, restart portals left from an earlier session so they
# pick it up, then become the hub.
if [ "${1:-}" = "--hub" ]; then
    dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE WAYFIRE_SOCKET \
        || echo "opusdm-session-wayland: cannot update the D-Bus activation environment" >&2
    systemctl --user try-restart xdg-desktop-portal-gtk.service xdg-desktop-portal.service \
        || echo "opusdm-session-wayland: cannot restart the portals" >&2
    exec "$HERE/bin/opusdm-hub"
fi

case "${1:-}" in
    labwc|wayfire) COMPOSITOR="$1" ;;
    "") COMPOSITOR="${OPUSDM_COMPOSITOR:-}" ;;
    *) echo "opusdm-session-wayland: unknown compositor $1 (labwc or wayfire)" >&2; exit 2 ;;
esac
if [ -z "$COMPOSITOR" ]; then
    if command -v wayfire >/dev/null 2>&1; then COMPOSITOR=wayfire; else COMPOSITOR=labwc; fi
fi

# The login also starts KDE's wallet daemons (pam_kwallet5), which compete with
# gnome-keyring for org.freedesktop.secrets. OpusDM keeps its secrets in
# gnome-keyring: stop them so only one Secret Service answers.
pkill -u "$(id -u)" -x 'ksecretd|kwalletd5|kwalletd6' || true

# Hotkeys such as exec:opusdm-run find the OpusDM binaries by name.
export PATH="$HERE/bin:$PATH"
export XDG_SESSION_TYPE=wayland
# GTK must not be pushed onto XWayland by a leftover setting.
unset GDK_BACKEND

# The portal backends of the OpusDM desktop (GTK), made the first time and
# then left to the user.
PORTALS_CONF="${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal/opusdm-portals.conf"
if [ ! -f "$PORTALS_CONF" ]; then
    mkdir -p "$(dirname "$PORTALS_CONF")"
    cp "$HERE/config/opusdm-portals.conf" "$PORTALS_CONF"
fi

if [ "$COMPOSITOR" = "wayfire" ]; then
    # Wayfire reads a per-user copy of the OpusDM wayfire.ini (made the first
    # time, then left to the user), not ~/.config/wayfire.ini: a Wayfire
    # setup of the user's own stays untouched. It starts $OPUSDM_HUB, this
    # script again with --hub.
    WAYFIRE_INI="${XDG_CONFIG_HOME:-$HOME/.config}/opusdm/wayfire.ini"
    if [ ! -f "$WAYFIRE_INI" ]; then
        mkdir -p "$(dirname "$WAYFIRE_INI")"
        cp "$HERE/config/wayfire.ini" "$WAYFIRE_INI"
    fi
    export OPUSDM_HUB="$HERE/opusdm-session-wayland --hub"
    # Wayfire's output goes to its own log (the previous run's is kept as
    # wayfire.log.1). OPUSDM_WAYFIRE_DEBUG=1, or the file wayfire-debug next
    # to wayfire.ini (a login manager sets no variables), adds -d.
    LOG_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/opusdm"
    mkdir -p "$LOG_DIR"
    [ -f "$LOG_DIR/wayfire.log" ] && mv -f "$LOG_DIR/wayfire.log" "$LOG_DIR/wayfire.log.1"
    WAYFIRE_DEBUG=""
    if [ "${OPUSDM_WAYFIRE_DEBUG:-0}" = "1" ] || [ -f "$(dirname "$WAYFIRE_INI")/wayfire-debug" ]; then
        WAYFIRE_DEBUG="-d"
    fi
    exec wayfire $WAYFIRE_DEBUG -c "$WAYFIRE_INI" >"$LOG_DIR/wayfire.log" 2>&1
fi

# labwc reads ~/.config/labwc/rc.xml. The first time, start from the OpusDM
# one; the hub then keeps its own marked blocks in it (global hotkeys, input
# settings) and never touches the rest.
LABWC_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/labwc"
if [ ! -f "$LABWC_DIR/rc.xml" ]; then
    mkdir -p "$LABWC_DIR"
    cp "$HERE/config/labwc-rc.xml" "$LABWC_DIR/rc.xml"
fi

# -s (not -S): the session lives as long as labwc, so restarting the hub
# (scripts/live-update.sh) does not log the user out.
exec labwc -s "$HERE/bin/opusdm-hub"
SESSION
chmod +x "$DIST/opusdm-session-wayland"

cat > "$DIST/opusdm.desktop" <<'DESKTOP'
[Desktop Entry]
Name=OpusDM (X11)
Comment=OpusDM desktop on Openbox
Exec=@PREFIX@/opusdm-session
Type=Application
DESKTOP

cat > "$DIST/opusdm-wayland.desktop" <<'DESKTOP'
[Desktop Entry]
Name=OpusDM (@COMPOSITOR@)
Comment=OpusDM desktop on @COMPOSITOR@
Exec=@PREFIX@/opusdm-session-wayland @COMPOSITOR@
Type=Application
DesktopNames=OpusDM;wlroots
DESKTOP

cat > "$DIST/opusdm-session-native" <<'SESSION'
#!/bin/sh
# OpusDM native session: opusdm-compositor on the DRM backend (the login
# manager starts this script on a VT), with opusdm-hub started by the
# compositor as its startup command.
# Usage: opusdm-session-native            start the session
#        opusdm-session-native --hub      internal: the startup command
# OPUSDM_DEBUG=1, or the file native-debug next to the OpusDM config (a login
# manager sets no variables), turns on the compositor's debug log.
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

# "--hub": run by the compositor as its startup command, so WAYLAND_DISPLAY,
# DISPLAY (XWayland, absent when Xwayland is missing) and
# OPUSDM_COMPOSITOR_SOCKET are already in the environment. Hand the
# environment over to D-Bus and systemd (the portal backends could not open a
# display otherwise and every GTK app, the hub too, would wait 25 s for the
# Settings portal; the screen sharing chooser needs the compositor socket),
# restart portals left from an earlier session so they pick it up (the wlr one
# too: it must see this session's WAYLAND_DISPLAY and XDG_CURRENT_DESKTOP),
# then become the hub.
if [ "${1:-}" = "--hub" ]; then
    [ -n "${DISPLAY:-}" ] || echo "opusdm-session-native: DISPLAY is not set (no XWayland): X11 apps will not start" >&2
    # portal-wlr hands out transient restore tokens (kept in its memory only):
    # Brave and Chrome open two portal sessions for one "share" and the second
    # one then starts without asking again.
    export XDPW_PERSIST_MODE=transient
    dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE OPUSDM_COMPOSITOR_SOCKET XDPW_PERSIST_MODE \
        || echo "opusdm-session-native: cannot update the D-Bus activation environment" >&2
    systemctl --user try-restart xdg-desktop-portal-gtk.service xdg-desktop-portal.service \
        || echo "opusdm-session-native: cannot restart the portals" >&2
    # Its own call: a wlr unit that is not installed must never stop the restart above
    systemctl --user try-restart xdg-desktop-portal-wlr.service \
        || echo "opusdm-session-native: cannot restart xdg-desktop-portal-wlr (screen sharing needs it)" >&2
    exec "$HERE/bin/opusdm-hub"
fi

if [ -n "${1:-}" ]; then
    echo "opusdm-session-native: unknown argument $1 (only --hub)" >&2
    exit 2
fi

# The login also starts KDE's wallet daemons (pam_kwallet5), which compete with
# gnome-keyring for org.freedesktop.secrets. OpusDM keeps its secrets in
# gnome-keyring: stop them so only one Secret Service answers.
pkill -u "$(id -u)" -x 'ksecretd|kwalletd5|kwalletd6' || true

# Hotkeys such as exec:opusdm-run find the OpusDM binaries by name.
export PATH="$HERE/bin:$PATH"
export XDG_SESSION_TYPE=wayland
# OpusDMNative first: xdg-desktop-portal picks opusdmnative-portals.conf (wlr
# screen sharing) and xdg-desktop-portal-wlr reads its OpusDMNative settings;
# everything that matches OpusDM still matches.
export XDG_CURRENT_DESKTOP=OpusDMNative:OpusDM
# GTK must not be pushed onto XWayland by a leftover setting.
unset GDK_BACKEND

# The portal backends of the native session (GTK, wlr for screen sharing), made
# the first time and then left to the user. opusdm-portals.conf is not touched.
PORTALS_CONF="${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal/opusdmnative-portals.conf"
if [ ! -f "$PORTALS_CONF" ]; then
    # A failed copy must not stop the login: say so (stderr, which the session
    # log of the login manager keeps) and go on, without screen sharing.
    { mkdir -p "$(dirname "$PORTALS_CONF")" && cp "$HERE/config/opusdmnative-portals.conf" "$PORTALS_CONF"; } \
        || echo "opusdm-session-native: cannot copy opusdmnative-portals.conf to $PORTALS_CONF: screen sharing will not work" >&2
fi

# PipeWire client rule: a screen-cast consumer stream (browser) is never moved by
# WirePlumber onto the webcam that comes back after a VT switch. Made the first
# time and then left to the user; it applies to every PipeWire client of the
# user (all sessions), see docs/WAYLAND-PORT.md.
PIPEWIRE_RULE="${XDG_CONFIG_HOME:-$HOME/.config}/pipewire/client.conf.d/90-opusdm-screencast.conf"
if [ ! -f "$PIPEWIRE_RULE" ]; then
    { mkdir -p "$(dirname "$PIPEWIRE_RULE")" && cp "$HERE/config/pipewire-screencast.conf" "$PIPEWIRE_RULE"; } \
        || echo "opusdm-session-native: cannot copy pipewire-screencast.conf to $PIPEWIRE_RULE: screen sharing may freeze after a VT switch" >&2
fi

# The compositor's output goes to its own log (the previous run's is kept as
# compositor.log.1): a login manager shows no terminal.
CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/opusdm"
LOG_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/opusdm"
if [ -f "$CONFIG_DIR/native-debug" ]; then
    export OPUSDM_DEBUG=1
fi

# A log that cannot be prepared must not stop the login (a black screen): say
# so on stderr and start the compositor without the redirect.
LOG_OK=1
mkdir -p "$LOG_DIR" || { echo "opusdm-session-native: cannot create $LOG_DIR, starting without a log file" >&2; LOG_OK=0; }
if [ "$LOG_OK" -eq 1 ] && [ -f "$LOG_DIR/compositor.log" ]; then
    mv -f "$LOG_DIR/compositor.log" "$LOG_DIR/compositor.log.1" \
        || echo "opusdm-session-native: cannot rotate $LOG_DIR/compositor.log, it will be overwritten" >&2
fi
# A redirect that fails on "exec" ends a non-interactive sh before the
# fallback below: probe the log file first (in a subshell, so a failure
# here only returns non-zero).
if [ "$LOG_OK" -eq 1 ] && ! ( : >>"$LOG_DIR/compositor.log" ) 2>/dev/null; then
    echo "opusdm-session-native: cannot write $LOG_DIR/compositor.log, starting without a log file" >&2
    LOG_OK=0
fi
if [ "$LOG_OK" -eq 1 ]; then
    exec opusdm-compositor --drm --startup "$HERE/opusdm-session-native --hub" >"$LOG_DIR/compositor.log" 2>&1
fi
exec opusdm-compositor --drm --startup "$HERE/opusdm-session-native --hub"
SESSION
chmod +x "$DIST/opusdm-session-native"

cat > "$DIST/opusdm-native.desktop" <<'DESKTOP'
[Desktop Entry]
Name=OpusDM (native)
Comment=OpusDM desktop on its own Wayland compositor
Exec=@PREFIX@/opusdm-session-native
Type=Application
DesktopNames=OpusDM
DESKTOP

cat > "$DIST/install.sh" <<'INSTALL'
#!/bin/sh
# Copy this dist to a prefix and register the OpusDM session(s) for the login
# manager (SDDM, GDM, LightDM...).
# Usage: ./install.sh --x11|--wayland labwc|wayfire [--wayland labwc|wayfire] [prefix]
#   --x11              register "OpusDM (X11)" (Openbox + picom) in /usr/share/xsessions
#   --wayland labwc    register "OpusDM (labwc)" in /usr/share/wayland-sessions
#   --wayland wayfire  register "OpusDM (wayfire)" in /usr/share/wayland-sessions
#   At least one session is required; --wayland can be given once per compositor.
#   prefix             default /opt/opusdm (needs sudo)
set -eu
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
PREFIX=/opt/opusdm
X11=0
# Space separated Wayland compositors to register a session for
COMPOSITORS=""

usage() {
    sed -n '4,9p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --x11) X11=1 ;;
        --wayland)
            [ $# -ge 2 ] || { echo "install: --wayland needs the compositor: labwc or wayfire" >&2; usage; }
            case "$2" in
                labwc|wayfire) ;;
                *) echo "install: unknown compositor $2 (labwc or wayfire)" >&2; usage ;;
            esac
            case " $COMPOSITORS " in
                *" $2 "*) ;;
                *) COMPOSITORS="${COMPOSITORS:+$COMPOSITORS }$2" ;;
            esac
            shift ;;
        -h|--help) usage ;;
        -*) echo "install: unknown option $1" >&2; usage ;;
        *) PREFIX="$1" ;;
    esac
    shift
done

# Exit conditions up front
[ "$X11" -eq 1 ] || [ -n "$COMPOSITORS" ] || { echo "install: choose the session: --x11 and/or --wayland labwc|wayfire" >&2; usage; }
for COMPOSITOR in $COMPOSITORS; do
    command -v "$COMPOSITOR" >/dev/null 2>&1 || { echo "install: $COMPOSITOR is not installed, the \"OpusDM ($COMPOSITOR)\" session needs it (package: $COMPOSITOR)" >&2; exit 1; }
done
if [ "$X11" -eq 1 ] && ! command -v openbox >/dev/null 2>&1; then
    echo "install: warning: openbox is not installed, the X11 session needs it (package: openbox)" >&2
fi
if [ -n "$COMPOSITORS" ]; then
    command -v wlr-randr >/dev/null 2>&1 || echo "install: warning: wlr-randr is not installed, the screen settings need it (package: wlr-randr)" >&2
fi

if [ "$(id -u)" -eq 0 ]; then SUDO=""; else SUDO="sudo"; fi

$SUDO mkdir -p "$PREFIX/bin"
$SUDO cp -r "$HERE/config" "$HERE/themes" "$PREFIX/"
$SUDO mkdir -p /usr/share/themes
$SUDO cp -r "$HERE/share/themes/." /usr/share/themes/
# Binaries and session scripts of a running OpusDM cannot be overwritten in
# place ("Text file busy"): copy each next to it, then rename it over the old one.
for f in "$HERE"/bin/* "$HERE/opusdm-session" "$HERE/opusdm-session-wayland"; do
    case "$f" in "$HERE"/bin/*) DEST="$PREFIX/bin/$(basename "$f")" ;; *) DEST="$PREFIX/$(basename "$f")" ;; esac
    $SUDO install -m 755 "$f" "$DEST.new"
    $SUDO mv -f "$DEST.new" "$DEST"
done
# The folder handler needs opusdm-open-folder on the PATH of the programs that call it
$SUDO mkdir -p /usr/local/bin
$SUDO ln -sf "$PREFIX/bin/opusdm-open-folder" /usr/local/bin/opusdm-open-folder
$SUDO mkdir -p /usr/share/applications
$SUDO cp "$HERE/opusdm-lister.desktop" /usr/share/applications/opusdm-lister.desktop
$SUDO cp "$HERE"/share/applications/*.desktop /usr/share/applications/
$SUDO mkdir -p /usr/share/icons/hicolor/512x512/apps
$SUDO cp "$HERE/share/icons/hicolor/512x512/apps/opusdm.png" /usr/share/icons/hicolor/512x512/apps/opusdm.png
$SUDO mkdir -p /usr/share/icons/hicolor/scalable/apps
$SUDO cp "$HERE"/share/icons/hicolor/scalable/apps/*.svg /usr/share/icons/hicolor/scalable/apps/
$SUDO gtk-update-icon-cache -f -t /usr/share/icons/hicolor 2>/dev/null || true
echo "Installed to $PREFIX"

if [ "$X11" -eq 1 ]; then
    $SUDO mkdir -p /usr/share/xsessions
    sed "s|@PREFIX@|$PREFIX|" "$HERE/opusdm.desktop" | $SUDO tee /usr/share/xsessions/opusdm.desktop >/dev/null
    echo "Session \"OpusDM (X11)\": /usr/share/xsessions/opusdm.desktop"
fi
if [ -n "$COMPOSITORS" ]; then
    $SUDO mkdir -p /usr/share/wayland-sessions
    # The single "OpusDM (Wayland)" entry of earlier versions is replaced by one per compositor
    $SUDO rm -f /usr/share/wayland-sessions/opusdm-wayland.desktop
    for COMPOSITOR in $COMPOSITORS; do
        ENTRY="/usr/share/wayland-sessions/opusdm-$COMPOSITOR.desktop"
        sed -e "s|@PREFIX@|$PREFIX|" -e "s|@COMPOSITOR@|$COMPOSITOR|g" "$HERE/opusdm-wayland.desktop" | $SUDO tee "$ENTRY" >/dev/null
        echo "Session \"OpusDM ($COMPOSITOR)\": $ENTRY"
    done
fi
# The native session (own compositor), only when this dist carries it
if [ -x "$HERE/bin/opusdm-compositor" ] && [ -f "$HERE/opusdm-session-native" ]; then
    $SUDO install -m 755 "$HERE/opusdm-session-native" "$PREFIX/opusdm-session-native.new"
    $SUDO mv -f "$PREFIX/opusdm-session-native.new" "$PREFIX/opusdm-session-native"
    $SUDO mkdir -p /usr/share/wayland-sessions
    sed "s|@PREFIX@|$PREFIX|" "$HERE/opusdm-native.desktop" | $SUDO tee /usr/share/wayland-sessions/opusdm-native.desktop >/dev/null
    echo "Session \"OpusDM (native)\": /usr/share/wayland-sessions/opusdm-native.desktop"
    # portal-wlr settings for the native session (screen sharing), named after
    # XDG_CURRENT_DESKTOP
    # Not fatal (the rest is installed), but said: without it screen sharing has no chooser
    { $SUDO mkdir -p /etc/xdg/xdg-desktop-portal-wlr \
        && sed "s|@PREFIX@|$PREFIX|" "$HERE/config/xdg-desktop-portal-wlr-opusdm.conf" | $SUDO tee /etc/xdg/xdg-desktop-portal-wlr/OpusDMNative >/dev/null; } \
        || echo "install: warning: cannot write /etc/xdg/xdg-desktop-portal-wlr/OpusDMNative: screen sharing will not work" >&2
    command -v xdg-desktop-portal-wlr >/dev/null 2>&1 || [ -x /usr/libexec/xdg-desktop-portal-wlr ] || echo "install: warning: xdg-desktop-portal-wlr is not installed, screen sharing in the native session needs it (package: xdg-desktop-portal-wlr)" >&2
fi
echo "Folders open in OpusDM by default: opusdm-hub sets opusdm-lister.desktop for inode/directory at every start"
INSTALL
chmod +x "$DIST/install.sh"

echo "Done: $DIST"
