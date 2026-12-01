# opusdm-terminal: integrated AI agent (ACP)

Branch: `terminal-ai`. Date: 2026-11-30. Status: draft for approval.

## Intent and why

The owner wants an AI agent inside `opusdm-terminal`, without leaving the
terminal window. A configurable hotkey opens a sidebar in the window; the agent
lives there. The agent talks ACP (Agent Client Protocol), so the same sidebar
can drive `claude-code` or `pi` (pi.dev), chosen in the terminal Preferences.

The agent sees the shell the owner was working in, and when it needs to run a
bash command it runs it in that terminal, visibly, as if typed by the owner.
This is the point of the feature: the work happens in the owner's real shell
(same cwd, same environment, same `cd` and `export` effects), not in a hidden
sandbox process.

Reference implementation: `~/dev/ext/lapce` (`goldenide-proxy/src/agent/`,
`goldenide-app/src/agent.rs`). It uses the `agent-client-protocol` crate 2.2.0
and starts servers from a command plus arguments. Lapce only advertises the
`fs` capability, so the agent runs bash itself. We differ on purpose: we also
advertise the ACP `terminal/*` capability and serve it from the VTE terminal.

## Goals

- Hotkey (configurable, like every `Action`) toggles an agent sidebar in the
  current terminal window.
- ACP client over stdio to a configured server. Presets: `claude-code`
  (`npx -y @agentclientprotocol/claude-agent-acp@latest`) and `pi`
  (`npx -y pi-acp`). Command and arguments are editable in Preferences.
- The agent's "current terminal" is the terminal of the window that had the
  focus last, excluding the sidebar (`Shared::last_focused_in`).
- ACP `terminal/*` requests run in that terminal and return output and exit code.
- Conversation UI: messages, tool calls, permission requests with Allow/Deny.
- Every failure is visible in the sidebar and logged (`err_log!`).

## Non-goals

- No agent editing of files through the terminal UI beyond ACP `fs` (start with
  `fs` read/write limited to the session cwd, same as lapce, if the server asks).
- No multi-agent, no agent shared between windows, no history across restarts.
- No shell rc modification, no shell integration scripts installed on the system.
- Not a general chat client: one conversation per window.

## Anti-goals (a failure even if it works)

- Any regression of the terminal itself (typing, splits, tabs, hotkeys). The
  agent code must be inert when the sidebar was never opened.
- An agent command that silently does nothing, or that mixes with text the
  owner is typing at the prompt.
- Hidden command execution: everything the agent runs must be visible in the
  terminal.

## Constraints

- Production software (see `CLAUDE.md`): behaviour first, no silent failure,
  lifetime/ownership changes need the written "who owns this object" answer in
  the commit body, run the real thing before saying done, one risky change per
  commit, update `CHANGES.md` including what was not verified, never push.
- GTK4 main loop is single threaded; the ACP client is async. The ACP client
  runs on its own thread and talks to the GTK side through `async-channel`
  (already a workspace dependency), consumed with `glib::spawn_future_local`.
- Constants in UPPERCASE, English comments, JSDoc/rustdoc on public items,
  early-return one-liners, no em dash.
- Unix socket paths must stay under 108 bytes (see memory: Xephyr sandbox).

## Approaches considered (how the agent's command gets run and read back)

- **A. Markers in the text, read the screen.** Type `cmd; echo __END_<id>_$?`.
  Pro: no helper. Con: visible marker, fragile parsing.
- **B. Helper that executes and tees.** Type `opusdm-exec <id> cmd`. Exact
  output and code. Con: runs in a child shell, so `cd`/`export`/aliases do not
  persist in the owner's session. Rejected.
- **C. Hybrid (chosen).** Type `cmd; opusdm-done <id> $?`. The command runs in
  the real shell. A tiny helper reports only the exit code over a Unix socket.
  Output is read from the VTE scrollback, from the row recorded before the
  command to the return of the prompt. The owner confirmed this, and asked to
  use the scrollback rows as the output source.

## Design

### Components (all in `crates/terminal`, new module `agent/`)

- `agent/config.rs`: `AgentConfig { server: claude-code | pi | custom, command,
  arguments, hotkey via Action }`, stored in `terminal.json` next to the existing
  options. Defaults as above. Missing fields fall back to defaults.
- `agent/client.rs`: the ACP client thread. Spawns the server process, runs
  the session (initialize, new session with cwd, prompt turns), maps ACP
  updates to `AgentEvent` values sent to the GTK side, and receives
  `AgentCommand` values (prompt, cancel, permission answer, shutdown). Uses
  `agent-client-protocol` 2.2.0 like lapce. Advertises `fs` (cwd-scoped) and
  `terminal`.
- `agent/exec.rs`: the terminal bridge (GTK side). Given a request
  `terminal/create {command, cwd?}` it picks the target terminal, checks the
  prompt is free, records start row and the text of that row, types the line,
  waits for the exit code, reads the output, answers the ACP request.
- `agent/done.rs` + a hidden CLI flag of the existing binary (e.g.
  `opusdm-terminal --agent-done <id> <code>`): the "helper". No new binary:
  the terminal binary connects to the socket, sends `<id> <code>`, exits.
- `agent/sidebar.rs`: the GTK sidebar (see UI).
- `Action::ToggleAgent`: new entry in `actions.rs`, listed in Preferences
  hotkeys, shown in the context menu like the others.
- Preferences: new "Agent" page (server choice, command, arguments).

### UI

A `gtk::Paned` (or end-side revealer) per window, holding the existing
notebook on the left and the sidebar on the right. A window that never opens
the sidebar keeps exactly today's widget tree (the sidebar is created on first
toggle). Sidebar: status line (server name, connecting / ready / error),
scrolling conversation (user messages, agent text, tool calls collapsible,
permission request with Allow and Deny), multi-line input (Enter sends,
Shift+Enter newline), a Stop button. Opening it focuses the input; the same
hotkey closes it and gives the focus back to the target terminal.

### Target terminal

`Shared::remember_focus` already records focus order. The sidebar's widgets
are not VTE terminals, so `last_focused_in(window)` is the agent's terminal.
If it was closed meanwhile, the next most recent in the window is used; if
none, the request fails with a message in the sidebar and `err_log!`.

### Running a command (flow of approach C)

1. ACP `terminal/create` arrives with a command string.
2. Pre-check: the target terminal is at a shell prompt and the input line is
   empty. If the owner is typing (non-empty line, or a foreground program that
   is not the shell), the request waits (sidebar shows "waiting for the
   prompt"); it is answered with an error after a timeout (constant, 60 s).
3. Show the ACP permission request in the sidebar before running (Allow/Deny).
   "Always allow for this session" is a sidebar choice, not stored.
4. Record start row and its text, create an id, type
   `<cmd>; opusdm-terminal --agent-done <id> $?` plus Enter into the VTE
   (`feed_child`). For fish the status variable is `$status`; the shell is
   detected from the basename of `$SHELL`/foreground process, unknown shells
   use `$?`.
5. Wait on the socket for `<id> <code>`.
6. Read the text from the start row to the current cursor row. Check the
   start row text still matches (scrollback may have discarded rows); if not,
   search backwards, else return the last N lines (constant) with
   `truncated = true`. The trailing helper line is removed from the output.
7. Answer `terminal/output` / `terminal/wait_for_exit` with output, exit code
   and the truncated flag. `kill`/`release` while running send Ctrl+C
   (`feed_child(\x03)`) and release forgets the id.
8. If the VTE is on the alternate screen (vim, less) at read time, the output
   is not captured: return "output not capturable" with the exit code.

The typed line shows the helper trailer; hiding it is not attempted (it is
the honest record of what ran).

### Failure handling (no silent paths)

- Server process cannot start or exits: sidebar error plus `err_log!`,
  "Restart" button. A restart replaces the session; the old session's events
  are ignored (generation counter, as in lapce).
- Weak references to terminals/windows that fail to upgrade: `err_log!` and a
  sidebar message, never a bare `return`.
- Socket not created/bound: error answered to the ACP request.
- Closing the window stops the session and kills the server process.

### Ownership (to be restated in the commit body)

- The `ApplicationWindow` owns the sidebar widget; the sidebar owns its
  `async_channel` receiver loop and the `AgentCommand` sender.
- The ACP client thread owns the server process; it ends when the command
  sender is dropped or on `shutdown`. The window close handler calls shutdown.
- Closures hold `glib::WeakRef` to window/sidebar; an upgrade failure logs.
  The window is held strongly by `gtk::Application`, so the existing window
  lifetime does not change.

## Testing and verification

- Unit tests: config defaults and (de)serialization, ACP event mapping,
  row-recovery logic (pure function on text rows), shell detection, socket
  path length, helper CLI parsing.
- A mock ACP server example (as lapce's `mock_acp_agent`) to drive the client
  without network.
- Regression checks required by `CLAUDE.md` for GUI code: run the real window
  (`run-x11.sh` sandbox or live session), toggle the hotkey several times,
  confirm the terminal still works with the sidebar closed, run a command via
  the mock agent, a command with `cd`, a failing command, and a typed-prompt
  collision. Note what could not be exercised in `CHANGES.md`.
- A test that the window and the sidebar are still alive after the first
  prompt turn and after N main context iterations (lifetime regression).

## Left to the builder

- Exact widget for the conversation (a `gtk::ListView` vs a `Box` of rows).
- Markdown rendering in agent messages (plain text is acceptable first).
- Values of the constants (output line cap, timeouts).
- Whether `fs` capability ships in the first slice (it may be omitted if the
  servers work without it).
- Order of implementation; suggested slices: config + Action + empty sidebar,
  then ACP client with plain chat, then terminal bridge, then permissions UI,
  then Preferences page.

## Calls made after the builder check (mine, to be checked)

- **Free prompt detection.** The target terminal is free when the foreground
  process group of its pty (`tcgetpgrp`) is the shell's own, and the owner has
  typed nothing since the last Enter (a flag set from the VTE `commit` signal,
  cleared on Enter). A half-typed line is never cleared: the request waits.
  Completion is signalled only by the socket message, never by prompt
  detection. This is the riskiest part, so the first slice of the bridge is a
  proof of concept exercised in a real shell before the rest is built on it.
- **What is typed.** The command is wrapped so that newlines, heredocs and a
  trailing `#` comment cannot swallow the trailer: `{ <cmd>\n}; <trailer>`
  (fish: `begin; <cmd>\nend; <trailer>`), sent as a bracketed paste when the
  shell enabled it, otherwise as plain input. The trailer uses the absolute
  path from `std::env::current_exe()`, so `PATH` does not matter. An
  unbalanced quote is the agent's error and surfaces as a command that does
  not finish; the wait ends with the ACP `kill` or the agent's own timeout.
- **Socket.** One listener per `opusdm-terminal` process, at
  `$XDG_RUNTIME_DIR/opusdm-terminal-<pid>.sock` (checked < 108 bytes), removed
  on exit. The full path goes in the typed trailer. `--agent-done` is handled
  at the top of `main`, before any GTK init, and exits at once.
- **ACP terminal lifecycle.** Requests are serialized per target terminal:
  `terminal/create` returns an id at once, the command waits its turn,
  `terminal/output` before the end returns what the scrollback holds so far
  with no exit status, `wait_for_exit` resolves on the socket message,
  `release` forgets the id, `kill` sends Ctrl+C. The 60 s limit counts only the
  wait for a free prompt, never the running time of a command.
- **Layout.** The window gets a permanent horizontal box with the notebook
  and a revealer at creation time (a hidden revealer with no content; the
  sidebar itself is built on first toggle). This avoids reparenting the
  notebook live, which risks VTE focus and size glitches. The behaviour of a
  window with the sidebar closed must be verified identical (focus, resize,
  hotkeys, splits).
- **Runtime.** No tokio. The reference uses `agent-client-protocol` 2.2.0 and
  `futures` 0.3 only. We add those two dependencies and nothing else, run the
  client with `futures::executor` on its own thread, and talk to GTK through
  `async-channel`. Pinned version, as in lapce.
- **Server environment.** The presets keep the `npx -y ...@latest` form from
  lapce (needs Node and network at first start, documented in the Preferences
  page). The session cwd is the target terminal's cwd when the session starts.
  API keys come from the inherited environment only.
- **Output text.** The kept part is the tail when the cap is exceeded. The
  echoed command line and the helper trailer are stripped. `clear`, `reset` or
  a resize that rewraps lines makes the row check fail and the result is
  flagged `truncated`.
- **Preferences changes** apply to the next session start; a "Restart" button
  restarts the running session. The agent config lives in `terminal.json`
  next to the existing options.

## Decided by the owner

- **Permissions: a single prompt.** The ACP `session/request_permission` of the
  server decides. If the owner allows it, the command is typed into the
  terminal with no second confirmation of ours. The command stays visible in
  the terminal and Ctrl+C stops it. The sidebar offers "Allow always for this
  session" (not stored). This replaces the extra Allow/Deny of step 3 in the
  flow above: step 3 is the ACP request, nothing more.

Status: design approved by the owner on 2026-11-30. Everything else above that
is not listed here is a default of mine.
