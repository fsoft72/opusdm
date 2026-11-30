# Terminal AI agent: command rows (copy, show, monospace) and the working directory rule

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** (1) Every shell command the agent runs shows a small "copy" button and a "show" button (monospace popover) and is drawn in a monospace font in the chat. (2) The agent is told to work ONLY in the directory of the active shell and to ask before leaving it.

**Architecture:** (1) The tool row of a terminal command gets a header with the heading label plus two flat buttons; the full command is stored in the row; "copy" writes it to the clipboard, "show" opens a `gtk::Popover` with a read-only monospace text view. (2) A pure module builds the rule text and the per-prompt context note; the session delivers the rule through `_meta.systemPrompt.append` for the Claude Code server and by prepending it to the first prompt of the session for every other server, and prepends a one-line `Active shell directory` note to a prompt whenever the active terminal's directory changed since the last prompt.

**Tech Stack:** Rust, GTK4 0.10, the existing `crates/terminal` agent module (`sidebar.rs`, `session.rs`, `client.rs`), `agent-client-protocol` 2.2.0 (`NewSessionRequest::meta`).

**Spec:** `docs/superpowers/specs/2026-11-30-terminal-ai-agent-design.md` and this plan. Owner decisions 2026-11-30: popover for "show" (the owner said "popup": a popover was proposed and accepted by "procedi"); the rule text below; per-prompt context note when the directory changed.

## Design decisions

- **Command rows.** Only rows created for `terminal/create` commands (title `$ <command>`) get the buttons. The row stores the FULL command (not the ellipsized heading). The heading and the expanded detail of those rows use a monospace font (CSS class `agent-command` with `font-family: monospace`, or a Pango attribute; one place). A multi-line command shows its first line plus an ellipsis mark in the heading; "show" and the expanded detail show everything. The "Command `x` failed" error row and the permission title use monospace for the command part ONLY when it can be isolated reliably (inspect what the ACP permission request carries: the tool call's raw input/title); otherwise leave them as they are and say so in the report. Agent Markdown code is already monospace through the shared tags (do not touch).
- **Buttons.** Two flat, small buttons "copy" and "show" at the right of the heading, never widening the column (the heading ellipsizes, the buttons keep their natural size; check at the 200 px minimum width). "copy" calls `gdk::Display::clipboard().set_text(full_command)` and confirms visibly for about one second (the label becomes "copied", then back; weak refs, a failed upgrade logs). "show" opens a `gtk::Popover` anchored on the button: a read-only, selectable `TextView` in a `ScrolledWindow` (monospace, no wrap or char wrap, max about 520x320 px, scrolls), `autohide` true. The popover is unparented when its button goes away (GTK4 requires it) and never keeps the row alive.
- **Rule text (constant, English):** `Work ONLY inside the active shell directory given in the context. Do not read, write or run anything outside it. If a task needs a path outside it (including .., ~, /etc or any absolute path outside), stop and ask the user first.` Delivered: Claude Code server (`AgentServer::ClaudeCode`): `NewSessionRequest` meta `{"systemPrompt": {"append": RULE}}`, which keeps the standard Claude Code system prompt; every other server (pi, custom): the rule is prepended to the FIRST prompt of each session (and again after a Restart), as a clearly delimited block the owner does not see in the chat. The chat always shows only what the owner typed.
- **Context note.** The session computes the working directory of the active terminal (`sidebar.target_terminal()` and `pane::working_directory`) when the owner sends a prompt; when it differs from the directory noted with the previous prompt of this session (or on the first prompt), `Active shell directory: <path>` is prepended to the prompt text sent to the agent; unknown directory: `Active shell directory: unknown`, once, and never a path from anywhere else. A prompt in an unchanged directory gets nothing added.
- **Limits, stated plainly in docs and CHANGES.md:** this is an instruction to the model, not enforcement; the ACP permission request stays the real guard; a model can ignore it.

## Global Constraints

- Branch `terminal-ai` (continue on it). One risky change per commit. Commit only the files you changed. **Never push** (project `CLAUDE.md`). No AI attribution lines in commit messages.
- PRODUCTION software; the terminal with the sidebar closed must behave as before; no silent failure (log with `opusdm_ipc::err_log!("opusdm-terminal", ...)`); commit bodies answer ownership questions when lifetimes change (the popover, the copy confirmation timer).
- Code rules: English code and comments, doc comment on every function, UPPERCASE constants, one-line early returns, no em dash character anywhere, files end with an empty line.
- Keep `CHANGES.md` updated in every task, including what was NOT verified; update `docs/usage.md` (agent section).
- Test commands: `env -u DISPLAY cargo test -p opusdm-terminal` (never initialise GTK on the owner's display `:0`); lint: `cargo clippy -p opusdm-terminal --all-targets -- -D warnings`.
- Real checks only in a private nested X server: own `Xephyr :N`, own `DISPLAY`, own `XDG_CONFIG_HOME` with a `terminal.json` selecting a `custom` agent = the built mock `target/debug/examples/mock_acp_agent`, a SHORT `XDG_RUNTIME_DIR` under the scratchpad (mode 0700), kill by PID, never the owner's display or live session, never a real claude-code/pi server, do not override `HOME` for cargo.

## Review Focus

- A command with quotes, `$`, newlines, tabs, unicode and a 100 KB length: "copy" puts it in the clipboard byte for byte; "show" displays it; the column never widens (Task 1).
- The popover and the copy timer never keep a dead row/window alive and never fire on a destroyed widget (Task 1).
- The rule reaches the Claude server through `_meta` and the other servers through the first prompt, once per session and again after Restart; the directory note appears only when the directory changed and never shows a stale or wrong path (Task 2).
- The chat never shows the rule or the note as the owner's message (Task 2).

---

### Task 1: Command rows: copy, show, monospace

**Files:**
- Modify: `crates/terminal/src/agent/sidebar.rs` (the `ToolRow`, `set_tool_call`, a new `set_tool_command`), `crates/terminal/src/agent/session.rs` (where terminal commands create their row, ~`set_tool_call(&tool, &format!("$ {command}"), ...)`), `crates/terminal/src/main.rs` (CSS class if used)
- Test: pure unit tests; real checks

**Interfaces:**
- Produces: `Sidebar::set_tool_command(&self, id: &str, command: &str)` (stores the full command in the row and makes the buttons visible; logs for an unknown id); pure helpers `pub fn command_heading(command: &str) -> String` (first line, `$ ` prefix, a trailing ` ...` mark when the command has more than one line) and `pub fn popover_size(text: &str) -> (i32, i32)` (clamped width/height from the text, max 520x320).

- [ ] **Step 1: Write failing tests** for `command_heading` (single line; multi-line; empty first line; tabs; very long line is left whole because the label ellipsizes; unicode) and `popover_size` (small text, many lines, one huge line, empty).
- [ ] **Step 2: Run, see FAIL. Step 3: Implement** the row header (heading + "copy" + "show" flat buttons, small), the monospace CSS class on the heading and the detail label of command rows, "copy" with a visible one second confirmation, "show" with the popover (unparent on destroy), and `set_tool_command` called by the session when the command row is created. Audit the other places a shell command is displayed (the "Command `x` failed" error row, the permission title): monospace for the command part only if it can be isolated reliably.
- [ ] **Step 4: Real checks** in the private Xephyr with the mock (`terminal <command>` scripted behaviour exists in the mock; extend it if needed with commands containing quotes, `$HOME`, a newline, a tab, unicode, and a 100 KB command): the row shows the heading in monospace and the two buttons; "copy" puts the exact full command in the clipboard (verify with `xclip -o -selection clipboard` or `xsel -ob` if installed, otherwise paste into the sidebar input and compare); "show" opens a monospace popover with the full text, scrolls for long text, closes on click outside and Escape; the column width stays at its stored width, also at 200 px; 20 commands in a row and closing the window with a popover open: stderr clean, no leak; the row cap still drops old rows without breaking the buttons.
- [ ] **Step 5: Commit** `terminal: agent command rows have copy and show buttons and a monospace font`. Commit body: who owns the popover and the confirmation timer, what happens when the row/window is gone. `CHANGES.md` and `docs/usage.md` updated.

### Task 2: The working directory rule and the context note

**Files:**
- Create: `crates/terminal/src/agent/guard.rs` (`pub mod guard;`)
- Modify: `crates/terminal/src/agent/client.rs` (`start` takes the optional system prompt append and puts it in the `NewSessionRequest` meta), `crates/terminal/src/agent/session.rs` (prompt building and per-session state, reset on Restart), `docs/usage.md`
- Test: pure unit tests in `guard.rs`; client test with the mock; real checks

**Interfaces:**
- Produces in `guard.rs`: `pub const WORK_DIR_RULE: &str` (exactly the rule text of the design), `pub fn system_prompt_append(server: AgentServer) -> Option<&'static str>` (Some(RULE) only for `ClaudeCode`), `pub struct PromptContext { rule_pending: bool, last_dir: Option<Option<PathBuf>> }` with `PromptContext::new(server: AgentServer) -> Self`, `fn build(&mut self, text: &str, dir: Option<&Path>) -> String` (prepends the delimited rule block on the first call when `rule_pending`, and `Active shell directory: <path>` when the directory differs from the last noted one or on the first call; returns the text unchanged otherwise), `fn reset(&mut self)` (for Restart). `client::start` gains a parameter for the append text (`Option<String>` or `Option<&'static str>`; the mock echoes the received `_meta` so tests can assert it).

- [ ] **Step 1: Write failing tests**: `claude_gets_the_rule_through_meta_and_not_in_the_prompt`, `other_servers_get_the_rule_in_the_first_prompt_only`, `restart_delivers_the_rule_again`, `the_directory_note_appears_on_the_first_prompt_and_when_it_changes`, `an_unchanged_directory_adds_nothing`, `an_unknown_directory_is_said_once_and_not_repeated`, `the_original_text_follows_the_blocks_unchanged` (byte for byte, including a prompt that itself contains the delimiter text), `the_rule_text_is_the_agreed_one`; client: `the_session_request_carries_the_system_prompt_append` (mock records the meta).
- [ ] **Step 2: Run, see FAIL. Step 3: Implement** `guard.rs`, thread the append text through `client::start` into `NewSessionRequest::new(cwd).meta(...)`, build the text in `session.rs::_on_output(SidebarOutput::Prompt)` with the active terminal's directory at that moment (the user message shown in the chat stays exactly what the owner typed; only the text sent to the agent is extended), reset the context on Restart and on a new session.
- [ ] **Step 4: Real checks** with the mock (extend it: a `echo-prompt` behaviour that returns the prompt text it received and a `show-meta` behaviour returning the received `_meta`): first prompt contains the rule block and the directory note for a custom/pi-like server, the second prompt in the same directory contains neither, `cd` in the shell to another directory then a prompt: only the new note; after Restart: rule again; with the server set to Claude (use the mock with `server` ClaudeCode mapped to the mock command through `command` override? if not possible, assert at the client test level) the meta is sent and the prompt has no rule block; the chat shows only the owner's text.
- [ ] **Step 5: Commit** `terminal: the agent is told to work only in the active shell directory`. `CHANGES.md` and `docs/usage.md` updated; say plainly that this is an instruction to the model, not enforcement, and that real claude-code/pi behaviour was NOT checked.

## Final verification

`env -u DISPLAY cargo test -p opusdm-terminal` three times, clippy. Report what was NOT checked: real claude-code and pi (does Claude honour `_meta.systemPrompt.append`? does pi follow the first-prompt rule?), the live session.
