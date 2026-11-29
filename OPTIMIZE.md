# Optimization and cleanup notes

Items judged not worth the risk right now (CLAUDE.md rule 8). Each says what
and why it was kept.

## Panel

- RESOLVED (2026-11-29, labwc / Wayfire removal): the native request worker in `crates/panel/src/wl_windows.rs` no longer duplicates a Wayfire one (`WAYFIRE_JOBS`, `start_wayfire_worker`, `with_wayfire` were deleted with the Wayfire support). Nothing left to merge.

## Packaging

- `scripts/live-update.sh --config` reinstalls `opusdm-session` but never `opusdm-session-native`, so a changed native session script needs a real install (pre-existing gap, noted 2026-11-29, not fixed: live-update restarts the live session).

## Input settings

- `crates/input-config/src/backend.rs` `NativeBackend`: with no `input.json` the Input window shows the model default keyboard (`us`, repeat 500 / 33), not the one the compositor has. Since the stage 4 final fix a pointer change no longer sends it, but a repeat-only change sends the shown layout too, and Save writes the shown keyboard to `input.json`. A read-back (an `input/current` IPC request answering the seat keyboard's XKB names and repeat) would fix both; kept for later (2026-11-28): it adds a request to the compositor contract and changes what the window shows on the daily desktop (CLAUDE.md rule 1).

## Compositor

- `crates/compositor/src/backend/drm.rs`: the DRM event loop wakes every 16 ms (`TICK`) for the whole run and builds the scene and calls `render_frame` even when nothing changed (laptop battery). Kept (2026-11-28, stage 4 final review): the frame path is what every owner VT run exercised; changing when it runs is a risk to the daily desktop.
- `crates/compositor/src/idle.rs`: idle notify and idle inhibit are driven by that same tick (`State::idle_tick` from `refresh`). A future "stop the tick when idle" change must give idle its own timer (a calloop `Timer` at the next deadline) and re-evaluate the inhibitors on surface / desktop / minimize changes, else `idled` never comes and a gone inhibitor keeps inhibiting.
- `crates/compositor/src/idle.rs`: compositor-made pointer moves (the pointer moved when its output is removed, a layout change, the releases of a session pause) go through `pointer_motion` / `pointer_button` and count as idle activity. Harmless today; a future DPMS (monitors off on `idled`) could loop: monitor off -> output removed -> pointer moved -> `resumed` -> monitor on. Such a change must report only real input as activity.
- `crates/compositor/src/backend/capture.rs` (`service_captures`): each ext-image-copy-capture frame gets `full.clone()` of the whole output picture (about 8 MB at 1920x1080) before `complete_image_capture` writes it into the client buffer; with one cast that is one extra 8 MB copy per frame (up to 30/s). Kept (2026-11-28, stage 5 task 5 review): to be judged after the Task 7 CPU measurement at 1920x1080 30 fps; the fix would hand the picture by reference (or move it out for its last user), which changes the completion signature shared with the headless backend. Since stage 5 task 7b an idle source also costs one render + copy per second per session (the 1 s capture keepalive), where it cost nothing before.
- `crates/compositor/src/wm/mod.rs` `notify_watchers`: it runs after every state change and calls `workspaces_update` and `foreign_list_sync` even when no foreign-toplevel client and no IPC watcher is listening (only the window views and the diffs are skipped). Kept (2026-11-29, stage 5 final review): cheap per call, and the order is what keeps the foreign list and the views in step; a "nobody listens" early exit before `foreign_list_sync` would stop handles being created for later watchers.
- `crates/compositor/src/protocols/image_capture.rs` (`_output_signature`, `_window_signature`): the content signature is rebuilt every 16 ms tick while a capture frame waits for a change (Debug-string hashing of `decor_views` / the themes). Kept (2026-11-29, stage 5 final review): it is only paid during a share, and a cheaper signature (a generation counter bumped where decor or theme change) must find every place that changes them, or a share would freeze on a stale picture.
- `crates/compositor/src/xwayland.rs` / `outputs.rs` (limit, no code): override-redirect X11 windows (menus, tooltips, popups of X clients) are not moved when their output is removed; they stay at their old coordinates until the client moves or closes them.
