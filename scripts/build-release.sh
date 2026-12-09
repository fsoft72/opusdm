#!/bin/sh
# Build OpusDM in release mode and stage everything needed to deploy it in ./dist.
#
# Layout of dist/:
#   bin/      opusdm-hub, opusdm-lister, opusdm-settings, opusdm-dock, opusdm-run,
#             opusdm-shot, opusdm-terminal, opusdm-player, opusdm-viewer, opusdm-input-config, opusdm-screen, opusdm-apps-editor,
#             opusdm-network-manager, opusdm-printer-manager, opusdm-bluetooth-manager, opusdm-polkit, opusdm-notify, opusdm-keyring-watch,
#             opusdm-applets, opusdm-applet-browser, opusdm-share-chooser, opusdm-lock,
#             opusdm-compositor
#             (the hub finds opusdm-lister next to itself, keep them together)
#   config/   openbox-rc.xml, picom.conf, opusdmnative-portals.conf,
#             xdg-desktop-portal-wlr-opusdm.conf, pipewire-screencast.conf
#             (the last three: native session screen sharing)
#   themes/   <slug>.zip theme packages
#   share/    themes/OpusDMTheme, the Openbox window theme (installed in /usr/share/themes)
#   opusdm-session            X11 session script (Openbox + picom + opusdm-hub)
#   opusdm-session-native     native session script (opusdm-compositor --drm, started
#                             on a VT, + opusdm-hub as its startup command)
#   opusdm-lock.pam           PAM service of the screen locker (install.sh installs it as
#                             /etc/pam.d/opusdm-lock)
#   opusdm.desktop            "OpusDM (X11)" xsession entry template
#   opusdm-native.desktop     "OpusDM (native)" wayland-session entry template
#                             (install.sh installs it, with opusdm-session-native,
#                             only when bin/opusdm-compositor is present)
#   install.sh                copies dist to a prefix and registers the
#                             session(s): install.sh [--x11] [prefix]
set -eu
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
DIST="$REPO_ROOT/dist"
BINARIES="opusdm-hub opusdm-lister opusdm-settings opusdm-dock opusdm-run opusdm-shot opusdm-terminal opusdm-player opusdm-viewer opusdm-input-config opusdm-screen opusdm-apps-editor opusdm-network-manager opusdm-printer-manager opusdm-bluetooth-manager opusdm-polkit opusdm-notify opusdm-keyring-watch opusdm-applets opusdm-applet-browser opusdm-share-chooser opusdm-lock"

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

# PAM service of the screen locker (installed as /etc/pam.d/opusdm-lock)
cp "$REPO_ROOT/opusdm-lock.pam" "$DIST/opusdm-lock.pam"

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
# The Viewer entry also takes the files to open (%F: local paths, any number)
# and declares what the viewer shows (kind.rs: pictures, videos, PDF, comics,
# EPUB, Markdown, plain text and source), so "Open with" lists it and
# xdg-mime can make it the default. Audio is left out: only the Sidecar shows it.
VIEWER_MIMES="image/png;image/jpeg;image/gif;image/webp;image/svg+xml;image/bmp;image/x-ms-bmp;image/vnd.microsoft.icon;image/x-icon;image/tiff;\
video/mp4;video/x-matroska;video/webm;video/x-msvideo;video/quicktime;video/x-m4v;video/mpeg;video/x-ms-wmv;video/x-flv;video/ogg;\
application/pdf;application/vnd.comicbook+zip;application/vnd.comicbook-rar;application/x-cbz;application/x-cbr;application/epub+zip;\
text/markdown;text/x-markdown;text/plain;"
VIEWER_DESKTOP="$DIST/share/applications/org.opusdm.Viewer.desktop"
sed -i 's|^Exec=opusdm-viewer$|Exec=opusdm-viewer %F|' "$VIEWER_DESKTOP"
grep -q '^Exec=opusdm-viewer %F$' "$VIEWER_DESKTOP" || { echo "build-release: Viewer Exec line not updated" >&2; exit 1; }
printf 'MimeType=%s\n' "$VIEWER_MIMES" >> "$VIEWER_DESKTOP"

cp "$REPO_ROOT/openbox-rc.xml" "$REPO_ROOT/picom.conf" "$DIST/config/"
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

cat > "$DIST/opusdm.desktop" <<'DESKTOP'
[Desktop Entry]
Name=OpusDM (X11)
Comment=OpusDM desktop on Openbox
Exec=@PREFIX@/opusdm-session
Type=Application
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
# Usage: ./install.sh [--x11] [prefix]
#   --x11              register "OpusDM (X11)" (Openbox + picom) in /usr/share/xsessions
#   The "OpusDM (native)" session is registered when this dist carries
#   bin/opusdm-compositor; with no flag it is the only one installed.
#   prefix             default /opt/opusdm (needs sudo)
set -eu
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
PREFIX=/opt/opusdm
X11=0
# 1 when this dist carries the native compositor and its session
NATIVE=0
if [ -x "$HERE/bin/opusdm-compositor" ] && [ -f "$HERE/opusdm-session-native" ]; then NATIVE=1; fi

usage() {
    sed -n '4,8p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --x11) X11=1 ;;
        -h|--help) usage ;;
        -*) echo "install: unknown option $1" >&2; usage ;;
        *) PREFIX="$1" ;;
    esac
    shift
done

# Exit conditions up front
[ "$X11" -eq 1 ] || [ "$NATIVE" -eq 1 ] || { echo "install: no session to register: give --x11 for \"OpusDM (X11)\", or use a dist that carries bin/opusdm-compositor for \"OpusDM (native)\"" >&2; usage; }
if [ "$X11" -eq 1 ] && ! command -v openbox >/dev/null 2>&1; then
    echo "install: warning: openbox is not installed, the X11 session needs it (package: openbox)" >&2
fi

if [ "$(id -u)" -eq 0 ]; then SUDO=""; else SUDO="sudo"; fi

$SUDO mkdir -p "$PREFIX/bin"
$SUDO cp -r "$HERE/config" "$HERE/themes" "$PREFIX/"
$SUDO mkdir -p /usr/share/themes
$SUDO cp -r "$HERE/share/themes/." /usr/share/themes/
# Binaries and the session script of a running OpusDM cannot be overwritten in
# place ("Text file busy"): copy each next to it, then rename it over the old one.
for f in "$HERE"/bin/* "$HERE/opusdm-session"; do
    case "$f" in "$HERE"/bin/*) DEST="$PREFIX/bin/$(basename "$f")" ;; *) DEST="$PREFIX/$(basename "$f")" ;; esac
    $SUDO install -m 755 "$f" "$DEST.new"
    $SUDO mv -f "$DEST.new" "$DEST"
done
# The folder handler needs opusdm-open-folder on the PATH of the programs that call it
$SUDO mkdir -p /usr/local/bin
$SUDO ln -sf "$PREFIX/bin/opusdm-open-folder" /usr/local/bin/opusdm-open-folder
# Same for the viewer: GLib drops a desktop entry whose Exec program is not on the PATH of
# the process that lists the handlers (xdg-desktop-portal, started by systemd, has no PREFIX/bin)
$SUDO ln -sf "$PREFIX/bin/opusdm-viewer" /usr/local/bin/opusdm-viewer
$SUDO mkdir -p /usr/share/applications
$SUDO cp "$HERE/opusdm-lister.desktop" /usr/share/applications/opusdm-lister.desktop
$SUDO cp "$HERE"/share/applications/*.desktop /usr/share/applications/
$SUDO mkdir -p /usr/share/icons/hicolor/512x512/apps
$SUDO cp "$HERE/share/icons/hicolor/512x512/apps/opusdm.png" /usr/share/icons/hicolor/512x512/apps/opusdm.png
$SUDO mkdir -p /usr/share/icons/hicolor/scalable/apps
$SUDO cp "$HERE"/share/icons/hicolor/scalable/apps/*.svg /usr/share/icons/hicolor/scalable/apps/
$SUDO gtk-update-icon-cache -f -t /usr/share/icons/hicolor 2>/dev/null || true
echo "Installed to $PREFIX"

# PAM service of the screen locker: without it opusdm-lock falls back to the
# "login" service (logged), so a failure here is not fatal but is said
$SUDO mkdir -p /etc/pam.d
$SUDO install -m 644 "$HERE/opusdm-lock.pam" /etc/pam.d/opusdm-lock \
    || echo "install: warning: could not write /etc/pam.d/opusdm-lock, the screen lock will use the login PAM service" >&2

# Session entries and script of the labwc and Wayfire sessions, removed from
# OpusDM: take them away on every install, whatever the sessions chosen
$SUDO rm -f /usr/share/wayland-sessions/opusdm-wayland.desktop /usr/share/wayland-sessions/opusdm-labwc.desktop /usr/share/wayland-sessions/opusdm-wayfire.desktop
$SUDO rm -f "$PREFIX/opusdm-session-wayland"
$SUDO rm -f "$PREFIX/config/labwc-rc.xml" "$PREFIX/config/wayfire.ini" "$PREFIX/config/opusdm-portals.conf"

if [ "$X11" -eq 1 ]; then
    $SUDO mkdir -p /usr/share/xsessions
    sed "s|@PREFIX@|$PREFIX|" "$HERE/opusdm.desktop" | $SUDO tee /usr/share/xsessions/opusdm.desktop >/dev/null
    echo "Session \"OpusDM (X11)\": /usr/share/xsessions/opusdm.desktop"
fi
# The native session (own compositor), only when this dist carries it
if [ "$NATIVE" -eq 1 ]; then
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
