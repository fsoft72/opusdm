# Terminal agent: run Claude Code's commands in the owner's shell (MCP) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** With the Claude Code server, every shell command of the agent is typed and run in the window's target terminal through our MCP tool `run_in_terminal`, and Claude Code's own `Bash` is disabled.

**Architecture:** When the sidebar starts a Claude Code session, the client binds a private Unix socket and sends `session/new` with a stdio MCP server entry that runs this same binary as `opusdm-terminal --agent-mcp SOCKET`. The helper speaks MCP on stdio and forwards every `tools/call` to the socket; the client side of the socket drives the EXISTING terminal request path (`TerminalRequest::Create`, `WaitForExit`, `Output`, `Release`, `Kill`), exactly the sequence an ACP agent sends for `terminal/create`, so the GTK side runs it with no new executor. A `hello` from the helper proves it started; without it the session is restarted once without MCP.

**Tech Stack:** Rust, `agent-client-protocol` 2.2.0 (stable features only), `serde_json`, `libc`, std Unix sockets and threads, GTK4 0.10 (only `agent/session.rs`), the mock server `crates/terminal/examples/mock_acp_agent.rs`.

**Spec:** `docs/superpowers/specs/2026-12-01-terminal-agent-mcp-run-design.md` (read it first).

## Global Constraints

- Branch `terminal-ai`. Commit only the files you changed. **Never push** (project `CLAUDE.md`). No AI attribution lines in commit messages. Never `--no-verify`.
- PRODUCTION software: with the sidebar closed the terminal behaves exactly as before; NOTHING new runs at terminal startup (no socket, no thread, no env lookup before the sidebar starts a session).
- pi and custom servers: no `mcpServers`, no `disallowedTools`, no rule change (byte-identical `session/new` to today).
- No silent failure: every early return on a failure path logs with `opusdm_ipc::err_log!(TAG, ...)` (`TAG = "opusdm-terminal"`); a failed `Weak::upgrade()` is logged.
- A commit that changes lifetimes (listener ownership, threads, the restart without MCP) answers in its body: who owns this object for the whole run, and what happens when it is gone?
- Code rules: English code and comments, a doc comment on every function, UPPERCASE constants, one-line early returns at the top, private items start with `_` (project style), no em dash character anywhere, files end with an empty line.
- Tests: `env -u DISPLAY cargo test -p opusdm-terminal` (never initialise GTK on the owner's display `:0`); lint: `cargo clippy -p opusdm-terminal --all-targets -- -D warnings`.
- Sandbox checks only in a private nested X server: own `Xephyr :N`, own `DISPLAY`, own `XDG_CONFIG_HOME`, a SHORT `XDG_RUNTIME_DIR` (mode 0700) under `/tmp/claude-1000/` (socket path < 108 bytes), kill by PID, never the owner's display or live session.
- Fixed values (from the spec and its decisions):
  - MCP server name `opusdm-terminal`, tool name `run_in_terminal`, full Claude Code name `mcp__opusdm-terminal__run_in_terminal`.
  - Helper flag `--agent-mcp SOCKET`; token in env `OPUSDM_AGENT_MCP_TOKEN` (never in argv).
  - Helper program path: `/proc/<terminal pid>/exe` (always the binary of the running terminal, even after `live-update.sh` replaced the file; the helper and the terminal can never be different versions).
  - Socket: `$XDG_RUNTIME_DIR/opusdm-terminal-mcp-<pid>-<generation>.sock`, mode 0600, same stale/inode rules as the done socket.
  - `_meta.claudeCode.options.disallowedTools: ["Bash"]`.
  - `HELLO_TIMEOUT = 15 s` from the `Ready` of the session; `MCP_OUTPUT_LIMIT = 30_000` bytes (the `output_byte_limit` of the `Create`).
  - Permission options of the adapter are passed through untouched (owner decision).

## Review Focus

1. Claude calls `run_in_terminal` twice in parallel: both commands queue on the terminal and both calls get their own answer; none is lost or swapped. (Test in Task 4.)
2. The window or the sidebar closes, or Restart is pressed, while a call waits: the helper gets an error reply ("the agent session ended"), never hangs; the old socket file is removed; the old helper's token is refused by the new session. (Tests in Tasks 3 and 4.)
3. A multi-line command (heredoc, `for` loop over lines): accepted as today by `check_command` and sent whole. (Test in Task 2: the JSON string with `\n` reaches `Create` unchanged.)
4. A huge output: cut to `MCP_OUTPUT_LIMIT` with the truncated note in the tool result, never the whole screen. (Test in Task 4.)
5. The helper never says hello (exec failed, Claude Code ignored the server): exactly ONE automatic restart without MCP, an error row, no loop of restarts; a manual Restart tries MCP again. (Tests in Tasks 4 and 5.)

---

### Task 1: Probe when Claude Code starts its stdio MCP servers (no code)

The hello wait starts at `Ready`; that is right only if Claude Code spawns the stdio server during `session/new` (the adapter awaits `q.initializationResult()` there, `dist/v1/acp-agent.js:8336`). Verify before building on it.

**Files:** none committed. Scratch script in the session scratchpad.

- [ ] **Step 1: Ask the owner** for permission to start the real `claude-agent-acp` (their `npx` copy, their login) for one `initialize` + `session/new` with NO prompt (no tokens spent), then kill it.
- [ ] **Step 2:** Write a scratch stdio MCP "server" (a shell script) that appends `date +%s.%N` and its argv to a scratch log and then answers nothing. Send `session/new` with `mcpServers: [{name: "probe", command: <script>, args: [], env: []}]` through the mock-free path (a tiny Python or Rust JSON-RPC driver over the adapter's stdio).
- [ ] **Step 3:** Record: time of the `session/new` answer vs the script's start time.
  Expected: the script starts before or within a few seconds of the `session/new` answer. If it starts only at the first prompt, STOP and report to the owner: the hello wait must move to the first prompt (spec, "Helper handshake").
- [ ] **Step 4:** Write the result (versions, times) in the "Verified facts" note at the top of `CHANGES.md`'s entry of Task 7 (keep it in your notes until then).

### Task 2: The stdio MCP helper (`--agent-mcp`)

**Files:**
- Create: `crates/terminal/src/agent/mcp_helper.rs` (MCP protocol, pure + the stdio loop)
- Modify: `crates/terminal/src/agent/mod.rs` (declare the module)
- Modify: `crates/terminal/src/cli.rs` (`agent_mcp: Option<PathBuf>`, usage stays hidden like `--agent-done`)
- Modify: `crates/terminal/src/main.rs:65` (branch before GTK, next to `agent_done`)

**Interfaces:**
- Consumes: `mcp_socket::{send_hello, run_call, CallReply}` from Task 3 (write Task 3 first if you prefer; the helper's tests use a fake `Relay`).
- Produces:
  - `pub const MCP_SERVER_NAME: &str = "opusdm-terminal";`, `pub const MCP_TOOL_NAME: &str = "run_in_terminal";`, `pub const MCP_TOOL_FULL_NAME: &str = "mcp__opusdm-terminal__run_in_terminal";`, `pub const TOKEN_ENV: &str = "OPUSDM_AGENT_MCP_TOKEN";`
  - `pub trait Relay: Send + Sync + 'static { fn hello(&self) -> Result<(), String>; fn run(&self, command: &str, cancel: CancelToken) -> Result<CallReply, String>; }`
  - `pub struct CancelToken` (clonable; `cancel()`, `is_cancelled()`; the socket relay shuts its stream down on cancel).
  - `pub fn handle_line(line: &str, relay: &Arc<dyn Relay>, calls: &CallTable, out: &Output) -> ()` where `Output` writes one JSON line under a mutex; `tools/call` runs on its own thread.
  - `pub fn run_helper(socket: &Path) -> Result<(), String>`: reads the token from `TOKEN_ENV`, sends hello (failure: logged to stderr, the helper still serves and every call answers the hello error with `isError: true`), loops over stdin lines, returns when stdin closes (waits for running call threads to answer or be cancelled).
  - `pub fn tool_result_text(reply: &CallReply) -> String`

- [ ] **Step 1: Write the failing tests** in `mcp_helper.rs` (`#[cfg(test)]`, fake `Relay` recording calls):
  - `initialize_echoes_the_protocol_version_and_offers_tools`: request `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"c","version":"1"}}}` → result has `protocolVersion == "2025-06-18"`, `capabilities.tools` is an object, `serverInfo.name == "opusdm-terminal"`.
  - `tools_list_has_one_tool_with_a_required_command`: `tools[0].name == "run_in_terminal"`, `inputSchema.required == ["command"]`, `inputSchema.properties.command.type == "string"`, description mentions "visible" and "background".
  - `a_call_runs_the_command_and_returns_output_and_exit_code`: relay returns `CallReply { output: "hi".into(), truncated: false, exit_code: 3 }` → `content[0].text == "hi\n[exit code: 3]"`, `isError == false`, relay saw command `"echo hi"`.
  - `a_multi_line_command_reaches_the_relay_unchanged`: command `"cat <<EOF\na\nEOF"` arrives byte-identical.
  - `truncated_is_said`: with `truncated: true` the text ends with `"[output truncated: the start was lost]\n[exit code: 0]"`.
  - `a_relay_error_is_an_error_result`: `Err("no terminal")` → `isError == true`, text `"no terminal"`.
  - `a_missing_command_is_an_invalid_params_error`: JSON-RPC error code `-32602`.
  - `an_unknown_method_is_method_not_found` (`-32601`); `ping_answers_an_empty_result`; notifications (no `id`) never get an answer.
  - `cancelled_cancels_the_running_call`: `notifications/cancelled {"requestId": 7}` while call 7 blocks in the fake relay → its `CancelToken::is_cancelled()` turns true; no result line for 7 is required after cancel (MCP allows dropping it), but if the relay returns, the answer is still written once.
  - In `cli.rs` tests: `--agent-mcp /run/x.sock` → `agent_mcp == Some("/run/x.sock")`; missing value is an error.
- [ ] **Step 2: Run** `env -u DISPLAY cargo test -p opusdm-terminal mcp_helper cli` → FAIL (module missing).
- [ ] **Step 3: Implement** `mcp_helper.rs` with hand-written JSON-RPC over newline-delimited stdio (`serde_json::Value`, no new dependency); `initialize` answers the client's `protocolVersion` as given (log it to stderr with `OPUSDM_DEBUG`); stdout writes are one line each under one `Mutex`; `CallTable` maps request id → `CancelToken`. Add the CLI flag and the `main.rs` branch: `run_helper(socket)`, exit code SUCCESS/FAILURE, error text to stderr (Claude Code keeps MCP stderr in its log).
- [ ] **Step 4: Run** the tests → PASS; clippy clean.
- [ ] **Step 5: Commit** `terminal: the --agent-mcp helper serves run_in_terminal over MCP stdio`.

### Task 3: The private MCP socket (terminal side and helper side)

**Files:**
- Create: `crates/terminal/src/agent/mcp_socket.rs`
- Modify: `crates/terminal/src/agent/done.rs` (make `_clear_stale` and the 0600/inode bind reusable as `pub(crate) fn bind_private(path: &Path) -> Result<(UnixListener, u64), String>`; `DoneListener::bind` calls it; behaviour identical, its existing tests must pass unchanged)

**Interfaces:**
- Produces:
  - Wire format, one JSON line each way per connection. Helper → terminal: `{"token":"<hex>","hello":true}` or `{"token":"<hex>","run":"<command>"}`. Terminal → helper: `{"ok":true}` (hello), `{"output":"..","truncated":false,"exit_code":0}` or `{"error":".."}`. A connection closed by the helper before the answer = cancel.
  - `pub struct CallReply { pub output: String, pub truncated: bool, pub exit_code: i32 }` (serde; the same facts `TerminalOutput` gives today, a full screen program shows as empty output exactly like `terminal/output`).
  - `pub fn mcp_socket_path(runtime_dir: &Path, pid: u32, generation: u64) -> Result<PathBuf, String>` (same 107-byte limit as `done::socket_path`).
  - `pub fn new_token() -> Result<String, String>` (32 hex chars from `/dev/urandom`; error if it cannot be read, never a weak fallback).
  - `pub trait CallHandler: Send + Sync + 'static { fn hello(&self); fn run(&self, command: String, cancelled: async_channel::Receiver<()>) -> Result<CallReply, String>; }` (`run` blocks its connection thread; `cancelled` gets a message or closes when the helper closed the connection).
  - `pub struct McpListener` with `pub fn bind(path: PathBuf, token: String, handler: Arc<dyn CallHandler>) -> Result<McpListener, String>`, `pub fn path(&self) -> &Path`, `pub fn token(&self) -> &str`; `Drop` stops the accept thread (poll flag like `DoneListener`) and removes the file if still ours (inode check). Connection threads are detached; each reads its first line within 2 s (`READ_DEADLINE`, like done), checks the token with a constant-time compare, refuses a bad token with `{"error":"bad token"}` + `err_log!`.
  - Helper side: `pub fn send_hello(socket: &Path, token: &str) -> Result<(), String>`; `pub fn run_call(socket: &Path, token: &str, command: &str, cancel: &CancelToken) -> Result<CallReply, String>` (registers the stream so `cancel()` does `shutdown(Both)`); `SocketRelay { socket, token }` implements `mcp_helper::Relay`.

- [ ] **Step 1: Write the failing tests** (temp dir, real sockets, a fake `CallHandler`):
  - `hello_with_the_right_token_reaches_the_handler`; `a_bad_token_is_refused_and_never_reaches_the_handler` (both for hello and run).
  - `a_run_returns_the_handler_reply`: handler returns `CallReply{output:"x",..exit_code:2}` → `run_call` returns it.
  - `closing_the_helper_side_signals_cancel`: handler blocks on `cancelled.recv()`; helper `cancel()` → handler wakes within 1 s.
  - `dropping_the_listener_removes_the_socket_and_answers_new_calls_with_an_error`: after drop, `run_call` → `Err` mentioning the socket.
  - `two_calls_at_once_get_their_own_replies` (handler echoes the command).
  - `the_token_is_32_hex_chars_and_two_tokens_differ`; `a_too_long_socket_path_is_refused`.
  - `done.rs` tests unchanged and passing.
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement** (std threads + `UnixListener`; the cancel watch is a second blocking read on a `try_clone` of the stream: EOF or error → send on the cancel channel).
- [ ] **Step 4: Run** tests and clippy → PASS.
- [ ] **Step 5: Commit** `terminal: a private socket carries the MCP helper's calls to the terminal` (body: the listener is owned by whoever holds `McpListener`; connection threads own only their stream and an `Arc` of the handler; when the listener is gone the file is removed and new calls fail with an error).

### Task 4: Client wiring: `session/new`, the call driver, hello wait (with the mock)

**Files:**
- Modify: `crates/terminal/src/agent/client.rs` (`ServerLaunch`, `_launch`, `_new_session_request`, `_spawn_session`, `_session_thread`, `SessionEnv`, new `AgentEvent::McpUnavailable`)
- Modify: `crates/terminal/src/agent/guard.rs` (`RUN_IN_TERMINAL_RULE`)
- Modify: `crates/terminal/examples/mock_acp_agent.rs` (MCP client side)
- Test: `crates/terminal/src/agent/client_tests.rs`

**Interfaces:**
- Consumes: Task 2 constants, Task 3 `McpListener`, `CallHandler`, `CallReply`, `mcp_socket_path`, `new_token`.
- Produces:
  - `AgentEvent::McpUnavailable { message: String, restart: bool }`: `restart: false` when the socket could not be set up (the session already runs without MCP, today's behaviour); `restart: true` when no hello came within `HELLO_TIMEOUT` of `Ready`.
  - `ServerLaunch` gains `mcp: bool` and `hello_timeout: Duration`; `_launch(config, mcp_allowed: bool)` sets `mcp = mcp_allowed && config.server == AgentServer::ClaudeCode`.
  - `pub fn start(config: &AgentConfig, cwd: PathBuf) -> AgentHandle` (unchanged signature, MCP allowed); `AgentHandle::restart(&mut self, config: &AgentConfig, cwd: PathBuf, mcp_allowed: bool)`.
  - `guard::RUN_IN_TERMINAL_RULE`: "Run every shell command with the run_in_terminal tool: it types the command in the user's visible shell, in that shell's current directory, and returns its output and exit code when it ends. Never start background processes." Appended (after a space) to `WORK_DIR_RULE` in `_meta.systemPrompt.append` only when MCP is on.
  - `_new_session_request(cwd, append: Option<&str>, mcp: Option<&McpEntry>)` where `McpEntry { program: String, socket: PathBuf, token: String }`: adds `McpServer::Stdio { name: "opusdm-terminal", command: program, args: ["--agent-mcp", socket], env: [EnvVariable(TOKEN_ENV, token)] }` and `_meta.claudeCode.options.disallowedTools = ["Bash"]`, merged into the same `_meta` object as `systemPrompt`.
  - `SessionCallHandler` (in client.rs) implements `CallHandler` with a `Weak<SessionEnv>`: `hello()` sets `env.mcp_hello` (`AtomicBool`); `run()` emits `TerminalRequest::Create { command, cwd: None, output_byte_limit: Some(MCP_OUTPUT_LIMIT), reply }` → id, then waits on `WaitForExit` OR `cancelled`; on cancel emits `Kill` then `Release` and returns `Err("cancelled")`; else `Output` (gives the limited output and truncated flag) then `Release`, and maps to `CallReply` (exit code from `WaitForExit`, output and truncated from `Output`). A failed `Weak::upgrade()` returns `Err("the agent session ended")` and `err_log!`s it.
  - Ownership: the `McpListener` is created in `_spawn_session` and MOVED into the session thread closure; it is dropped when `_session_thread` returns (session end, restart, window close), which removes the socket. The listener holds only the handler with a `Weak<SessionEnv>` (no cycle).
  - Hello wait: after `Ready`, when MCP is on, a timer (`_delay(hello_timeout)` raced inside `_serve`, or a small thread; must not block the turn loop) checks `mcp_hello`; if false, emit `McpUnavailable { restart: true }` once, `err_log!`.
- Mock (`mock_acp_agent.rs`): advertise nothing new; on `session/new`, if an `mcpServers` stdio entry is present and the mock was NOT started with `--mcp-ignore`, spawn it (command, args, env), do `initialize` + `notifications/initialized` + `tools/list`; a prompt `mcp-run <command>` sends `tools/call {name: "run_in_terminal", arguments: {command}}` and streams the result text back as agent text; `mcp-run2 <a> ;; <b>` sends two calls at once; `mcp-cancel <command>` sends a call, waits 300 ms, sends `notifications/cancelled`. Also record the `session/new` params to the log file the mock already writes, so tests can check them.

- [ ] **Step 1: Write the failing tests** in `client_tests.rs` (they may call the private `_start(ServerLaunch, cwd)` with the mock as program and `mcp: true`, `hello_timeout: 2 s`):
  - `claude_code_session_new_carries_the_mcp_server_and_disallows_bash` (unit, on `_new_session_request`): `mcpServers[0].name == "opusdm-terminal"`, `args == ["--agent-mcp", <socket>]`, env has `OPUSDM_AGENT_MCP_TOKEN`, `_meta.claudeCode.options.disallowedTools == ["Bash"]`, `_meta.systemPrompt.append` ends with `RUN_IN_TERMINAL_RULE`.
  - `pi_and_custom_session_new_is_unchanged`: `_launch` for Pi and Custom has `mcp == false`, request JSON equal to today's (the existing `expected` of line ~508 still passes).
  - `an_mcp_run_goes_through_create_wait_output_release`: prompt `mcp-run echo hi`; the test answers `Create` (assert `command == "echo hi"`, `output_byte_limit == Some(30_000)`) with `Ok(5)`, `WaitForExit{5}` with `Ok(0)`, `Output{5}` with `"hi"`, sees `Release{5}`; then a `Text` containing `"hi"` and `"[exit code: 0]"`.
  - `two_parallel_calls_get_their_own_answers` (`mcp-run2`): two `Create`s, answered in reverse order with different outputs; each text pairs with its command.
  - `a_huge_output_is_cut_to_the_limit`: answering `Output` with 100 KB → the tool text is at most `MCP_OUTPUT_LIMIT` plus the notes and says truncated. (The limit is applied by the GTK side's `limit_output` in the real run; here assert the client passes `Some(30_000)` and forwards the `truncated` flag it receives.)
  - `a_cancelled_call_kills_and_releases_its_terminal` (`mcp-cancel sleep 9`): `Create` → `Ok(6)`, do not answer `WaitForExit`; expect `Kill{6}` then `Release{6}`.
  - `no_hello_restarts_without_mcp_once`: mock with `--mcp-ignore` → `McpUnavailable { restart: true }` within 2 s + margin; exactly one.
  - `the_socket_is_removed_when_the_session_ends`: after drop of the handle, the socket path from the recorded `session/new` does not exist.
  - `a_bind_failure_falls_back_without_mcp`: `XDG_RUNTIME_DIR` set to a path making the socket path too long → `McpUnavailable { restart: false }` and the recorded `session/new` has no `mcpServers` and no `disallowedTools` (run this test in a child process or guard env changes with the existing test lock, if any; never change `HOME`).
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement** as in Interfaces. The helper program is `format!("/proc/{}/exe", std::process::id())`.
- [ ] **Step 4: Run** all `opusdm-terminal` tests + clippy → PASS.
- [ ] **Step 5: Commit** `terminal: the agent runs its commands in the terminal through the MCP tool` (never write "Claude" in a commit message: the commit hook drops that line) (body: ownership as above; what happens when the session ends: socket removed, pending calls answered with an error, helper calls fail with an error).

### Task 5: GTK side: the fallback restart and its row

**Files:**
- Modify: `crates/terminal/src/agent/session.rs` (`_on_event`, `_restart`, new `mcp_off: Cell<bool>`)

**Interfaces:**
- Consumes: `AgentEvent::McpUnavailable { message, restart }`, `AgentHandle::restart(config, cwd, mcp_allowed)`.
- Produces: behaviour only.
  - `McpUnavailable { restart: false }`: `err_log!`, `sidebar.append_error("The run in terminal tool is not available: <message>. Commands run in the agent's own process.")`.
  - `McpUnavailable { restart: true }`: if `mcp_off` is already true, log only (never a second automatic restart); else set `mcp_off = true`, `append_error("The run in terminal tool did not start: commands run in the agent's own process.")`, then restart like `_restart` but with `mcp_allowed = false` (same `_end_turn_ui`, `_forget_slots`, `PromptContext` reset).
  - A manual Restart, or a server change in Preferences, sets `mcp_off = false` and restarts with `mcp_allowed = true`.
  - Decide and write in the commit body whether a prompt typed before the fallback is re-sent (the probe of Task 1 says when the helper starts; with a 15 s wait from `Ready` it normally fires before any answer). Minimum: the owner sees the error row and the prompt state is reset like a manual restart.

- [ ] **Step 1: Write the failing tests** in `session.rs` pure parts (the `Flow`-style state, no GTK): `the_fallback_happens_once_and_a_manual_restart_rearms_it` (a small pure struct `McpFallback { off: bool }` with `fn on_missing(&mut self) -> bool` (true = restart now) and `fn manual_restart(&mut self) -> bool` (returns `mcp_allowed`)).
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** tests + clippy → PASS.
- [ ] **Step 5: Commit** `terminal: restart once without MCP when the run in terminal tool does not start` (body: ownership; the restart goes through the existing `AgentHandle::restart`; the old listener is dropped with the old session thread).

### Task 6: One row per command and a readable permission

**Files:**
- Modify: `crates/terminal/src/agent/client.rs` (`_map_update`, the `RequestPermissionRequest` handler, `ExecuteCalls`-style memory)

**Interfaces:**
- Produces:
  - `fn _is_run_in_terminal(meta: Option<&serde_json::Map<..>>, title: Option<&str>) -> bool`: true when `_meta.claudeCode.toolName == MCP_TOOL_FULL_NAME`, or the title equals `MCP_TOOL_FULL_NAME`.
  - The ids of such tool calls are remembered (bounded, like `ExecuteCalls`); their `ToolCall` events are not shown (debug log) EXCEPT a `failed` status, shown as a row `Run in terminal: <command>` with status failed (so a refused call is visible). Our own `Create` row (with phases, copy/show) is the visible row of the command.
  - Permission title for such a call: `"Run in terminal: <rawInput.command>"` (when `rawInput.command` is a string; else the adapter's title).
- [ ] **Step 1: Write the failing tests** (in the existing `execute_command_tests`-style module): `run_in_terminal_tool_calls_are_folded_into_our_row`, `a_failed_run_in_terminal_call_is_shown`, `the_permission_title_shows_the_command`, `other_mcp_tools_are_shown_as_today`.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** tests + clippy → PASS.
- [ ] **Step 5: Commit** `terminal: one row per run_in_terminal command and the command in its permission`.

### Task 7: Real checks, docs, changelog

**Files:**
- Modify: `docs/usage.md` (agent section: Claude Code commands run in the target terminal through `run_in_terminal`; `Bash` is disabled; pi unchanged; the automatic fallback; the "don't ask again" option writes a project-wide allow rule to `.claude/settings.local.json`)
- Modify: `CHANGES.md` (what was done, verified facts of Task 1, what was verified and what was NOT)
- Modify: `OPTIMIZE.md` ("Terminal AI agent": anything left on purpose)

- [ ] **Step 1: Startup time.** Measure `opusdm-terminal -e true` wall time 10 times before (on `master` build or `HEAD~6`) and after, in the sandbox. Expected: no measurable difference (same order, within noise). Record numbers.
- [ ] **Step 2: Sandbox run with the mock** (private Xephyr, custom server = mock). MCP is Claude Code only and production code gets no debug switch for it, so the MCP path is covered by the client tests of Task 4; the sandbox run checks that nothing else changed: the terminal starts with no MCP socket in `$XDG_RUNTIME_DIR`, the sidebar opens, a mock `terminal/create` command still runs with its row, and closing the window leaves no `opusdm-terminal-mcp-*` file.
- [ ] **Step 3: Ask the owner** for the live check with the real Claude Code (it spends tokens): open the sidebar, ask "run `ls` and `echo $SHELL`", check: commands typed in the pane, one row each with copy/show, permission shows the command, Stop on `sleep 30` interrupts it, `Bash` absent (ask Claude to list its tools), restart works, the socket file is removed on window close. If not done, write it as NOT verified.
- [ ] **Step 4:** Update `docs/usage.md`, `CHANGES.md`, `OPTIMIZE.md`; commit `docs: the run in terminal tool of the agent`.
