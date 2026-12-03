# OpusDM native compositor - screen sharing (stage 5, part 1) - design

Status: draft for owner approval. Parent design:
`docs/superpowers/specs/2026-11-25-opusdm-compositor-design.md` (stage 5:
"screen sharing (ext-image-copy-capture with a portal backend)").

## Intent

The owner joins video calls from the browser (Google Chrome) inside the
native OpusDM session and must be able to share either the **whole screen**
(one monitor) or **one single window**. Today the native session cannot
share anything: Chrome asks the xdg-desktop-portal `ScreenCast` interface,
and no portal backend in the OpusDM session implements it (the session uses
the GTK backend, which has no Wayland screen cast).

Order decided by the owner for stage 5: screen sharing first, then screen
lock, then keyboard-shortcuts-inhibit and fractional scale. This document
covers screen sharing only; the others get their own designs.

## Goals

- In the native session, Chrome's "share screen" offers, through an OpusDM
  chooser, every monitor and every open window (Wayland and X11 windows),
  and the call shows the chosen monitor or window live.
- Works with any portal client (Firefox, OBS, ...), because it uses only
  the standard protocols.
- The chooser looks like OpusDM (same style as the Run bar) and always asks:
  nothing is shared without an explicit choice.

## Non-goals

- Our own portal backend, our own PipeWire code (approach B, rejected).
- Sharing a region of the screen, sharing several windows at once.
- Remote desktop / remote input (portal `RemoteDesktop`).
- A screen-sharing indicator in the panel (Chrome shows its own "you are
  sharing" bar; see Calls).
- Screen sharing in the X11, labwc and Wayfire sessions (they must not
  change, see Constraints).

## Anti-goals (failure even if it "works")

- Something is shared without the user picking it, or a window other than
  the one picked is shown (privacy).
- Sharing makes the compositor stutter or freeze: capture must never block
  the event loop on a client (parent design anti-goal).
- The X11, labwc or Wayfire sessions behave differently after this change
  (project CLAUDE.md rule 1), or the live session is touched by any test.
- A capture that silently produces black or frozen frames with nothing in
  the log (rule 3).

## Constraints

- Compositor: Smithay 0.7.0. It has a helper for `ext-foreign-toplevel-list-v1`
  (`smithay::wayland::foreign_toplevel_list`) but none for
  `ext-image-copy-capture-v1`: that server is hand-written, like the existing
  `wlr-screencopy` server (`crates/compositor/src/protocols/screencopy.rs`),
  using `wayland-protocols` 0.32 (staging) types.
- Portal backend: `xdg-desktop-portal-wlr` 0.8.4 (Ubuntu package; depends on
  pipewire, xdg-desktop-portal). It captures outputs and toplevels through
  `ext-image-copy-capture-v1` with `ext-output-image-capture-source-v1` and
  `ext-foreign-toplevel-image-capture-source-v1`, finds windows through
  `ext-foreign-toplevel-list-v1`, and falls back to `wlr-screencopy` for
  outputs only when the compositor also advertises `zwp_linux_dmabuf_v1`
  (the nested and DRM backends do, headless does not). It asks the chooser
  given by `chooser_cmd`. With `chooser_type=dmenu` the chooser gets, on
  stdin, one line per source of the type the app requested, as
  `Monitor: <name> <description>` and `Window: <title> (<identifier>)`, and
  must print back one of those exact lines; nothing (any exit code except
  127) means cancelled. portal-wlr runs it with `/bin/sh -c`, waits for it
  with no timeout and is blocked meanwhile. It is a D-Bus / systemd user
  service, so the chooser does not inherit the compositor's environment.
  The cursor is decided by the client: portal-wlr asks for it to be painted
  (`paint_cursors`) when the cursor mode is EMBEDDED, its default. A frame
  failing for an `unknown` reason ends the whole cast. With
  `XDPW_PERSIST_MODE` unset (never set by OpusDM) no restore token is given,
  so the chooser runs on every share.
- Every OpusDM session exports `XDG_CURRENT_DESKTOP=OpusDM`, and the session
  scripts copy `opusdm-portals.conf` to
  `~/.config/xdg-desktop-portal/opusdm-portals.conf` only when it is missing
  (then it belongs to the user and is never rewritten). No Rust code reads
  `XDG_CURRENT_DESKTOP`. xdg-desktop-portal looks in the user's folder first
  and, inside a folder, tries each name of `XDG_CURRENT_DESKTOP` in order.
- The owner's session runs from `/opt/opusdm` installed by `install.sh` /
  `live-update.sh`, not from the .deb packages (never installed so far).
- The headless backend has no renderer (captures are a fixed fill colour),
  so capture content can only be checked in the nested backend.
- Hardware: Intel Core Ultra 7 (Lunar Lake, i915/xe), eDP-1 1920x1080, an
  external monitor sometimes. Capture must be cheap enough for a 30 fps
  stream during a call on battery.
- Sandbox rules of stage 4 apply (private Xvfb, private D-Bus, never the live
  `DISPLAY=:0`, the live PipeWire or the live portal; owner-run checks on a
  spare VT for real hardware). `common-rules.md` of stage 4 is the base for
  the stage 5 one.

## Approaches

- **A. Portal wlr plus the standard capture protocols in the compositor
  (chosen by the owner).** The compositor serves `ext-image-copy-capture-v1`
  (output and toplevel sources) and `ext-foreign-toplevel-list-v1`;
  `xdg-desktop-portal-wlr` does D-Bus, PipeWire and the stream; an OpusDM
  chooser picks the source. Least delicate code, standard, works with any
  client. Costs one more system package (`Recommends`) and the chooser must
  follow the portal's line format.
- **B. Own portal backend in Rust** (D-Bus `org.freedesktop.impl.portal.ScreenCast`
  plus a PipeWire producer talking to the compositor IPC). Full control and a
  native chooser, no extra package, but much more and much more delicate
  code (PipeWire buffer negotiation, dmabuf), owned by us. Rejected.
- **Portal wlr with the existing `wlr-screencopy` only.** About a day of
  work, but whole screen only; window sharing is required. Rejected as an
  end state; it is the natural first milestone of A (see Stages).

## Design (approach A)

### Compositor (`crates/compositor`)

1. **`ext-foreign-toplevel-list-v1`**, through Smithay's helper: one handle
   per window (xdg and X11) on every desktop, with title and app id, a stable
   `identifier` for the window's lifetime, closed when the window goes. The
   existing `wlr-foreign-toplevel-management` (panel tasklist) is unchanged.
2. **`ext-image-copy-capture-v1`** with the two source managers
   `ext-output-image-capture-source-manager-v1` and
   `ext-foreign-toplevel-image-capture-source-manager-v1`:
   - output source: the output as drawn (the same scene the screen shows);
   - toplevel source: the window's own content (its surface tree with
     subsurfaces and popups, server side title bar included when it has one),
     at the window's size, also when it is covered by other windows;
   - buffer constraints: shm (`Xrgb8888` / `Argb8888`) at least; dmabuf when
     the renderer can export cheaply (builder decides, see "Left to the
     builder");
   - damage reported per frame; a frame is answered only when the source has
     new content (no busy 60 fps copies of an idle window);
   - cursor: the `paint_cursors` option is honoured for output captures
     (the pointer is drawn when it is over that output) and ignored for
     window captures (never drawn); the optional cursor-session part of the
     protocol may be left out; the existing `wlr-screencopy` keeps ignoring
     `overlay_cursor` (stage 1 shares the screen without the pointer);
   - a source that goes away (window closed, output unplugged) ends the
     session with the protocol's `stopped` event and a log line; a window
     minimized or on another desktop keeps its last frame (no black frames)
     until it is shown again;
   - while the DRM session is paused (VT switch, suspend) or outputs are off,
     pending captures are held, not failed (a failure ends the call's share
     in portal-wlr): the call shows a frozen picture and resumes when the
     session is back; screencopy and the new protocol behave the same;
   - never blocks: each capture is rendered on the frame tick, like
     screencopy today.
3. **Private IPC:** `windows/list` (and the window events) gain the
   window's `ext-foreign-toplevel-list` identifier, so the chooser can answer
   `Window: <identifier>`.

### Chooser (`opusdm-share-chooser`, new small GTK4 binary in the `opusdm` package)

- Runs as portal-wlr's `chooser_type=dmenu` chooser: reads the offered lines
  from stdin (only screens, only windows, or both, as the app asked), shows
  them in a centred OpusDM-styled list (same look as the Run bar), and prints
  back the chosen line exactly as received, then exits 0; prints nothing and
  exits 1 on cancel.
- Enriches the list from the compositor IPC when available (`outputs/list`
  for size, `windows/list` matched by identifier for the app icon and the
  desktop number); without the IPC it still works with the plain lines.
- Finds the IPC socket itself: `OPUSDM_COMPOSITOR_SOCKET` if set, else
  `$XDG_RUNTIME_DIR/opusdm-compositor-$WAYLAND_DISPLAY.sock` (portal-wlr does
  not inherit the compositor's environment).
- Cancels by itself after `CHOOSER_TIMEOUT` (60 s) with a log line, because
  portal-wlr is blocked while the chooser runs.
- Keyboard and mouse: arrows / type to filter, Enter or double click shares,
  Esc or close cancels. Logs every outcome with `err_log!` / `debug_log!`
  (rule 3).

### Portal wiring and packaging

- `opusdm-compositor` package: `Recommends: xdg-desktop-portal-wlr`, and
  ships the portal-wlr config for the OpusDM native session
  (`[screencast] chooser_type=simple`, `chooser_cmd=<prefix>/bin/opusdm-share-chooser`,
  `max_fps=30`).
- Portal selection, native session only: the native session exports
  `XDG_CURRENT_DESKTOP=OpusDMNative:OpusDM` (everything that matches
  `OpusDM`, such as `OnlyShowIn=OpusDM` entries, still matches) and copies a
  new `opusdmnative-portals.conf` to `~/.config/xdg-desktop-portal/` when
  missing: same content as `opusdm-portals.conf` plus
  `org.freedesktop.impl.portal.ScreenCast=wlr`. The user's existing
  `opusdm-portals.conf` is never edited, and the X11, labwc and Wayfire
  sessions (which keep `XDG_CURRENT_DESKTOP=OpusDM`) are unchanged. The
  builder verifies the lookup order with xdg-desktop-portal 1.21 in the
  sandbox and checks that nothing in the repo or in the shipped scripts
  compares `XDG_CURRENT_DESKTOP` to exactly `OpusDM`.
- Install paths: portal-wlr reads its config only from
  `$XDG_CONFIG_HOME/xdg-desktop-portal-wlr/` and
  `/etc/xdg/xdg-desktop-portal-wlr/`, under the first name of
  `XDG_CURRENT_DESKTOP` or `config`; the config is installed as
  `/etc/xdg/xdg-desktop-portal-wlr/OpusDMNative` by both `install.sh` (the
  owner's path, already uses sudo) and the `opusdm-compositor` .deb.
  `xdg-desktop-portal-wlr` itself is installed by the owner with apt (an
  owner step in the plan) or comes through the .deb `Recommends`.
- The native session script makes sure the portal-wlr user service sees
  `WAYLAND_DISPLAY` (it already updates the activation environment, and adds
  `OPUSDM_COMPOSITOR_SOCKET`) and restarts it like the other portals
  (`try-restart`).

### Stages (each ends with tests, the sandbox and CHANGES.md)

1. Portal wiring + chooser, over the existing `wlr-screencopy` (needs the
   dmabuf global: nested or DRM): whole-screen sharing works end to end,
   without the pointer.
2. `ext-foreign-toplevel-list-v1` + identifiers in the IPC + windows in the
   chooser.
3. `ext-image-copy-capture-v1` with output and toplevel sources; window
   sharing works; output sharing moves to it.
4. Owner check on a spare VT: a real call (or a WebRTC `getDisplayMedia`
   test page) sharing the laptop screen, the external monitor, a Wayland
   window, an X11 window, a covered window, a minimized window, and stopping
   the share; then packaging.

## Testing

- Headless integration tests (as for screencopy): a test client binds the new
  globals, captures an output and a toplevel into shm, checks size, format,
  damage, `stopped` on window close / output removal, held (not failed)
  captures while the session is paused, and that an idle source does not
  answer a second frame until it changes. Capture content (a known
  solid-colour window, the pointer in output captures and not in window
  captures) is checked in the nested backend, which has a renderer.
- Unit tests for the chooser's output format and its IPC parsing.
- Sandbox: nested compositor with a private D-Bus, a private PipeWire and
  portal-wlr started inside it (never the live ones), a capture client
  (for example `wf-recorder`-like or a small test client, builder's choice),
  screenshots opened and described.
- Owner VT step as in Stages 4, with the log read and the captures opened by
  the agent, results in CHANGES.md as PASS / FAIL / NOT CHECKED.
- Project CLAUDE.md rule 4 checks after any change outside `crates/compositor`.

## Decided by the owner

- Stage 5 order: screen sharing, then screen lock, then the rest.
- Use case: video calls from the browser (Chrome), whole screen and single
  window.
- Approach A.

## Calls made by Claude (owner may correct)

- No panel indicator while sharing: Chrome shows its own sharing bar; the
  compositor logs start and stop of every capture session.
- The chooser always asks; no remembered choice / restore token
  (`XDPW_PERSIST_MODE` is never set). Changed by the owner 2026-11-29:
  transient restore tokens (`XDPW_PERSIST_MODE=transient` in the native
  session) + the last choice preselected for 30 s (Brave/Chrome open two
  portal sessions).
- The chooser is a `dmenu` chooser: it shows only what the app asked for
  (Chrome's "Window" tab shows windows only), instead of always both lists.
- Native session only, through `XDG_CURRENT_DESKTOP=OpusDMNative:OpusDM` and
  a new portals file; the user's existing portals file is never edited.
- A share survives a VT switch or suspend (frozen picture, resumes), it does
  not end.
- The chooser cancels itself after 60 s.
- The chooser lists windows of every desktop, with the desktop number.
- Window captures include the server side title bar when the window has one,
  but never the pointer; output captures include the pointer.
- A minimized or hidden shared window shows its last frame, not black.
- `max_fps=30` for the portal (battery); the builder may change it with a
  reason.
- The chooser is a separate small binary in the main `opusdm` package (it
  needs GTK; the compositor package stays GTK-free).

## Builder check (done)

A builder read this document; its questions were settled as the calls above
(portal scoping, dmenu chooser, install path, pause behaviour) and its
corrections (dmabuf needed for the screencopy fallback, client-chosen cursor,
chooser environment, chooser blocking portal-wlr, headless has no renderer,
restore tokens) are folded into Constraints and Design.

## Left to the builder

- shm only or shm plus dmabuf for the capture buffers, after measuring CPU at
  1920x1080 30 fps.
- The exact module split in the compositor and whether the toplevel capture
  reuses the scene builder or renders the window tree on its own.
- How the sandbox runs a private PipeWire and portal-wlr.
- The capture client used in tests.
