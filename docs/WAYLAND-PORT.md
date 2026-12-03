# Wayland port: exploration notes

Status: **implemented** (2026-10-10). The sessions OpusDM supports are X11 and its own
native compositor (`opusdm-compositor`).
See "Decisions", "Implementation plan" and "What works where" at the end;
the analysis below is from 2026-10-05.

## Summary

- Difficulty: **medium-high**. Days of work, not hours.
- The size of the code to touch is small (about 2200 lines). The difficulty is
  that the most distinctive features (desktop window, panel, dock, tasklist,
  global hotkeys, absolute positioning) are outside the Wayland security
  model by design.
- Realistic target: OpusDM's own **native compositor** (wlroots-like protocols) or KDE.
  GNOME/Mutter cannot support the desktop, panel and tasklist features.

## What is already portable

- The whole UI is GTK4 (gtk4-rs), which runs natively on Wayland.
- Lister, `fsops`, `ftp`, `iconview`, themes, `ipc` and all ordinary windows
  do not depend on X11.
- There is already a soft degradation: every `downcast::<X11Surface>()` fails
  without panicking and the helpers become no-ops outside X11. On Wayland
  OpusDM would start, but lose features.
- The StatusNotifierItem tray (`panel/src/sni.rs`) is already implemented and
  is the right tray mechanism on Wayland.

## X11 code inventory

| File | Lines | Role |
|---|---|---|
| `crates/ui/src/x11.rs` | 232 | Shared EWMH helpers: geometry, `_NET_WM_STATE`, restack, all-desktops |
| `crates/ui/src/screen.rs` | 256 | Monitor geometry (RandR) |
| `crates/buttonbank/src/x11.rs` | 67 | Skip taskbar, all desktops, read/set window position |
| `crates/hub/src/desktop.rs` | 87 | Hub window turned into the WM desktop |
| `crates/hub/src/global_keys.rs` | 282 | System-global hotkeys via `XGrabKey` |
| `crates/panel/src/ewmh.rs` | 392 | EWMH observer: window list, desktops, activate, iconify |
| `crates/panel/src/systray.rs` | 419 | XEmbed system tray |
| `crates/panel/src/window.rs` | 200 | Panel window placement and struts |
| `crates/dock/src/{placement,window}.rs` | 266 | Dock placement |

Crates with X11 dependencies: `ui` (x11rb, randr), `hub` (x11rb, gdk4-x11),
`panel` (x11rb, gdk4-x11), `dock` (x11rb, gdk4-x11), `buttonbank` (x11rb,
gdk4-x11).

## What does not port directly

| Feature | Today (X11) | On Wayland |
|---|---|---|
| **Global hotkeys** (`global_keys.rs`) | Passive `XGrabKey` on the root window | No equivalent. Use the `org.freedesktop.portal.GlobalShortcuts` portal (GNOME and KDE yes, wlroots depends on the portal backend), or compositor-side bindings that run an IPC command. |
| **Desktop as a window** (`desktop.rs`: type DESKTOP, BELOW, sticky, monitor-sized) | EWMH hints | There is no desktop window type. Use `wlr-layer-shell` (BACKGROUND layer, via `gtk4-layer-shell`). Mutter does **not** support layer-shell: wlroots and KDE only. |
| **Panel and dock** (struts, edge anchoring) | `_NET_WM_STRUT` and absolute placement | `layer-shell` with an exclusive zone. Clean fit, same compositor limits. |
| **Tasklist and pager** (`ewmh.rs`) | `_NET_CLIENT_LIST`, client messages | A client cannot list or control other clients' windows. Needs `wlr-foreign-toplevel-management` (wlroots) or `ext-foreign-toplevel-list` plus compositor-specific protocols. Impossible on GNOME. |
| **Absolute positioning** (button banks, `move_to`, `position`, `pin_geometry`) | X coordinates | A client can neither place itself nor read its position. Banks with a saved position lose meaning unless they become layer-shell surfaces with margins. |
| **XEmbed tray** (`systray.rs`) | `_NET_SYSTEM_TRAY` selection | Does not exist. Keep SNI only. |
| **Sandbox and tests** (`run-x11.sh`, openbox, picom, Xephyr) | Nested X server | Needs a nested Wayland compositor to test: `run-native.sh` runs the native one in a window. |

## Compositor choice

- **Openbox is X11 only.** It has no Wayland backend and upstream is
  essentially dormant, so none is coming.
- Its Wayland counterpart is OpusDM's own **native compositor**
  (`opusdm-compositor`): it implements `layer-shell` and `foreign-toplevel`,
  and reads Openbox-style theme and title-bar settings.
- **XWayland shortcut**: under a Wayland compositor OpusDM could run unchanged
  through XWayland, but only partially. X11 clients cannot see native Wayland
  windows, so the tasklist (`_NET_CLIENT_LIST`) lists only XWayland apps and
  `XGrabKey` only sees keys pressed while an X11 window has focus.
- Reasonable target for a desktop-manager replacement: a compositor of its
  own, not an app on top of GNOME.

## Proposed strategy

1. **Window-system backend abstraction.** A trait with X11, layer-shell and
   no-op implementations. Today the calls are scattered over 5 crates but few
   and well isolated.
2. **Hotkeys.** GlobalShortcuts portal, plus a CLI/IPC fallback so the user can
   bind keys in the compositor config (the IPC already exists).
3. **Desktop, panel, dock.** `gtk4-layer-shell` on Wayland. The GTK layout is
   unchanged, only the anchoring changes. Moderate effort.
4. **Tasklist and pager.** `foreign-toplevel` where available, otherwise hide
   the widgets.
5. **Button banks.** Rethink positioning (layer-shell with margins, or plain
   windows with no stored position).
6. **Test environment.** Add a `run-wayland.sh` sibling of `run-x11.sh` using a
   nested wlroots compositor.

## Effort estimate (rough)

- Starts and runs on Wayland with reduced features (lister, ordinary windows,
  SNI tray): **1-2 days**, mostly free thanks to the existing no-ops.
- Reasonable parity on wlroots/KDE (layer-shell, foreign-toplevel, hotkey
  portal): **1-2 weeks**, plus the headless test setup.
- Parity on GNOME: **not reachable** for desktop, panel and tasklist, because of
  compositor limits and not of the code.

## Global hotkeys today

- There are **no default global hotkeys**: `hotkeys.json` is empty (`[]`) and
  `Bindings::default()` has none.
- The mechanism is complete but X11 only (`crates/hub/src/global_keys.rs`).
  Each entry of `hotkeys.json` looks like
  `{ "key": "Ctrl+Alt+U", "function": "<id>", "global": true }`.
- With `global: true` the hub grabs the key on the root window with
  `XGrabKey`, so it fires with any window focused. A global hotkey needs at
  least Ctrl, Alt or Super: otherwise it is dropped with a log line and the
  editor validation reports it (`HotkeyGlobalNeedsModifier`).
- Non-global hotkeys only work inside listers.
- Configured from the Hotkey Editor (`lister/src/hotkey_editor.rs`).
- Typical uses (see FEATURES.md F-03 and the hide/reveal feature): open a new
  lister from any window, `Toggle Hide`.
- FEATURES.md F-03 already documents that Wayland is unsupported for global
  grabs.

## Decisions (2026-10-10)

- **One binary for both sessions.** The window system is detected at run time
  (`opusdm_ipc::session`): `GDK_BACKEND` forcing x11 wins, then
  `WAYLAND_DISPLAY`, then `DISPLAY`, the same order GDK uses. X11 must keep
  working exactly as before: every Wayland path is chosen only when the
  session is Wayland, never as a replacement.
- Under a Wayland session `DISPLAY` is usually set too (XWayland). The X11
  code must **not** run there: it would talk to XWayland and see only X
  clients. Every X11 entry point is gated on the detected window system, not
  on whether an X connection happens to open.
- **Target: full parity** under the native compositor, the reference
  (and for `run-native.sh`). Panel, dock and desktop use `gtk4-layer-shell`;
  where layer-shell is missing they stay plain windows.
- System packages are installed by hand:
  `sudo apt install libgtk4-layer-shell-dev`.

## Code inventory update (2026-10-10)

New X11 code since the analysis:

| File | Role | Wayland plan |
|---|---|---|
| `crates/x11` | Shared connection and EWMH helpers (no GTK) | X11 only, gated |
| `crates/hub/src/launch_focus.rs` | Startup notification + `_NET_ACTIVE_WINDOW` | xdg-activation token (`XDG_ACTIVATION_TOKEN`) |
| `crates/hub/src/tray_start.rs` | Minimize + close the first window of a tray app | foreign-toplevel `close` |
| `crates/hub/src/fullscreen.rs` | Is the desktop covered? | foreign-toplevel `fullscreen` state |
| `crates/hub/src/screen_hotplug.rs` | RandR events -> reapply `screens.json` | GDK monitor list changes |
| `crates/screen` | `xrandr` backend | the native compositor's IPC (`wlr-randr` backend removed 2026-12-03) |
| `crates/input-config` | `xinput`/`xset` backend | not portable (compositor config), message |
| `crates/shot/src/capture.rs` | `GetImage` on the root | `grim` (wlr-screencopy), portal fallback |
| `crates/snap` | Edge snapping of other windows | impossible for a client; the compositor snaps natively. Off on Wayland |
| `crates/runner/src/ui.rs` | Run window placement | layer-shell OVERLAY, keyboard on demand |
| `crates/panel/src/device_popup.rs` | Popup in the corner | layer-shell OVERLAY with margins |
| `crates/hub/src/toolbar.rs` | Desktop count | `ext-workspace` when the compositor offers it |

## Implementation plan

Each step is one or more commits; X11 is tested after each one.

1. **Session detection and gating.** `opusdm_ipc::session`; every X11 entry
   point (helpers, observer threads, grabs, hot plug, launch focus, tray
   start, snap, shot) does nothing on Wayland. `run-native.sh` with the nested
   native compositor. Result: clean start on Wayland with reduced features.
2. **Layer shell.** `gtk4-layer-shell` for desktop (BACKGROUND), panel (TOP,
   exclusive zone), dock (BOTTOM), Run window and device popup (OVERLAY).
   Button banks: TOP layer, position kept as margins.
3. **Foreign toplevel.** A Wayland observer thread
   (`zwlr_foreign_toplevel_manager_v1`) feeding the same `EwmhEvent`s to the
   tasklist; activate, minimize, close. Used also by fullscreen detection and
   tray start. Pager and desktop count through `ext-workspace-v1` when present,
   otherwise hidden.
4. **Global hotkeys.** `org.freedesktop.portal.GlobalShortcuts` where the
   portal offers it; otherwise a `opusdm-hub --function <id>` command line and
   the native compositor's own keybinds.
5. **Screens and screenshots.** `wlr-randr` backend for `opusdm-screen` and the
   hot plug; `grim` for `opusdm-shot`.
6. **Launch focus** through xdg-activation tokens.

## What works where (2026-10-10)

One binary, chosen at run time (`opusdm_ipc::session`). Build and run time
need `libgtk4-layer-shell` (on X11 too). Since 2026-12-03 the GlobalShortcuts portal
hotkeys and the `wlr-randr` screen backend are gone: OpusDM supports only X11 and its
native session.

| Feature | X11 | Native compositor | KDE Plasma | GNOME |
|---|---|---|---|---|
| Desktop, panel, dock, Run window, device popup | EWMH | layer shell | layer shell | plain windows |
| Borderless button banks (saved position) | EWMH | layer shell, Alt+drag | layer shell, Alt+drag | plain windows |
| Tasklist, pager, desktop switch | EWMH | the compositor's private IPC (windows with pid, geometry and desktop, move to desktop) | no (KDE protocols) | no |
| Full screen pause, Start in Tray | EWMH | the compositor's private IPC | no | no |
| Global hotkeys | `XGrabKey` | the compositor's private IPC (`hotkeys/set`) | no | no |
| Screen settings, hot plug | `xrandr` | the compositor's IPC (`crates/screen` `Kind::Native`) | no | no |
| Input settings | `xinput`, `setxkbmap`, `xset` | the native compositor (IPC) | no | no |
| Screenshots | `GetImage` | wlr-screencopy | no | no |
| XEmbed tray | yes | no (SNI only) | no (SNI only) | no (SNI only) |
| Window snapping (`opusdm-snap`) | yes | compositor's own | compositor's own | compositor's own |
| Launch focus | startup notification | not needed (the compositor focuses new windows) | - | - |
| Number of virtual desktops | EWMH | compositor config | - | - |
| Window opacity (picom) | yes | no | no | no |
| Fractional scale (`wp_fractional_scale`, `wp_viewporter`) | no (`xrandr --scale`) | yes, per output (Wayland scale 1 to 4) | compositor's own | compositor's own |

Known gaps on other Wayland compositors (generic wlroots path via foreign-toplevel,
ext-workspace and `wlr-randr`, unsupported; not the native compositor, which
answers pid, geometry, desktop and move to desktop on its IPC): the tasklist shows no window icons from the
window itself (the desktop file of the app id instead), no Force kill
(no pid) and no Move to desktop; the pager draws a cascaded placeholder box per window (no real position); a full
screen window on another workspace also pauses the background.

Testing: `./run-native.sh` (the native compositor in a window); `crates/wayland/examples/watch.rs` prints the windows and
workspaces, `examples/screenshot.rs` saves every output.

## Fractional scale (native compositor)

The compositor serves `wp_fractional_scale_manager_v1` and `wp_viewporter`. The
scale of an output is the `scale` of its monitor in the layout (`screens.json`,
`outputs/apply`), which is the `xrandr --scale` factor: Wayland scale 1.5 is
`0.6667` there (1/1.5), 2 is `0.5`. Allowed: Wayland scale 1 to 4 (anything else
is logged and scale 1 is used). The logical size of the output is its mode
divided by the scale (rounded up): 1920x1080 at 1.5 is 1280x720, and windows,
panel, dock and the pointer live in logical pixels. Clients are told the
scale of their output in 1/120 (`preferred_scale`, kept up to date by
`State::refresh`); clients that only know integer scales get the rounded up
`wl_output` scale and are scaled down. The compositor drawn parts (title
bars, menus, switcher) are drawn at the largest output scale rounded up, so
they stay sharp. Screen captures (screenshots and screen sharing) are
at the logical size of the output. `layout::FRACTIONAL_SCALE_DRAWN` switches
the feature off (a scale is then refused as before). The Settings screen
window lists 0.5 and 0.75 (Wayland 2 and 1.33) and any other value already in
the layout; there is no 1.5 entry in its list yet.

## Native compositor (opusdm-compositor)

OpusDM's own Wayland compositor, `crates/compositor` (Smithay 0.7), built in
five stages (design: `docs/superpowers/specs/2026-11-25-opusdm-compositor-design.md`).
Stages 1, 2 and 3 are done: it runs nested, as a window of the current
desktop (winit backend, GLES rendering), and is not a session yet.

What stage 1 covers:

- xdg-shell windows: cascade placement, client side decorations, move by
  title bar, maximize / restore, fullscreen (above the TOP layer); `Alt` +
  left drag moves, `Alt` + right drag resizes.
- xdg popups (menus) kept inside the output, with grabs: a click outside
  closes them.
- wlr-layer-shell: desktop (BACKGROUND), dock (BOTTOM), panel (TOP, its
  exclusive zone respected by maximized windows), Run window and
  notifications (OVERLAY, exclusive keyboard for the Run window).
- Click to focus, keyboard and pointer to clients; a client that dies
  (even `kill -9`) does not take the compositor down.

What stage 2 adds:

- Window ids, 4 virtual desktops (`desktop.json` `virtual_screens`, 1..16,
  changed live by the hub through `desktops/set-count`), minimize. A desktop
  switch focuses the top window of the new desktop; a layer surface (panel,
  Run window) never takes the active window.
- A private IPC (`$XDG_RUNTIME_DIR/opusdm-compositor-<WAYLAND_DISPLAY>.sock`,
  exported to children as `OPUSDM_COMPOSITOR_SOCKET`): window list and
  actions, desktops, hotkeys, a `watch` event stream. The panel and the hub
  use it through `opusdm_wayland::native` when they run under the compositor.
- wlr-foreign-toplevel and ext-workspace: the panel tasklist (minimize,
  restore, Move to desktop, Force kill) and pager (one box per desktop,
  click to switch) work as on X11.
- Global hotkeys: the hub sends its `hotkeys.json` global table
  (`hotkeys/set`, sent again after a hub restart; a hotkey pressed with no
  hub logs `hotkey <combo>: no hub connected`). Built in: Quit
  (`Ctrl+Alt+BackSpace`) and the window menu (`Alt+space`), configurable in
  `compositor.json` (`window_menu`, `quit`, `quit_enabled`; another file
  with `OPUSDM_COMPOSITOR_CONFIG`).
- The window menu, drawn by the compositor with the OpusDMTheme colours:
  Maximize / Restore, Minimize, Move to desktop 1..N, Close, Kill; keyboard
  and pointer.
- An exclusive layer (the Run window) closes open menus; xdg-activation
  (a notification click brings its application's window forward).

What stage 3 adds:

- Window manager built-ins, configurable in `compositor.json` (an empty
  key disables one; `bindings/list` lists them, `reload` reads the file
  again): the Alt+Tab switcher (`switcher_next` `Alt+Tab`, `switcher_prev`
  `Alt+Shift+Tab`, `switcher_all` `Ctrl+Alt+Tab` over every desktop; hold
  Alt and press Tab again, Shift goes backwards, Escape cancels), `close`
  `Alt+F4`, `desktop_left` / `desktop_right` `Ctrl+Alt+Left` / `Right`,
  `desktop_1`..`desktop_4` `Super+F1`..`F4`, `send_left` / `send_right`
  `Shift+Alt+Left` / `Right` (the window and the view move), `show_desktop`
  `Super+d`, `lower` `Alt+Escape`, `focus_left` / `right` / `up` / `down`
  `Super+Shift+<arrow>`, `window_menu` `Alt+space`, `quit`
  `Ctrl+Alt+BackSpace`. `snap_threshold` (10 px) and `title_layout`
  (`close,iconify,max:`) are read there too.
- Snapping: a window dragged to the left / right edge takes that half, to
  the top it maximizes (a preview shows where); dragging it more than 8 px
  restores it. Opacity of active (100) / inactive (88) windows from
  Settings, applied at once (the hub calls `reload`).
- Server side title bars (xdg-decoration) for clients that ask for them
  (`foot`): buttons, double click maximizes, right click opens the window
  menu, middle click lowers, borders resize. GTK4 windows keep their own.
- wlr-screencopy (`opusdm-shot` full screen and region), clipboard and
  primary selection, drag and drop between clients.
- Strict xdg-activation: a token made from a recent input of the asking
  client focuses the window; any other marks it urgent (`windows/list`
  `"urgent": true`).

Not there yet (stage 4 and later): wlr-output-management (the hub logs
that `wlr-randr` failed), XWayland,
the DRM / libinput session and the VT-switch bindings. The tasklist keeps
the map order as on X11 (the IPC lists windows in stacking order, the
panel sorts them by id). The keymap is the xkb default
(`us`) unless `XKB_DEFAULT_LAYOUT` and the other `XKB_DEFAULT_*` variables
are set. On a software renderer (Xephyr, llvmpipe) `linux-dmabuf` is not
offered and one log line says so; clients use shared memory.

Running it: `./run-native.sh [--debug] [resolution]` builds the workspace,
opens the compositor window (default 1920x1080) and starts `opusdm-hub`
inside it with its own runtime dir, `target/release` first on `PATH` and
no Startup Apps (`--no-startup-apps`, as `run-x11.sh`). `--debug` sets
`OPUSDM_DEBUG=1` and writes the hub output to `/ramdisk/opusdm.log`, or
to `$NATIVE_LOG` when set; `NATIVE_RES` sets the default resolution.
The sandbox never writes the live configuration: `XDG_CONFIG_HOME` (for
the compositor, which only reads it, and the hub with every tool it starts)
is a temp folder whose `opusdm` is a copy of `~/.config/opusdm` and whose
other entries are symlinks to `~/.config`, removed at exit. In the copy
every global hotkey gets `Super+` before its key name, so the host desktop
keeps its own combos (the table used is printed at start; an entry that
already has `Super` is kept and listed on stderr as "may be taken by the
host"; `jq` is needed):

    Alt+Super+1             builtin-desktop-prev
    Alt+Super+2             builtin-desktop-next
    Ctrl+Super+backslash    exec:opusdm-terminal
    Ctrl+Super+Print        exec:opusdm-shot
    Ctrl+Shift+Super+space  exec:opusdm-run

The host Openbox also grabs every default built-in of the compositor, so
the sandbox writes a temp `compositor.json` (through
`OPUSDM_COMPOSITOR_CONFIG`) that moves them to `Ctrl+Super` combos, printed
at start after the hotkey table (Openbox matches the exact modifiers, so
these reach the nested window):

    Ctrl+Super+Tab          switcher_next
    Ctrl+Shift+Super+Tab    switcher_prev
    Ctrl+Alt+Super+Tab      switcher_all
    Ctrl+Super+F4           close
    Ctrl+Super+Left         desktop_left
    Ctrl+Super+Right        desktop_right
    Ctrl+Shift+Super+F1..F4 desktop_1..desktop_4
    Ctrl+Shift+Super+Left   send_left
    Ctrl+Shift+Super+Right  send_right
    Ctrl+Super+d            show_desktop
    Ctrl+Super+Escape       lower
    Ctrl+Alt+Super+<arrow>  focus_left / right / up / down
    Super+Alt+space         window_menu
    Ctrl+Alt+BackSpace      quit (default: Openbox does not grab it)

Shift and Alt are added where two built-ins (or a built-in and a sandbox
hotkey) would clash: `close` takes `Ctrl+Super+F4`, so the desktops are
`Ctrl+Shift+Super+F<n>`; `send_*` takes `Ctrl+Shift+Super+<arrow>`, so the
directional focus is `Ctrl+Alt+Super+<arrow>`. The switcher stays open
while Ctrl or Super is held. The table lives in `SANDBOX_BUILTINS` in
`run-native.sh`; a sandbox global hotkey that ends up on one of these
keys is listed on stderr (the built-in wins, it does nothing there). The
real combos are checked on a spare VT in stage 4.

The script always runs on a private D-Bus session bus (it runs itself
again under `dbus-run-session`, needed on `PATH`), so the sandbox hub
never takes the live session's
`org.freedesktop.FileManager1`, notification or SNI names; `kill <script pid>`
or Ctrl+C still ends the compositor, the hub and the tools it started. E.g.
in a Xephyr:

    Xephyr :7 -ac -screen 1600x1000 -no-host-grab &
    env -u WAYLAND_DISPLAY DISPLAY=:7 ./run-native.sh --debug 1440x900

Without a window manager in Xephyr, give the compositor window the
keyboard focus (`xdotool windowfocus`) or keys do not arrive. On an Xvfb /
Xephyr with the default keymap, `xdotool key F2` presses `Alt_L` with the
F-key (the F-keys have the `CTRL+ALT` key type): the Lister sees Alt+F2 and
does nothing, and under a window manager `xdotool key F4` is Alt+F4, which
closes the window. Load a keymap whose F-keys are `ONE_LEVEL` first
(`xkbcomp` a dump of the server's keymap with `key <FK02> { type=
"ONE_LEVEL", symbols[Group1]= [ F2 ] };` and so on), or check with `xev`.

### Native session script and login entry

`dist/opusdm-session-native` starts the session on a VT: it sets `PATH`, `XDG_SESSION_TYPE=wayland`
and `XDG_CURRENT_DESKTOP=OpusDMNative:OpusDM` (the X11
session keeps `OpusDM`), unsets `GDK_BACKEND`, stops KDE's wallet
daemons, copies `config/opusdmnative-portals.conf` to
`~/.config/xdg-desktop-portal/` the first time (the native session has its own
portals file; the removed `opusdm-portals.conf` is neither read nor copied), then runs
`exec opusdm-compositor --drm --startup "<script> --hub"` with its output in
`~/.local/state/opusdm/compositor.log` (the previous run's is kept as
`compositor.log.1`). `OPUSDM_DEBUG=1`, or an empty file
`~/.config/opusdm/native-debug` (a login manager sets no variables), turns on
the compositor's debug log.

`--hub` is the startup command, run inside the compositor (so
`WAYLAND_DISPLAY`, `DISPLAY` and `OPUSDM_COMPOSITOR_SOCKET` are set): it hands
`WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE OPUSDM_COMPOSITOR_SOCKET`
to D-Bus and systemd, restarts the portals (`xdg-desktop-portal-gtk` and
`xdg-desktop-portal` in one call, `xdg-desktop-portal-wlr` in its own; a failure
is only logged), then becomes `opusdm-hub`. `DISPLAY` is not
set when Xwayland is missing: that is logged and the hub starts anyway.
`dist/opusdm-native.desktop` is the login entry (`Name=OpusDM (native)`,
`DesktopNames=OpusDM`, `Exec=@PREFIX@/opusdm-session-native`).

A log that cannot be prepared (`mkdir -p` of the state folder or the rotation
of the old log fails) is reported on stderr and the compositor is started
without the redirect: it never ends in a black screen before the `exec`.

### Building and installing the native session

`scripts/build-release.sh` builds the whole workspace and stages
`opusdm-compositor` in `dist/bin`, with `dist/opusdm-session-native` and
`dist/opusdm-native.desktop`.

- Package: `scripts/build-deb.sh` writes two files in `target/deb`:
  `opusdm_<version>_<arch>.deb` (the desktop, unchanged except that it
  `Recommends` `opusdm-compositor`; it does not contain the compositor, the
  native session script or the native entry) and
  `opusdm-compositor_<version>_<arch>.deb` with
  `/opt/opusdm/bin/opusdm-compositor`, `/opt/opusdm/opusdm-session-native` and
  `/usr/share/wayland-sessions/opusdm-native.desktop`. It
  `Depends: opusdm (= same version)` plus the libraries `dpkg-shlibdeps` finds
  on the compositor binary only (libinput, libseat, gbm, xkbcommon, ...) and
  `Recommends: xwayland`. Install both (`sudo apt install ./opusdm_*.deb
  ./opusdm-compositor_*.deb`) and pick "OpusDM (native)" in the login manager.
- Without a package: `dist/install.sh` installs the native session script and
  entry too, but only when `bin/opusdm-compositor` is in its dist (it always is
  with `build-release.sh`); the other sessions are installed as before.

### Screen sharing in the native session (portal-wlr)

Owner check (2026-11-29, Brave in Wayland mode): whole-screen and window shares,
the chooser and the rule 4 checklist passed; three FAILs (idle window, portal
crash with an embedded cursor, freeze after a VT switch) are fixed (6b898ec,
431f967, 72c8d1a). Not checked: external monitor, VT switch during a whole-screen
share, battery / 30 fps CPU, Chrome / Firefox / OBS, a real call, the
session-installed PipeWire rule, dmabuf. Details in `CHANGES.md`.

Brave and WirePlumber: after a VT switch the webcam returns and WirePlumber can
move the browser's screen-cast stream onto it ("no more input formats", frozen
share). It is not a compositor bug; the PipeWire rule below prevents it.

Only the native session shares the screen. `XDG_CURRENT_DESKTOP` is
`OpusDMNative:OpusDM`: `xdg-desktop-portal` tries the names in order (checked with 1.21.1: with both
files in `~/.config/xdg-desktop-portal/` it logs `Using portal configuration
file '.../opusdmnative-portals.conf' for desktop 'opusdmnative'`), so it
finds `~/.config/xdg-desktop-portal/opusdmnative-portals.conf` (the session's own
file, with `org.freedesktop.impl.portal.ScreenCast=wlr`), and
`xdg-desktop-portal-wlr` reads
`/etc/xdg/xdg-desktop-portal-wlr/OpusDMNative`:

    [screencast]
    chooser_type=dmenu
    chooser_cmd=<prefix>/bin/opusdm-share-chooser
    max_fps=30

portal-wlr runs the chooser at `SelectSources` and writes one line per source on
its stdin (`Monitor: <name> <description>`, `Window: <title> (<identifier>)`);
`opusdm-share-chooser` prints the chosen line and exits 0 (empty stdout means
cancelled). Everything that matches `OpusDM` still matches `OpusDMNative:OpusDM`
(no code, script or `.desktop` file compares `XDG_CURRENT_DESKTOP` with exactly
`OpusDM`).

- `dist/config/opusdmnative-portals.conf` and
  `dist/config/xdg-desktop-portal-wlr-opusdm.conf` come from the repo root.
  `dist/install.sh` writes the portal-wlr file (`@PREFIX@` replaced) only when
  `bin/opusdm-compositor` is in the dist; the `opusdm-compositor` .deb ships it
  in `/etc/xdg/xdg-desktop-portal-wlr/OpusDMNative`, the portals file in
  `/opt/opusdm/config/`, and `Recommends: xdg-desktop-portal-wlr`. The `opusdm`
  package only gains `opusdm-share-chooser`.
- `opusdmnative-portals.conf` is the native session's own portals file
  (`opusdm-portals.conf` was removed with the labwc and Wayfire sessions and
  nothing reads or copies it any more). `install.sh` and the `opusdm-compositor` .deb both write
  `/etc/xdg/xdg-desktop-portal-wlr/OpusDMNative`. The .deb ships it as a plain
  file, NOT a conffile (there is no `DEBIAN/conffiles`): a package upgrade and
  `install.sh` both overwrite local edits, and nobody gets a conffile prompt.
- Brave and Chrome open two portal ScreenCast sessions for one "share" (a
  preview in their own picker, then the real one). Since 2026-11-29
  `opusdm-session-native` exports `XDPW_PERSIST_MODE=transient` (also handed to
  the D-Bus activation environment, which is all the activated portal-wlr
  sees) and `opusdm-share-chooser` preselects the last chosen line when it
  starts again within 30 s (`$XDG_RUNTIME_DIR/opusdm-share-chooser.last`, mode
  0600, never in `~/.config`); Enter or a double click is still needed. In the
  private-bus sandbox with portal-wlr 0.8.4 and xdg-desktop-portal, a screen
  cast with `persist_mode` 1 returned a `restore_token` and a second session
  with that token started without the chooser; a window cast returned no token
  and asked again. The same happened with `XDPW_PERSIST_MODE` unset or `none`,
  so in that stack the token comes from the client's `persist_mode`, not from
  the variable (see CHANGES.md).
- `pipewire-screencast.conf` (repo root, `dist/config/`, `/opt/opusdm/config/`
  in the `opusdm-compositor` .deb) is copied by `opusdm-session-native` to
  `~/.config/pipewire/client.conf.d/90-opusdm-screencast.conf` only when that
  file is missing (a failed copy is logged, the login goes on). Why: after a VT
  switch the webcam's v4l2 node vanishes and comes back, and WirePlumber 0.5.17
  moves the browser's screen-cast consumer stream ("follow default") onto the
  webcam: Brave reports "no more input formats" and the share freezes. The rule
  is a libpipewire client rule (`stream.rules`) that sets
  `node.dont-reconnect = true` on streams with `media.role = "Screen"` or
  `media.name = "webrtc-consume-stream"` (libwebrtc, no media role); it matches
  those streams for every PipeWire client of the user. It lives in the user's PipeWire client config, so it applies to
  every PipeWire client of the user in every session (X11, native), not
  only the native one. To remove it: delete
  `~/.config/pipewire/client.conf.d/90-opusdm-screencast.conf` and restart the
  client (the native session copies it again at the next login; to stop that,
  leave an empty file there). An updated rule in a later package does not reach
  users who already have the file: delete
  `~/.config/pipewire/client.conf.d/90-opusdm-screencast.conf` to get the new
  copy at the next login.
- portal-wlr 0.8.4 needs the compositor's `zwp_linux_dmabuf_v1` global
  (`wlr-screencopy` is only used together with it). The nested backend offers it
  only on a hardware EGL device: inside a software-rendered host (Xvfb) it is
  missing and portal-wlr stops with "Compositor supports neither
  ext_image_copy_capture or wlr_screencopy". A sandbox for screen sharing needs
  a host with a render node (for example a headless compositor).

## Screen lock (native session)

Design: `docs/superpowers/specs/2026-11-29-screen-lock-design.md`. The hub owns
the lock controller (state Unlocked / Dimmed / Locked, triggers, the locker
child); the compositor only enforces the lock.

- `opusdm-lock` is the locker (a GTK4 program in the `opusdm` package). It
  checks the password through PAM (service `opusdm-lock`, file
  `/etc/pam.d/opusdm-lock`; `install.sh` and the `opusdm` .deb install it;
  `login` is the fallback, logged).
- Lock mode in the compositor (`lock/enter {"pid": ...}`, IPC from the hub
  only): every output is solid black plus the surfaces of the locker's pid;
  windows, layers (panel, dock, notifications), menus, the switcher and the
  other clients' pointer are not drawn; keyboard and pointer go only to the
  locker; hub hotkeys are not sent; new windows map hidden; xdg-activation and
  foreign-toplevel requests that would raise or focus are refused (logged).
  VT switching (Ctrl+Alt+Fn) and the compositor's quit still work.
- The hub sends `lock/enter {"pid": null}` first (black at once, no locker
  yet), then the pid when the locker is up, and again at every compositor
  connection. The compositor sends `{"event":"lock","state":"black"}` when
  every output drew a black frame (the safe point before a suspend), `shown`
  when the locker is on screen, and `locker-gone {pid}` when it dies (the hub
  restarts it; the screen stays black meanwhile).
- Idle: the compositor dims, then asks the hub to lock (`idle/set`, values from
  Settings, Behavior); Wayland idle-inhibit and the count of
  `org.freedesktop.ScreenSaver` inhibitors the hub serves (`idle/inhibit
  {"count"}`) hold the timers. Monitors turn off after a few seconds on the
  lock screen (`outputs/power`) and any input wakes them.
- Suspend: the hub takes a logind `delay` inhibitor for `sleep`, locks on
  `PrepareForSleep(true)` and releases the inhibitor at the `black` event.
- Verified in the nested sandbox only; the DRM paths (lock while paused or
  powered off, lid, real suspend) are owner steps.
