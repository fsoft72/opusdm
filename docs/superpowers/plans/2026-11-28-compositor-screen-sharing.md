# Native compositor screen sharing (stage 5, part 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** In the native OpusDM session, Chrome (any portal client) can share a whole monitor or a single window, chosen in an OpusDM chooser.

**Architecture:** `xdg-desktop-portal-wlr` 0.8.4 does D-Bus, PipeWire and the stream. The compositor serves the standard capture protocols (`ext-foreign-toplevel-list-v1`, `ext-image-copy-capture-v1` with output and toplevel sources; `wlr-screencopy` already exists). A new GTK4 binary `opusdm-share-chooser` is portal-wlr's `dmenu` chooser. Only the native session selects the wlr portal, through `XDG_CURRENT_DESKTOP=OpusDMNative:OpusDM` and a new portals file.

**Tech Stack:** Rust, Smithay 0.7.0 (`foreign_toplevel_list` helper; hand-written image-copy-capture server like `crates/compositor/src/protocols/screencopy.rs`), `wayland-protocols` 0.32 staging (server), GTK4 (chooser), POSIX sh (session / install heredocs in `scripts/build-release.sh`), Debian packaging (`scripts/build-deb.sh`).

**Spec:** `docs/superpowers/specs/2026-11-28-compositor-screen-sharing-design.md` (approved 2026-11-28). Parent: `docs/superpowers/specs/2026-11-25-opusdm-compositor-design.md`.

## Global Constraints

- Project `CLAUDE.md` rules 1-8 bind every task: X11, labwc and Wayfire sessions unchanged; rule 2 ownership answer in commit bodies; rule 3 no silent failure (`err_log!` / `debug_log!` tag `"opusdm-compositor"` in the compositor, the crate's own tag elsewhere); rule 4 run the real thing; CHANGES.md with what was NOT verified.
- Branch `opus-wayland`; never a new branch, never a git worktree, never push, never `--no-verify`, no AI attribution, English only, never the em dash character.
- No `unwrap` / `expect` / `panic!` / panicking indexing outside tests (the one documented `xwm_state` panic of stage 4 stays the only one); doc comment on every function; UPPER_CASE constants; one-line early exits.
- Never touch the live session: no `DISPLAY=:0`, never the live D-Bus, PipeWire or portals, never `apt install` / `sudo` / `install.sh` by an agent; sandbox per `.superpowers/sdd/2026-11-25-compositor-stage3/sandbox-protocol.md` (private Xvfb, private D-Bus); `~/.config/opusdm` sha256 and picom.conf mtime unchanged after every run.
- `xdg-desktop-portal-wlr` 0.8.4 is NOT installed on the machine: agents use the package extracted into the scratchpad (`apt-get download xdg-desktop-portal-wlr` + `dpkg-deb -x`, no install) with `XDG_DESKTOP_PORTAL_DIR` pointing at the extracted `portals` folder, inside the private D-Bus, with a private PipeWire + WirePlumber in a private `XDG_RUNTIME_DIR`.
- Portal-wlr chooser contract (`chooser_type=dmenu`): stdin carries one line per offered source, `Monitor: <name> <description>` or `Window: <title> (<identifier>)`; the chooser prints one received line back verbatim and exits 0; empty stdout = cancelled; never exit code 127.
- Chooser socket lookup: `OPUSDM_COMPOSITOR_SOCKET` if set, else `$XDG_RUNTIME_DIR/opusdm-compositor-$WAYLAND_DISPLAY.sock`. `CHOOSER_TIMEOUT` = 60 s.
- Portal-wlr config (installed as `/etc/xdg/xdg-desktop-portal-wlr/OpusDMNative`): `[screencast]`, `chooser_type=dmenu`, `chooser_cmd=<prefix>/bin/opusdm-share-chooser`, `max_fps=30`.
- Native portals file `opusdmnative-portals.conf`: the content of `opusdm-portals.conf` plus `org.freedesktop.impl.portal.ScreenCast=wlr`; copied to `~/.config/xdg-desktop-portal/` only when missing; the user's `opusdm-portals.conf` is never edited.
- `XDPW_PERSIST_MODE` is never set by OpusDM (the chooser runs on every share).
- Capture never blocks the event loop; captures are serviced on the frame tick; while the DRM session is paused captures are held, never failed.
- Output captures draw the pointer when the client asks (`paint_cursors`); window captures never draw it.

## Review Focus

- A shared window resized during the call: the session sends new buffer constraints, the stream continues at the new size, no protocol error (Task 6 test).
- A shared window closed, or a shared monitor unplugged, during the call: the session gets `stopped`, the compositor logs one line and keeps running (Tasks 5 and 6 tests).
- VT switch or suspend during a share: captures are held and resume, the share is not ended (Task 3 for screencopy, Task 5 for the new protocol).
- A shared window minimized, on another desktop or covered: the call shows its content (covered) or its last frame (hidden), never black (Task 6 test).
- The chooser cancelled, closed, timed out, or started with an empty stdin: nothing is shared, portal-wlr gets empty stdout, the reason is logged (Task 1 tests).

---

### Task 1: `opusdm-share-chooser`

**Files:**
- Create: `crates/share-chooser/Cargo.toml` (package and bin `opusdm-share-chooser`, deps `opusdm-ui`, `opusdm-ipc`, `opusdm-wayland`, `gtk4`, `serde_json`; dev-deps `tempfile`), `crates/share-chooser/src/main.rs`, `crates/share-chooser/src/lines.rs`, `crates/share-chooser/src/ui.rs`
- Modify: `Cargo.toml` (workspace `members` add `crates/share-chooser`), `CHANGES.md`

**Interfaces:**
- Consumes: `opusdm_wayland::native` IPC client (`Client::_connect_at(path)` or a new `pub fn connect_at(path: &Path) -> Result<Client, String>` in `crates/wayland/src/native.rs` if the existing one is private; `outputs/list`, `windows/list` replies).
- Produces (in `lines.rs`):
  - `pub enum Offer { Monitor { name: String, description: String, line: String }, Window { title: String, identifier: String, line: String } }`
  - `pub fn parse_offers(stdin: &str) -> (Vec<Offer>, Vec<String>)` (offers, plus the unparsable lines for the log)
  - `pub fn chooser_socket(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf>`
  - `pub const CHOOSER_TIMEOUT: Duration = Duration::from_secs(60);`
  - Windows enrichment: `windows/list` entries gain `foreign_id` in Task 4; until then the chooser shows the plain title. Code the lookup against an `Option<&str>` field so Task 4 only adds data.

- [ ] **Step 1: Failing unit tests in `lines.rs`**: `parse_offers("Monitor: eDP-1 BOE 0x0BCA\nWindow: foot - ~ (a1b2c3)\n")` gives `Monitor{name:"eDP-1", description:"BOE 0x0BCA", line:"Monitor: eDP-1 BOE 0x0BCA"}` and `Window{title:"foot - ~", identifier:"a1b2c3", line:"Window: foot - ~ (a1b2c3)"}`; a title containing parentheses `Window: f(x) (id9)` gives title `f(x)`, identifier `id9`; an empty stdin gives no offers; `garbage` goes to the unparsable list; `chooser_socket` returns the env value when `OPUSDM_COMPOSITOR_SOCKET` is set, `/run/user/1000/opusdm-compositor-wayland-1.sock` from `XDG_RUNTIME_DIR=/run/user/1000` and `WAYLAND_DISPLAY=wayland-1`, and `None` when either is missing.
- [ ] **Step 2:** `cargo test -p opusdm-share-chooser` fails (not defined).
- [ ] **Step 3: Implement** `lines.rs`, then `main.rs` (read all stdin; no offers -> log and exit 1 with empty stdout; build the UI; on choice print `offer.line` + `\n`, exit 0; on cancel / close / `CHOOSER_TIMEOUT` exit 1 with empty stdout; every outcome logged with `opusdm_ipc::err_log!` / `debug_log!` tag `"opusdm-share-chooser"`), then `ui.rs`: a centred window styled like `crates/runner/src/ui.rs` (same width constant style, OpusDM theme), a filter entry and a list: section "Screens" (monitor name, size from `outputs/list` when the IPC answers), section "Windows" (app icon by `app_id`, title, "Desktop N" from `windows/list` matched by `foreign_id`), only the sections that have offers; arrows / typing filter, Enter or double click chooses, Esc or the close button cancels. Without IPC the list shows the plain lines (log once why).
- [ ] **Step 4:** tests pass; `cargo clippy -p opusdm-share-chooser --all-targets` clean.
- [ ] **Step 5: Manual (private Xvfb, nested `run-native.sh`):** `printf 'Monitor: NESTED-1 nested\nWindow: foot (x1)\n' | opusdm-share-chooser` inside the sandbox: screenshot of the list, Enter prints `Monitor: NESTED-1 nested`; Esc prints nothing (exit 1); a run left alone ends after 60 s. Open the screenshots.
- [ ] **Step 6: Commit** `share-chooser: OpusDM chooser for portal-wlr screen sharing`.

### Task 2: Native session portal wiring and packaging (whole-screen sharing over wlr-screencopy)

**Files:**
- Create: `opusdmnative-portals.conf` (repo root, beside `opusdm-portals.conf`), `xdg-desktop-portal-wlr-opusdm.conf` (repo root)
- Modify: `scripts/build-release.sh` (`BINARIES` add `opusdm-share-chooser`; copy the two new files into `dist/config/`; `opusdm-session-native` heredoc; `INSTALL` heredoc), `scripts/build-deb.sh` (`opusdm-compositor` package), `docs/WAYLAND-PORT.md`, `CHANGES.md`

**Interfaces:**
- Consumes: Task 1 binary `opusdm-share-chooser` in `dist/bin`.
- Produces: in the native session, `XDG_CURRENT_DESKTOP=OpusDMNative:OpusDM`; `~/.config/xdg-desktop-portal/opusdmnative-portals.conf` (copied when missing); `dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE OPUSDM_COMPOSITOR_SOCKET`; `systemctl --user try-restart xdg-desktop-portal-gtk.service xdg-desktop-portal-wlr.service xdg-desktop-portal.service`; `/etc/xdg/xdg-desktop-portal-wlr/OpusDMNative` from `install.sh` (only when `bin/opusdm-compositor` is present) and from the `opusdm-compositor` .deb, `@PREFIX@` substituted in `chooser_cmd`; `opusdm-compositor` .deb `Recommends: xdg-desktop-portal-wlr`.

- [ ] **Step 1: Check before changing:** grep the repo and the generated scripts for any exact comparison of `XDG_CURRENT_DESKTOP` with `OpusDM` (Rust, sh, `.desktop` `OnlyShowIn` / `NotShowIn`, `live-update.sh`) and list them in the report; if any would break with `OpusDMNative:OpusDM`, stop and report NEEDS_CONTEXT.
- [ ] **Step 2: Write the two config files and the script changes** (values in Global Constraints). The X11 (`opusdm-session`), labwc / Wayfire (`opusdm-session-wayland`) heredocs must stay byte for byte the same (diff them in the report).
- [ ] **Step 3: Verify the generated pieces without installing:** extract the native session and INSTALL sections into a temp script with `DIST` in a temp dir, `bash -n`; run the session script with the stubbed commands of Task 11 / 12 of stage 4 (stubs for `systemctl`, `dbus-update-activation-environment`, `pkill`, `opusdm-compositor`) and show `XDG_CURRENT_DESKTOP`, the copied portals file and the stub call log; build both .debs (`scripts/build-deb.sh`) and show `dpkg-deb -I` / `-c`: the compositor package has `/etc/xdg/xdg-desktop-portal-wlr/OpusDMNative` and `Recommends: xdg-desktop-portal-wlr`; the `opusdm` package gains only `bin/opusdm-share-chooser` (and its `/usr/bin` link) compared with the stage 4 package.
- [ ] **Step 4: Sandbox end-to-end (whole screen, nested):** private Xvfb + private D-Bus + private `XDG_RUNTIME_DIR` running `pipewire` and `wireplumber`, the extracted portal-wlr (`XDG_DESKTOP_PORTAL_DIR`), `xdg-desktop-portal` from the system, `XDG_CURRENT_DESKTOP=OpusDMNative:OpusDM`, the native portals file in a private config dir, nested `run-native.sh`. A small capture client (scratchpad, the implementer's choice, e.g. a Python `ScreenCast` D-Bus script plus `gst-launch-1.0 pipewiresrc ... ! pngenc` for one frame) starts a screen cast: the chooser appears (screenshot), Enter, one PNG frame of the nested output is saved and opened. Log `xdg-desktop-portal` and portal-wlr output; explain every ERROR / WARN; verify the live session's portals and PipeWire were not used (`XDG_RUNTIME_DIR`, bus address in the logs).
- [ ] **Step 5: Rule 4:** `run-x11.sh` and a short `run-wayland.sh` (labwc) start as before; their `XDG_CURRENT_DESKTOP` is still `OpusDM`.
- [ ] **Step 6: Commit** `session, packaging: wlr portal for screen sharing in the native session`.

### Task 3: Captures held, not failed, while the DRM session is paused

**Files:**
- Modify: `crates/compositor/src/backend/capture.rs`, `crates/compositor/src/backend/drm.rs` (the `fail_captures(&mut data.state, PAUSED_CAPTURE)` call at the pause point, ~line 736), `crates/compositor/src/protocols/screencopy.rs` (hold), `crates/compositor/tests/headless.rs`, `CHANGES.md`

**Interfaces:**
- Consumes: `Screencopy::set_hold(bool)` / `held()`; IPC `debug/session {"active": bool}` (headless).
- Produces: `State::set_captures_paused(paused: bool)` (one switch the Task 5 protocol also obeys): while paused, `take_pending_captures` returns nothing and the queue keeps the frames; on resume they are serviced on the next tick. The `debug/screencopy` hold stays independent of the pause.

- [ ] **Step 1: Failing headless test** `a_screencopy_during_a_paused_session_is_answered_after_the_resume`: `debug/session {"active": false}`, a client `copy`s an output frame, no `ready` / `failed` within 300 ms, `debug/session {"active": true}`, then `ready` within 2 s.
- [ ] **Step 2:** run, see it fail (today the headless pause does not hold, the DRM pause fails the frame).
- [ ] **Step 3: Implement** the switch; DRM pause sets it instead of `fail_captures`, resume clears it; headless `debug/session` drives the same switch; log one `debug_log!` per pause / resume with the number of held captures.
- [ ] **Step 4:** test passes 10 runs in a row; full `cargo test -p opusdm-compositor`; clippy clean.
- [ ] **Step 5: Commit** `compositor: captures wait for the resume instead of failing`.

### Task 4: `ext-foreign-toplevel-list-v1` and window identifiers

**Files:**
- Create: `crates/compositor/src/protocols/foreign_toplevel_list.rs`
- Modify: `crates/compositor/src/protocols/mod.rs`, `crates/compositor/src/state.rs` (one field), the window lifecycle sites that already announce windows to `protocols/foreign_toplevel.rs` (map, title / app id change, unmap / destroy; xdg and X11 in `src/xwayland.rs`), `crates/compositor/src/ipc/protocol.rs` (`WindowView`), `crates/compositor/Cargo.toml` (enable `wayland-protocols` `server` feature only if the Smithay helper needs it), `crates/wayland/src/native.rs` (`NativeWindow.foreign_id`), `crates/compositor/tests/headless.rs`, `crates/compositor/tests/ipc.rs`, `CHANGES.md`

**Interfaces:**
- Consumes: `smithay::wayland::foreign_toplevel_list::{ForeignToplevelListState, ForeignToplevelListHandler, ForeignToplevelHandle}` (`new`, `new_toplevel(title, app_id)`, handle `identifier()`, `send_title`, `send_app_id`, `send_done`, `send_closed`).
- Produces: `WindowView.foreign_id: String` (the handle's `identifier()`), serialised as `"foreign_id"` in `windows/list` and the window events; `opusdm_wayland::native::NativeWindow.foreign_id: Option<String>`; `State::foreign_id_of(id: WindowId) -> Option<String>` and `State::window_of_foreign_id(identifier: &str) -> Option<WindowId>` (Task 6 uses the second).

- [ ] **Step 1: Failing headless tests**: a client binding `ext_foreign_toplevel_list_v1` sees one handle per mapped window (an xdg window and, with Xwayland, an X11 window) with title, app id and an identifier equal to `foreign_id` in `windows/list`; a title change sends `title` + `done`; closing the window sends `closed`; windows on another desktop and minimized windows are listed too. IPC test: `windows/list` entries have a non-empty `foreign_id`, unique per window.
- [ ] **Step 2:** run, fail.
- [ ] **Step 3: Implement** with the Smithay helper; handle created at map, closed at unmap / destroy (an X11 window unmapped and mapped again gets a new handle, as it gets a new `WindowId`); ownership: the handle lives in the window's `WindowInfo` (rule 2 answer in the commit).
- [ ] **Step 4:** tests pass (X11 ones 5x); full compositor suite; `cargo test -p opusdm-wayland`; clippy.
- [ ] **Step 5:** Task 1 chooser now shows icon and desktop for windows (it reads `foreign_id`): nested check with two windows, screenshot opened.
- [ ] **Step 6: Commit** `compositor: ext-foreign-toplevel-list and window identifiers in the IPC`.

### Task 5: `ext-image-copy-capture-v1` with output sources

**Files:**
- Create: `crates/compositor/src/protocols/image_capture.rs` (source managers, capture manager, session, frame, pending queue)
- Modify: `crates/compositor/src/protocols/mod.rs`, `crates/compositor/src/state.rs`, `crates/compositor/src/backend/capture.rs` (service the new queue with the same offscreen render), `crates/compositor/src/backend/headless.rs` (fill like screencopy), `crates/compositor/src/backend/nested.rs`, `crates/compositor/src/backend/drm.rs` (call sites only), `crates/compositor/src/outputs.rs` (stop sessions of a removed output), `crates/compositor/Cargo.toml` (`wayland-protocols` `server` + `staging` if not reachable through Smithay's re-export), `crates/compositor/tests/headless.rs`, `CHANGES.md`

**Interfaces:**
- Consumes: Task 3 `State::set_captures_paused`; `crop_xrgb`, the offscreen render in `capture.rs`; `State::output_rect`.
- Produces:
  - globals `ext_output_image_capture_source_manager_v1` (v1), `ext_image_copy_capture_manager_v1` (v1); `ext_foreign_toplevel_image_capture_source_manager_v1` is added in Task 6;
  - `pub enum CaptureSource { Output(Output), Toplevel(WindowId) }` stored as the source resource's user data;
  - `pub struct PendingImageCapture { pub frame: ExtImageCopyCaptureFrameV1, pub buffer: WlBuffer, pub source: CaptureSource, pub paint_cursors: bool }`;
  - `State::take_pending_image_captures() -> Vec<PendingImageCapture>` and `State::complete_image_capture(c, Result<Vec<u8>, String>)`;
  - session behaviour: on creation and on every source size change, `buffer_size(w, h)`, `shm_format(Xrgb8888)` and `shm_format(Argb8888)`, `done`; a frame is answered only after the source has new content since the session's previous frame (first frame always), with `damage` (whole buffer is acceptable), `presentation_time`, `transform(normal)`, `ready`; a buffer of the wrong size / format gets `failed(buffer_constraints)`; source gone -> `stopped`; the `paint_cursors` option draws the pointer into output captures when it is over that output.

- [ ] **Step 1: Failing headless tests**: bind both globals, create an output source and a session (`paint_cursors` and not): `buffer_size(1920,1080)` + shm formats + `done`; capture into a 1920x1080 Xrgb8888 shm buffer -> `ready` with the headless fill; a second `capture` with nothing changed gets no answer within 500 ms, and gets `ready` after a client commits a new buffer on that output; a 100x100 buffer -> `failed(buffer_constraints)`; `debug/session {"active": false}` -> no answer until resume (Task 3 switch); removing the output (`debug/outputs`) -> `stopped`; a frame destroyed before servicing leaves the compositor running.
- [ ] **Step 2:** run, fail.
- [ ] **Step 3: Implement**, hand-written like `protocols/screencopy.rs`; servicing on the frame tick through `capture.rs` (one render per output per tick shared with screencopy); damage gate through a per-output "content changed" counter bumped on commits of surfaces on that output, layout / layer / window moves (the implementer picks the bump points; the tests above pin the behaviour); pointer drawn only for output sources with `paint_cursors`. shm only in this task; dmabuf stays for later (spec: left to the builder after measuring CPU at 1920x1080 30 fps in Task 7; if it is needed, an OPTIMIZE.md note, not a change here). Rule 2 answer in the commit (who owns sessions and frames; what happens when an output or a client goes).
- [ ] **Step 4:** tests pass 10x; full compositor suite; clippy.
- [ ] **Step 5: Nested content check:** a test client (or the Task 2 sandbox pipeline, which now uses ext-image-copy-capture instead of screencopy: check portal-wlr's log) captures `NESTED-1` with `paint_cursors`: PNG opened, the pointer is visible where it is; without `paint_cursors` it is not.
- [ ] **Step 6: Commit** `compositor: ext-image-copy-capture for outputs`.

### Task 6: Toplevel capture sources (window sharing)

**Files:**
- Modify: `crates/compositor/src/protocols/image_capture.rs`, `crates/compositor/src/backend/capture.rs` (render one window tree offscreen), `crates/compositor/src/backend/scene.rs` (only if a window-only element list is needed), `crates/compositor/tests/headless.rs`, `CHANGES.md`

**Interfaces:**
- Consumes: Task 4 `State::window_of_foreign_id`; Task 5 `CaptureSource::Toplevel(WindowId)`, session / frame machinery.
- Produces: global `ext_foreign_toplevel_image_capture_source_manager_v1` (v1); a toplevel source from an `ext_foreign_toplevel_handle_v1` of Task 4; window captures render the window's surface tree (subsurfaces, popups) with its server side title bar when it has one, never the pointer (ignore `paint_cursors`), at the window's frame size, whether covered, minimized or on another desktop (a hidden window renders its last committed buffers; it never answers with black); a size change re-sends `buffer_size` + `done`; window closed -> `stopped`; X11 windows work the same.

- [ ] **Step 1: Failing headless tests** (protocol level; headless fill): a toplevel source for a mapped xdg window gives `buffer_size` = its frame size; a `ready` capture; the window resized by its client -> new `buffer_size` + `done`, the next capture with the old size -> `failed(buffer_constraints)`, with the new size -> `ready`; window minimized -> the first capture of a new session is `ready` with the window's last buffers (never `failed`); window moved to another desktop -> same; window closed -> `stopped`; an X11 window (Xwayland) works the same.
- [ ] **Step 2:** run, fail.
- [ ] **Step 3: Implement** the source manager and the window render path.
- [ ] **Step 4:** tests pass 10x (X11 ones included); full suite; clippy.
- [ ] **Step 5: Nested content check:** a solid-colour test window covered half by another window: the window capture PNG is the full solid colour, no pointer, no other window; foot with its server side title bar shows the title bar; then the sandbox pipeline of Task 2 shares a window chosen in the chooser (screenshot of the chooser's Windows section, one PNG frame from PipeWire, both opened).
- [ ] **Step 6: Commit** `compositor: window sharing through ext-image-copy-capture`.

### Task 7: Owner check in the real native session

**Files:**
- Modify: `CHANGES.md`, `docs/WAYLAND-PORT.md`

- [ ] **Step 1: Prepare:** `scripts/build-release.sh`; owner instructions (Italian, commands in English): `sudo apt install xdg-desktop-portal-wlr`; `cd dist && sudo ./install.sh` (keeps the X11 session; check the exact flags of the generated `install.sh`); log out, pick "OpusDM (native)" at the login screen; X11 session stays the fallback. Also note the CPU use of `opusdm-compositor` and `xdg-desktop-portal-wlr` (`top`) during a 1-minute screen share. Checklist: Chrome on a `getDisplayMedia` test page (for example `https://webrtc.github.io/samples/src/content/getusermedia/getdisplaymedia/`) and a real call if possible: share the laptop screen (pointer visible), the external monitor, a Wayland window (foot), an X11 window (xterm), a covered window, a minimized window, resize the shared window, close it during the share, VT switch away and back during a share, cancel the chooser, let it time out (60 s); then the CLAUDE.md rule 4 checklist in the real session (Lister, global hotkeys, hub). Where the logs are: `~/.local/state/opusdm/compositor.log`, `journalctl --user -u xdg-desktop-portal-wlr`.
- [ ] **Step 2 (owner):** STOP; the owner runs it and sends the results.
- [ ] **Step 3:** read the whole compositor log and the portal-wlr journal (grep ERROR / WARN, every line explained or FAIL), open any screenshot the owner sends, record PASS / FAIL / NOT CHECKED with the commit in CHANGES.md. A FAIL goes back to the controller, not fixed here.
- [ ] **Step 4: Commit** `compositor: stage 5 screen sharing owner check`.
