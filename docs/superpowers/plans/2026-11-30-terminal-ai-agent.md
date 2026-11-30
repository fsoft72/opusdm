# Terminal AI agent (ACP) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An ACP agent sidebar in `opusdm-terminal` whose bash commands run, visibly, in the owner's last active terminal.

**Architecture:** A new `agent/` module in `crates/terminal`. The ACP client runs on its own thread (`futures` executor, `agent-client-protocol` 2.2.0) and talks to the GTK main loop through `async-channel`. The agent's `terminal/*` requests are served by typing `{ cmd }; <helper> $?` into the VTE; the exit code returns over a Unix socket and the output is read from the VTE scrollback rows.

**Tech Stack:** Rust, GTK4 0.10, vte4 0.9, `agent-client-protocol` =2.2.0, `futures` 0.3, `async-channel` 2.5 (already in the workspace).

**Spec:** `docs/superpowers/specs/2026-11-30-terminal-ai-agent-design.md` (approved 2026-11-30). Read it first; this plan only records what the spec leaves to the implementer plus exact names.

## Global Constraints

- Branch `terminal-ai`. One risky change per commit. Commit only the files changed. **Never push** (project `CLAUDE.md`). No AI attribution lines in commit messages.
- Production software: with the sidebar never opened, behaviour of the terminal must be identical (typing, splits, tabs, hotkeys, resize, focus).
- Commit bodies of lifetime/ownership changes answer: *who owns this object for the whole run, and what happens when it is gone?*
- A failed `Weak::upgrade()`, a dead channel or any early return on a failure path must log with `opusdm_ipc::err_log!("opusdm-terminal", ...)`. No silent return.
- Constants UPPERCASE; English comments; doc comment on every function; internal helpers in Rust follow the crate style (one-line early returns, `if cond { return; }`); text files end with an empty line; no em dash anywhere.
- New dependencies: only `agent-client-protocol = "=2.2.0"` and `futures = "0.3"` in `crates/terminal/Cargo.toml`. No tokio.
- Unix socket path under 108 bytes: `$XDG_RUNTIME_DIR/opusdm-terminal-<pid>.sock`.
- Keep `CHANGES.md` updated in every task, including what was NOT verified.
- GUI/IPC changes need a run in the real thing (`run-x11.sh` sandbox; see memory `xephyr-sandbox-limits`) before saying done. State plainly what could not be exercised.
- Test command: `cargo test -p opusdm-terminal`; lint: `cargo clippy -p opusdm-terminal -- -D warnings`.

## Review Focus

- The owner types in the target terminal while the agent's command waits: the half-typed line must never be cleared or mixed (Task 6 test).
- A command with newlines, a heredoc, a trailing `# comment` or `&` must still produce the trailer (Task 4 tests).
- The VTE scrollback is full or was cleared during the command: output flagged `truncated`, never wrong text (Task 3 tests).
- The target terminal is closed while a request is pending: an error answer and a log, not a hang (Task 8 test).
- Prompt with a multi-line or empty last row (powerline style): the last non-empty row is dropped, documented limit (Task 3 test).
- The agent server dies or `npx` is missing: visible sidebar error and a Restart button (Task 7).
- Window closed with a running session: server process killed, socket removed (Task 9).

---

### Task 1: Dependencies, agent config and `ToggleAgent` action

**Files:**
- Modify: `crates/terminal/Cargo.toml`, `crates/terminal/src/config.rs`, `crates/terminal/src/actions.rs`
- Create: `crates/terminal/src/agent/mod.rs`, `crates/terminal/src/agent/config.rs`
- Modify: `crates/terminal/src/main.rs` (add `mod agent;`)
- Test: unit tests inside `config.rs` / `actions.rs` / `agent/config.rs`

**Interfaces:**
- Produces: `agent::config::AgentServer { ClaudeCode, Pi, Custom }`, `agent::config::AgentConfig { server: AgentServer, command: String, arguments: Vec<String> }` (`Default`, `Serialize`, `Deserialize`, `serde(default)`), `AgentConfig::resolved(&self) -> (String, Vec<String>)`, constants `CLAUDE_CODE_ARGS`, `PI_ARGS`. `TerminalConfig.agent: AgentConfig`. `Action::ToggleAgent` (id `"toggle-agent"`, label `"Toggle AI Agent"`, default hotkey `"<Ctrl><Shift>l"`).

- [ ] **Step 1: Write failing tests.** In `agent/config.rs`: `presets_resolve_to_npx_commands` asserts `ClaudeCode` resolves to `("npx", ["-y","@agentclientprotocol/claude-agent-acp@latest"])` and `Pi` to `("npx", ["-y","pi-acp"])`; `custom_uses_the_fields`; `a_missing_agent_section_gives_the_default` (JSON without `agent` loads with `AgentServer::ClaudeCode`); `the_agent_config_round_trips`. In `actions.rs` the existing `ids_and_default_hotkeys_are_unique` must pass with the new action (update `Action::ALL` length to 23).
- [ ] **Step 2: Run** `cargo test -p opusdm-terminal agent` and `actions`. Expected: compile errors / FAIL.
- [ ] **Step 3: Implement** the types above; add the two dependencies; add `ToggleAgent` to `ALL`, `id`, `label`, `default_hotkey`; add the `agent` field to `TerminalConfig` and its `Default`. `run_action` gets a `Action::ToggleAgent => {}` arm for now (wired in Task 5).
- [ ] **Step 4: Run** `cargo test -p opusdm-terminal` and clippy. Expected: PASS, no warnings.
- [ ] **Step 5: Commit** `terminal: agent config and ToggleAgent action`; add a `CHANGES.md` entry.

### Task 2: Window layout with a closed sidebar slot

Risky: changes the widget tree of every window. Own commit.

**Files:**
- Modify: `crates/terminal/src/window.rs` (`open_window`, `current_terminal` at line ~184 which does `window.child().and_downcast::<gtk::Notebook>()`)

**Interfaces:**
- Produces: `pub const SLOT_CLASS: &str = "agent-slot"`; `pub fn agent_slot(window: &gtk::Window) -> Option<gtk::Revealer>` returning the revealer that will hold the sidebar; `pub fn notebook_of(window: &gtk::Window) -> Option<gtk::Notebook>` replacing every `window.child()` use.

- [ ] **Step 1: Write a failing unit test** only for the pure part: none is possible for GTK. Instead add a startup self-check: after building the window, `debug_assert!(notebook_of(&window).is_some())` and an `err_log!` when it is not (rule 5 of the project `CLAUDE.md`).
- [ ] **Step 2: Implement.** `window.set_child(Some(&root))` where `root` is a horizontal `gtk::Box` holding the notebook (`hexpand`) and an empty `gtk::Revealer` (slide-left, not revealed, no child). `current_terminal` and any other lookup use `notebook_of`.
- [ ] **Step 3: Run** unit tests, clippy, then the app in the sandbox: type in the terminal, split (Ctrl+Shift+O/E), open a second tab, resize the window, close panes, check the focus outline and that every hotkey still works. Compare with `master` behaviour.
- [ ] **Step 4: Commit.** Body answers the ownership question (the window owns the box, the box owns the notebook; nothing holds a weak reference to the old child). `CHANGES.md`: list what was verified by hand.

### Task 3: Screen text helpers (pure)

**Files:**
- Create: `crates/terminal/src/agent/screen.rs`
- Test: unit tests in the same file

**Interfaces:**
- Produces:
  - `pub struct StartMark { pub row: usize, pub text: String }`
  - `pub struct Captured { pub text: String, pub truncated: bool }`
  - `pub const OUTPUT_LINE_CAP: usize = 2000;`
  - `pub fn extract_output(rows: &[String], mark: &StartMark, helper_marker: &str, cap: usize) -> Captured` where `rows` is every buffer row from the top of the scrollback to the cursor row.

Behaviour: find the start (row equals `mark.text` at `mark.row`, else the last row equal to `mark.text` searching backwards, else `None` meaning truncated); skip every row up to and including the first row at or after the start that contains `helper_marker` (the echo of the typed block); drop the last non-empty row (the new prompt) and everything after it; trim trailing empty rows; keep the tail when more than `cap` lines (`truncated = true`).

- [ ] **Step 1: Write failing tests**: `finds_the_output_between_echo_and_prompt`, `row_shift_is_recovered_by_searching_backwards`, `a_missing_start_row_returns_the_tail_truncated`, `output_over_the_cap_keeps_the_tail`, `a_command_with_no_output_gives_empty_text`, `a_multi_line_echo_is_skipped_up_to_the_helper_marker`, `the_marker_inside_the_output_does_not_end_the_echo_early` (the echo ends at the first marker row).
- [ ] **Step 2: Run, see FAIL. Step 3: Implement. Step 4: Run, PASS + clippy.**
- [ ] **Step 5: Commit** `terminal: screen output extraction for the agent`.

### Task 4: Command wrapping and shell detection (pure)

**Files:**
- Create: `crates/terminal/src/agent/wrap.rs`
- Test: unit tests in the same file

**Interfaces:**
- Consumes: `crate::quote::shell_quote(&str) -> String`.
- Produces: `pub enum ShellKind { Posix, Fish }`, `ShellKind::detect(shell: &str) -> ShellKind` (basename `fish` gives `Fish`, anything else `Posix`), `pub fn wrap_command(kind: ShellKind, command: &str, helper_exe: &Path, socket: &Path, id: u64) -> String`, `pub fn helper_marker(id: u64) -> String` (returns exactly `--agent-done <id> `, with a trailing space; it is a substring of the wrapped trailer and is what `extract_output` looks for).

Result for `Posix`: `{ <command>\n}; <exe> --agent-done <id> <socket> $?` ; for `Fish`: `begin; <command>\nend; <exe> --agent-done <id> <socket> $status`. Paths go through `shell_quote`. A command ending in a `# comment` or `&` or a heredoc stays safe because of the newline before `}`/`end`.

- [ ] **Step 1: Write failing tests**: `posix_wrapping_puts_the_trailer_on_its_own_line`, `fish_uses_begin_end_and_status`, `a_trailing_comment_cannot_swallow_the_trailer`, `a_heredoc_command_is_kept_intact`, `paths_with_spaces_are_quoted`, `detect_reads_the_basename` (`/usr/bin/fish`, `/bin/zsh`, `/bin/bash`).
- [ ] **Step 2-4: Run FAIL, implement, run PASS + clippy.**
- [ ] **Step 5: Commit** `terminal: wrap agent commands for the shell`.

### Task 5: Done helper and socket

**Files:**
- Create: `crates/terminal/src/agent/done.rs`
- Modify: `crates/terminal/src/cli.rs` (new `LaunchOptions.agent_done: Option<(u64, PathBuf, i32)>` and the `--agent-done ID SOCKET CODE` form), `crates/terminal/src/main.rs` (run the helper before any GTK init and exit)
- Test: unit tests in `done.rs` (tempdir sockets) and `cli.rs`

**Interfaces:**
- Produces: `pub fn socket_path(runtime_dir: &Path, pid: u32) -> Result<PathBuf, String>` (error when longer than 107 bytes), `pub struct DoneListener` with `DoneListener::bind(path: &Path) -> Result<Self, String>`, `fn rx(&self) -> async_channel::Receiver<(u64, i32)>`, and `Drop` removing the socket file; `pub fn send_done(socket: &Path, id: u64, code: i32) -> Result<(), String>`. Wire format: one text line `<id> <code>\n`.

- [ ] **Step 1: Write failing tests**: `socket_path_rejects_a_long_runtime_dir`, `a_sent_done_is_received_with_id_and_code`, `dropping_the_listener_removes_the_socket`, `send_to_a_missing_socket_is_an_error`, in `cli.rs` `agent_done_parses_id_socket_and_code` and `agent_done_with_a_bad_number_is_an_error`.
- [ ] **Step 2-4: FAIL, implement (a thread accepts connections and pushes into the channel; read errors are logged), PASS + clippy.**
- [ ] **Step 5: Commit** `terminal: --agent-done helper and its socket`. Run `opusdm-terminal --agent-done 1 <missing-socket> 0` by hand: exit status non-zero, message on stderr, no window.

### Task 6: Terminal bridge (proof of concept first)

Riskiest part. Build and exercise it without any ACP before continuing.

**Files:**
- Create: `crates/terminal/src/agent/exec.rs`
- Modify: `crates/terminal/src/pane.rs` (record the shell pid of each terminal: store it from the `spawn_async` callback in a per-terminal `RefCell`/object data; add a `commit` handler that sets a "dirty input" flag, cleared on Enter)
- Test: unit tests for the pure parts; manual PoC for the rest

**Interfaces:**
- Consumes: `screen::{StartMark, extract_output, OUTPUT_LINE_CAP}`, `wrap::{ShellKind, wrap_command, helper_marker}`, `done::DoneListener`.
- Produces: `pub fn shell_pid(term: &vte4::Terminal) -> Option<i32>`, `pub fn input_is_dirty(term: &vte4::Terminal) -> bool`, `pub fn is_at_prompt(term: &vte4::Terminal) -> bool` (foreground pgrp of the pty equals the shell pid and the input is not dirty), `pub struct Bridge`, `Bridge::new(shared: Rc<Shared>) -> Result<Bridge, String>`, `pub async fn Bridge::run(&self, term: &vte4::Terminal, command: &str) -> Result<RunResult, String>`, `pub struct RunResult { pub output: String, pub truncated: bool, pub exit_code: i32, pub capturable: bool }`, `pub const PROMPT_WAIT: Duration = 60 s`.

`Bridge::run` follows the spec flow: wait (poll every 200 ms, up to `PROMPT_WAIT`) for `is_at_prompt`, record the `StartMark`, build the line with `wrap_command` and feed it to the VTE as bracketed paste when the terminal is in that mode else plain, followed by Enter, await `(id, code)` from the listener, read the rows, call `extract_output`. If the alternate screen is active at read time, return `capturable = false` with empty output. During the PoC determine and write in a doc comment which row coordinate system `vte::Terminal::cursor_position` and `text_range_format` use (absolute buffer rows or visible-relative) and how the scrollback is read.

- [ ] **Step 1: Write failing tests** for the pure helpers (the dirty flag state machine as a small struct `InputTracker { fn on_commit(&mut self, text: &str); fn dirty(&self) -> bool }`: typing sets dirty, `\r` clears it, paste sets it).
- [ ] **Step 2-4: FAIL, implement, PASS + clippy.**
- [ ] **Step 5: Proof of concept by hand.** Add a temporary `OPUSDM_TERMINAL_AGENT_POC=<command>` environment trigger that runs `Bridge::run` on the focused terminal 2 s after start and prints the `RunResult` with `err_log!`. In the sandbox verify: `echo hi`; `ls /nonexistent` (exit code 2); `cd /tmp` persists in the shell; a multi-line command; a command with output over 2000 lines (`truncated`); `clear` inside the command; `vim` (not capturable); typing text at the prompt before the trigger (the command waits, the typed text is untouched). Remove the trigger before committing. Record the results in `CHANGES.md`, including what failed.
- [ ] **Step 6: Commit** `terminal: agent bridge to run a command in the active terminal`. Body: ownership answer (Bridge owned by the window state, listener thread ends when the Bridge drops, a closed target terminal gives an error and a log).

### Task 7: ACP client thread, events, mock server

**Files:**
- Create: `crates/terminal/src/agent/client.rs`, `crates/terminal/examples/mock_acp_agent.rs`
- Test: `crates/terminal/tests/agent_session.rs`

**Interfaces:**
- Produces:
  - `pub enum AgentEvent { Status(AgentStatus), Text(String), Thought(String), ToolCall { id: String, title: String, status: String }, Permission { id: u64, title: String, options: Vec<(String, String)> }, TurnEnded(String), Error(String), Terminal(TerminalRequest) }`
  - `pub enum AgentStatus { Starting, Ready, Disconnected }`
  - `pub enum TerminalRequest { Create { id: u64, command: String, reply: async_channel::Sender<Result<RunResult, String>> }, ... }` (exact members: create, output, wait_for_exit, kill, release, each with a reply sender)
  - `pub enum AgentCommand { Prompt(String), Cancel, Permission { id: u64, option_id: Option<String> }, Shutdown }`
  - `pub struct AgentHandle { pub events: async_channel::Receiver<AgentEvent>, pub commands: async_channel::Sender<AgentCommand> }` and `pub fn start(config: &AgentConfig, cwd: PathBuf) -> AgentHandle`.

Mirror lapce `goldenide-proxy/src/agent/session.rs` and `process.rs`: spawn the server in its own process group (killed with the handle's `Shutdown`), `InitializeRequest::new(ProtocolVersion::V1)` with `ClientCapabilities::new().terminal(true)` and fs read/write limited to the cwd, `NewSessionRequest::new(cwd)`, handlers for `SessionNotification`, `RequestPermissionRequest` (answered later through a `oneshot`, never awaited inside the handler) and the terminal requests (`CreateTerminalRequest` has separate `command` and `args`: join with `quote::shell_quote`). A generation counter silences a replaced session. The `CreateTerminalResponse` id is a `TerminalId` from a counter; the request waits its turn on the target terminal (serialized, see spec "ACP terminal lifecycle").

- [ ] **Step 1: Write the mock** `mock_acp_agent` (stdio ACP server answering initialize and session/new, streaming one text chunk per prompt, optionally calling `session/request_permission` and `terminal/create` with a command read from the prompt text).
- [ ] **Step 2: Write failing integration tests**: `a_prompt_gets_a_streamed_answer`, `a_terminal_request_reaches_the_event_channel_and_the_reply_is_returned`, `a_denied_permission_cancels_the_tool`, `shutdown_kills_the_server_process`, `a_server_that_cannot_start_reports_an_error_event` (command `/nonexistent`).
- [ ] **Step 3: Run FAIL. Step 4: Implement. Step 5: Run PASS + clippy.**
- [ ] **Step 6: Commit** `terminal: ACP client thread for the agent`. Body: the thread owns the process; it ends on `Shutdown` or when the command sender drops; every dead channel is logged.

### Task 8: Sidebar UI and toggle

**Files:**
- Create: `crates/terminal/src/agent/sidebar.rs`
- Modify: `crates/terminal/src/window.rs` (toggle, build lazily into the revealer of Task 2, `Action::ToggleAgent` arm), `crates/terminal/src/main.rs` (CSS for the sidebar if needed)

**Interfaces:**
- Consumes: `AgentHandle`, `AgentEvent`, `AgentCommand`, `Bridge`, `window::agent_slot`.
- Produces: `pub struct Sidebar` (widget root `gtk::Box`), `Sidebar::new(shared: &Rc<Shared>, window: &gtk::ApplicationWindow) -> Rc<Sidebar>`, `Sidebar::toggle(&self)`, `Sidebar::target_terminal(&self) -> Option<vte4::Terminal>` (last focused terminal in the window excluding the sidebar, next most recent when it was closed).

Contents: status line (server name and Starting/Ready/Error), scrolling conversation (user text, agent text, collapsible tool calls, permission row with Allow, Allow always for this session, Deny, "waiting for the prompt" note), multi-line input (Enter sends, Shift+Enter newline), Stop button, Restart button on error. Opening focuses the input and starts the session lazily with the target terminal's cwd; closing returns the focus to the target terminal. The event loop is a `glib::spawn_future_local` over `AgentHandle::events`; it holds `WeakRef`s to the window and sidebar and logs when the upgrade fails (lesson of commit `5be25d9`: the window must be owned by `gtk::Application`, check it stays alive).

- [ ] **Step 1: Write the regression test as a startup self-check** (GTK tests are not possible here): after the first agent turn and 100 main-context iterations the sidebar and the window are still alive, otherwise `err_log!`; verify by hand and write the procedure in `CHANGES.md`.
- [ ] **Step 2: Implement** the sidebar without ACP first (static messages), exercise open/close/focus/hotkey in the sandbox, commit `terminal: agent sidebar shell` before connecting it.
- [ ] **Step 3: Connect** the sidebar to `agent::client::start` with the mock server (`cargo run --example mock_acp_agent` through a custom server command) and the `Bridge`: prompt, streamed answer, permission row (single prompt, Allow always scoped to the session), `terminal/create` served by `Bridge::run` on the target terminal, errors shown and logged. Commit `terminal: agent sidebar talks ACP`.
- [ ] **Step 4: Verify in the sandbox with the mock**: a command that runs in the terminal, a failing one, a typed-prompt collision, closing the target terminal during a request, Stop, Restart after killing the server, closing the window (process killed, socket file gone).

### Task 9: Preferences page and cleanup

**Files:**
- Modify: `crates/terminal/src/prefs.rs` (new Agent page in `build_form`: server dropdown `claude-code`/`pi`/`custom`, command and arguments entries enabled only for `custom`, a hint about Node and network at first start; saved through `Shared::update_config`), `crates/terminal/src/window.rs` (close handler: shutdown the session and drop the bridge)

**Interfaces:**
- Consumes: `AgentConfig`, `Shared::update_config`. Applies to the next session start; the Restart button re-reads it.

- [ ] **Step 1: Write failing test** for the pure mapping `agent_config_from_form(server_index: u32, command: &str, arguments: &str) -> AgentConfig` (split arguments with `shell-words` style rules: simple whitespace split is enough, documented) in `prefs.rs`.
- [ ] **Step 2-4: FAIL, implement, PASS + clippy.**
- [ ] **Step 5: Real checks** with the real servers when available: `claude-code` and `pi` (Node and network needed). If they cannot be run, say so in `CHANGES.md` and the final message.
- [ ] **Step 6: Commit** `terminal: agent preferences page`. Update `CHANGES.md` and `docs/usage.md` (hotkey and settings), list every check not done.

## Final verification (before saying done)

Run `cargo test -p opusdm-terminal`, clippy, then in the sandbox and, with the owner, in the live session (`scripts/live-update.sh --all` may need sudo): sidebar closed means a normal terminal; open and close the sidebar ten times; run a command through each real server; a `cd` through the agent persists; two terminals in one window, the agent follows the last active one. Report what was not exercised, as `CLAUDE.md` requires.
