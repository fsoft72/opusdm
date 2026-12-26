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
- `crates/compositor/src/input.rs`: two leftovers of the still pointer fix, not done (2026-12-26, final review of the drop-down terminal). A button held without a grab after a dismissed menu can have its release sent to a surface that appeared under the pointer meanwhile. The ended popup grab of a menu that its client closed by itself keeps the old pointer focus until the next motion. Both found by reading, not reproduced; the code handles the input of every client.

## Drop-down terminal

- `crates/terminal/src/dropdown/place.rs`, X11: with a GTK scale above 1 the drop-down may open on the wrong monitor. Not done (2026-12-26, final review): found by reading, not reproduced, no such display to try it on.
- `crates/terminal`: a closed terminal (tab, pane or `exit`) keeps about 0.4 to 0.6 MiB until its process ends, plus 2 open descriptors of deleted files with a full scrollback; after Ctrl+Shift+W its shell stays alive too. Not done (2026-12-26, measured in the X11 sandbox, cause not looked for): normal terminals share the closing code, so it is a lifetime change of its own. It counts more for the drop-down, which stays resident for the whole session.

## Terminal AI agent

Left on purpose after the final review of the `terminal-ai` branch (2026-11-30).

- `crates/terminal/src/agent/exec.rs`: commands queued on one terminal take turns through a `futures` `Mutex` (`run_lock`), which is not FIFO: two queued agent commands may run in another order than created. Kept: servers send one command at a time per terminal in practice; a FIFO queue changes the run path every command takes.
- `crates/terminal/src/agent/sidebar.rs`: each flush of streamed text calls `set_text` with the whole block, so a very long answer costs time quadratic in its length per main-loop iteration. Kept: answers are short in practice; appending to a `TextBuffer` instead changes the widget of every text block.
- Size: `agent/exec.rs` (about 1200 lines) and `agent/client.rs` (about 900) are split candidates (exec: prompt watching, run, screen reading; client: process, handlers, turn loop). Kept: a move-only refactor of fresh code with no behaviour gain.
- `crates/terminal/src/agent/paths.rs`: `O_NOFOLLOW` covers only the last component. A directory of the path swapped for a link between the check and the open (a race inside the session directory) is not caught; closing it needs an `openat` walk component by component.
- SIGTERM / SIGINT / SIGHUP or the loss of the X / Wayland connection end the terminal without running the window close path, so a running agent server is left orphaned and the done socket file stays in `$XDG_RUNTIME_DIR` (the next start replaces a dead one). A `glib::unix_signal_add_local` quit handler installed when a session starts was considered and NOT done: it is a lifetime change of the whole process, not clearly worth the risk now.
- `crates/terminal/src/config.rs`, `agent/sidebar.rs`: saving the sidebar width, like the Preferences Save, rewrites `terminal.json` through `TerminalConfig` and so drops keys it does not know (hand-written or from a newer version); a Preferences Save from an older terminal process can also write an older sidebar width over a newer drag; with 4 or more side-by-side split panes opening the sidebar or dragging may grow the window step by step (not checked live); the hard display cap for very large answers (see the entry on a very big Markdown answer) is an open owner decision.
- `agent/exec.rs`: a readline builtin waiting for input (`read -e`, `select`) looks like a free prompt (line editor active, canonical mode off), so a queued agent command could be typed into it.
- `agent/exec.rs`: a PS2 continuation (the owner pressed Enter on an unfinished `for ... do`) cannot be told from a free prompt; an agent command would join the owner's compound command.
- `agent/exec.rs`: a tab in a command reaches the line editor as a completion key when the shell has no bracketed paste. Tab is allowed on purpose (heredocs, Makefile snippets).
- `agent/session.rs`: a `terminal/release` of a slot whose command was typed and still runs sends Ctrl+C and aborts the run task; safe because the next run on that terminal waits for a free prompt anyway.
- `agent/session.rs`: one `connect_shutdown` handler is added per window that opened the sidebar and never removed (small, bounded by the windows of the process).
- `agent/exec.rs`: a command with Windows line ends (`\r\n`) is refused (`\r` is a control character) instead of being converted.
- `agent/markdown_block.rs`: the one rendering at the end of a very big answer still blocks the main loop once: with a 1.5 MB answer about 7 s in a release build (1 s parse and fill, the rest GTK laying out a million characters of one `TextView`), and every redraw of that window then costs about 115 ms instead of 34 ms. Kept: answers are far smaller in practice; showing only the tail of a huge answer, or splitting it into several views, changes what the owner sees.
- `agent/text.rs`: zero-width and direction marks (U+200B, U+200E, U+200F, U+061C) pass `is_unsafe_char`, so they reach the sidebar (Markdown answers included) and could hide or reorder characters; same rule as the rest of the sidebar today.
- `agent/mcp_helper.rs`: the helper connects to the private socket without a timeout. A window that accepts and never answers would hold the helper until the agent kills it; the client side waits 15 s for the hello and falls back, so the owner is not blocked. Kept.
- The ACP crate logs the messages it sends, `session/new` with the MCP env (it holds the socket token), at `tracing` level. No subscriber is installed today, so nothing is written; if one is ever installed, filter that target or the token leaks into a log.
- `agent/session.rs` (`McpFallback`): a prompt typed before the one-time restart without the tool is not sent again; the owner types it again. Kept: re-sending could run a command twice.
- The run in terminal tool serves Claude Code only; commands are not run in the background and a command that does not end holds the prompt until Stop. Kept on purpose (see docs/usage.md).
- Live checks with the real Claude Code (command typed in the pane, Stop on `sleep 30`, `Bash` absent from its tools, socket removed on close) were not done by the agent that wrote the feature; the owner has to run them.
