# OpusDM screen lock Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Lock the X11 and native sessions on Ctrl+Shift+L, after 10 minutes idle (dim at 9:30) and before suspend, with one OpusDM GTK4 locker and the login password (PAM).

**Architecture:** New crate `crates/lock` (`opusdm-lock` binary + a small library: PAM through dlopen, back-off policy, hub protocol). The hub owns a lock controller (state machine, triggers, locker supervision, adoption). The native compositor gets a lock mode, idle events, a dim overlay and output power over its private IPC. X11: the locker holds keyboard and pointer grabs; the hub polls idle with XScreenSaver, dims the backlight, turns monitors off with DPMS.

**Tech Stack:** Rust, GTK4, zbus 5 (blocking), x11rb 0.13 (`screensaver`, `dpms` features), Smithay 0.7 (compositor), libloading (dlopen `libpam.so.0`), POSIX sh heredocs in `scripts/build-release.sh`, `scripts/build-deb.sh`.

**Spec:** `docs/superpowers/specs/2026-11-29-screen-lock-design.md` (approved 2026-11-29).

## Global Constraints

- CLAUDE.md rules 1-8 bind every task: X11 and native behaviour outside locking unchanged; rule 2 ownership answer in commit bodies; rule 3 no silent failure (`err_log!` / `debug_log!` with the crate's tag: `"opusdm-lock"`, `"opusdm-hub"`, `"opusdm-compositor"`); rule 4 run the real thing; CHANGES.md (newest first, top of the file) with what was NOT verified.
- Branch `opus-wayland`; never a new branch, never a git worktree, never push, never `--no-verify`, no AI attribution, English only, never the em dash character.
- No `unwrap` / `expect` / `panic!` / panicking indexing outside tests; doc comment on every function; UPPER_CASE constants; one-line early exits.
- Values (verbatim from the spec): hotkey `Ctrl+Shift+L` bound to function id `builtin-lock`; `lock_dim_after_secs` = 570; `lock_after_secs` = 600 (0 = never on idle); `lock_on_suspend` = true; `lock_screen_off_after_secs` = 30; wrong-password back-off: after 3 failures wait 5 s, doubling, capped at 60 s; PAM service `opusdm-lock` (file `/etc/pam.d/opusdm-lock` with `@include common-auth` and `@include common-account`), fallback service `login` with a log line; dim ramp 2 s; X11 grab retry every 100 ms, error log after 5 s, keep retrying; suspend inhibitor released after the lock is safe or after 4.5 s (X11, logged).
- Native lock IPC (hub connection only, `After::Hub`): `lock/enter {"pid": u32}`, `lock/exit {}`, `idle/set {"dim_secs": u32, "lock_secs": u32}`, `idle/inhibit {"count": u32}`, `outputs/power {"on": bool}`; events to the hub: `{"event":"idle","state":"dim"|"lock"|"active"}`, `{"event":"lock","state":"shown"|"locker-gone"|"locked"}` (`locked` is sent to a new hub connection while the lock mode is on).
- The lock fails closed: nothing but a correct password (or ending the session) leaves the Locked state; native stays locked without a hub or locker.
- PAM is never exercised by an agent with a real password: sandbox runs use a test PAM service (`pam_permit` / `pam_deny`) in a private `PAM` config dir or the fake authenticator; agents never edit `/etc`.
- The owner is logged into the native session on this machine (compositor `wayland-1`, Xwayland `:1`): agents never touch it, its D-Bus, PipeWire, portals, logind sessions or `systemctl --user`; sandbox in a private Xvfb (never `:0`/`:1`) with private runtime dir and bus; logind inhibitors and signals are tested against a fake bus service, never the system logind.

## Review Focus

- The hub restarts (live-update) while locked: the new hub adopts the lock and the session is still locked - Task 4 (compositor `locked` event) and Task 6 (adoption test).
- A second monitor plugged in while locked shows black / the locker, never the desktop - Task 4 headless hot-plug test.
- A video playing in Brave (Wayland) or an X11 player keeps the screen from dimming - Task 5 (Wayland inhibitor) and Task 7 (D-Bus ScreenSaver) tests.
- Wrong password several times then the right one unlocks after the back-off; the UI never freezes during PAM - Task 2 policy tests, Task 3 worker test.
- Resume from suspend never shows the desktop in native - Task 4 (black at `lock/enter` before the locker frame) and Task 7 (suspend ordering test).

---

### Task 1: Settings, built-in function and hotkey

**Files:**
- Modify: `crates/ipc/src/proto.rs` (`Behavior`: `lock_dim_after_secs: u32`, `lock_after_secs: u32`, `lock_on_suspend: bool`, `lock_screen_off_after_secs: u32`, serde defaults per Global Constraints), `crates/ipc/src/function.rs` (`InternalCmd::Lock` in the enum, `ALL`, label "Lock screen", the matches list), `crates/ipc/src/bindings.rs` (`LOCK_ID = "builtin-lock"`, its default function, `Hotkey { key: "Ctrl+Shift+L", function: LOCK_ID, global: true }` in `default_hotkeys()`, and `pub fn migrate_lock_hotkey(hotkeys: &mut Vec<Hotkey>, functions: ...) -> bool` adding it once when `builtin-lock` is absent and `Ctrl+Shift+L` is free), the hub load path that calls the migration (logged when it changes the file), `crates/theme-config/src/ui.rs` (Behavior section: the four fields), `crates/compositor/src/activation.rs` (`builtin-lock` in `NO_GRACE_FUNCTIONS`), `CHANGES.md`

**Interfaces:**
- Produces: `opusdm_ipc::function::InternalCmd::Lock`; `opusdm_ipc::bindings::LOCK_ID`; `Behavior` fields above.

- [ ] **Step 1: Tests**: `behavior_lock_defaults` (missing fields deserialize to 570 / 600 / true / 30); `default_hotkeys_bind_ctrl_shift_l_to_builtin_lock`; `migration_adds_the_lock_hotkey_once` (absent -> added, second call -> false); `migration_skips_a_taken_key` (Ctrl+Shift+L bound elsewhere -> unchanged, returns false); `internal_lock_has_a_label`.
- [ ] **Step 2:** run, fail.
- [ ] **Step 3:** implement; the hub handler for `InternalCmd::Lock` logs "lock requested" (the controller arrives in Task 6).
- [ ] **Step 4:** `cargo test -p opusdm-ipc -p opusdm-hub -p opusdm-theme-config` pass; clippy; Settings Behavior section screenshot in a private Xvfb (run-x11.sh).
- [ ] **Step 5:** commit `ipc, settings: lock settings, builtin-lock and Ctrl+Shift+L`.

### Task 2: `crates/lock` library: PAM, back-off, hub protocol

**Files:**
- Create: `crates/lock/Cargo.toml` (package `opusdm-lock`, lib + bin `opusdm-lock`; deps `libloading`, `opusdm-ipc`; the bin's `gtk4`, `gdk4-x11`, `x11rb` are added in Task 3), `crates/lock/src/lib.rs`, `crates/lock/src/pam.rs`, `crates/lock/src/backoff.rs`, `crates/lock/src/proto.rs`, `opusdm-lock.pam` (repo root: `@include common-auth` / `@include common-account`)
- Modify: `Cargo.toml` (workspace member), `CHANGES.md`

**Interfaces:**
- Produces: `pub trait Authenticator: Send { fn check(&mut self, user: &str, password: &str) -> AuthResult; }`, `pub enum AuthResult { Ok, Wrong, Error(String) }`, `pub struct Pam` (dlopen `libpam.so.0`; `Pam::open(service: &str) -> Result<Pam, String>`; service `opusdm-lock`, fallback `login` when `/etc/pam.d/opusdm-lock` is missing, logged); `pub struct Backoff` (`fn on_failure(&mut self) -> Option<Duration>`, `fn on_success(&mut self)`), `pub const PAM_SERVICE: &str = "opusdm-lock"`; `proto.rs`: the locker -> hub message `LockerMsg::Unlocked` / `LockerMsg::Shown` and the hub -> locker ack, carried on the hub's existing socket framing (`opusdm_ipc::frame`), and `pid_file() -> Option<PathBuf>` = `$XDG_RUNTIME_DIR/opusdm-lock.pid`.

- [ ] **Step 1: Tests**: `backoff_starts_after_three_failures` (1st-3rd: None; 4th: 5 s; 5th: 10 s; ... capped at 60 s; success resets); `pam_conversation_answers_echo_off_with_the_password` (the conversation callback unit, no libpam); `a_missing_service_file_falls_back_to_login` (service choice with an injected dir); `proto_round_trip`.
- [ ] **Step 2:** run, fail.
- [ ] **Step 3:** implement (the PAM conversation copies the password into libc-malloc'd memory per PAM rules; the Rust copy is overwritten after use; `pam_end` always called).
- [ ] **Step 4:** tests; clippy; one manual check in the scratchpad: `Pam::open` against a private PAM config (`PAM` env is not honoured by Linux-PAM: use a test binary built against a service file in a temp dir via `pam_start_confdir` if available in `libpam.so.0`, else only the unit tests; state which) - never a real password.
- [ ] **Step 5:** commit `lock: PAM through dlopen, back-off and hub protocol`.

### Task 3: Locker UI (`opusdm-lock` binary)

**Files:**
- Create: `crates/lock/src/main.rs`, `crates/lock/src/ui.rs`, `crates/lock/src/x11grab.rs`
- Modify: `crates/lock/Cargo.toml` (`gtk4`, `gdk4-x11`, `x11rb` workspace deps, `opusdm-ui` for the theme), `Cargo.lock`, `CHANGES.md`

**Interfaces:**
- Consumes: Task 2 `Pam`, `Backoff`, `proto`.
- Produces: binary `opusdm-lock` started by the hub with `--hub-sock <path>` (and, in the sandbox, `--authenticator fake-ok|fake-wrong`, compiled only with `cfg(debug_assertions)`); writes the pid file; one undecorated full-screen window per GDK monitor (follows hot plug); password window on the monitor under the pointer; others time and date; wallpaper darkened (OpusDM theme / desktop settings wallpaper); real name from gecos; status line; PAM in a worker thread; on success sends `Unlocked`, waits for the ack, exits 0; X11 only: `x11grab.rs` grabs keyboard and pointer on the root (retry 100 ms, error log at 5 s, keep retrying), sends `Shown` when both grabs are held; native: sends `Shown` after the first frame of every window.

- [ ] **Step 1: Tests** (pure parts): `the_password_window_goes_to_the_pointer_monitor`, `gecos_name_or_login`, `grab_retry_policy` (100 ms steps, error after 5 s, never gives up).
- [ ] **Step 2:** run, fail; **Step 3:** implement.
- [ ] **Step 4:** sandbox: run-x11.sh and run-native.sh in a private Xvfb, the locker started by hand with `--authenticator fake-wrong` then `fake-ok`: screenshots of every monitor window (2 monitors in nested if possible), wrong then right password, status line, back-off; the UI stays responsive during the fake 2 s check.
- [ ] **Step 5:** commit `lock: OpusDM locker windows, password worker, X11 grabs`.

### Task 4: Compositor lock mode

**Files:**
- Create: `crates/compositor/src/lock.rs`
- Modify: `crates/compositor/src/state.rs`, `crates/compositor/src/backend/scene.rs` (lock mode: black + locker surfaces only), `crates/compositor/src/input.rs` (route keyboard and pointer only to the locker; hub hotkeys not sent; VT switch and quit stay), `crates/compositor/src/hotkeys.rs`, `crates/compositor/src/activation.rs` (refuse while locked, logged), `crates/compositor/src/protocols/foreign_toplevel.rs` (activate refused while locked), `crates/compositor/src/ipc/protocol.rs` (`lock/enter`, `lock/exit`, hub-only), `crates/compositor/src/ipc/mod.rs` (send `locked` to a new hub connection), `crates/compositor/src/protocols/image_capture.rs` / `backend/capture.rs` (captures held while locked through `set_captures_paused`), `crates/compositor/tests/headless.rs`, `crates/compositor/tests/ipc.rs`, `CHANGES.md`

**Interfaces:**
- Produces: `State::lock_enter(pid: u32)`, `State::lock_exit()`, `State::locked() -> bool`; events per Global Constraints.

- [ ] **Step 1: Tests**: `lock_enter_is_refused_from_a_non_hub_connection`; `while_locked_only_the_locker_pid_gets_keyboard_and_pointer`; `while_locked_other_windows_and_layers_are_not_in_the_scene` (scene element ids); `a_new_window_while_locked_stays_hidden_and_unfocused`; `activation_and_foreign_activate_are_refused_while_locked`; `the_locker_dying_keeps_the_lock_and_sends_locker_gone`; `a_new_hub_connection_gets_locked`; `an_output_added_while_locked_is_black`; `captures_are_held_while_locked_and_resume_after_exit`; `hub_hotkeys_are_not_sent_while_locked`; `shown_is_sent_after_the_locker_has_a_buffer_on_every_output`.
- [ ] **Step 2:** run, fail; **Step 3:** implement (rule 2 answer: who owns the lock state; what happens when the hub, the locker or an output goes).
- [ ] **Step 4:** tests 10x; full compositor suite; clippy; nested check: a fake locker (any GTK window started with a known pid) under `lock/enter` sent from a test IPC client acting as the hub: screenshot shows only that window on black; typing reaches only it.
- [ ] **Step 5:** commit `compositor: lock mode`.

### Task 5: Compositor idle events, inhibitor count, dim, output power

**Files:**
- Modify: `crates/compositor/src/idle.rs`, `crates/compositor/src/state.rs`, `crates/compositor/src/backend/scene.rs` (dim overlay), `crates/compositor/src/backend/drm.rs` (outputs power off/on, captures paused while off), `crates/compositor/src/backend/{nested,headless}.rs` (logged no-op), `crates/compositor/src/ipc/protocol.rs` (`idle/set`, `idle/inhibit`, `outputs/power`), `crates/compositor/tests/headless.rs`, `CHANGES.md`

- [ ] **Step 1: Tests**: `idle_dim_then_lock_events_follow_the_set_timers` (short timers); `input_after_dim_sends_active`; `a_shown_wayland_inhibitor_stops_the_idle_events`; `an_external_inhibitor_count_stops_the_idle_events`; `the_dim_overlay_is_in_the_scene_while_dimmed`; `outputs_power_off_pauses_captures_and_on_resumes`.
- [ ] **Step 2:** run, fail; **Step 3:** implement (dim ramp 2 s).
- [ ] **Step 4:** tests; suite; clippy; nested: dim visible in a screenshot with a 5 s timer.
- [ ] **Step 5:** commit `compositor: idle events, dim overlay and output power for the lock`.

### Task 6: Hub lock controller (both sessions)

**Files:**
- Create: `crates/hub/src/lock/mod.rs` (state machine, pure), `crates/hub/src/lock/native.rs` (compositor IPC: idle/set, lock/enter, lock/exit, outputs/power, events), `crates/hub/src/lock/x11.rs` (XScreenSaver idle poll, backlight dim through `opusdm-brightness`, DPMS), `crates/hub/src/lock/locker.rs` (spawn, supervise without give-up, pid file adoption, socket messages)
- Modify: `crates/hub/src/functions.rs` (`InternalCmd::Lock` -> controller), `crates/hub/src/main.rs`, `crates/hub/src/server.rs` (settings changes -> controller, locker messages on the hub socket), `crates/hub/Cargo.toml` (x11rb `screensaver`, `dpms`; `opusdm-brightness`, `opusdm-lock`), the notification server hold while locked (`crates/notify`, minimal), `CHANGES.md`

**Interfaces:**
- Consumes: Tasks 1-5.
- Produces: `pub enum LockState { Unlocked, Dimmed, Locked }`, `Lock::on(event: LockEvent) -> Vec<LockAction>` (pure), events Hotkey / IdleDim / IdleLock / Active / Suspend / LogindLock / LockerShown / LockerGone / LockerUnlocked / HubAdoptLocked / SettingsChanged; actions SpawnLocker / EnterNative(pid) / ExitNative / DimOn / DimOff / ScreenOff / ScreenOn / HoldNotifications / ReleaseNotifications / ReleaseSuspendInhibitor.

- [ ] **Step 1: Tests (pure)**: `hotkey_locks`; `idle_dims_then_locks`; `input_after_dim_undims_without_lock`; `lock_after_zero_never_locks_on_idle`; `unlock_only_from_the_locker`; `logind_unlock_is_ignored`; `locker_gone_while_locked_respawns_and_stays_locked`; `a_new_hub_adopts_a_locked_native_session`; `x11_adopts_a_live_locker_from_the_pid_file`; `screen_off_after_30_s_on_the_lock_screen`.
- [ ] **Step 2:** run, fail; **Step 3:** implement (rule 2 answer: the controller is owned by the hub main loop for the whole run; the locker child, the IPC connection, the timers).
- [ ] **Step 4:** tests; clippy; sandbox both sessions with short timers (`lock_dim_after_secs` 5, `lock_after_secs` 10 in a private config) and the fake authenticator: hotkey lock, idle dim, idle lock, wrong then right, locker killed (`kill <recorded pid>`) and restarted, hub restarted while locked (native: still black, new locker); screenshots opened; rule 4 checklist (Lister, hotkeys, hub) after unlock.
- [ ] **Step 5:** commit `hub: lock controller`.

### Task 7: D-Bus: ScreenSaver inhibitors, logind sleep and lock

**Files:**
- Create: `crates/hub/src/lock/dbus.rs`
- Modify: `crates/hub/src/lock/mod.rs` (wiring), `CHANGES.md`

- [ ] **Step 1: Tests** (against a private bus with a fake logind service object and a fake client): `screensaver_inhibit_and_uninhibit_count`; `the_name_is_not_taken_when_owned`; `prepare_for_sleep_locks_then_releases_the_delay_inhibitor_after_shown`; `the_inhibitor_is_released_after_4_5_s_on_x11_with_an_error_log`; `the_inhibitor_is_taken_again_after_resume`; `session_lock_signal_locks`.
- [ ] **Step 2:** run, fail; **Step 3:** implement (native: inhibit count forwarded with `idle/inhibit`; X11: counted in the idle poll).
- [ ] **Step 4:** tests; clippy; never the system logind.
- [ ] **Step 5:** commit `hub: ScreenSaver inhibitors and logind sleep / lock`.

### Task 8: Packaging and docs

**Files:**
- Modify: `scripts/build-release.sh` (`BINARIES` + `opusdm-lock`; copy `opusdm-lock.pam`; INSTALL: `$SUDO install -m 644` to `/etc/pam.d/opusdm-lock`), `scripts/build-deb.sh` (`opusdm` package: `/etc/pam.d/opusdm-lock`), `docs/usage.md`, `docs/WAYLAND-PORT.md` (lock section; also the parked `opusdm-portals.conf` mentions at ~365, 425-426, 448-449), `CHANGES.md`

- [ ] **Step 1:** edit; X11 and native session heredocs byte-identical (cmp).
- [ ] **Step 2:** INSTALL stub in a temp root installs the PAM file; `build-release.sh`, `build-deb.sh`, `dpkg-deb -c` shows `/etc/pam.d/opusdm-lock` and `usr/bin` / `opt` binary; never installed.
- [ ] **Step 3:** commit `packaging, docs: screen lock`.

### Task 9: Owner check

**Files:**
- Modify: `CHANGES.md`

- [ ] **Step 1: Prepare:** build; Italian instructions (commands in English): `cd dist && sudo ./install.sh --x11`; checklist in both sessions: Ctrl+Shift+L, wrong then right password, idle 10 min (or a shorter value set in Settings for the test, then put back), dim and undim, lid close and open, suspend from the menu, external monitor, monitors off after 30 s and on, VT switch while locked (native), a video playing in Brave (no dim), a shared window while locked (frozen), `loginctl lock-session`, then the CLAUDE.md rule 4 checklist; logs to collect.
- [ ] **Step 2 (owner):** STOP; the owner runs it.
- [ ] **Step 3:** read the compositor log, `hub.log`, the journal of the session around suspend; record PASS / FAIL / NOT CHECKED; commit `screen lock: owner check`.
