//! Mock ACP agent used by the tests of `agent::client`. It serves ACP over
//! stdio, answers `initialize` and `session/new`, and on every prompt streams
//! a text chunk and runs a scripted behaviour chosen by the prompt text:
//!
//! - `permission`: reports tool call `tool-1`, asks for permission (options
//!   `allow` allow-once, `always` allow-always, `reject` reject-once), then marks
//!   the tool completed (allowed) or failed (rejected or cancelled); a
//!   cancelled request ends the turn with the `Cancelled` stop reason.
//! - `terminal <command> [args...]`: creates a terminal (words after the
//!   command go in `args`), waits for its exit, reads its output, releases it
//!   and streams `exit <code>: <output>`.
//! - `terminal-line <shell line>`: the same with the whole line as `command`.
//! - `terminal-file <path>`: the same with the whole content of the file as
//!   `command` (newlines, tabs, quotes, any size; for the command rows).
//! - `claude-bash <shell line>` / `claude-bash-file <path>` / `claude-bash-slow`
//!   (3 s between steps): the shell tool call as claude-agent-acp 0.113.0 sends
//!   it (`Terminal`, execute, empty rawInput; then an update with the command
//!   as title and rawInput and NO kind; then completed). `claude-bash-v73` is
//!   the 0.73.0 shape (one call with kind, title and rawInput).
//! - `pi-bash <shell line>` / `pi-bash-file <path>` / `pi-bash-slow`: as pi-acp
//!   0.0.34 sends it (no rawInput; title `bash`, a half-streamed title, the full
//!   title, completed). Nothing runs: the real servers use their own process.
//! - `read-file <path>`: a `read` tool call (not a command) titled `Read <path>`.
//! - `read <path>` / `write <path>`: asks the client to read or write the file
//!   and streams `read: <content>`, `written` or `refused: <error>`.
//! - `slow`: streams `slow` and waits for `session/cancel`, then ends the turn
//!   with `Cancelled`.
//! - `exit`: writes a line on stderr and exits with code 3.
//! - `run <shell line>`: like a real agent running bash: reports a tool call,
//!   asks for permission (same options as `permission`), and when allowed
//!   runs the line as `terminal-line` does and streams `exit <code>:
//!   <output>`; when not, streams `denied`.
//! - `run-kill <shell line>`: creates a terminal, waits 1.5 s, kills it, then
//!   waits for its exit, reads the output, releases it and streams the result.
//! - `peek <shell line>`: creates a terminal, reads its output at once (before
//!   the end), then waits, reads again, releases it and streams both.
//! - `stream <n>`: streams `n` small chunks (`w1 w2 ...`), then ends the turn.
//! - `think`: streams a thought chunk, then a text chunk.
//! - `hang`: streams `hanging` and never ends the turn, not even on cancel.
//! - `bad nul|esc|cr`: asks for a terminal running a command with an
//!   embedded NUL, a bracketed-paste end (`ESC [ 201 ~`) or a carriage
//!   return, and streams how it went.
//! - `say-nul`: streams text, a thought and a tool call title holding a NUL
//!   and an ESC.
//! - `kill-at <ms> <shell line>`: creates a terminal, waits `ms`, sends kill
//!   and release for it (without waiting for its end) and streams `kill-at
//!   done`.
//! - `markdown [port]`: streams [`markdown_sample`] in one chunk: every
//!   Markdown feature the sidebar renders plus hostile input (a remote
//!   picture at `http://127.0.0.1:<port>/pwned.png`, default port
//!   `MARKDOWN_IMAGE_PORT`, raw HTML, `javascript:`, `file:` and
//!   `mailto:?attach=` links, an unterminated code fence, a 5000 character
//!   word, a wide table, deeply nested lists).
//! - `stream-markdown [port]`: the same text in `MARKDOWN_CHUNK_CHARS`
//!   character chunks with a `MARKDOWN_CHUNK_PAUSE_MS` pause every
//!   `MARKDOWN_CHUNKS_PER_PAUSE` chunks.
//! - `stream-big [kib]`: streams about `kib` KiB (default
//!   `BIG_DEFAULT_KIB`) of Markdown in `BIG_CHUNK_CHARS` character chunks,
//!   ending with the line `BIG-END`.
//! - `echo-prompt ...`: streams `prompt{{{<the whole prompt text>}}}`, the
//!   text exactly as received (with the OpusDM context blocks).
//! - `show-meta`: streams `meta: <json>`, the `_meta` received in
//!   `session/new` (`null` when there was none).
//! - `terminal-then-read <path> <shell line>`: runs the line as
//!   `terminal-line` does, then, in the same turn, reads `<path>` as `read`
//!   does (to see the file root follow a `cd` of the agent's own command).
//! - `fail`: answers the prompt with an error (no text, no turn end).
//! - `config-update <model>`: switches the model as if it changed outside
//!   the client (a `/model` command, a refusal fallback) and sends a
//!   `config_option_update` with every option, as claude-agent-acp does in
//!   `updateConfigOption` (pi-acp sends a `current_mode_update` first), then
//!   streams `config updated` (needs `--config`).
//! - `show-session-new`: streams `session-new: <json>`, the whole params of
//!   the `session/new` received (`mcpServers`, `_meta`, ...).
//! - `mcp-run <command>`: calls the `run_in_terminal` tool of the MCP server
//!   started at `session/new` and streams `mcp: <result text>` (`mcp error:
//!   <text>` for an `isError` result, `mcp rpc error: <error>` for a JSON-RPC
//!   error, `no mcp client` without a server).
//! - `mcp-run2 <a> ;; <b>`: two calls at once; streams `mcp <command>:
//!   <result text>` for each, in the order they end.
//! - `mcp-cancel <command>`: sends a call, waits `MCP_CANCEL_AFTER_MS`, sends
//!   `notifications/cancelled` for it, then streams `mcp cancelled: no
//!   answer, as MCP says` (a cancelled request is not answered).
//! - anything else: streams `echo: <text>` and ends the turn.
//!
//! The behaviour is chosen from the prompt text after the context blocks
//! OpusDM prepends (the `[OpusDM rules]` block and the `Active shell
//! directory:` line, see `agent::guard`); `echo:` echoes that text too.
//!
//! When the environment variable `MOCK_ACP_PROMPT_LOG` names a file, every
//! prompt received is appended to it as one JSON string per line (exact
//! text, for the real checks).
//!
//! Arguments: `--exit-at-start` writes a line on stderr and exits with code 2
//! before reading anything; `--linger` starts a `sleep` child (same process
//! group) and keeps running after the client closed stdin, so only a kill
//! ends it; other arguments are ignored (tests use them to tag the process).
//!
//! MCP client: when `session/new` carries a stdio entry in `mcpServers`, the
//! mock starts it (command, args, env) before answering, as Claude Code
//! does, and runs the MCP handshake as a client (`initialize`,
//! `notifications/initialized`, `tools/list`). `--mcp-ignore` leaves the
//! entry unused (no process, so no hello reaches the terminal).
//!
//! Config options (model and effort), off unless asked:
//!
//! - `--config claude|claude-073|pi|grouped` advertises `configOptions` in
//!   `session/new` in the shape of claude-agent-acp 0.113.0 (`model`,
//!   `effort`, Fast mode with category `speed`, `mode`), of 0.73.0 (`mode`
//!   first, Fast mode with category `model_config`), of pi-acp 0.0.35
//!   (`model` with `provider/id` values, `thought_level`), or with grouped
//!   model choices (a shape no real server was seen to send). The model ids,
//!   names and descriptions are examples: the real lists come from the
//!   account. `--config-from <file>` reads the shape from the first word of
//!   `<file>` at start (so a Restart can change it), else uses `--config`.
//! - `session/set_config_option` answers with every option, as both servers
//!   do; pi first sends `current_mode_update` and `config_option_update`. An
//!   unknown option or value is refused with the server's error (code and
//!   text); claude also rebuilds the effort option on a model switch (no
//!   effort for `haiku`, as for a real model without effort levels).
//! - `--refuse <value>` refuses to set `<value>` with an internal error, like
//!   a failed model switch of Claude Code.
//! - `--start-delay-ms <n>` answers `session/new` after `n` ms;
//!   `--set-delay-ms <n>` answers each `session/set_config_option` after
//!   `n` ms.
//! - When `MOCK_ACP_CONFIG_LOG` names a file, every `session/set_config_option`
//!   received is appended to it as `set <configId> <value>`.

use agent_client_protocol::schema::v1::{
    AgentCapabilities, CancelNotification, ConfigOptionUpdate, ContentBlock, ContentChunk, CreateTerminalRequest, CurrentModeUpdate, InitializeRequest, InitializeResponse,
    KillTerminalRequest, NewSessionRequest, NewSessionResponse, PermissionOption, PermissionOptionKind, PromptRequest, PromptResponse, ReadTextFileRequest,
    ReleaseTerminalRequest, RequestPermissionOutcome, RequestPermissionRequest, SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectGroup,
    SessionConfigSelectOption, SessionId, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StopReason,
    TerminalOutputRequest, TextContent, ToolCall, ToolCallStatus, ToolCallUpdate, ToolKind, ToolCallUpdateFields, WaitForTerminalExitRequest,
    WriteTextFileRequest,
};
use agent_client_protocol::schema::v1::McpServer;
use agent_client_protocol::{Agent, ConnectionTo, Client, Result, Stdio};
use std::io::{BufRead, Write};
use std::sync::Arc;

/// Name of the tool the MCP helper of the terminal offers.
const MCP_TOOL: &str = "run_in_terminal";
/// MCP protocol version the mock client asks for.
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
/// How long `mcp-cancel` lets the call run before cancelling it.
const MCP_CANCEL_AFTER_MS: u64 = 300;
/// Separator of the two commands of `mcp-run2`.
const MCP_RUN2_SEPARATOR: &str = " ;; ";

/// The params of the last `session/new`, as JSON text, for `show-session-new`.
static SESSION_NEW: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The MCP client of the session, once its server answered the handshake.
static MCP: std::sync::Mutex<Option<Arc<McpClient>>> = std::sync::Mutex::new(None);

/// A minimal MCP client over the stdio of a server process.
struct McpClient {
    /// The server's stdin (one JSON line per message).
    stdin: std::sync::Mutex<std::process::ChildStdin>,
    /// Requests waiting for their answer, by id.
    pending: std::sync::Mutex<std::collections::HashMap<u64, async_channel::Sender<serde_json::Value>>>,
    /// Id of the next request.
    next_id: std::sync::atomic::AtomicU64,
    /// The server process (kept, never waited for: the group kill ends it).
    _child: std::process::Child,
}

impl McpClient {
    /// Starts the server of `entry` and a reader thread for its answers.
    fn start(command: &std::path::Path, args: &[String], env: &[(String, String)]) -> std::result::Result<Arc<McpClient>, String> {
        let mut child = std::process::Command::new(command)
            .args(args)
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .map_err(|err| format!("cannot start the MCP server {}: {err}", command.display()))?;
        let stdin = child.stdin.take().ok_or("no stdin for the MCP server")?;
        let stdout = child.stdout.take().ok_or("no stdout for the MCP server")?;
        let client = Arc::new(McpClient { stdin: std::sync::Mutex::new(stdin), pending: Default::default(), next_id: std::sync::atomic::AtomicU64::new(1), _child: child });
        let reader = client.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(message) = serde_json::from_str::<serde_json::Value>(&line) else {
                    eprintln!("mock agent: bad MCP line: {line}");
                    continue;
                };
                let Some(id) = message.get("id").and_then(serde_json::Value::as_u64) else { continue };
                let waiter = reader.pending.lock().ok().and_then(|mut pending| pending.remove(&id));
                if let Some(waiter) = waiter { let _ = waiter.try_send(message); }
            }
            eprintln!("mock agent: the MCP server closed its output");
        });
        Ok(client)
    }

    /// Writes `message` as one line.
    fn send(&self, message: &serde_json::Value) -> std::result::Result<(), String> {
        let mut stdin = self.stdin.lock().map_err(|_| "poisoned MCP stdin")?;
        stdin.write_all(format!("{message}\n").as_bytes()).and_then(|()| stdin.flush()).map_err(|err| format!("cannot write to the MCP server: {err}"))
    }

    /// Sends request `method` and returns its id and the receiver of its answer.
    fn request(&self, method: &str, params: serde_json::Value) -> std::result::Result<(u64, async_channel::Receiver<serde_json::Value>), String> {
        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = async_channel::bounded(1);
        self.pending.lock().map_err(|_| "poisoned MCP table")?.insert(id, tx);
        self.send(&serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        Ok((id, rx))
    }

    /// The MCP handshake: `initialize`, `notifications/initialized`, `tools/list`.
    fn handshake(&self) -> std::result::Result<(), String> {
        let params = serde_json::json!({ "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {}, "clientInfo": { "name": "mock-acp-agent", "version": "1" } });
        let (_, answer) = self.request("initialize", params)?;
        answer.recv_blocking().map_err(|_| "no answer to initialize")?;
        self.send(&serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;
        let (_, answer) = self.request("tools/list", serde_json::json!({}))?;
        let tools = answer.recv_blocking().map_err(|_| "no answer to tools/list")?;
        let listed = tools.pointer("/result/tools").and_then(serde_json::Value::as_array).is_some_and(|tools| tools.iter().any(|t| t["name"] == MCP_TOOL));
        if !listed { return Err(format!("the MCP server does not list {MCP_TOOL}: {tools}")); }
        Ok(())
    }

    /// Calls the tool with `command`; returns the request id and the answer receiver.
    fn call(&self, command: &str) -> std::result::Result<(u64, async_channel::Receiver<serde_json::Value>), String> {
        self.request("tools/call", serde_json::json!({ "name": MCP_TOOL, "arguments": { "command": command } }))
    }
}

/// The text the mock streams for the answer of a `tools/call`.
fn mcp_answer_text(answer: &serde_json::Value) -> String {
    if let Some(error) = answer.get("error") { return format!("rpc error: {error}"); }
    let text = answer.pointer("/result/content/0/text").and_then(serde_json::Value::as_str).unwrap_or("<no text>");
    if answer.pointer("/result/isError") == Some(&serde_json::Value::Bool(true)) { return format!("error: {text}"); }
    text.to_string()
}

/// The MCP client of the session, if any.
fn mcp_client() -> Option<Arc<McpClient>> {
    MCP.lock().ok().and_then(|client| client.clone())
}

/// Starts the first stdio MCP server of `servers` (unless `--mcp-ignore`)
/// and runs the handshake; returns a receiver that closes when it is done,
/// `None` when nothing was started. Runs on a thread of its own, so the
/// connection is not blocked.
fn start_mcp(servers: &[McpServer]) -> Option<async_channel::Receiver<()>> {
    if std::env::args().any(|arg| arg == "--mcp-ignore") { return None; }
    let stdio = servers.iter().find_map(|server| match server { McpServer::Stdio(stdio) => Some(stdio.clone()), _ => None })?;
    let (done_tx, done) = async_channel::bounded::<()>(1);
    std::thread::spawn(move || {
        let env: Vec<(String, String)> = stdio.env.iter().map(|var| (var.name.clone(), var.value.clone())).collect();
        let started = McpClient::start(&stdio.command, &stdio.args, &env).and_then(|client| client.handshake().map(|()| client));
        match started {
            Ok(client) => match MCP.lock() {
                Ok(mut slot) => *slot = Some(client),
                Err(_) => eprintln!("mock agent: cannot store the MCP client"),
            },
            Err(err) => eprintln!("mock agent: MCP start failed: {err}"),
        }
        drop(done_tx);
    });
    Some(done)
}

/// The `mcp-run`, `mcp-run2` and `mcp-cancel` behaviours.
async fn mcp_prompt(connection: &ConnectionTo<Client>, session_id: &SessionId, verb: &str, line: &str) -> Result<()> {
    let Some(client) = mcp_client() else { return say(connection, session_id, "no mcp client") };
    let commands: Vec<&str> = if verb == "mcp-run2" { line.split(MCP_RUN2_SEPARATOR).collect() } else { vec![line] };
    let mut calls = Vec::new();
    for command in &commands {
        match client.call(command) {
            Ok(call) => calls.push((command.to_string(), call)),
            Err(err) => return say(connection, session_id, &format!("mcp call failed: {err}")),
        }
    }
    if verb == "mcp-cancel" {
        pause(MCP_CANCEL_AFTER_MS).await;
        let id = calls[0].1 .0;
        if let Err(err) = client.send(&serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": id, "reason": "mock cancel" } })) {
            return say(connection, session_id, &format!("mcp cancel failed: {err}"));
        }
        // MCP: a cancelled request is not answered, so do not wait for it.
        return say(connection, session_id, "mcp cancelled: no answer, as MCP says");
    }
    let mut waits: futures::stream::FuturesUnordered<_> = calls.into_iter().map(|(command, (_, answer))| async move { (command, answer.recv().await) }).collect();
    while let Some((command, answer)) = futures::StreamExt::next(&mut waits).await {
        let text = match answer {
            Ok(answer) => mcp_answer_text(&answer),
            Err(_) => "the MCP server never answered".to_string(),
        };
        let shown = match verb {
            "mcp-run2" => format!("mcp {command}: {text}"),
                        _ => format!("mcp: {text}"),
        };
        say(connection, session_id, &shown)?;
    }
    Ok(())
}

/// Exit code of `--exit-at-start`.
const START_FAILURE_CODE: i32 = 2;
/// Exit code of the `exit` prompt.
const DIE_CODE: i32 = 3;
/// How long a `--linger` mock and its child stay alive without a kill.
const LINGER_SECONDS: u64 = 300;
/// Id of the tool call of the `permission` prompt.
const TOOL_ID: &str = "tool-1";
/// How long `run-kill` lets the command run before the kill.
const KILL_AFTER_MS: u64 = 1500;
/// How long `hang` waits (never in practice).
const HANG_SECONDS: u64 = 3600;

/// Port of the remote picture of `markdown` when none is given.
const MARKDOWN_IMAGE_PORT: u16 = 47321;
/// Characters per chunk of `stream-markdown`.
const MARKDOWN_CHUNK_CHARS: usize = 7;
/// Chunks of `stream-markdown` between two pauses.
const MARKDOWN_CHUNKS_PER_PAUSE: usize = 20;
/// Length of a pause of `stream-markdown`, in milliseconds.
const MARKDOWN_CHUNK_PAUSE_MS: u64 = 15;
/// Size of `stream-big` when none is given, in KiB.
const BIG_DEFAULT_KIB: usize = 1500;
/// Characters per chunk of `stream-big`.
const BIG_CHUNK_CHARS: usize = 400;
/// Length of the unbroken word of `markdown`.
const LONG_WORD_CHARS: usize = 5000;

/// First line of the rule block of `agent::guard`.
const RULE_BLOCK_START: &str = "[OpusDM rules]";
/// Last line of the rule block of `agent::guard`, followed by a blank line.
const RULE_BLOCK_END: &str = "[/OpusDM rules]\n\n";
/// Start of the directory line of `agent::guard`.
const DIR_NOTE_PREFIX: &str = "Active shell directory: ";

/// Environment variable naming the file the prompts are logged to.
const PROMPT_LOG_VAR: &str = "MOCK_ACP_PROMPT_LOG";

/// The `_meta` of `session/new`, as JSON text, for `show-meta`.
static SESSION_META: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Environment variable naming the file the config changes are logged to.
const CONFIG_LOG_VAR: &str = "MOCK_ACP_CONFIG_LOG";

/// JSON-RPC code of invalid params.
const INVALID_PARAMS: i32 = -32602;
/// JSON-RPC code of an internal error.
const INTERNAL_ERROR: i32 = -32603;

/// The models of the Claude shapes: value, name, description, effort support.
const CLAUDE_MODELS: [(&str, &str, &str, bool); 4] = [
    ("default", "Default (recommended)", "Opus · Most capable for complex work", true),
    ("opus", "Opus", "Opus · Most capable for complex work", true),
    ("sonnet", "Sonnet", "Sonnet · Best for everyday tasks", true),
    ("haiku", "Haiku", "Haiku · Fastest for quick answers", false),
];
/// The effort levels of a Claude model with effort support, lowest first.
const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// The permission modes of the Claude shapes (category `mode`, ignored by the client).
const CLAUDE_MODES: [(&str, &str); 4] = [("default", "Default"), ("acceptEdits", "Accept Edits"), ("plan", "Plan Mode"), ("bypassPermissions", "Bypass Permissions")];
/// The models of the pi shape: `provider/id` and `provider/name`.
const PI_MODELS: [(&str, &str); 3] = [
    ("anthropic/claude-sonnet-4-5", "anthropic/Claude Sonnet 4.5"),
    ("anthropic/claude-opus-4-1", "anthropic/Claude Opus 4.1"),
    ("openai/gpt-5", "openai/GPT-5"),
];
/// The thinking levels of the pi shape.
const PI_LEVELS: [&str; 5] = ["off", "minimal", "low", "medium", "high"];
/// A group of model choices: group id, group name, `(value, name)` choices.
type ModelGroup = (&'static str, &'static str, &'static [(&'static str, &'static str)]);
/// The grouped models of the `grouped` shape.
const GROUPED_MODELS: [ModelGroup; 2] = [
    ("anthropic", "Anthropic", &[("anthropic/opus", "Opus"), ("anthropic/sonnet", "Sonnet")]),
    ("openai", "OpenAI", &[("openai/gpt-5", "GPT-5")]),
];

/// Which server's `configOptions` the mock imitates.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    /// claude-agent-acp 0.113.0.
    Claude113,
    /// claude-agent-acp 0.73.0.
    Claude73,
    /// pi-acp 0.0.35.
    Pi,
    /// Grouped model choices (not seen from a real server).
    Grouped,
}

impl Shape {
    /// The shape named `name`.
    fn from_name(name: &str) -> Option<Shape> {
        match name.trim() {
            "claude" => Some(Shape::Claude113),
            "claude-073" => Some(Shape::Claude73),
            "pi" => Some(Shape::Pi),
            "grouped" => Some(Shape::Grouped),
            _ => None,
        }
    }

    /// True for the two Claude shapes.
    fn is_claude(self) -> bool {
        matches!(self, Shape::Claude113 | Shape::Claude73)
    }
}

/// The config state of the session.
struct ConfigState {
    shape: Shape,
    model: String,
    /// The effort (Claude) or thinking level (pi, grouped).
    effort: String,
    mode: String,
    fast: String,
}

impl ConfigState {
    /// The state a new session starts with.
    fn new(shape: Shape) -> ConfigState {
        let (model, effort) = match shape {
            Shape::Claude113 | Shape::Claude73 => ("default", "default"),
            Shape::Pi => (PI_MODELS[0].0, "medium"),
            Shape::Grouped => ("anthropic/sonnet", "medium"),
        };
        ConfigState { shape, model: model.into(), effort: effort.into(), mode: "default".into(), fast: "off".into() }
    }

    /// True when the current Claude model has effort levels.
    fn claude_model_has_effort(&self) -> bool {
        CLAUDE_MODELS.iter().any(|(value, _, _, effort)| *value == self.model && *effort)
    }

    /// Every option, in the order and shape of the imitated server.
    fn options(&self) -> Vec<SessionConfigOption> {
        let select = |id: &str, name: &str, description: Option<&str>, category: SessionConfigOptionCategory, current: &str, choices: Vec<SessionConfigSelectOption>| {
            SessionConfigOption::select(id.to_string(), name.to_string(), current.to_string(), choices).description(description.map(String::from)).category(category)
        };
        let plain = |values: &[(&str, &str)]| -> Vec<SessionConfigSelectOption> { values.iter().map(|(v, n)| SessionConfigSelectOption::new(v.to_string(), n.to_string())).collect() };
        match self.shape {
            Shape::Claude113 | Shape::Claude73 => {
                let models = CLAUDE_MODELS.iter().map(|(v, n, d, _)| SessionConfigSelectOption::new(v.to_string(), n.to_string()).description(d.to_string())).collect();
                let model = select("model", "Model", Some("AI model to use"), SessionConfigOptionCategory::Model, &self.model, models);
                let mut efforts = vec![("default".to_string(), "Default".to_string())];
                efforts.extend(CLAUDE_EFFORTS.iter().map(|level| (level.to_string(), effort_level_name(level))));
                let efforts = efforts.into_iter().map(|(v, n)| SessionConfigSelectOption::new(v, n)).collect();
                let effort = select("effort", "Effort", Some("Available effort levels for this model"), SessionConfigOptionCategory::ThoughtLevel, &self.effort, efforts);
                let fast_category = if self.shape == Shape::Claude73 { SessionConfigOptionCategory::ModelConfig } else { SessionConfigOptionCategory::Other("speed".into()) };
                let fast = select("fast", "Fast mode", Some("Faster responses on supported models"), fast_category, &self.fast, plain(&[("off", "Off"), ("on", "On")]));
                let mode = select("mode", "Mode", Some("Session permission mode"), SessionConfigOptionCategory::Mode, &self.mode, plain(&CLAUDE_MODES));
                let mut options = vec![model];
                if self.claude_model_has_effort() { options.push(effort); }
                options.push(fast);
                // 0.113.0 orders model, effort, fast, mode; 0.73.0 puts the mode first.
                if self.shape == Shape::Claude73 { options.insert(0, mode); } else { options.push(mode); }
                options
            }
            Shape::Pi => {
                let models = PI_MODELS.iter().map(|(v, n)| SessionConfigSelectOption::new(v.to_string(), n.to_string())).collect();
                let levels = PI_LEVELS.iter().map(|level| SessionConfigSelectOption::new(level.to_string(), format!("Thinking: {level}"))).collect();
                vec![
                    select("model", "Model", Some("Select the model for this session"), SessionConfigOptionCategory::Model, &self.model, models),
                    select("thought_level", "Thinking", Some("Set the reasoning effort for this session"), SessionConfigOptionCategory::ThoughtLevel, &self.effort, levels),
                ]
            }
            Shape::Grouped => {
                let groups: Vec<SessionConfigSelectGroup> = GROUPED_MODELS.iter().map(|(id, name, values)| SessionConfigSelectGroup::new(id.to_string(), name.to_string(), plain(values))).collect();
                let model = SessionConfigOption::select("model", "Model", self.model.clone(), groups).category(SessionConfigOptionCategory::Model);
                let levels = PI_LEVELS.iter().map(|level| SessionConfigSelectOption::new(level.to_string(), level.to_string())).collect();
                vec![model, select("effort", "Effort", None, SessionConfigOptionCategory::ThoughtLevel, &self.effort, levels)]
            }
        }
    }

    /// The values `config_id` offers now, `None` for an unknown option.
    fn offered(&self, config_id: &str) -> Option<Vec<String>> {
        let options = self.options();
        let option = options.iter().find(|o| o.id.to_string() == config_id)?;
        let agent_client_protocol::schema::v1::SessionConfigKind::Select(select) = &option.kind else { return Some(Vec::new()) };
        Some(match &select.options {
            agent_client_protocol::schema::v1::SessionConfigSelectOptions::Ungrouped(values) => values.iter().map(|v| v.value.to_string()).collect(),
            agent_client_protocol::schema::v1::SessionConfigSelectOptions::Grouped(groups) => groups.iter().flat_map(|g| g.options.iter().map(|v| v.value.to_string())).collect(),
            _ => Vec::new(),
        })
    }

    /// Switches the model; for Claude the effort is kept only when it is
    /// pinned (not `default`) and the new model has effort levels.
    fn switch_model(&mut self, model: &str) {
        self.model = model.to_string();
        if self.shape.is_claude() && (!self.claude_model_has_effort() || !CLAUDE_EFFORTS.contains(&self.effort.as_str())) { self.effort = "default".into(); }
    }

    /// Applies `value` to `config_id`, or the error the imitated server gives.
    fn set(&mut self, config_id: &str, value: &str) -> std::result::Result<(), agent_client_protocol::Error> {
        let shape = self.shape;
        // 0.73.0 throws plain errors, which reach the client as internal errors.
        let refuse = |message: String| agent_client_protocol::Error::new(if shape == Shape::Claude73 { INTERNAL_ERROR } else { INVALID_PARAMS }, message);
        let Some(offered) = self.offered(config_id) else { return Err(refuse(format!("Unknown config option: {config_id}"))) };
        if !offered.iter().any(|v| v == value) {
            return Err(match (shape, config_id) {
                (Shape::Claude113, "model") => refuse(format!("Invalid value for config option model: {value}. Model '{value}' not found")),
                (Shape::Pi, "model") => refuse(format!("Unknown modelId: {value}")),
                (Shape::Pi, _) => agent_client_protocol::Error::new(INTERNAL_ERROR, format!("Invalid thinking level: {value}")),
                _ => refuse(format!("Invalid value for config option {config_id}: {value}")),
            });
        }
        match config_id {
            "model" => self.switch_model(value),
            "effort" | "thought_level" => self.effort = value.to_string(),
            "mode" => self.mode = value.to_string(),
            "fast" => self.fast = value.to_string(),
            _ => {}
        }
        Ok(())
    }
}

/// The name claude-agent-acp gives an effort level (`effortLevelName`).
fn effort_level_name(level: &str) -> String {
    level.split(['_', '-']).map(|part| {
        let mut chars = part.chars();
        chars.next().map(|first| first.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
    }).collect::<Vec<_>>().join(" ")
}

/// The config state of the session, when `--config` (or `--config-from`) asked for one.
static CONFIG: std::sync::Mutex<Option<ConfigState>> = std::sync::Mutex::new(None);

/// The value `--refuse` names, if any.
static REFUSED_VALUE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The value following the argument `name`, if any.
fn arg_value(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|arg| arg == name).and_then(|index| args.get(index + 1).cloned())
}

/// The shape asked by `--config-from <file>` (first word of the file), else by `--config`.
fn configured_shape() -> Option<Shape> {
    if let Some(path) = arg_value("--config-from") {
        match std::fs::read_to_string(&path) {
            Ok(text) => return text.split_whitespace().next().and_then(Shape::from_name),
            Err(err) => eprintln!("mock agent: cannot read {path}: {err}"),
        }
    }
    arg_value("--config").and_then(|name| Shape::from_name(&name))
}

/// Appends `line` to the file of `CONFIG_LOG_VAR`, if set.
fn log_config(line: &str) {
    let Some(path) = std::env::var_os(CONFIG_LOG_VAR) else { return };
    let written = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut file| std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()));
    if let Err(err) = written { eprintln!("mock agent: cannot log the config change: {err}"); }
}

/// The options of the session now (empty without `--config`).
fn current_options() -> Vec<SessionConfigOption> {
    CONFIG.lock().map(|config| config.as_ref().map(ConfigState::options).unwrap_or_default()).unwrap_or_default()
}

/// Sends the notifications a config change of the imitated server sends:
/// pi a `current_mode_update` (its thinking level) and a
/// `config_option_update`; Claude a `config_option_update` only when
/// `external` (a change the client did not ask for).
fn notify_config(connection: &ConnectionTo<Client>, session_id: &SessionId, external: bool) -> Result<()> {
    let (shape, effort) = match CONFIG.lock() {
        Ok(config) => match config.as_ref() {
            Some(config) => (config.shape, config.effort.clone()),
            None => return Ok(()),
        },
        Err(_) => return Ok(()),
    };
    if shape == Shape::Pi {
        connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(effort))))?;
    } else if !external {
        return Ok(());
    }
    connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(current_options()))))
}

/// Counter of the tool calls of `run`, for unique ids.
static RUN_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A future that resolves after `ms` milliseconds, without blocking the
/// connection (the executor has no timers: a helper thread wakes it).
async fn pause(ms: u64) {
    let (tx, rx) = async_channel::bounded::<()>(1);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        let _ = tx.send_blocking(());
    });
    if rx.recv().await.is_err() { eprintln!("mock agent: the pause thread died"); }
}

/// Streams one thought chunk.
fn think(connection: &ConnectionTo<Client>, session_id: &SessionId, text: &str) -> Result<()> {
    let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
    connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::AgentThoughtChunk(chunk)))
}

/// Reports a status change of tool call `id`.
fn tool_update(connection: &ConnectionTo<Client>, session_id: &SessionId, id: &str, status: ToolCallStatus) -> Result<()> {
    let update = ToolCallUpdate::new(id.to_string(), ToolCallUpdateFields::new().status(status));
    connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::ToolCallUpdate(update)))
}

/// The `run` behaviour: tool call, permission, then the terminal.
async fn run_with_permission(connection: &ConnectionTo<Client>, session_id: &SessionId, line: String) -> Result<()> {
    let tool = format!("run-{}", RUN_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let title = format!("Run {line}");
    let call = ToolCall::new(tool.clone(), title.clone()).status(ToolCallStatus::Pending);
    connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::ToolCall(call)))?;
    let options = vec![
        PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
        PermissionOption::new("always", "Always allow", PermissionOptionKind::AllowAlways),
        PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
    ];
    let fields = ToolCallUpdateFields::new().title(title);
    let request = RequestPermissionRequest::new(session_id.clone(), ToolCallUpdate::new(tool.clone(), fields), options);
    let answer = connection.send_request(request).block_task().await?;
    let allowed = matches!(&answer.outcome, RequestPermissionOutcome::Selected(selected) if ["allow", "always"].contains(&selected.option_id.to_string().as_str()));
    if !allowed {
        tool_update(connection, session_id, &tool, ToolCallStatus::Failed)?;
        return say(connection, session_id, "denied");
    }
    tool_update(connection, session_id, &tool, ToolCallStatus::InProgress)?;
    run_terminal(connection, session_id, line, Vec::new()).await?;
    tool_update(connection, session_id, &tool, ToolCallStatus::Completed)
}

/// The `run-kill` behaviour.
async fn run_and_kill(connection: &ConnectionTo<Client>, session_id: &SessionId, line: String) -> Result<()> {
    let created = match connection.send_request(CreateTerminalRequest::new(session_id.clone(), line)).block_task().await {
        Ok(created) => created,
        Err(err) => return say(connection, session_id, &format!("refused: {err}")),
    };
    let id = created.terminal_id;
    pause(KILL_AFTER_MS).await;
    connection.send_request(KillTerminalRequest::new(session_id.clone(), id.clone())).block_task().await?;
    let exit = connection.send_request(WaitForTerminalExitRequest::new(session_id.clone(), id.clone())).block_task().await;
    let output = connection.send_request(TerminalOutputRequest::new(session_id.clone(), id.clone())).block_task().await;
    connection.send_request(ReleaseTerminalRequest::new(session_id.clone(), id)).block_task().await?;
    let code = match exit {
        Ok(exit) => exit.exit_status.exit_code.map_or_else(|| "none".to_string(), |code| code.to_string()),
        Err(err) => format!("error ({err})"),
    };
    let output = output.map_or_else(|err| format!("error ({err})"), |o| o.output);
    say(connection, session_id, &format!("killed, exit {code}: {output}"))
}

/// The `bad` behaviour: a terminal command the client must refuse.
async fn bad_command(connection: &ConnectionTo<Client>, session_id: &SessionId, kind: &str) -> Result<()> {
    let command = match kind {
        "nul" => "echo a\0b",
        "esc" => "\x1b[201~echo pwned",
        "cr" => "echo one\recho two",
        other => return say(connection, session_id, &format!("unknown bad kind {other}")),
    };
    match connection.send_request(CreateTerminalRequest::new(session_id.clone(), command)).block_task().await {
        Ok(created) => say(connection, session_id, &format!("ACCEPTED as {}", created.terminal_id)),
        Err(err) => say(connection, session_id, &format!("refused: {err}")),
    }
}

/// The `kill-at` behaviour.
async fn kill_at(connection: &ConnectionTo<Client>, session_id: &SessionId, ms: u64, line: String) -> Result<()> {
    let created = match connection.send_request(CreateTerminalRequest::new(session_id.clone(), line)).block_task().await {
        Ok(created) => created,
        Err(err) => return say(connection, session_id, &format!("refused: {err}")),
    };
    let id = created.terminal_id;
    pause(ms).await;
    let killed = connection.send_request(KillTerminalRequest::new(session_id.clone(), id.clone())).block_task().await;
    let released = connection.send_request(ReleaseTerminalRequest::new(session_id.clone(), id)).block_task().await;
    say(connection, session_id, &format!("kill-at done (kill ok {}, release ok {})", killed.is_ok(), released.is_ok()))
}

/// The `peek` behaviour.
async fn peek_terminal(connection: &ConnectionTo<Client>, session_id: &SessionId, line: String) -> Result<()> {
    let created = match connection.send_request(CreateTerminalRequest::new(session_id.clone(), line)).block_task().await {
        Ok(created) => created,
        Err(err) => return say(connection, session_id, &format!("refused: {err}")),
    };
    let id = created.terminal_id;
    let before = connection.send_request(TerminalOutputRequest::new(session_id.clone(), id.clone())).block_task().await?;
    let exit = connection.send_request(WaitForTerminalExitRequest::new(session_id.clone(), id.clone())).block_task().await?;
    let after = connection.send_request(TerminalOutputRequest::new(session_id.clone(), id.clone())).block_task().await?;
    connection.send_request(ReleaseTerminalRequest::new(session_id.clone(), id)).block_task().await?;
    let before_code = before.exit_status.and_then(|s| s.exit_code).map_or_else(|| "none".to_string(), |c| c.to_string());
    let code = exit.exit_status.exit_code.map_or_else(|| "none".to_string(), |code| code.to_string());
    say(connection, session_id, &format!("before: {:?} exit {before_code}; after: exit {code}: {}", before.output, after.output))
}

/// The text of the `markdown` and `stream-markdown` prompts, with the
/// remote picture on `port`. It ends with an unterminated code fence whose
/// last line is `LAST-CHUNK-END`.
fn markdown_sample(port: u16) -> String {
    let long_word = "x".repeat(LONG_WORD_CHARS);
    let wide_header: Vec<String> = (1..=30).map(|i| format!("column{i}")).collect();
    let wide_rule = vec!["---"; 30].join(" | ");
    let wide_row: Vec<String> = (1..=30).map(|i| format!("value-{i}-wide")).collect();
    format!(
        "# Heading one\n\n## Heading two\n\n### Heading three\n\n\
Some **bold**, *italic*, ~~strike~~ and `inline code` text.\n\n\
```rust\nfn main() {{\n    let answer = 42; // a comment\n    println!(\"{{answer}}\");\n}}\n```\n\n\
| Name | Value |\n| --- | ---: |\n| alpha | 1 |\n| beta | 22 |\n\n\
- item one\n  - nested two\n    - nested three\n- item four\n\n\
1. first\n2. second\n\n\
> a quoted line\n\n---\n\n\
Links: [web](https://example.org/page), [js](javascript:alert(1)), [file](file:///etc/passwd), [mail](mailto:someone@example.org), [att](mailto:someone@example.org?attach=/etc/passwd).\n\n\
Picture: ![remote picture](http://127.0.0.1:{port}/pwned.png)\n\n\
Raw HTML: <script>alert(1)</script><b>bold</b> end.\n\n\
Long word: {long_word}\n\n\
| {} |\n| {wide_rule} |\n| {} |\n\n\
- l1\n  - l2\n    - l3\n      - l4\n        - l5\n          - l6\n            - l7\n              - l8 deep\n\n\
```python\nprint(\"unterminated\")\nLAST-CHUNK-END",
        wide_header.join(" | "),
        wide_row.join(" | "),
    )
}

/// The text of `stream-big`: Markdown paragraphs, lists and code up to
/// about `kib` KiB, then `BIG-END`.
fn big_markdown(kib: usize) -> String {
    let mut text = String::new();
    let mut n = 0;
    while text.len() < kib * 1024 {
        n += 1;
        text.push_str(&format!("## Part {n}\n\nSome **bold** and *italic* words with `code` and a [link](https://example.org/{n}).\n\n- item {n}\n  - nested\n\n```rust\nlet x{n} = {n};\n```\n\n"));
    }
    text.push_str("BIG-END");
    text
}

/// Streams `text` in `MARKDOWN_CHUNK_CHARS` character chunks, pausing
/// every `MARKDOWN_CHUNKS_PER_PAUSE` chunks.
async fn stream_in_chunks(connection: &ConnectionTo<Client>, session_id: &SessionId, text: &str) -> Result<()> {
    let chars: Vec<char> = text.chars().collect();
    for (index, chunk) in chars.chunks(MARKDOWN_CHUNK_CHARS).enumerate() {
        say(connection, session_id, &chunk.iter().collect::<String>())?;
        if index % MARKDOWN_CHUNKS_PER_PAUSE == MARKDOWN_CHUNKS_PER_PAUSE - 1 { pause(MARKDOWN_CHUNK_PAUSE_MS).await; }
    }
    Ok(())
}

/// Returns the text of the first text block of a prompt.
fn prompt_text(req: &PromptRequest) -> String {
    req.prompt.iter().find_map(|block| match block {
        ContentBlock::Text(text) => Some(text.text.clone()),
        _ => None,
    }).unwrap_or_default()
}

/// The owner's text of a prompt: `text` without the rule block and the
/// directory line that OpusDM may have put in front of it.
fn strip_context(text: &str) -> &str {
    let mut rest = text;
    if rest.starts_with(RULE_BLOCK_START) {
        if let Some(end) = rest.find(RULE_BLOCK_END) { rest = &rest[end + RULE_BLOCK_END.len()..]; }
    }
    if rest.starts_with(DIR_NOTE_PREFIX) {
        if let Some(end) = rest.find("\n\n") { rest = &rest[end + 2..]; }
    }
    rest
}

/// Appends `text` as a JSON string line to the file of `PROMPT_LOG_VAR`, if set.
fn log_prompt(text: &str) {
    let Some(path) = std::env::var_os(PROMPT_LOG_VAR) else { return };
    let line = format!("{}\n", serde_json::Value::String(text.to_string()));
    let written = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut file| std::io::Write::write_all(&mut file, line.as_bytes()));
    if let Err(err) = written { eprintln!("mock agent: cannot log the prompt: {err}"); }
}

/// Streams one agent text chunk.
fn say(connection: &ConnectionTo<Client>, session_id: &SessionId, text: &str) -> Result<()> {
    let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
    connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::AgentMessageChunk(chunk)))
}

/// Reports a status change of the tool call of the `permission` prompt.
fn tool_status(connection: &ConnectionTo<Client>, session_id: &SessionId, status: ToolCallStatus) -> Result<()> {
    let update = ToolCallUpdate::new(TOOL_ID, ToolCallUpdateFields::new().status(status));
    connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::ToolCallUpdate(update)))
}

/// Characters of the option label of the `permission-long` prompt.
const LONG_OPTION_CHARS: usize = 200;

/// The `permission` behaviour (with `long_label`, the "Always allow" option
/// has a label of `LONG_OPTION_CHARS` characters without a space). Returns
/// the stop reason of the turn.
async fn ask_permission(connection: &ConnectionTo<Client>, session_id: &SessionId, long_label: bool) -> Result<StopReason> {
    let call = ToolCall::new(TOOL_ID, "Run tool").status(ToolCallStatus::Pending);
    connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::ToolCall(call)))?;
    let options = vec![
        PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
        PermissionOption::new("always", if long_label { "L".repeat(LONG_OPTION_CHARS) } else { "Always allow".to_string() }, PermissionOptionKind::AllowAlways),
        PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
    ];
    let fields = ToolCallUpdateFields::new().title("Run tool".to_string());
    let request = RequestPermissionRequest::new(session_id.clone(), ToolCallUpdate::new(TOOL_ID, fields), options);
    let answer = connection.send_request(request).block_task().await?;
    let allowed = matches!(&answer.outcome, RequestPermissionOutcome::Selected(selected) if ["allow", "always"].contains(&selected.option_id.to_string().as_str()));
    if allowed {
        tool_status(connection, session_id, ToolCallStatus::Completed)?;
        say(connection, session_id, "allowed")?;
        return Ok(StopReason::EndTurn);
    }
    tool_status(connection, session_id, ToolCallStatus::Failed)?;
    say(connection, session_id, "denied")?;
    if matches!(answer.outcome, RequestPermissionOutcome::Cancelled) { return Ok(StopReason::Cancelled); }
    Ok(StopReason::EndTurn)
}

/// The `terminal` behaviour: create, wait, read, release, report.
async fn run_terminal(connection: &ConnectionTo<Client>, session_id: &SessionId, command: String, args: Vec<String>) -> Result<()> {
    let created = connection.send_request(CreateTerminalRequest::new(session_id.clone(), command).args(args)).block_task().await;
    let created = match created {
        Ok(created) => created,
        Err(err) => return say(connection, session_id, &format!("refused: {err}")),
    };
    let id = created.terminal_id;
    // Errors after the create are reported as text, like a real agent
    // that goes on with its turn (and the client tests expect `exit`).
    let exit = match connection.send_request(WaitForTerminalExitRequest::new(session_id.clone(), id.clone())).block_task().await {
        Ok(exit) => exit,
        Err(err) => return say(connection, session_id, &format!("wait failed: {err}")),
    };
    let output = match connection.send_request(TerminalOutputRequest::new(session_id.clone(), id.clone())).block_task().await {
        Ok(output) => output,
        Err(err) => return say(connection, session_id, &format!("output failed: {err}")),
    };
    connection.send_request(ReleaseTerminalRequest::new(session_id.clone(), id)).block_task().await?;
    let code = exit.exit_status.exit_code.map_or_else(|| "none".to_string(), |code| code.to_string());
    say(connection, session_id, &format!("exit {code}: {}", output.output))
}

/// Pause between the steps of the `-slow` shell behaviours, in milliseconds.
const SLOW_PAUSE_MS: u64 = 3000;

/// The wire shapes of the shell tool calls of the real servers.
#[derive(Clone, Copy)]
enum BashShape {
    /// claude-agent-acp 0.113.0: `tool_call` {title "Terminal", kind execute,
    /// rawInput {}}, then an update {title = command, rawInput {command}} WITHOUT
    /// a kind (its field tracker drops unchanged fields), then completed.
    Claude113,
    /// claude-agent-acp 0.73.0: one `tool_call` with kind, title = command and
    /// rawInput {command}, then completed.
    Claude73,
    /// pi-acp 0.0.34: no rawInput ever; `tool_call` titled "bash", an update
    /// with a half-streamed title, an update with the full title (kind execute
    /// on each), then completed.
    Pi,
}

/// Sends one `tool_call_update` of the shell call `id`.
fn bash_update(connection: &ConnectionTo<Client>, session_id: &SessionId, id: &str, fields: ToolCallUpdateFields) -> Result<()> {
    let update = ToolCallUpdate::new(id.to_string(), fields);
    connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::ToolCallUpdate(update)))
}

/// The `claude-bash` and `pi-bash` behaviours: a shell tool call with the
/// wire shape of the real server (see [`BashShape`]), `pause_ms` between the
/// steps. Nothing runs: the real servers use their own hidden process.
async fn server_bash(connection: &ConnectionTo<Client>, session_id: &SessionId, shape: BashShape, command: &str, pause_ms: u64) -> Result<()> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let id = format!("srv-bash-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let first = match shape {
        BashShape::Claude113 => ToolCall::new(id.clone(), "Terminal").kind(ToolKind::Execute).status(ToolCallStatus::Pending).raw_input(serde_json::json!({})),
        BashShape::Claude73 => ToolCall::new(id.clone(), command.to_string()).kind(ToolKind::Execute).status(ToolCallStatus::Pending).raw_input(serde_json::json!({ "command": command })),
        BashShape::Pi => ToolCall::new(id.clone(), "bash").kind(ToolKind::Execute).status(ToolCallStatus::Pending),
    };
    connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::ToolCall(first)))?;
    pause(pause_ms).await;
    match shape {
        BashShape::Claude113 => {
            let fields = ToolCallUpdateFields::new().title(command.to_string()).raw_input(serde_json::json!({ "command": command }));
            bash_update(connection, session_id, &id, fields)?;
        }
        BashShape::Claude73 => {}
        BashShape::Pi => {
            let half: String = command.chars().take(command.chars().count() / 2).collect();
            bash_update(connection, session_id, &id, ToolCallUpdateFields::new().title(half).kind(ToolKind::Execute).status(ToolCallStatus::Pending))?;
            pause(pause_ms).await;
            bash_update(connection, session_id, &id, ToolCallUpdateFields::new().title(command.to_string()).kind(ToolKind::Execute).status(ToolCallStatus::InProgress))?;
        }
    }
    pause(pause_ms).await;
    bash_update(connection, session_id, &id, ToolCallUpdateFields::new().status(ToolCallStatus::Completed))
}

/// The command of a `*-bash` prompt: the line, or the content of the file for
/// the `-file` verbs.
fn bash_command(file: bool, rest: &[String]) -> std::result::Result<String, String> {
    if !file { return Ok(rest.join(" ")); }
    std::fs::read_to_string(rest.join(" ")).map_err(|err| format!("cannot read the command file: {err}"))
}

/// The `read` behaviour.
async fn read_file(connection: &ConnectionTo<Client>, session_id: &SessionId, path: &str) -> Result<()> {
    match connection.send_request(ReadTextFileRequest::new(session_id.clone(), path)).block_task().await {
        Ok(read) => say(connection, session_id, &format!("read: {}", read.content)),
        Err(err) => say(connection, session_id, &format!("refused: {err}")),
    }
}

/// The `write` behaviour.
async fn write_file(connection: &ConnectionTo<Client>, session_id: &SessionId, path: &str) -> Result<()> {
    match connection.send_request(WriteTextFileRequest::new(session_id.clone(), path, "written by mock")).block_task().await {
        Ok(_) => say(connection, session_id, "written"),
        Err(err) => say(connection, session_id, &format!("refused: {err}")),
    }
}

/// Runs one prompt and returns its stop reason.
async fn run_prompt(connection: ConnectionTo<Client>, req: PromptRequest, cancels: async_channel::Receiver<()>) -> Result<StopReason> {
    let session_id = req.session_id.clone();
    let full = prompt_text(&req);
    log_prompt(&full);
    let text = strip_context(&full).to_string();
    let mut words = text.split_whitespace();
    let verb = words.next().unwrap_or_default();
    let rest: Vec<String> = words.map(String::from).collect();
    match verb {
        "permission" => return ask_permission(&connection, &session_id, false).await,
        "permission-long" => return ask_permission(&connection, &session_id, true).await,
        "terminal" if !rest.is_empty() => run_terminal(&connection, &session_id, rest[0].clone(), rest[1..].to_vec()).await?,
        "terminal-line" => run_terminal(&connection, &session_id, rest.join(" "), Vec::new()).await?,
        "terminal-file" => match std::fs::read_to_string(rest.join(" ")) {
            Ok(command) => run_terminal(&connection, &session_id, command, Vec::new()).await?,
            Err(err) => say(&connection, &session_id, &format!("cannot read the command file: {err}"))?,
        },
        "claude-bash" | "claude-bash-file" | "claude-bash-v73" | "pi-bash" | "pi-bash-file" | "pi-bash-slow" | "claude-bash-slow" => {
            let shape = if verb.starts_with("pi") { BashShape::Pi } else if verb.ends_with("-v73") { BashShape::Claude73 } else { BashShape::Claude113 };
            let pause = if verb.ends_with("-slow") { SLOW_PAUSE_MS } else { 0 };
            match bash_command(verb.ends_with("-file"), &rest) {
                Ok(command) => server_bash(&connection, &session_id, shape, &command, pause).await?,
                Err(err) => say(&connection, &session_id, &err)?,
            }
        }
        "read-file" => {
            let path = rest.join(" ");
            let call = ToolCall::new(format!("srv-read-{path}"), format!("Read {path}")).kind(ToolKind::Read).status(ToolCallStatus::Completed);
            connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::ToolCall(call)))?;
        }
        "read" => read_file(&connection, &session_id, &rest.join(" ")).await?,
        "terminal-then-read" if !rest.is_empty() => {
            run_terminal(&connection, &session_id, rest[1..].join(" "), Vec::new()).await?;
            read_file(&connection, &session_id, &rest[0]).await?;
        }
        "write" => write_file(&connection, &session_id, &rest.join(" ")).await?,
        "run" => run_with_permission(&connection, &session_id, rest.join(" ")).await?,
        "run-kill" => run_and_kill(&connection, &session_id, rest.join(" ")).await?,
        "peek" => peek_terminal(&connection, &session_id, rest.join(" ")).await?,
        "stream" => {
            let count: usize = rest.first().and_then(|n| n.parse().ok()).unwrap_or(10);
            for i in 1..=count {
                say(&connection, &session_id, &format!("w{i} "))?;
            }
        }
        "stream-big" => {
            let kib = rest.first().and_then(|k| k.parse().ok()).unwrap_or(BIG_DEFAULT_KIB);
            let chars: Vec<char> = big_markdown(kib).chars().collect();
            for (index, chunk) in chars.chunks(BIG_CHUNK_CHARS).enumerate() {
                say(&connection, &session_id, &chunk.iter().collect::<String>())?;
                if index % MARKDOWN_CHUNKS_PER_PAUSE == MARKDOWN_CHUNKS_PER_PAUSE - 1 { pause(MARKDOWN_CHUNK_PAUSE_MS).await; }
            }
        }
        "markdown" | "stream-markdown" => {
            let port = rest.first().and_then(|p| p.parse().ok()).unwrap_or(MARKDOWN_IMAGE_PORT);
            let sample = markdown_sample(port);
            if verb == "markdown" { say(&connection, &session_id, &sample)?; } else { stream_in_chunks(&connection, &session_id, &sample).await?; }
        }
        "bad" => bad_command(&connection, &session_id, rest.first().map_or("", String::as_str)).await?,
        "say-nul" => {
            say(&connection, &session_id, "before\0after \x1b[31mred")?;
            think(&connection, &session_id, "thought\0with nul")?;
            let call = ToolCall::new("nul-tool", "tool\0title\x1b[2J").status(ToolCallStatus::Completed);
            connection.send_notification(SessionNotification::new(session_id.clone(), SessionUpdate::ToolCall(call)))?;
        }
        "kill-at" => {
            let ms = rest.first().and_then(|n| n.parse().ok()).unwrap_or(1000);
            kill_at(&connection, &session_id, ms, rest[1.min(rest.len())..].join(" ")).await?
        }
        "fail" => return Err(agent_client_protocol::Error::internal_error().data("mock agent: failing the prompt on request")),
        "config-update" => {
            let model = rest.first().cloned().unwrap_or_default();
            let switched = match CONFIG.lock() {
                Ok(mut config) => match config.as_mut() {
                    Some(config) => {
                        config.switch_model(&model);
                        true
                    }
                    None => false,
                },
                Err(_) => false,
            };
            if !switched { return say(&connection, &session_id, "no config options (start the mock with --config)").map(|()| StopReason::EndTurn); }
            notify_config(&connection, &session_id, true)?;
            say(&connection, &session_id, "config updated")?;
        }
        "echo-prompt" => say(&connection, &session_id, &format!("prompt{{{{{{{full}}}}}}}"))?,
        "show-session-new" => {
            let params = SESSION_NEW.lock().map(|params| params.clone()).unwrap_or_else(|_| Some("poisoned".to_string()));
            say(&connection, &session_id, &format!("session-new: {}", params.unwrap_or_else(|| "null".to_string())))?;
        }
        "mcp-run" | "mcp-run2" | "mcp-cancel" => mcp_prompt(&connection, &session_id, verb, &rest.join(" ")).await?,
        "show-meta" => {
            let meta = SESSION_META.lock().map(|meta| meta.clone()).unwrap_or_else(|_| Some("poisoned".to_string()));
            say(&connection, &session_id, &format!("meta: {}", meta.unwrap_or_else(|| "null".to_string())))?;
        }
        "think" => {
            think(&connection, &session_id, "thinking about it")?;
            say(&connection, &session_id, "thought done")?;
        }
        "hang" => {
            say(&connection, &session_id, "hanging")?;
            pause(HANG_SECONDS * 1000).await;
        }
        "slow" => {
            say(&connection, &session_id, "slow")?;
            if cancels.recv().await.is_err() { eprintln!("mock agent: the cancel channel closed"); }
            return Ok(StopReason::Cancelled);
        }
        "exit" => {
            eprintln!("mock agent: dying on request");
            std::process::exit(DIE_CODE);
        }
        _ => say(&connection, &session_id, &format!("echo: {text}"))?,
    }
    Ok(StopReason::EndTurn)
}

/// Serves the mock agent over stdio until the client disconnects.
fn main() -> Result<()> {
    if std::env::args().any(|arg| arg == "--exit-at-start") {
        eprintln!("mock agent: refusing to start");
        std::process::exit(START_FAILURE_CODE);
    }
    let linger = std::env::args().any(|arg| arg == "--linger");
    if linger {
        let child = std::process::Command::new("sleep").arg(LINGER_SECONDS.to_string()).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).spawn();
        if let Err(err) = child { eprintln!("mock agent: cannot start the sleep child: {err}"); }
    }
    if let Some(shape) = configured_shape() {
        match CONFIG.lock() {
            Ok(mut config) => *config = Some(ConfigState::new(shape)),
            Err(_) => eprintln!("mock agent: cannot set the config shape"),
        }
    }
    if let Some(value) = arg_value("--refuse") {
        match REFUSED_VALUE.lock() {
            Ok(mut refused) => *refused = Some(value),
            Err(_) => eprintln!("mock agent: cannot set the refused value"),
        }
    }
    let start_delay_ms: u64 = arg_value("--start-delay-ms").and_then(|ms| ms.parse().ok()).unwrap_or(0);
    let set_delay_ms: u64 = arg_value("--set-delay-ms").and_then(|ms| ms.parse().ok()).unwrap_or(0);
    let (cancel_tx, cancel_rx) = async_channel::unbounded::<()>();
    let result = futures::executor::block_on(
        Agent
            .builder()
            .name("mock-acp-agent")
            .on_receive_request(
                async move |init: InitializeRequest, responder, _cx| {
                    responder.respond(InitializeResponse::new(init.protocol_version).agent_capabilities(AgentCapabilities::new()))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: NewSessionRequest, responder, cx| {
                    let meta = req.meta.as_ref().map(|meta| serde_json::Value::Object(meta.clone()).to_string());
                    match SESSION_META.lock() {
                        Ok(mut slot) => *slot = meta,
                        Err(_) => eprintln!("mock agent: cannot record the session meta"),
                    }
                    let params = serde_json::to_string(&req).unwrap_or_else(|err| format!("\"cannot encode: {err}\""));
                    match SESSION_NEW.lock() {
                        Ok(mut slot) => *slot = Some(params),
                        Err(_) => eprintln!("mock agent: cannot record the session/new params"),
                    }
                    let mcp_done = start_mcp(&req.mcp_servers);
                    let has_config = CONFIG.lock().map(|config| config.is_some()).unwrap_or(false);
                    let response = if has_config { NewSessionResponse::new("mock-session").config_options(current_options()) } else { NewSessionResponse::new("mock-session") };
                    if start_delay_ms == 0 && mcp_done.is_none() { return responder.respond(response); }
                    // As Claude Code, the MCP server is started before the answer.
                    cx.spawn(async move {
                        if let Some(done) = mcp_done { let _ = done.recv().await; }
                        if start_delay_ms > 0 { pause(start_delay_ms).await; }
                        responder.respond(response)
                    })
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest, responder, cx| {
                    let config_id = req.config_id.to_string();
                    let value = req.value.as_value_id().map(|v| v.to_string()).unwrap_or_default();
                    log_config(&format!("set {config_id} {value}"));
                    let session_id = req.session_id.clone();
                    let connection = cx.clone();
                    cx.spawn(async move {
                        if set_delay_ms > 0 { pause(set_delay_ms).await; }
                        let refused = REFUSED_VALUE.lock().map(|refused| refused.as_deref() == Some(value.as_str())).unwrap_or(false);
                        if refused {
                            return responder.respond_with_error(agent_client_protocol::Error::new(INTERNAL_ERROR, format!("mock agent: switching to {value} refused on request")));
                        }
                        let result = match CONFIG.lock() {
                            Ok(mut config) => match config.as_mut() {
                                Some(config) => config.set(&config_id, &value),
                                None => Err(agent_client_protocol::Error::new(INVALID_PARAMS, format!("Unknown config option: {config_id}"))),
                            },
                            Err(_) => Err(agent_client_protocol::Error::internal_error().data("mock agent: poisoned config")),
                        };
                        if let Err(err) = result { return responder.respond_with_error(err); }
                        notify_config(&connection, &session_id, false)?;
                        responder.respond(SetSessionConfigOptionResponse::new(current_options()))
                    })
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                async move |_cancel: CancelNotification, _cx| {
                    if cancel_tx.try_send(()).is_err() { eprintln!("mock agent: cannot record a cancel"); }
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |req: PromptRequest, responder, cx| {
                    let connection = cx.clone();
                    let cancels = cancel_rx.clone();
                    cx.spawn(async move {
                        match run_prompt(connection, req, cancels).await {
                            Ok(stop) => responder.respond(PromptResponse::new(stop)),
                            Err(err) => responder.respond_with_error(err),
                        }
                    })
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(Stdio::new()),
    );
    if linger { std::thread::sleep(std::time::Duration::from_secs(LINGER_SECONDS)); }
    result
}
