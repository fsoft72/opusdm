# Remove the labwc and Wayfire sessions Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** OpusDM keeps only the X11 and the native compositor sessions; every labwc / Wayfire session, backend, script, config file and package reference is removed, with X11 and native behaviour unchanged.

**Architecture:** Deletion in small commits. Shared pieces (`Rect`, `fold`) move first; then each crate drops its labwc / Wayfire branch; then environment lists, packaging and docs. The generic non-native Wayland code (GlobalShortcuts portal, `wlr-randr`, panel foreign-toplevel fallback) stays (NEXT-PHASE.md).

**Tech Stack:** Rust workspace, POSIX sh heredocs in `scripts/build-release.sh`, `scripts/build-deb.sh`.

**Spec:** `docs/superpowers/specs/2026-11-29-remove-labwc-wayfire-design.md` (approved 2026-11-29). Reference map (file:line of every labwc / Wayfire reference): `.superpowers/sdd/2026-11-29-remove-labwc-wayfire/map-summary.md`.

## Global Constraints

- CLAUDE.md rules 1-8 bind every task: the X11 and native sessions behave exactly as before; rule 3 no silent failure; rule 4 run the real thing; CHANGES.md with what was NOT verified.
- Branch `opus-wayland`; never a new branch, never a git worktree, never push, never `--no-verify`, no AI attribution, English only, never the em dash character.
- Every commit builds and passes `cargo test --workspace` and `cargo clippy --workspace --all-targets` (no new warnings).
- Only labwc / Wayfire-only tests are deleted; tests that mix them with other cases are split and the other cases kept.
- The generic non-native Wayland code stays: hub `portal` module, screen `WlrRandr`, panel foreign-toplevel fallback, `crates/wayland` `client.rs` / `model.rs` / `screencopy.rs`, `frame.rs`, `compositor.rs` (socket peer pid).
- The owner's `~/.config` files (labwc rc.xml, wayfire.ini, xdg-desktop-portal files) are never read, edited or deleted by OpusDM code or scripts; agents never write to `~/.config`.
- The owner is logged into the native session on this machine (compositor `wayland-1` in `/run/user/1000`, Xwayland `:1`): agents never touch it, its D-Bus, PipeWire, portals or `systemctl --user`; sandbox runs in a private Xvfb (never `:0`/`:1`) with private runtime dir and bus, per `.superpowers/sdd/2026-11-25-compositor-stage3/sandbox-protocol.md`.
- Unsupported-session message (input-config, non-native Wayland): `"OpusDM input settings need the X11 session or the OpusDM native session"`.

## Review Focus

- Logout from the panel in the native session still ends the compositor (`compositor::pid` socket peer path) - Task 5 keeps the peer-pid test and the rule 4 run includes a logout.
- The native input backend still folds changes exactly as before after `fold` moves - Task 1 moves the existing fold test unchanged.
- Native window geometry over the IPC still parses (`Rect` move) - Task 1: `cargo test -p opusdm-wayland` native tests unchanged.
- `install.sh` still installs an X11-only dist and a dist with the compositor - Task 7 stub runs both.
- Panel window actions under native (switch desktop, activate, minimize, close, move to desktop) unchanged - Task 2 rule 4 run.

---

### Task 1: Move the shared pieces (`Rect`, `fold`)

**Files:**
- Modify: `crates/wayland/src/native.rs` (define `Rect` here instead of `pub use crate::wayfire::Rect`), `crates/wayland/src/wayfire.rs` (use `crate::native::Rect`), `crates/input-config/src/change.rs` (receive `fold`), `crates/input-config/src/labwc.rs`, `crates/input-config/src/wayfire.rs`, `crates/input-config/src/backend.rs` (call sites), `CHANGES.md`

**Interfaces:**
- Produces: `opusdm_wayland::native::Rect` (`pub struct Rect { pub x: i32, pub y: i32, pub w: i32, pub h: i32 }` with the same field types and derives it has today in `wayfire.rs`: Debug, Clone, Copy, Default, PartialEq, Eq); `opusdm_input_config::change::fold` with the exact signature it has today in `labwc.rs`.

- [ ] **Step 1:** Move `Rect` and `fold` (with the test `every_change_folds_into_the_settings`) unchanged; old modules import from the new place.
- [ ] **Step 2:** `cargo test -p opusdm-wayland -p opusdm-input-config -p opusdm-panel` pass with the same test counts as before (list them in the report).
- [ ] **Step 3:** Commit `wayland, input-config: move Rect and fold out of the labwc / Wayfire modules`.

### Task 2: Panel without Wayfire

**Files:**
- Modify: `crates/panel/src/wl_windows.rs`, `CHANGES.md`

- [ ] **Step 1:** Delete `spawn_wayfire`, `wayfire_events`, `wayfire_client`, `WayfireJob` / `WAYFIRE_JOBS` / `start_wayfire_worker` / `with_wayfire`, the `opusdm_wayland::wayfire` import, the Wayfire line in `spawn()` and in `switch_desktop`, `activate_window`, `iconify_window`, `close_window`, `move_window_to_desktop`, and the Wayfire-only tests (`wayfire_state` helper, `wayfire_windows_carry_rect_desktop_and_pid`, `a_wayfire_desktop_switch_moves_the_window_off_screen`); fix the comments (lines ~10-12, ~96).
- [ ] **Step 2:** `cargo test -p opusdm-panel` pass; clippy.
- [ ] **Step 3:** Rule 4 in a private Xvfb: `run-native.sh` (tasklist shows windows; click activates; minimize; close; desktop switch via the pager; move to desktop) and `run-x11.sh` (tasklist, desktop switch). Screenshots opened.
- [ ] **Step 4:** Commit `panel: drop the Wayfire window backend`.

### Task 3: Hub without labwc keybinds

**Files:**
- Modify: `crates/hub/src/global_keys_wl.rs`, `crates/hub/src/remote.rs` (comment), `crates/hub/src/server.rs` (comment ~473), `crates/hub/src/input_apply.rs` (comment ~27), `CHANGES.md`

- [ ] **Step 1:** Remove `GlobalKeysWl::Labwc`, the labwc branch in `start()` and `set()`, `labwc_key`, `shell_quote`, `labwc_block`, `sync_labwc`, `BLOCK_NAME`; delete `the_block_runs_the_hub_with_quoted_arguments`; split `keys_become_labwc_and_portal_names` keeping its `portal_trigger` assertions in a test named `keys_become_portal_names`.
- [ ] **Step 2:** `cargo test -p opusdm-hub` pass; clippy.
- [ ] **Step 3:** Rule 4: `run-native.sh` and `run-x11.sh`: Ctrl+backslash, Ctrl+Shift+space, Ctrl+Print, Alt+1 / Alt+2; Lister Enter in the path bar, double click; a second Lister, a Copy job. Screenshots opened.
- [ ] **Step 4:** Commit `hub: drop the labwc keybind backend`.

### Task 4: input-config without labwc / Wayfire backends

**Files:**
- Delete: `crates/input-config/src/labwc.rs`, `crates/input-config/src/wayfire.rs`
- Modify: `crates/input-config/src/lib.rs`, `crates/input-config/src/backend.rs`, `crates/input-config/src/ui.rs` (only if a `for_session` call is unguarded), `CHANGES.md`

**Interfaces:**
- Produces: `SessionBackend { X, Native }`; `session_problem_from(ws: WindowSystem) -> Option<String>` (no `known_compositor`): `None` for X11, the Global Constraints message for Wayland outside native, the existing message for no display; `session_problem()` returns `None` under native first, as today.

- [ ] **Step 1: Tests** in `backend.rs`: `the_native_backend_is_chosen_only_under_the_native_compositor` asserts native -> `Native`, X11 -> `X`; `a_wayland_session_outside_the_native_compositor_is_a_problem` asserts `session_problem_from(WindowSystem::Wayland)` is `Some(..)` containing "native session"; X11 -> `None`; no display -> `Some(..)`.
- [ ] **Step 2:** Run: fail (old signature).
- [ ] **Step 3:** Implement; every `match` on `SessionBackend` / `Kind` loses the two arms; check `ui.rs:501,591` `for_session` callers are reached only after `session_problem()` is `None`.
- [ ] **Step 4:** `cargo test -p opusdm-input-config -p opusdm-hub` pass; clippy.
- [ ] **Step 5:** Rule 4: input settings window in `run-native.sh` and `run-x11.sh` opens and applies one change (e.g. key repeat delay) as before. Screenshots opened.
- [ ] **Step 6:** Commit `input-config: X11 and native backends only`.

### Task 5: wayland crate without labwc / Wayfire

**Files:**
- Delete: `crates/wayland/src/labwc.rs`, `crates/wayland/src/wayfire.rs`, `crates/wayland/src/wayfire_ini.rs`, `crates/wayland/examples/wayfire.rs`
- Modify: `crates/wayland/src/lib.rs`, `crates/wayland/src/compositor.rs` (drop only the `LABWC_PID` branch of `pid()` and its doc words), comments in `native.rs`, `frame.rs` (the "Wayfire" peer name in its test becomes a neutral name; same assertion shape), `screencopy.rs`, `crates/ui/src/layer.rs`, `crates/screen/src/wlr.rs`, `CHANGES.md`

- [ ] **Step 1:** Delete / edit; `grep -rni 'labwc\|wayfire' crates/wayland crates/ui crates/screen` returns nothing.
- [ ] **Step 2:** `cargo test --workspace` pass (the `peer_pid` test stays); clippy.
- [ ] **Step 3:** Rule 4: `run-native.sh`: panel menu Logout ends the nested compositor (log line), plus the Task 3 hotkey list once more. Screenshots opened.
- [ ] **Step 4:** Commit `wayland: drop the labwc and Wayfire modules`.

### Task 6: Environment lists

**Files:**
- Modify: `crates/compositor/src/child.rs` (stop stripping `OPUSDM_LABWC_RC`; also stop stripping `LABWC_PID` / `WAYFIRE_SOCKET`; update its test), `run-native.sh`, `run-x11.sh` (~138-139), `scripts/native-vt-check.sh` (~131), `scripts/live-update.sh` (SESSION_VARS without `LABWC_PID WAYFIRE_SOCKET WAYFIRE_CONFIG_FILE OPUSDM_LABWC_RC`; delete the Wayfire env block ~85-93, the `opusdm-session-wayland` install line ~129 and the `kill -HUP $LABWC_PID` branch ~130-135; the X11 `openbox --reconfigure` branch unchanged), comment-only refs in `crates/compositor/src/{config.rs,input_config.rs,ipc/mod.rs,ipc/frame.rs}`, `crates/compositor/tests/common/ipc.rs`; `decor/geometry.rs:65` stays (native config syntax), `CHANGES.md`

- [ ] **Step 1:** Edit all lists in one commit; `the_live_session_list_matches_run_native_sh` passes.
- [ ] **Step 2:** `cargo test -p opusdm-compositor` pass; `bash -n` on the four scripts.
- [ ] **Step 3:** `run-native.sh` and `run-x11.sh` start as before (one screenshot each).
- [ ] **Step 4:** Commit `scripts, compositor: drop labwc / Wayfire session variables`.

### Task 7: Packaging and install

**Files:**
- Delete: `run-wayland.sh`, `labwc-rc.xml`, `wayfire.ini`, `opusdm-portals.conf`
- Modify: `scripts/build-release.sh` (header, the config copy line ~117, the `opusdm-session-wayland` heredoc, the `opusdm-wayland.desktop` heredoc, the INSTALL heredoc: no `--wayland`, sessions = X11 (`--x11`) and/or native (when `bin/opusdm-compositor` is in the dist), at least one of them or a usage error that names both; `rm -f /usr/share/wayland-sessions/opusdm-wayland.desktop /usr/share/wayland-sessions/opusdm-labwc.desktop /usr/share/wayland-sessions/opusdm-wayfire.desktop` and `/opt/opusdm/opusdm-session-wayland` (prefix-relative) on every install), `scripts/build-deb.sh` (header, the session script install line, the per-compositor `.desktop` loop, `Recommends` without `labwc, wayfire` (keep `wlr-randr`), description), `CHANGES.md`

- [ ] **Step 1:** Edit; the X11 `opusdm-session` heredoc and the native heredoc byte for byte unchanged (`cmp` of the extracted sections before / after).
- [ ] **Step 2:** Extract INSTALL into a temp dir with `$SUDO` and the system paths redirected to a temp root (stubs as in stage 5 Task 2): an X11-only dist installs the X11 session; a dist with the compositor installs X11 + native; no session -> usage error, exit non-zero; pre-existing fake `opusdm-wayland.desktop` / `opusdm-labwc.desktop` / `opusdm-wayfire.desktop` in the temp `wayland-sessions` are removed.
- [ ] **Step 3:** `scripts/build-release.sh` and `scripts/build-deb.sh` run; `dpkg-deb -c` / `-I` of both packages before (current HEAD build) and after: only the removed files differ, `Recommends` without labwc / wayfire. Never install.
- [ ] **Step 4:** Commit `packaging: X11 and native sessions only, old Wayland session entries removed`.

### Task 8: Docs and the live-update socket

**Files:**
- Modify: `docs/WAYLAND-PORT.md`, `docs/usage.md`, `OpusDM-Features-Guide.md`, `OPTIMIZE.md` (the Wayfire / native worker duplication note is resolved), `scripts/live-update.sh` (add `OPUSDM_COMPOSITOR_SOCKET` to SESSION_VARS - separate commit), `CHANGES.md`

- [ ] **Step 1:** Docs: describe only X11 and native; keep history in CHANGES.md and docs/superpowers untouched. Commit `docs: X11 and native sessions only`.
- [ ] **Step 2:** live-update: add `OPUSDM_COMPOSITOR_SOCKET`; `bash -n`; a stub run shows the variable passed to the restarted hub. Commit `live-update: pass the native compositor socket to the restarted hub`.

### Task 9: Owner check

**Files:**
- Modify: `CHANGES.md`

- [ ] **Step 1: Prepare:** `scripts/build-release.sh`; owner instructions in Italian (commands in English): `cd dist && sudo ./install.sh --x11`; check `/usr/share/wayland-sessions/` holds only `opusdm-native.desktop` and `/usr/share/xsessions/opusdm.desktop` is there; log into X11: rule 4 checklist; log into native: rule 4 checklist + panel logout.
- [ ] **Step 2 (owner):** STOP; the owner runs it.
- [ ] **Step 3:** read the compositor log and `~/.local/state/opusdm/hub.log*`; record PASS / FAIL / NOT CHECKED in CHANGES.md; commit `labwc / Wayfire removal: owner check`.
