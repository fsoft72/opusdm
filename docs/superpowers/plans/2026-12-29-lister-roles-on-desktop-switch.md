# Lister Roles Cleared on Desktop Switch - Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans (or superpowers:subagent-driven-development) to implement this plan task by task.

**Goal:** When the virtual desktop changes, every Lister that is not on the new desktop loses SOURCE/DEST and lock.

**Architecture:** A watcher thread in the hub reports the PIDs whose windows are away as a `HubCmd`. The owner loop maps them to Listers and applies a pure role event.

**Tech Stack:** Rust, x11rb, `opusdm_wayland::native`.

**Spec:** `docs/superpowers/specs/2026-12-29-lister-roles-on-desktop-switch-design.md`

## Global Constraints

- Lister program and IPC protocol unchanged.
- Never clear on a guess: no PID or no desktop means the Lister keeps its role.
- Every failure is logged with `opusdm_ipc::err_log!`.
- `CHANGES.md` updated, commit and push after each task, no version bump.

## Review Focus

- A Lister with a second window (dialog, viewer of the same PID) on the current desktop: not away.
- A Lister shown on all desktops: keeps role and lock.
- Locked SOURCE left behind while the Lister of the new desktop already reported focus: it becomes SOURCE.
- Window manager rewrites the current desktop with the same value: nothing happens.
- A Lister that registered but has no window yet: keeps its role.

---

### Task 1: Role event and hub command

**Files:** Modify `crates/hub/src/roles.rs`, `crates/hub/src/server.rs`; test `crates/hub/src/roles.rs`, `crates/hub/src/server/tests.rs`.

**Interfaces - Produces:**
- `RoleEvent::Left { away: Vec<ListerId>, last_focused: Option<ListerId> }`
- `HubCmd::DesktopLeft(Vec<u32>)` (PIDs)
- `Hub::last_focused: Option<u64>`, set on every `ToHub::FocusGained`

- [ ] Write failing tests in `roles.rs`:
  - `leaving_clears_roles_and_locks`: a locked SOURCE, b locked DEST, both away -> no source, no dests, `!source_locked()`, one `Broadcast`.
  - `a_lister_that_stays_keeps_its_role`: only a away -> b keeps DEST and lock.
  - `leaving_replays_the_focus_a_locked_source_refused`: a locked SOURCE, b focused (ignored); `Left { away: [a], last_focused: Some(b) }` -> b is SOURCE.
  - `leaving_without_a_locked_source_replays_nothing`: unlocked a away, `last_focused: Some(b)` with b roleless -> b stays NONE.
  - `leaving_with_no_role_is_silent`: no effects.
- [ ] Write failing test `a_left_desktop_takes_the_roles_of_its_listers` in `server/tests.rs`: register pids 1 and 2, focus a then b, `handle.cmd_tx.send(HubCmd::DesktopLeft(vec![1]))`, expect `RoleChanged` with `source == Some(b)` and empty `dests`.
- [ ] Run `cargo test -p opusdm-hub roles:: server::tests::a_left_desktop`; expect compile failure.
- [ ] Implement: the `Left` arm removes the away slots and, only if a locked SOURCE was removed and `last_focused` is not away, applies the `FocusGained` rule to it. `HubCmd::DesktopLeft` maps PIDs to registered connections; `last_focused` is passed only if still registered.
- [ ] Run `cargo test -p opusdm-hub`; expect PASS.
- [ ] Commit `feat(hub): role event that clears the Listers of a left desktop`.

### Task 2: Desktop watcher

**Files:** Create `crates/hub/src/desktop_leave.rs`; modify `crates/hub/src/lib.rs`, `crates/hub/src/main.rs` (next to `activation_follow::start()`), `CHANGES.md`.

**Interfaces - Consumes:** `HubCmd::DesktopLeft`. **Produces:**
- `pub fn away_pids(current: u32, windows: &[(u32, u32)]) -> Vec<u32>` - pairs `(pid, desktop)`; sorted, unique; a PID is away only if none of its windows is on `current` or on `opusdm_x11::ALL_DESKTOPS`.
- `pub fn start(cmd_tx: Sender<HubCmd>)`

- [ ] Write failing tests: `only_listers_off_the_current_desktop_are_away` (`away_pids(1, &[(10,0),(11,1),(12,ALL_DESKTOPS)]) == [10]`), `one_window_here_keeps_the_whole_process` (`away_pids(1, &[(10,0),(10,1)]) == []`).
- [ ] Run `cargo test -p opusdm-hub desktop_leave`; expect compile failure.
- [ ] Implement. Under `opusdm_wayland::native::under_native()`: `native::watch`. Else if `session::is_x11()`: own thread, `PROPERTY_CHANGE` on the root, `_NET_CURRENT_DESKTOP`, then `_NET_CLIENT_LIST`, `_NET_WM_PID`, `_NET_WM_DESKTOP` (skip windows lacking either, `opusdm_x11::gone` for closed ones). Else nothing. Act only when `current` differs from the last seen.
- [ ] Run `cargo test -p opusdm-hub`, `cargo clippy -p opusdm-hub --all-targets -- -D warnings`, `cargo build --release --workspace`; expect PASS.
- [ ] Add the `CHANGES.md` entry, with what was not verified.
- [ ] Commit `feat(hub): Listers lose their role when their desktop is left`.

### Task 3: Run the real thing

- [ ] Sandbox (`run-x11.sh`): two Listers on two desktops, switch with and without lock, check the roles.
- [ ] Ask the owner, then `scripts/live-update.sh --all` and run the `CLAUDE.md` checklist (Lister keys, global hotkeys, second Lister, Copy job, function run).
- [ ] Record in `CHANGES.md` what was and was not exercised; commit, push.
