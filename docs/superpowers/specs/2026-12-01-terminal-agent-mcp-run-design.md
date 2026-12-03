# Terminal agent: commands run in the owner's shell (MCP "run in terminal")

Date: 2026-12-01. Branch: `terminal-ai`. Status: approved by the owner
(2026-12-01: approach A, no background, MCP only when the sidebar opens,
adapter permission options untouched, automatic fallback when the helper
does not start).

## Intent and why

The agent sidebar of `opusdm-terminal` was built so that the commands of the
agent run in the owner's visible shell: the owner sees them typed, sees the
output, can stop them, and the shell state (directory, variables, venv)
is the one the owner works in. The ACP `terminal/create` path does exactly
that, but on 2026-11-30 we found that the real servers never call it:
`claude-agent-acp` (0.73.0 / 0.113.0) and `pi-acp` (0.0.34 / 0.0.35) run
their commands in their own hidden process. Only our mock server used
`terminal/create`.

This change makes Claude Code run its commands through a tool we provide,
so they really run in the owner's shell.

## Goals

- With the Claude Code server, every shell command of the agent runs in the
  target terminal of the window (the same pane `terminal/create` picks
  today), typed at a free prompt, with output and exit code sent back to the
  agent.
- Claude Code's own `Bash` tool is disabled, so it cannot fall back to the
  hidden process.
- Nothing is opened, bound or spawned at terminal startup. The MCP socket
  exists only while an agent session runs (from the opening of the sidebar).

## Non-goals

- pi: `pi-acp` stores `mcpServers` and never uses them (checked in
  `pi-acp/dist/index.js`, `mcpCapabilities: {http: false, sse: false}`). Its
  commands keep running in its own process. No change for pi.
- Custom servers: unchanged (no MCP server sent, no tool disabled).
- Background commands. The owner said (2026-12-01): a command that does not
  end may hold the prompt of its pane; no background mode is wanted. A long
  command waits until it ends or the owner stops it; the agent's next
  commands on that pane queue behind it (as `terminal/create` does today).

## Anti-goals (a failure even if it "works")

- Any extra cost at terminal startup (no socket, no thread, no file before
  the sidebar opens a session).
- A silent dead end: if the tool cannot be offered, Claude must not be left
  without any way to run commands while the log is empty.
- Two runners: the MCP tool must reuse the existing run path
  (`Session::_create`, `exec::Bridge::run`, slots, command rows, Ctrl+C),
  not a second executor.
- Unstable protocol parts (`"type": "acp"` MCP-over-ACP, HTTP negotiation).

## Constraints found in the code

- `agent::session::start` (`crates/terminal/src/agent/session.rs:399`) starts
  the session only when the sidebar opens; `Shared::bridge`
  (`shared.rs:163`) binds the done socket lazily, at the first command.
- `claude-agent-acp` 0.113 advertises `mcpCapabilities {http, sse, acp}` and
  accepts a server without `type` as stdio (`dist/mcp-servers.js`). Stdio is
  the transport every ACP agent must support.
- The client's `_meta.claudeCode.options.disallowedTools` is merged into the
  SDK options (`dist/v1/acp-agent.js:8154`).
- MCP tools are named `mcp__<server>__<tool>` in Claude Code; the adapter
  reports their tool calls like any other (`dist/tool-calls/renderer.js`).
- `main.rs` already handles a helper mode (`--agent-done`) before GTK
  starts; a second helper mode costs nothing to the normal startup.
- Project rules (`CLAUDE.md`): lifetime/ownership changes need the owner
  of each object written in the commit body, failed `Weak::upgrade` and every
  early failure return must `err_log!`, one risky change per commit, real
  checks before saying "done".

## Approaches considered

- **A. stdio helper (picked by the owner).** Claude Code spawns
  `opusdm-terminal --agent-mcp <socket>`; the helper speaks MCP on
  stdin/stdout and forwards each call to the terminal process over a private
  Unix socket. Stable transport, no network port, same binary. Cost: one
  extra process per session and a small socket protocol.
- B. HTTP MCP server on 127.0.0.1 inside the terminal, with a token. No
  extra process, but a new HTTP dependency, a port visible to every local
  user, and the Claude Code HTTP negotiation the adapter itself warns about
  (`server/discover`, server listed as failed under some flags).
- C. MCP over ACP (`"type": "acp"`). No socket, no process, but marked
  unstable in both the Rust crate (`unstable_mcp_over_acp`) and the adapter,
  which turns it into HTTP anyway (same risk as B).

The owner picked A (2026-12-01).

## Design

### Pieces

1. **MCP listener** (new module, e.g. `agent/mcp.rs`): a Unix socket bound
   when a Claude Code session starts, owned by that session, removed when the
   session ends (restart, server change, window close). Path under
   `$XDG_RUNTIME_DIR`, `opusdm-terminal-mcp-<pid>-<n>.sock` (`n` grows per
   session of the process), mode 0600, same checks as the done socket
   (`done.rs`: path length, stale file replace; neither socket checks the peer
   uid: protection is mode 0600, the 0700 runtime directory and the token). A random token per
   session is required in every request, so a helper of an old session cannot
   run commands in a new one.
2. **Helper mode** `opusdm-terminal --agent-mcp <socket>` (token in the
   environment variable `OPUSDM_AGENT_MCP_TOKEN`, not in argv, so `ps` does
   not show it): handled in `main.rs` next to `--agent-done`, no GTK. It
   speaks MCP JSON-RPC over newline-delimited stdio, hand-written with
   `serde_json` (no new dependency): `initialize`,
   `notifications/initialized`, `ping`, `tools/list`, `tools/call`,
   `notifications/cancelled`; any other request gets "method not found".
   It exits when stdin closes.
3. **The tool** `run_in_terminal`, input `{ "command": string }`. Its
   description tells the model: the command is typed in the user's visible
   interactive shell, in that shell's current directory, the call returns
   when the command ends with its output and exit code, nothing runs in the
   background, a command that never ends holds the call until the user stops
   it.
4. **Session wiring** (`agent/client.rs`, `agent/session.rs`):
   - For `AgentServer::ClaudeCode` only, `session/new` carries
     `mcpServers: [{ name: "opusdm-terminal", command: <current exe>,
     args: ["--agent-mcp", <socket>], env: [OPUSDM_AGENT_MCP_TOKEN] }]` and
     `_meta.claudeCode.options.disallowedTools: ["Bash"]`, next to the
     existing `_meta.systemPrompt.append`.
   - `WORK_DIR_RULE` (or the Claude append) gains one sentence: run shell
     commands only with `run_in_terminal`.
   - A call arriving on the socket goes to the GTK main loop (async channel,
     like the done socket) and runs through the same path as
     `terminal/create`: `exec::check_command`, `sidebar.target_terminal()`,
     a slot, the command row with copy/show, phases, `bridge.run`. The
     result goes back on the same connection as one JSON line
     `{output, truncated, exit_code, capturable}` or `{error}`.
   - Output cap: the same cap the run path already applies (the
     `RunResult` lines); the helper returns it as MCP text content with a last
     line `exit code: N` (and a note when truncated or not capturable).
     A non-zero exit code is a normal result, not `isError`; `isError` is for
     refusals and failures (bad command, no terminal, session gone).
5. **Cancel.** When Claude Code cancels the call (the owner pressed Stop,
   or `notifications/cancelled`), the helper closes the socket connection;
   the terminal sees the closed connection and sends Ctrl+C to that command
   (same as `terminal/release` of a running slot today), and logs it.

### Permissions (owner decision, 2026-12-01)

Every `run_in_terminal` call keeps going through the ACP permission request
of the adapter, shown in the sidebar, with the three options the adapter
offers left untouched ("Yes", "Yes, and don't ask again", "No"). The owner
knows that "don't ask again" writes a whole-tool allow rule to the project's
`.claude/settings.local.json` (`dist/permissions/effects.js`), which also
bypasses the owner's `Bash(...)` rules of Claude Code; `exec::check_command`
still applies on our side. The permission row must show the command text
(from the tool call's `rawInput.command` when the title does not carry it),
so the owner always sees what is approved.

### Helper handshake and automatic fallback (owner decision, 2026-12-01)

The adapter does not tell the client when Claude Code fails to start an MCP
server (v1 path; `mcpStartupFailures` exists only in `dist/v2/reports.js`).
So the helper sends a `hello` (with the token) on the socket after it has
answered the engine's first `tools/list` (only then is the tool known to be
accepted; a hello at start-up would only prove the helper started, and a
rejected server would never fall back). It sends it once; a failed hello is
logged and every later call answers `isError`. The real engine asks for the
list within milliseconds of `session/new`. If no valid `hello` arrives within a few seconds
(constant `HELLO_TIMEOUT`, 15 s) of the moment Claude Code is expected to start its MCP
servers, the terminal:

1. `err_log!`s it and shows an error row in the sidebar ("the run in
   terminal tool did not start: commands run in the agent's own process");
2. restarts the session once WITHOUT `mcpServers` and WITHOUT
   `disallowedTools` (today's behaviour), for the rest of that sidebar
   session (a later manual Restart or server change tries MCP again).

Builder must verify on the real adapter WHEN Claude Code spawns the stdio
server (at `session/new`, or only at the first prompt) and start the wait
there; a wait that fires before the spawn would turn MCP off for nothing. If
the spawn happens only at the first prompt, the fallback restart loses that
first prompt: then the prompt must be re-sent after the restart, or the
fallback must happen before it is sent (builder's call, written in the plan).
This is a lifetime change (a timer and a client-driven restart): its own
commit, with the ownership note required by CLAUDE.md.

### Failure paths (none silent)

- The listener cannot bind (no `XDG_RUNTIME_DIR`, path too long, bind error):
  `err_log!`, an error row in the sidebar ("commands run in the agent's own
  process"), and `session/new` is sent WITHOUT `mcpServers` and WITHOUT
  `disallowedTools`, i.e. today's behaviour. Claude is never left with no way
  to run commands because of us.
- The helper cannot connect (session gone, wrong token): it returns an MCP
  error result with the reason and writes it to stderr; the terminal side logs
  refused connections with `err_log!`.
- Claude Code fails to start the helper (exec failure, a binary replaced by
  `live-update.sh`, an old terminal with a new helper): caught by the missing
  `hello`, see "Helper handshake and automatic fallback".
- The connection closes while a command runs: Ctrl+C plus `err_log!` /
  `debug_log!` as above.

### Ownership (rule 2 of CLAUDE.md)

- The listener (socket file plus accept thread) is owned by the client
  session (`_spawn_session` / `SessionEnv` or `AgentHandle`) for the whole
  life of that session; restart and drop stop the thread and remove the file,
  like `DoneListener`.
- Calls reach the GTK `Session` through a channel whose receiver loop holds a
  `Weak<Session>`; a failed upgrade answers the call with an error and
  `err_log!`s it (it never just returns).
- The `Session` itself stays owned by the window, as today; this change adds
  no new owner of the window or of the sidebar.

### The sidebar

Claude Code reports its own tool call for `mcp__opusdm-terminal__run_in_terminal`
and our run path makes its own command row. The owner must not see two rows
for one command. Builder's call how to fold them (for example: hide the
server's row for that tool name, or attach our run to it), as long as the one
row left shows the command, its phases, the copy/show buttons and the result.

## Startup speed

Nothing in this design runs before the sidebar starts a session: no socket,
no thread, no env lookup. The helper mode is a branch in `main.rs` before
GTK, like `--agent-done`; the normal path only parses one more flag.

## Tests and checks

- Unit: MCP message handling of the helper (initialize, tools/list,
  tools/call, unknown method, cancelled, stdin closed); socket protocol (good
  token, bad token, closed connection = cancel); `session/new` request for
  Claude Code contains `mcpServers` and `disallowedTools`, and for pi / custom
  contains neither; bind failure falls back to no `mcpServers` and no
  `disallowedTools`.
- Mock server: extend the mock ACP server to start the stdio MCP server it is
  given and call `run_in_terminal`, in the private Xephyr.
- Live, with the real `claude-agent-acp`: a command shows up typed in the
  pane, its output and exit code reach Claude, Stop interrupts a long one,
  Claude no longer has `Bash`, terminal startup time unchanged (measure before
  and after). What cannot be checked is written in `CHANGES.md`.

## Left to the builder

- Module split, names, the exact JSON line format on the socket.
- How the two tool rows are folded (see "The sidebar").
- Whether to also disallow `BashOutput` / `KillShell` (useless without
  `Bash`).
- MCP protocol version string to answer in `initialize` (take what Claude
  Code sends, within what the helper supports).
