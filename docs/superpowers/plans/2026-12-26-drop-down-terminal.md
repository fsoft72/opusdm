# Drop-down Terminal Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `opusdm-terminal --drop-down`, bound to `Ctrl+1`, slides one resident standard terminal window down from the top of the screen and back up.

**Architecture:** The drop-down is a second `GApplication` id without `NON_UNIQUE`: the first process stays resident, later launches only activate it, which toggles the window. A pure state machine decides, a small widget slides the content inside a transparent window that never moves, and a controller owned by the activate closure joins them to X11 or the layer shell.

**Tech Stack:** Rust, gtk4 0.11, vte4 0.10, `opusdm-ui` (`with_x11`, `layer`), Smithay compositor, no new dependency.

**Spec:** `docs/superpowers/specs/2026-12-26-drop-down-terminal-design.md`

## Global Constraints

- A plain `opusdm-terminal` launch, `Ctrl+\` and the F4 drawer of the Lister do not change.
- Default hotkey `Ctrl+1`; slide about 150 ms; full width, half height, top of the monitor, clear of a top panel.
- The terminal is never resized by the slide. Hiding never stops a shell.
- Every early return on a failure path logs with `opusdm_ipc::err_log!`; a failed `Weak::upgrade()` is logged.
- Comments, names and docs in English; doc comment on every function; no em dash; early exits as one-liners; constants in UPPERCASE; files end with a newline.
- Every commit updates `CHANGES.md` (including what was NOT verified), has no AI attribution and is followed by `git push`. Commits touching ownership answer in the body: who owns this object for the whole run, and what happens when it is gone?
- Sandbox apps run on a private D-Bus session and a private `XDG_CONFIG_HOME`; never touch `~/.config/opusdm`. Ask the owner before tests on the real display.

## Review Focus

- Hotkey pressed again right after a click elsewhere, or an X11 key grab dropping the focus for a moment: the window must not hide and pop up again (Task 3).
- Hotkey held down: X11 repeats the key press; the window must not flicker at the repeat rate (Task 3).
- `exit` in the last tab, then the hotkey during the slide up: a new shell, never an empty window (Task 6).
- Hiding or Alt+F4 while the agent sidebar is working: the agent session must go on (Task 6).
- Export dialog open (it may live in the portal process, so no GTK window shows it): the drop-down must stay (Task 7).

## File Structure

| File | Responsibility |
|---|---|
| `crates/ipc/src/bindings.rs`, `crates/hub/src/main.rs` | default hotkey, saved function, one-time upgrade |
| `crates/terminal/src/cli.rs`, `config.rs`, `prefs.rs` | `--drop-down`, focus-loss option |
| `crates/terminal/src/dropdown/state.rs` (new) | pure state machine, no GTK |
| `crates/terminal/src/dropdown/slide.rs` (new) | `SlideBin`, the sliding container |
| `crates/terminal/src/dropdown/place.rs` (new) | geometry, X11 hints, layer spec |
| `crates/terminal/src/dropdown/mod.rs` (new) | `DropDown` controller, `Hold` |
| `crates/terminal/src/window.rs`, `main.rs` | reusable window content; single instance start |
| `crates/compositor/src/shell/layer.rs` | keyboard kept from Exclusive to OnDemand |
| `picom.conf`, `docs/usage.md` | picom exclusions, user docs |

---

### Task 1: Default hotkey and one-time upgrade

**Files:** Modify `crates/ipc/src/bindings.rs`, `crates/hub/src/main.rs` (after the lock migration). Tests in `bindings.rs`.

**Interfaces:**
- Produces: `pub const DROP_DOWN_ID: &str = "builtin-drop-down-terminal"`, `pub const DROP_DOWN_KEY: &str = "Ctrl+1"`, `pub fn migrate_drop_down_hotkey_saved() -> bool`.

- [ ] **Step 1: Failing tests**

```rust
#[test]
fn default_hotkeys_bind_ctrl_1_to_the_drop_down_terminal() {
    let found: Vec<_> = default_hotkeys().into_iter().filter(|h| h.key == "Ctrl+1").collect();
    assert_eq!(found, vec![hk("Ctrl+1", "builtin-drop-down-terminal", true)]);
    let function = default_desktop_functions().into_iter().find(|f| f.id == DROP_DOWN_ID).unwrap();
    assert_eq!(function.name, "Drop-down terminal");
    let [FnStep::Internal { cmd, args }] = &function.steps[..] else { panic!("one internal step") };
    assert_eq!((*cmd, args.get(keys::COMMAND)), (InternalCmd::Run, Some("opusdm-terminal --drop-down")));
    assert!(!args.flag(keys::WAIT) && !args.flag(keys::WINDOW));
}
```

  Plus, mirroring the four lock migration tests: `drop_down_migration_adds_the_hotkey_once`, `drop_down_migration_skips_a_taken_key` (`Ctrl+1` bound to `exec:something`: nothing changes), `drop_down_migration_stays_off_after_the_hotkey_is_deleted` (function present, hotkey absent: returns `false`), and `both_migrations_run_on_one_old_file` (an old file ends with both keys).
- [ ] **Step 2:** `cargo test -p opusdm-ipc bindings` - expected: compile errors for the missing names.
- [ ] **Step 3:** Implement. Generalize the body of `migrate_lock_hotkey` and `migrate_lock_hotkey_in` into private `_migrate_hotkey(hotkeys, functions, id: &str, key: &str) -> bool` and `_migrate_hotkey_in(dir, functions_file, id, key) -> bool`; the lock functions keep signature and behaviour and call them. Check the real name of the "Run" variant and of its key constants in `crates/ipc/src/function.rs`. Call the new `_saved` function in the hub right after the lock one, with the same kind of log line.
- [ ] **Step 4:** `cargo test -p opusdm-ipc -p opusdm-hub` - expected: PASS, lock tests untouched.
- [ ] **Step 5:** Commit `ipc, hub: Ctrl+1 hotkey for the drop-down terminal`. Do not deploy before Task 6: until then the option is unknown to the terminal.

### Task 2: Command line and Preferences option

**Files:** Modify `crates/terminal/src/cli.rs`, `config.rs`, `prefs.rs`; tests in the same files.

**Interfaces:**
- Produces: `LaunchOptions::drop_down: bool`; `TerminalConfig::drop_down_hide_on_focus_loss: bool`, default `true`.

- [ ] **Step 1: Failing tests**

```rust
#[test]
fn drop_down_is_parsed_and_refuses_the_other_launch_options() {
    assert!(parse_args(&args(&["--drop-down"])).unwrap().drop_down);
    for other in [&["-d", "/tmp"][..], &["-e", "ls"], &["-x", "htop"]] {
        let mut list = vec!["--drop-down"];
        list.extend(other);
        assert_eq!(parse_args(&args(&list)), Err("--drop-down cannot be used with -d, -e or -x".to_string()));
    }
}
```

  In `config.rs`: `an_old_file_hides_the_drop_down_on_focus_loss` (JSON `{}` loads `true`) and `the_drop_down_option_round_trips` (`false` survives save and load). In `prefs.rs`, extend the existing form round trip test with the value `false`.
- [ ] **Step 2:** `cargo test -p opusdm-terminal` - expected: FAIL.
- [ ] **Step 3:** Implement: the check runs after the argument loop, so order does not matter; usage line `--drop-down   show or hide the drop-down terminal`; a check button on the General page after "Bold text is bright", labelled `Hide the drop-down terminal when it loses the focus`.
- [ ] **Step 4:** Same command - expected: PASS.
- [ ] **Step 5:** Commit `terminal: --drop-down argument and focus loss option`.

### Task 3: State machine

**Files:** Create `crates/terminal/src/dropdown/state.rs` and `dropdown/mod.rs` (only `mod state;` for now); add `mod dropdown;` to `main.rs`.

**Interfaces:**
- Produces:

```rust
pub enum Phase { Hidden, Showing, Shown, Hiding }
/// What the controller must do now.
pub enum Effect { None, SlideDown, SlideUp, Unmap }
pub struct Machine { /* private */ }
impl Machine {
    pub fn new() -> Self;                                   // Hidden
    pub fn phase(&self) -> Phase;
    pub fn toggle(&mut self, now_ms: u64) -> Effect;
    pub fn hide(&mut self) -> Effect;                       // Alt+F4, last tab closed
    pub fn focus_lost(&mut self, now_ms: u64) -> Effect;    // already debounced and allowed
    pub fn slide_ended(&mut self) -> Effect;
}
pub const FOCUS_LOSS_DELAY_MS: u64 = 150;
pub const FOCUS_TOGGLE_GRACE_MS: u64 = 400;
pub const TOGGLE_REPEAT_MS: u64 = 100;
```

- [ ] **Step 1: Failing tests** (names and what they assert)
  - `a_toggle_shows_then_hides`: `SlideDown`, `slide_ended` -> `None` and `Shown`, toggle -> `SlideUp`, `slide_ended` -> `Unmap` and `Hidden`.
  - `a_toggle_during_a_slide_reverses_it`: Showing -> `SlideUp`; Hiding -> `SlideDown`, and then `slide_ended` gives `Shown`, never `Unmap`.
  - `a_toggle_right_after_a_focus_loss_hide_keeps_hiding`: `focus_lost(1000)` -> `SlideUp`; `toggle(1399)` -> `None`, also when the slide already ended; `toggle(1400)` -> `SlideDown`.
  - `repeated_presses_of_a_held_key_are_ignored`: after a toggle at 1000, toggles at 1033, 1066, 1099, 1132 all give `None` (the gap is measured from the last request, ignored ones included); 1232 is accepted.
  - `focus_loss_and_hide_do_nothing_when_hidden_or_hiding`.
- [ ] **Step 2:** `cargo test -p opusdm-terminal dropdown::state` - expected: FAIL.
- [ ] **Step 3:** Implement with saturating time arithmetic.
- [ ] **Step 4:** Same command - expected: PASS.
- [ ] **Step 5:** Commit `terminal: state machine of the drop-down window`.

Known limit, to write in `CHANGES.md`: X11 waits before the first repeat, so a key held for more than about half a second counts as a second press once.

### Task 4: `SlideBin`

**Files:** Create `crates/terminal/src/dropdown/slide.rs`; test in the file through `gtk_test::run`.

**Interfaces:**
- Produces: `SlideBin` (a `gtk::Widget` subclass, pattern of `crates/dock/src/icon.rs`) with `new(child: &impl IsA<gtk::Widget>)`, `child() -> Option<gtk::Widget>`, `set_position(f64)` (0.0 above the edge, 1.0 in place), `position() -> f64`, `slide_to(target: f64, on_end: impl Fn() + 'static)`; `const SLIDE_MS: f64 = 150.0`.

Do not use `gtk::Revealer`: it allocates its child again on every frame, and each resize makes the shells redraw (see `SLOT_TRANSITION_MS` in `window.rs`).

- [ ] **Step 1: Failing test** `the_child_keeps_its_size_at_every_position`: a `SlideBin` with a `DrawingArea` in a 400x200 window; at positions 0.0, 0.3 and 1.0 the child is 400x200, `compute_bounds` relative to the bin gives y -200, -140 and 0, and `connect_resize` fired once in total. Second test `a_new_slide_replaces_the_running_one`: with animations disabled in `gtk::Settings`, `slide_to` ends at once and calls `on_end` once; with them enabled, a second `slide_to` drops the first `on_end` and starts from the current position.
- [ ] **Step 2:** `cargo test -p opusdm-terminal dropdown::slide` - expected: FAIL.
- [ ] **Step 3:** Implement: overflow hidden; `size_allocate` gives the child the full size with a `gsk::Transform` translation of `(position - 1.0) * height`; `slide_to` uses a tick callback on the frame clock, ease-out cubic, duration scaled by the distance left. `on_end` runs after the callback has been removed. The child is unparented in `dispose`.
- [ ] **Step 4:** Same command - expected: PASS (and not skipped: a display is needed).
- [ ] **Step 5:** Commit `terminal: sliding container that never resizes its child`.

### Task 5: Reusable window content

**Files:** Modify `crates/terminal/src/window.rs`; tests in the file.

**Interfaces:**
- Consumes: `SlideBin::child`.
- Produces: `pub struct Content { pub window: gtk::ApplicationWindow, pub root: gtk::Box, pub notebook: gtk::Notebook }` and `pub fn build_window(shared: &Rc<Shared>, on_empty: impl Fn(&gtk::ApplicationWindow) + 'static) -> Content` (everything `open_window` does today except the first tab, `set_child`, the layout self-check and `present`). `open_window` keeps its signature and passes `|w| w.close()`.

- [ ] **Step 1: Failing GTK tests:** `the_layout_is_found_directly_and_inside_a_slide_bin` (`notebook_of` and `agent_slot` are `Some` for both kinds of window child) and `the_last_page_runs_on_empty` (remove the only page: the callback ran once and the window is still there when the callback does nothing).
- [ ] **Step 2:** `cargo test -p opusdm-terminal window` - expected: FAIL.
- [ ] **Step 3:** Implement. A private `_root_box(window) -> Option<gtk::Box>` looks at the window child, or at the child of a `SlideBin`; `notebook_of` and `agent_slot` use it.
- [ ] **Step 4:** `cargo test -p opusdm-terminal` - expected: PASS. Then in `./run-x11.sh` with a private config: a normal terminal opens, splits, opens and closes tabs, toggles the agent sidebar, opens a new window, and `exit` in the last tab closes the window and ends the process.
- [ ] **Step 5:** Commit alone: `terminal: window content separated from the normal window`.

### Task 6: Controller, placement and single instance (X11)

**Files:** Create `crates/terminal/src/dropdown/place.rs`; modify `dropdown/mod.rs`, `main.rs`, `picom.conf`.

**Interfaces:**
- Consumes: Tasks 2 to 5.
- Produces: `place::geometry(monitor: MonitorRect, panel: PanelPosition) -> (i32, i32, i32, i32)`; `DropDown::new(shared: &Rc<Shared>) -> Rc<DropDown>`; `DropDown::toggle(self: &Rc<Self>)`; `const APP_ID: &str = "org.opusdm.Terminal.DropDown"`.

- [ ] **Step 1: Failing tests**

```rust
#[test]
fn the_window_is_half_the_monitor_under_a_top_panel() {
    assert_eq!(geometry((1920, 0, 1280, 1024), PanelPosition::Top), (1920, 40, 1280, 512));
    assert_eq!(geometry((0, 0, 1920, 1080), PanelPosition::Bottom), (0, 0, 1920, 540));
}
```

  GTK tests with animations off: `the_window_survives_hide_and_close` (toggle twice, then `window.close()`: hidden, same window, same tab, same shell pid), `a_show_without_tabs_opens_one` (remove the last page, toggle: one page, also when the toggle comes while hiding), `a_close_does_not_reach_later_close_handlers` (a `close_request` handler connected afterwards, as the agent session does, is not called).
- [ ] **Step 2:** `cargo test -p opusdm-terminal dropdown` - expected: FAIL.
- [ ] **Step 3: Controller.** `DropDown` holds the `Shared`, the `Content`, the `SlideBin` and a `RefCell<Machine>`. The machine borrow ends before an effect runs, because GTK calls back into it.
  - `connect_close_request` is connected in `new`, before any other, and returns `Stop` after `hide`: the agent session shuts down on a close request that reaches it.
  - `on_empty` calls `hide`. Every `SlideDown` first adds a tab when the notebook has none. New shells start in `$HOME`, not in the directory of the hub or of a Lister.
  - `SlideDown`: when hidden, position 0, place, `present`; then `slide_to(1.0)` and focus the last used terminal. `Unmap`: `set_visible(false)`.
  - `window.present()` in the primary process receives the startup id of the second launch through GTK, so the focus request is accepted.
- [ ] **Step 4: X11 placement.** Monitor under the pointer (`query_pointer`; the first monitor, logged, when it fails). `decorated(false)`, CSS class `opusdm-drop-down` with a transparent window background; the opaque background is on the root box, so the sliding area is not see-through. After realize and before each map: `set_fixed_geometry`, states ABOVE, SKIP_TASKBAR and SKIP_PAGER, `_NET_WM_DESKTOP` deleted (the window must open on the current desktop), cardinal `_OPUSDM_DROP_DOWN` = 1. After map: `pin_geometry` and `add_wm_states` with `retry_after_map(&PLACEMENT_RETRY_MS, ..)`, skipped when the phase is no longer Showing or Shown. Slide only when `compositor_running()`; otherwise set the position at once.
- [ ] **Step 5: picom.** In the repository `picom.conf` add `"_OPUSDM_DROP_DOWN@:c = 1"` to `shadow-exclude` and a `fade-exclude` list with the same rule. The hub builds the user's file from this one.
- [ ] **Step 6: `main.rs`.** With `drop_down`: application id `APP_ID`, flags empty; `app.register` is called explicitly and a failure logged with `err_log!` before exiting with FAILURE (the hub discards stderr). The activate closure owns `RefCell<Option<Rc<DropDown>>>`: the first activation creates and toggles, the next ones toggle. The plain launch keeps `NON_UNIQUE` and its code path.
- [ ] **Step 7:** `cargo test -p opusdm-terminal` and `cargo clippy -p opusdm-terminal` - expected: PASS, no warning.
- [ ] **Step 8: Sandbox run** (`./run-x11.sh`, private config, `Ctrl+1` hotkey; key events through XTEST with a scratchpad script, as `xdotool` is not installed). Check: one process and one window after 10 presses; `sleep 60; echo done` goes on while hidden; `stty size` identical before, during and after the slide; reversal; Alt+F4; `exit` then a new shell; another virtual desktop; the panel list does not show it; no shadow or fade around the empty area; the agent session survives a hide; no harm from the launch-focus watcher of the hub.
- [ ] **Step 9:** Commit `terminal: drop-down window on X11`. Body: the activate closure, owned by the `GApplication`, owns the `Rc<DropDown>` for the whole run; the handlers hold `Weak` and log when it is gone.

### Task 7: Hide on focus loss

**Files:** Modify `crates/terminal/src/dropdown/mod.rs`, `window.rs` (`export_contents`).

**Interfaces:**
- Produces: `pub struct Hold` (drop guard) and `pub fn hold(window: &gtk::Window) -> Option<Hold>`: while it lives, the drop-down does not hide on focus loss; `None` for a normal window. `fn may_hide(option_on: bool, active: bool, holds: u32, own_dialogs: bool) -> bool`.

- [ ] **Step 1: Failing tests:** `may_hide_needs_every_condition` (true only for `(true, false, 0, false)`; flip each one), and GTK `a_dialog_over_the_drop_down_counts_as_its_own` (a visible window transient for the drop-down, and one transient for that dialog, count; a hidden one and an independent terminal window do not).
- [ ] **Step 2:** `cargo test -p opusdm-terminal dropdown` - expected: FAIL.
- [ ] **Step 3:** Implement: `notify::is-active` false starts one timer of `FOCUS_LOSS_DELAY_MS`; when it fires, `may_hide` is evaluated again and `Machine::focus_lost` called. Becoming active, a toggle or a hide cancels the timer. Own dialogs: visible toplevels whose `transient_for` chain reaches the window. `export_contents` moves a `Hold` into the callback of the file dialog, so cancelling releases it too.
- [ ] **Step 4:** Same command - expected: PASS.
- [ ] **Step 5: Sandbox run:** click on another window hides; Preferences, its nested requesters, the font dialog, Export and the right-click menu do not; New Window opens a normal terminal that stays while the drop-down hides; option off keeps it open; key held for 300 ms while shown hides once and does not come back.
- [ ] **Step 6:** Commit `terminal: the drop-down hides when it loses the focus`.

### Task 8: Native compositor

**Files:** Modify `crates/compositor/src/shell/layer.rs` (end of `handle_commit`), `crates/compositor/tests/headless.rs`, `crates/terminal/src/dropdown/place.rs`, `dropdown/mod.rs`.

**Interfaces:**
- Produces: `place::layer_spec(keyboard: KeyboardMode, layer: Layer) -> LayerSpec`, namespace `opusdm-drop-down`, anchored top, left and right, `Exclusive::None`, no monitor (the compositor uses the output under the pointer).

An OnDemand layer gets the keyboard only on a click, and an Exclusive one never loses it. So the window maps as Exclusive and becomes OnDemand once active. Today that change gives the keyboard to the topmost window.

- [ ] **Step 1: Failing headless tests:** `an_exclusive_layer_that_becomes_on_demand_keeps_the_keyboard` (then a click on a window takes it) and `an_exclusive_layer_that_becomes_none_gives_the_keyboard_back` (today's behaviour, pinned).
- [ ] **Step 2:** `cargo test -p opusdm-compositor --test headless exclusive` - expected: the first one FAILS.
- [ ] **Step 3:** Implement: when a mapped layer that holds the exclusive keyboard becomes OnDemand, only `exclusive_layer` is cleared and the focus stays. Every other path still calls `_release_keyboard`.
- [ ] **Step 4:** `cargo test -p opusdm-compositor` - expected: PASS. Commit alone: `compositor: a layer going from exclusive to on demand keeps the keyboard`.
- [ ] **Step 5:** Terminal side: `layer::init` before realize; Exclusive before each map, OnDemand when `is-active` becomes true; height from the monitor, updated once the surface has entered it. While an own dialog or a `Hold` exists the layer is `Bottom`, otherwise `Top`: dialogs are normal windows and would open under a Top layer. Unit test `the_layer_spec_spans_the_top_edge`.
- [ ] **Step 6: Nested run** (`./run-native.sh --debug`, private config; global hotkeys there carry `Super+`): the checks of Task 6 Step 8 (not picom) and Task 7 Step 5, plus the focus going back to the previous window after a hide.
- [ ] **Step 7:** Commit `terminal: drop-down window on the native compositor`.

### Task 9: Documentation, delay and live check

**Files:** Modify `docs/usage.md` (section 3.35 and the default hotkeys), `FEATURES.md`, `CHANGES.md`.

- [ ] **Step 1:** Document: the hotkey and how to change or remove it (delete only the hotkey, keep the function), the focus-loss option, applications losing their own `Ctrl+1`, and that the resident process keeps the old binary after an update until the next login (or until it is ended, which ends its shells).
- [ ] **Step 2:** `cargo test --workspace` and `cargo clippy --workspace` - expected: PASS, no new warning.
- [ ] **Step 3:** Measure in the sandbox, release build, 20 toggles: time from the start of the second process to the window mapped. Write median and maximum in `CHANGES.md`. A median over 100 ms goes back to the owner, with approach B as the alternative.
- [ ] **Step 4:** Ask the owner before `scripts/live-update.sh --all --config` (sudo, closes the OpusDM windows). Then, in the real session: the drop-down on both monitors, plus the whole checklist of rule 4 in `CLAUDE.md` (Lister, global hotkeys, hub).
- [ ] **Step 5:** Commit `docs: drop-down terminal`, listing plainly every check that was not done.
