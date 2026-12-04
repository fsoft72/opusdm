//! The ACP client of the agent sidebar.
//!
//! [`start`] spawns the agent server (for example `npx -y
//! @agentclientprotocol/claude-agent-acp@latest`) in its own process group
//! and serves the ACP connection on a thread of its own, driven by a
//! `futures` executor (no tokio). The GTK side talks to that thread only
//! through the two `async_channel` channels of [`AgentHandle`], so it can
//! read the events with `glib::spawn_future_local`. Nothing here touches GTK.
//!
//! Ownership: the session thread owns the server process (the `Child`, its
//! pipes, the ACP connection) for the whole run. The [`AgentHandle`] keeps a
//! shared [`ServerProcess`] slot with the pid, so `Shutdown`, a dropped
//! command sender, a dropped handle or a restart kill the whole process group
//! even when the thread is busy. A generation counter shared by the handle
//! and its sessions silences a session as soon as it is replaced or its
//! handle is dropped: from then on it sends no event at all.
//!
//! The file root ([`FileRoot`], an `Arc<Mutex<PathBuf>>`) is shared by the
//! handle and the session's `SessionEnv`: the GTK side moves it with the
//! active shell directory, the session thread copies it at each `fs/*`
//! request (the lock is never held across an `await`). Each session has
//! its own root, created at its start directory; a restart replaces it.
//!
//! MCP "run in terminal" (Claude Code only, see `agent::mcp_helper` and
//! `agent::mcp_socket`): `_spawn_session` binds an [`McpListener`] for the
//! session and MOVES it into the session thread, which drops it when the
//! session ends (end, restart, window close): the socket file goes away then.
//! The listener's handler ([`SessionCallHandler`]) holds only a
//! `Weak<SessionEnv>` (no cycle). Its calls block a detached connection
//! thread each; they end with the session too, because the session thread
//! closes the `ended` channel when it returns. The hello wait is a small
//! detached thread holding a `Weak<SessionEnv>`; it ends when `_serve`
//! returns (its guard is dropped) or when it fires.
//!
//! Mirrors lapce `goldenide-proxy/src/agent/session.rs` and `process.rs`.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use agent_client_protocol::schema::v1::{
    CancelNotification, ClientCapabilities, ContentBlock, CreateTerminalRequest, CreateTerminalResponse, EnvVariable, FileSystemCapabilities, InitializeRequest,
    KillTerminalRequest, McpServer, McpServerStdio, KillTerminalResponse, NewSessionRequest, PermissionOption, PermissionOptionKind, PromptRequest, ReadTextFileRequest, ReadTextFileResponse, ReleaseTerminalRequest,
    ReleaseTerminalResponse, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse, SelectedPermissionOutcome,
    SessionConfigOptionValue, SessionId, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest, StopReason, TerminalExitStatus, TerminalId, TerminalOutputRequest, TerminalOutputResponse, TextContent,
    ToolCallStatus, ToolCallUpdate, ToolKind, WaitForTerminalExitRequest, WaitForTerminalExitResponse, WriteTextFileRequest, WriteTextFileResponse,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::{is_incoming_transport_closed, AcpAgent, AcpAgentConfig, Agent, ByteStreams, Client, ConnectionTo, Error as AcpError};
use futures::channel::oneshot;
use futures::future::FusedFuture;
use futures::stream::{BoxStream, StreamExt};
use futures::{select, AsyncRead, AsyncReadExt, FutureExt};

use super::config::AgentConfig;
use super::guard::{system_prompt_append, RUN_IN_TERMINAL_RULE};
use super::mcp_helper::{CallReply, MCP_SERVER_NAME, MCP_TOOL_FULL_NAME, TOKEN_ENV};
use super::mcp_socket::{mcp_socket_path, new_token, CallHandler, McpListener};
use super::slots::limit_output;
use super::options::{map_config_options, ConfigOption};

/// The commands a session reads: the GTK side's commands and the internal stop.
type Inputs = futures::stream::Fuse<BoxStream<'static, AgentCommand>>;
use super::paths::{read_in_cwd, write_in_cwd, FileRoot};
use crate::quote::shell_quote;

/// Log tag of the terminal process.
const TAG: &str = "opusdm-terminal";
/// How many trailing bytes of the server's stderr are kept for error messages.
const STDERR_TAIL_LIMIT: usize = 2048;
/// How long to wait for the server's exit after it closed its output, so
/// the error names the exit status rather than the closed connection.
const EXIT_GRACE: Duration = Duration::from_millis(1000);
/// How long to wait for the rest of the server's stderr after it ended.
const STDERR_GRACE: Duration = Duration::from_millis(500);
/// Stop reason of a prompt cancelled before it reached the server.
const CANCELLED_STOP_REASON: &str = "Cancelled";
/// Stop reason sent after `Error` when the server failed a prompt.
const FAILED_STOP_REASON: &str = "Error";
/// Title of a permission request whose tool has no title.
const DEFAULT_PERMISSION_TITLE: &str = "Agent action";
/// Error event for a prompt sent while a turn runs.
const BUSY_MESSAGE: &str = "The agent is still answering: wait for the turn to end or press Stop";
/// Error event for a model or effort change asked while the server starts
/// or a turn runs (the sidebar does not offer it then).
const CONFIG_BUSY_MESSAGE: &str = "The model and the effort can be changed only while the agent is ready and idle";
/// Name of the session thread.
const THREAD_NAME: &str = "opusdm-agent";
/// How long after `Ready` the MCP helper has to say hello before the
/// session reports `McpUnavailable { restart: true }`.
const HELLO_TIMEOUT: Duration = Duration::from_secs(15);
/// The `output_byte_limit` of the terminal a `run_in_terminal` call creates.
pub const MCP_OUTPUT_LIMIT: u64 = 30_000;
/// The flag that starts the terminal binary as the MCP helper.
const AGENT_MCP_FLAG: &str = "--agent-mcp";
/// The tool of Claude Code that `run_in_terminal` replaces.
const DISALLOWED_TOOL: &str = "Bash";
/// Name of the hello wait thread.
const HELLO_THREAD_NAME: &str = "opusdm-agent-hello";
/// Error of a `run_in_terminal` call whose session is gone.
const SESSION_ENDED: &str = "the agent session ended";
/// Error of a `run_in_terminal` call the helper cancelled.
const CALL_CANCELLED: &str = "cancelled";
/// What the sidebar says when the tool cannot be offered.
const MCP_FALLBACK_NOTE: &str = "commands run in the agent's own process";
/// Source of the socket generations: one per MCP session of the process
/// (every window has its own handle, so the handle generation is not unique).
static MCP_SOCKET_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Connection state of the agent server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStatus {
    /// The server is being spawned and the handshake runs.
    Starting,
    /// The session exists; prompts are sent at once.
    Ready,
    /// The session ended (shutdown, server exit or error). Always the last event.
    Disconnected,
}

/// What the GTK side answers to `terminal/output`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalOutput {
    /// The captured output so far.
    pub output: String,
    /// True when the beginning of the output was lost.
    pub truncated: bool,
    /// The exit code, once the command ended.
    pub exit_code: Option<i32>,
}

/// A terminal request of the agent, served by the GTK side (the bridge).
/// Every `reply` must be answered or dropped; a dropped reply is an error
/// for the agent.
#[derive(Debug)]
pub enum TerminalRequest {
    /// Run `command` (one shell line) in the target terminal; reply with the
    /// id the GTK side allocated for it. `output_byte_limit` is the most
    /// output (in bytes) the agent wants back from `terminal/output`.
    Create { command: String, cwd: Option<PathBuf>, output_byte_limit: Option<u64>, reply: async_channel::Sender<Result<u64, String>> },
    /// Output of terminal `terminal_id` so far.
    Output { terminal_id: u64, reply: async_channel::Sender<Result<TerminalOutput, String>> },
    /// Wait for terminal `terminal_id` to end and reply with its exit code.
    WaitForExit { terminal_id: u64, reply: async_channel::Sender<Result<i32, String>> },
    /// Interrupt the command of `terminal_id` (Ctrl+C).
    Kill { terminal_id: u64 },
    /// Forget `terminal_id`.
    Release { terminal_id: u64 },
}

/// One answer the agent offers in a permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionChoice {
    /// The ACP option id, sent back in [`AgentCommand::Permission`].
    pub id: String,
    /// The label the agent gave the option.
    pub label: String,
    /// True for the ACP kinds `allow_once` and `allow_always`, false for
    /// `reject_once`, `reject_always` and any kind this client does not know.
    pub allow: bool,
}

/// What the client thread tells the GTK side.
#[derive(Debug)]
pub enum AgentEvent {
    /// The connection state changed. `Starting` opens every session: events
    /// read before it belong to a replaced session.
    Status(AgentStatus),
    /// A chunk of the agent's answer.
    Text(String),
    /// A chunk of the agent's reasoning.
    Thought(String),
    /// A tool call or its update; `title` or `status` are empty when the
    /// update did not change them. Status: pending, in_progress, completed, failed.
    /// `command` is the shell command of an `execute` tool call that the
    /// agent runs in its own process (see [`execute_command`]).
    ToolCall { id: String, title: String, status: String, command: Option<ServerCommand> },
    /// The agent asks permission; answer with [`AgentCommand::Permission`].
    Permission { id: u64, title: String, options: Vec<PermissionChoice> },
    /// The turn ended with this stop reason (`EndTurn`, `Cancelled`, `Error`, ...).
    TurnEnded(String),
    /// Something failed; the message is for the user.
    Error(String),
    /// The model and effort options the server offers now, with their
    /// current values (see `agent::options`). Sent after `Ready` when the
    /// `session/new` answer carries options, after every answer to
    /// `SetConfig`, for every `config_option_update` of the server, and
    /// again (unchanged) after a refused `SetConfig`, so the sidebar can show
    /// the value really in use.
    ConfigOptions(Vec<ConfigOption>),
    /// A `SetConfig` failed or was refused; the session goes on. Followed by
    /// `ConfigOptions` with the options unchanged.
    ConfigError(String),
    /// A terminal request for the bridge.
    Terminal(TerminalRequest),
    /// The `run_in_terminal` MCP tool is not available in this session;
    /// `message` is for the user. `restart: false`: the socket could not be
    /// set up, the session already runs without MCP (commands run in the
    /// agent's own process). `restart: true`: the helper did not say hello
    /// within the hello timeout after `Ready`; the GTK side should restart
    /// the session without MCP. Sent at most once per session.
    McpUnavailable { message: String, restart: bool },
}

/// What the GTK side tells the client thread.
#[derive(Debug)]
pub enum AgentCommand {
    /// Start a turn with this text (queued while the handshake runs).
    Prompt(String),
    /// Cancel the running turn and every pending permission request.
    Cancel,
    /// Answer permission request `id`; `None` cancels it.
    Permission { id: u64, option_id: Option<String> },
    /// Set the config option `config_id` (a value id of its select) with
    /// `session/set_config_option`. Refused (`ConfigError`) while the server
    /// starts or a turn runs; queued while an earlier `SetConfig` waits for
    /// its answer.
    SetConfig { config_id: String, value: String },
    /// End the session and kill the server.
    Shutdown,
}

/// The GTK side's end of a session.
///
/// Dropping the handle (or every clone of `commands`) ends the session and
/// kills the server; a dropped handle also silences it. The receive loop
/// should hold a clone of `events`, since the handle cannot be taken apart.
pub struct AgentHandle {
    /// Events of the current session.
    pub events: async_channel::Receiver<AgentEvent>,
    /// Commands for the current session; replaced by [`AgentHandle::restart`],
    /// so send through the handle instead of keeping a clone.
    pub commands: async_channel::Sender<AgentCommand>,
    /// Sender of `events`, handed to the next session on a restart.
    events_tx: async_channel::Sender<AgentEvent>,
    /// Generation of the current session, shared with the sessions.
    generation: Arc<Mutex<u64>>,
    /// The server process of the current session.
    process: ServerProcess,
    /// The root of the file requests of the current session.
    root: FileRoot,
}

impl AgentHandle {
    /// Pid of the server process (its process group id), while it runs.
    pub fn server_pid(&self) -> Option<u32> {
        self.process.pid()
    }

    /// The root of the file requests of the current session, to move with
    /// the active shell directory. A restart starts a new root (at its
    /// start directory): ask again after one.
    pub fn file_root(&self) -> FileRoot {
        self.root.clone()
    }

    /// Replaces the session: the old one is silenced at once and its server
    /// killed, a new one starts with `config` in `cwd` and sends its events
    /// (beginning with `Starting`) on the same channel. `mcp_allowed: false`
    /// starts it without the `run_in_terminal` tool (the fallback after a
    /// missing hello).
    pub fn restart(&mut self, config: &AgentConfig, cwd: PathBuf, mcp_allowed: bool) {
        let next = {
            let mut current = _lock(&self.generation);
            *current += 1;
            *current
        };
        if self.commands.try_send(AgentCommand::Shutdown).is_err() {
            opusdm_ipc::debug_log!(TAG, "agent: the replaced session had already ended");
        }
        self.process.kill();
        let (commands, process, root) = _spawn_session(_launch(config, mcp_allowed), cwd, self.events_tx.clone(), self.generation.clone(), next);
        self.commands = commands;
        self.process = process;
        self.root = root;
    }
}

impl Drop for AgentHandle {
    /// Silences the session and kills its server at once; the thread then
    /// sees its command channel closed and ends.
    fn drop(&mut self) {
        *_lock(&self.generation) += 1;
        self.process.kill();
    }
}

/// Starts a session with the server of `config`, in the ACP session
/// directory `cwd`. For Claude Code, `session/new` carries the working
/// directory rule in `_meta.systemPrompt.append` (see
/// [`system_prompt_append`]) and the `run_in_terminal` MCP server; the
/// other servers get no `_meta` and no MCP server. Never
/// panics: a server that cannot start (or an empty `Custom` command, which
/// spawns nothing) is reported as `Error` followed by
/// `Status(Disconnected)` on the events channel, and logged.
pub fn start(config: &AgentConfig, cwd: PathBuf) -> AgentHandle {
    _start(_launch(config, true), cwd)
}

/// What a session spawns and tells the server at `session/new`.
struct ServerLaunch {
    /// Program of the server.
    program: String,
    /// Its arguments.
    args: Vec<String>,
    /// Text for `_meta.systemPrompt.append` of `session/new` (see
    /// [`system_prompt_append`]); `None` sends no `_meta`.
    system_prompt_append: Option<&'static str>,
    /// Offer the `run_in_terminal` MCP tool (Claude Code only).
    mcp: bool,
    /// How long after `Ready` the MCP helper has to say hello.
    hello_timeout: Duration,
    /// Directory of the MCP socket (`$XDG_RUNTIME_DIR`); `None` falls back
    /// to no MCP. Read only when `mcp` is on.
    runtime_dir: Option<PathBuf>,
    /// The program Claude Code starts as the MCP helper: the binary of the
    /// running terminal (`/proc/<pid>/exe`, so the helper is always the same
    /// version as the terminal, even after the file was replaced).
    helper_program: String,
}

/// The launch of the server chosen in `config`: the one place that maps a
/// config to what is spawned, to the system prompt append and to the MCP
/// tool (on only when `mcp_allowed` and the server is Claude Code).
fn _launch(config: &AgentConfig, mcp_allowed: bool) -> ServerLaunch {
    let (program, args) = config.resolved();
    let mcp = mcp_allowed && config.kind() == super::config::AgentServer::ClaudeCode;
    let runtime_dir = if mcp { std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from) } else { None };
    ServerLaunch {
        program,
        args,
        system_prompt_append: system_prompt_append(config.kind()),
        mcp,
        hello_timeout: HELLO_TIMEOUT,
        runtime_dir,
        helper_program: format!("/proc/{}/exe", std::process::id()),
    }
}

/// The MCP server entry of `session/new`: the helper program, its socket
/// and the session token (sent in the environment, never in argv).
#[derive(Debug, Clone)]
struct McpEntry {
    /// The helper program (see [`ServerLaunch::helper_program`]).
    program: String,
    /// The socket of the session's [`McpListener`].
    socket: PathBuf,
    /// The token of the session.
    token: String,
}

/// The system prompt append of a session: `base` alone, or with
/// [`RUN_IN_TERMINAL_RULE`] after a space when the MCP tool is offered.
fn _system_prompt_text(base: Option<&str>, mcp: bool) -> Option<String> {
    let base = base?;
    if !mcp { return Some(base.to_string()); }
    Some(format!("{base} {RUN_IN_TERMINAL_RULE}"))
}

/// Starts the first session of a new handle with `launch` in `cwd`.
fn _start(launch: ServerLaunch, cwd: PathBuf) -> AgentHandle {
    let (events_tx, events) = async_channel::unbounded();
    let generation = Arc::new(Mutex::new(0));
    let (commands, process, root) = _spawn_session(launch, cwd, events_tx.clone(), generation.clone(), 0);
    AgentHandle { events, commands, events_tx, generation, process, root }
}

/// The `session/new` request in `cwd`: with `append` as
/// `_meta.systemPrompt.append` (the object form, which `claude-agent-acp`
/// adds to its standard system prompt; the string form would replace it);
/// with `mcp`, the stdio MCP server of the helper and
/// `_meta.claudeCode.options.disallowedTools = ["Bash"]` in the same
/// `_meta`. No `_meta` at all when both are `None`.
///
/// The request carries the session token (in the MCP server's env): it must
/// never be logged. The ACP crate's own `tracing` output is inert here (no
/// subscriber is installed in the terminal and its `log` bridge is off).
fn _new_session_request(cwd: PathBuf, append: Option<&str>, mcp: Option<&McpEntry>) -> NewSessionRequest {
    let mut request = NewSessionRequest::new(cwd);
    let mut meta = serde_json::Map::new();
    if let Some(append) = append {
        meta.insert("systemPrompt".to_string(), serde_json::json!({ "append": append }));
    }
    if let Some(entry) = mcp {
        let args = vec![AGENT_MCP_FLAG.to_string(), entry.socket.to_string_lossy().to_string()];
        let server = McpServerStdio::new(MCP_SERVER_NAME, entry.program.clone()).args(args).env(vec![EnvVariable::new(TOKEN_ENV, entry.token.clone())]);
        request = request.mcp_servers(vec![McpServer::Stdio(server)]);
        meta.insert("claudeCode".to_string(), serde_json::json!({ "options": { "disallowedTools": [DISALLOWED_TOOL] } }));
    }
    if meta.is_empty() { return request; }
    request.meta(meta)
}

/// Locks `mutex`, recovering the data of a poisoned lock (a panic elsewhere
/// must not take the sidebar down).
fn _lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The command line of `terminal/create`: the command as given when there
/// are no arguments (the agent may send a whole shell line), otherwise the
/// command and every argument shell-quoted.
fn _terminal_command(command: &str, args: &[String]) -> String {
    if args.is_empty() { return command.to_string(); }
    std::iter::once(command).chain(args.iter().map(String::as_str)).map(shell_quote).collect::<Vec<_>>().join(" ")
}

/// Creates the session environment and starts its thread. Returns the
/// command sender, the process slot and the file root (at `cwd`) of the
/// new session.
fn _spawn_session(
    launch: ServerLaunch,
    cwd: PathBuf,
    events: async_channel::Sender<AgentEvent>,
    generation: Arc<Mutex<u64>>,
    session_generation: u64,
) -> (async_channel::Sender<AgentCommand>, ServerProcess, FileRoot) {
    let ServerLaunch { program, args, system_prompt_append, mcp, hello_timeout, runtime_dir, helper_program } = launch;
    let (commands_tx, commands_rx) = async_channel::unbounded();
    let (stop_tx, stop_rx) = async_channel::unbounded();
    // Closed (never sent to) when the session thread returns: it wakes the
    // `run_in_terminal` calls still waiting.
    let (ended_tx, ended_rx) = async_channel::bounded::<()>(1);
    let process = ServerProcess::default();
    let root = FileRoot::new(cwd.clone());
    let want_mcp = mcp && !program.trim().is_empty();
    let mut listener: Option<McpListener> = None;
    let mut mcp_error: Option<String> = None;
    let env = Arc::new_cyclic(|weak: &Weak<SessionEnv>| {
        let entry = if want_mcp {
            match _bind_mcp(runtime_dir.as_deref(), helper_program, weak.clone()) {
                Ok((bound, entry)) => {
                    listener = Some(bound);
                    Some(entry)
                }
                Err(message) => {
                    mcp_error = Some(message);
                    None
                }
            }
        } else {
            None
        };
        SessionEnv {
            events,
            generation,
            session_generation,
            broker: PermissionBroker::default(),
            cwd,
            root: root.clone(),
            system_prompt_append: _system_prompt_text(system_prompt_append, entry.is_some()),
            mcp: entry,
            mcp_hello: AtomicBool::new(false),
            hello_timeout,
            ended: ended_rx,
            calls_closed: AtomicBool::new(false),
            process: process.clone(),
            stop: stop_tx,
            receiver_gone: AtomicBool::new(false),
            execute_calls: Mutex::new(ExecuteCalls::default()),
            config_options: Mutex::new(Vec::new()),
        }
    });
    if program.trim().is_empty() {
        env.fail("The agent server command is empty: choose a server or set the command in Preferences".to_string());
        return (commands_tx, process, root);
    }
    env.emit(AgentEvent::Status(AgentStatus::Starting));
    if let Some(error) = mcp_error {
        opusdm_ipc::err_log!(TAG, "agent: the run_in_terminal tool cannot be offered, the session starts without it: {error}");
        env.emit(AgentEvent::McpUnavailable { message: format!("The run in terminal tool could not start ({error}): {MCP_FALLBACK_NOTE}"), restart: false });
    }
    let inputs = _inputs(commands_rx, stop_rx);
    let thread_env = env.clone();
    // The thread owns the listener and the `ended` sender for the whole
    // session; a failed spawn drops them with the closure (socket removed).
    let teardown = McpTeardown { listener, ended: ended_tx };
    let spawned = std::thread::Builder::new().name(THREAD_NAME.to_string()).spawn(move || _session_thread(thread_env, program, args, inputs, teardown));
    if let Err(err) = spawned { env.fail(format!("Cannot start the agent thread: {err}")); }
    (commands_tx, process, root)
}

/// Binds the MCP socket of a new session under `runtime_dir`, with a new
/// token and a [`SessionCallHandler`] holding `env`. Returns the listener
/// (owned by the session thread) and the entry for `session/new`.
fn _bind_mcp(runtime_dir: Option<&std::path::Path>, helper_program: String, env: Weak<SessionEnv>) -> Result<(McpListener, McpEntry), String> {
    let Some(runtime_dir) = runtime_dir else { return Err("XDG_RUNTIME_DIR is not set".to_string()) };
    let generation = MCP_SOCKET_GENERATION.fetch_add(1, Ordering::Relaxed);
    let path = mcp_socket_path(runtime_dir, std::process::id(), generation)?;
    let token = new_token()?;
    let listener = McpListener::bind(path, token, Arc::new(SessionCallHandler { env }))?;
    let entry = McpEntry { program: helper_program, socket: listener.path().to_path_buf(), token: listener.token().to_string() };
    opusdm_ipc::debug_log!(TAG, "agent: MCP socket bound at {}", entry.socket.display());
    Ok((listener, entry))
}

/// Merges the commands of the GTK side with the internal stop signal. A
/// closed command channel (every sender dropped) ends as `Shutdown`, logged.
fn _inputs(commands: async_channel::Receiver<AgentCommand>, stop: async_channel::Receiver<()>) -> Inputs {
    let closed = futures::stream::once(async {
        opusdm_ipc::err_log!(TAG, "agent: the command sender was dropped, stopping the session");
        AgentCommand::Shutdown
    });
    futures::stream::select(commands.chain(closed), stop.map(|()| AgentCommand::Shutdown)).boxed().fuse()
}

/// What the session thread owns for the MCP tool and drops at the end of
/// the session, before its last event.
struct McpTeardown {
    /// The socket of the session (`None` without MCP); dropping it stops the
    /// accept thread and removes the socket file.
    listener: Option<McpListener>,
    /// Never sent to; dropping it closes `SessionEnv::ended`, which wakes
    /// the `run_in_terminal` calls still waiting.
    ended: async_channel::Sender<()>,
}

/// Body of the session thread: runs the session, then kills what is left
/// of the server, ends the MCP side (no call may reach the sidebar any
/// more, socket removed, waiting calls woken) and reports the end, so
/// `Disconnected` stays the last event.
fn _session_thread(env: Arc<SessionEnv>, program: String, args: Vec<String>, inputs: Inputs, teardown: McpTeardown) {
    let result = futures::executor::block_on(_run_session(&env, &program, args, inputs));
    env.process.release();
    env.broker.cancel_all();
    env.close_calls();
    let McpTeardown { listener, ended } = teardown;
    drop(listener);
    drop(ended);
    match result {
        Ok(()) => opusdm_ipc::debug_log!(TAG, "agent: session with {program} ended"),
        Err(message) if env.process.was_killed() => opusdm_ipc::err_log!(TAG, "agent: stopped session with {program} ended: {message}"),
        Err(message) => {
            opusdm_ipc::err_log!(TAG, "agent: session with {program} failed: {message}");
            env.emit(AgentEvent::Error(message));
        }
    }
    env.emit(AgentEvent::Status(AgentStatus::Disconnected));
}

/// The `PATH` for a server run as `program`, when it must differ from the
/// inherited `current` one: for an absolute `program` whose directory is not
/// in `PATH`, that directory is added at the end. So `/opt/node/bin/npx`
/// finds the `node` next to it (`npx` runs `#!/usr/bin/env node`) when the
/// session `PATH` lacks it, while a `node` already in `PATH` still wins.
/// `None` keeps the inherited `PATH` (a relative program, a directory
/// already listed, a `PATH` or a directory that is not UTF-8).
fn _child_path(program: &str, current: Option<std::ffi::OsString>) -> Option<String> {
    let path = std::path::Path::new(program);
    if !path.is_absolute() { return None; }
    let dir = path.parent()?.to_str()?;
    let current = match current {
        None => String::new(),
        Some(value) => value.into_string().ok()?,
    };
    if current.split(':').any(|entry| entry.trim_end_matches('/') == dir.trim_end_matches('/')) { return None; }
    if current.is_empty() { return Some(dir.to_string()); }
    Some(format!("{current}:{dir}"))
}

/// Spawns the server and serves the connection until a `Shutdown`, a closed
/// command channel or the end of the server. The error carries the tail of
/// the server's stderr.
async fn _run_session(env: &Arc<SessionEnv>, program: &str, args: Vec<String>, inputs: Inputs) -> Result<(), String> {
    let mut agent_config = AcpAgentConfig::new(program).args(args);
    if let Some(path) = _child_path(program, std::env::var_os("PATH")) {
        opusdm_ipc::debug_log!(TAG, "agent: PATH of the server ends with the directory of {program}");
        agent_config = agent_config.env("PATH", path);
    }
    let agent = AcpAgent::new(agent_config);
    let (stdin, stdout, stderr, mut child) = agent.spawn_process().map_err(|err| format!("Cannot start the agent server {program}: {err}"))?;
    opusdm_ipc::debug_log!(TAG, "agent: server {program} spawned (pid {})", child.id());
    if !env.process.attach(child.id()) {
        if let Err(err) = child.status().await { opusdm_ipc::err_log!(TAG, "agent: cannot reap the stopped server: {err}"); }
        return Ok(());
    }
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    let drain = _drain_stderr(stderr, tail.clone()).fuse();
    let connection = _connect(ByteStreams::new(stdin, stdout), env.clone(), inputs).fuse();
    let exit = child.status().fuse();
    futures::pin_mut!(drain, connection, exit);
    let result = loop {
        select! {
            res = connection => match res {
                // The server closed its output, most likely because it died:
                // report its exit (and stderr) instead of the closed transport.
                Err(err) if is_incoming_transport_closed(&err) && !exit.is_terminated() => {
                    let grace = _delay(EXIT_GRACE).fuse();
                    futures::pin_mut!(grace);
                    select! {
                        status = exit => break Err(_exit_message(status)),
                        () = grace => break Err("The agent server closed the connection".to_string()),
                    }
                }
                res => break res.map_err(|err| err.to_string()),
            },
            status = exit => break Err(_exit_message(status)),
            () = drain => {},
        }
    };
    // Kill what is left of the group so stderr closes, then reap the child.
    env.process.release();
    if !exit.is_terminated() {
        if let Err(err) = exit.await { opusdm_ipc::err_log!(TAG, "agent: cannot reap the server: {err}"); }
    }
    let Err(message) = result else { return Ok(()) };
    if !drain.is_terminated() {
        let grace = _delay(STDERR_GRACE).fuse();
        futures::pin_mut!(grace);
        select! {
            () = drain => {},
            () = grace => opusdm_ipc::err_log!(TAG, "agent: the server's stderr did not close in time"),
        }
    }
    let bytes: Vec<u8> = _lock(&tail).iter().copied().collect();
    let stderr = String::from_utf8_lossy(&bytes).trim().to_string();
    if stderr.is_empty() { return Err(message); }
    Err(format!("{message}: {stderr}"))
}

/// The error message of the server's end, from the result of waiting for it.
fn _exit_message(status: std::io::Result<std::process::ExitStatus>) -> String {
    match status {
        Ok(status) => format!("The agent server exited ({status})"),
        Err(err) => format!("Cannot wait for the agent server: {err}"),
    }
}

/// Reads the server's stderr until it closes, keeping the last
/// [`STDERR_TAIL_LIMIT`] bytes. Draining also keeps a chatty server from
/// blocking on a full pipe.
async fn _drain_stderr(mut stderr: impl AsyncRead + Unpin, tail: Arc<Mutex<VecDeque<u8>>>) {
    let mut buf = [0u8; 1024];
    loop {
        let read = match stderr.read(&mut buf).await {
            Ok(0) => return,
            Ok(read) => read,
            Err(err) => {
                opusdm_ipc::err_log!(TAG, "agent: cannot read the server's stderr: {err}");
                return;
            }
        };
        let mut tail = _lock(&tail);
        tail.extend(&buf[..read]);
        let excess = tail.len().saturating_sub(STDERR_TAIL_LIMIT);
        tail.drain(..excess);
    }
}

/// A future that resolves after a duration, driven by a helper thread
/// because the session runs on a plain executor without timers. Dropping it
/// wakes and ends the helper thread at once.
struct Delay {
    /// Resolved by the helper thread when the time is up.
    fired: oneshot::Receiver<()>,
    /// Dropped with the future, which ends the helper thread's wait.
    _cancel: std::sync::mpsc::Sender<()>,
}

impl std::future::Future for Delay {
    type Output = ();

    /// Resolves once the helper thread reports the end of the duration.
    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        self.fired.poll_unpin(cx).map(|_| ())
    }
}

/// A future that resolves after `duration`. See [`Delay`].
fn _delay(duration: Duration) -> Delay {
    let (fired_tx, fired) = oneshot::channel();
    let (cancel, cancelled) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let timed_out = cancelled.recv_timeout(duration) == Err(std::sync::mpsc::RecvTimeoutError::Timeout);
        if timed_out && fired_tx.send(()).is_err() { opusdm_ipc::debug_log!(TAG, "agent: the delay was dropped when it fired"); }
    });
    Delay { fired, _cancel: cancel }
}

/// What a handle knows about the server process of one session.
#[derive(Default)]
struct ProcessSlot {
    /// Pid of the server, which leads its own process group. `None` before
    /// the spawn and after the session released the process.
    pid: Option<u32>,
    /// Set by [`ServerProcess::kill`]; a process attached later dies at once.
    killed: bool,
}

/// The server process of one session, shared by the handle and the thread,
/// so the group can be killed synchronously from either side.
#[derive(Clone, Default)]
struct ServerProcess {
    /// The shared state.
    slot: Arc<Mutex<ProcessSlot>>,
}

impl ServerProcess {
    /// Records the pid of the freshly spawned server. If the session was
    /// already killed, the group is killed at once and `false` is returned.
    fn attach(&self, pid: u32) -> bool {
        let mut slot = _lock(&self.slot);
        if slot.killed {
            _kill_group(pid);
            return false;
        }
        slot.pid = Some(pid);
        true
    }

    /// The pid of the running server.
    fn pid(&self) -> Option<u32> {
        _lock(&self.slot).pid
    }

    /// Kills the group now and forgets the pid, so a later call cannot hit
    /// a recycled pid.
    fn release(&self) {
        let pid = _lock(&self.slot).pid.take();
        if let Some(pid) = pid { _kill_group(pid); }
    }

    /// Marks the session killed and kills the group, if any.
    fn kill(&self) {
        let mut slot = _lock(&self.slot);
        slot.killed = true;
        if let Some(pid) = slot.pid.take() { _kill_group(pid); }
    }

    /// True once [`ServerProcess::kill`] was called.
    fn was_killed(&self) -> bool {
        _lock(&self.slot).killed
    }
}

/// Kills the process group led by `pid` (the server and what it started,
/// such as the `node` under `npx`). A group that is already gone is fine.
fn _kill_group(pid: u32) {
    let Ok(pgid) = libc::pid_t::try_from(pid) else {
        opusdm_ipc::err_log!(TAG, "agent: pid {pid} does not fit a pid_t, not killed");
        return;
    };
    // SAFETY: killpg only sends a signal.
    let done = unsafe { libc::killpg(pgid, libc::SIGKILL) };
    if done != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
        opusdm_ipc::err_log!(TAG, "agent: cannot kill the server group {pid}: {}", std::io::Error::last_os_error());
    }
}

/// Pending permission requests waiting for the user.
#[derive(Default)]
struct PermissionBroker {
    /// Next request id.
    next_id: AtomicU64,
    /// Waiting requests by id; dropping a sender cancels the request.
    pending: Mutex<HashMap<u64, oneshot::Sender<Option<String>>>>,
}

impl PermissionBroker {
    /// Registers a request and returns its id and the decision to await.
    fn register(&self) -> (u64, oneshot::Receiver<Option<String>>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        _lock(&self.pending).insert(id, tx);
        (id, rx)
    }

    /// Delivers the user's decision. An unknown or already answered id is logged.
    fn reply(&self, id: u64, option_id: Option<String>) {
        let Some(tx) = _lock(&self.pending).remove(&id) else {
            opusdm_ipc::err_log!(TAG, "agent: answer for unknown permission request {id} ignored");
            return;
        };
        if tx.send(option_id).is_err() { opusdm_ipc::err_log!(TAG, "agent: permission request {id} was gone when answered"); }
    }

    /// Cancels every pending request.
    fn cancel_all(&self) {
        _lock(&self.pending).clear();
    }
}

/// Everything the handlers of one session share.
struct SessionEnv {
    /// Events for the GTK side.
    events: async_channel::Sender<AgentEvent>,
    /// Generation of the current session, shared with the handle.
    generation: Arc<Mutex<u64>>,
    /// Generation of this session.
    session_generation: u64,
    /// Pending permission requests.
    broker: PermissionBroker,
    /// The ACP session directory given to `session/new` (fixed for the
    /// whole session).
    cwd: PathBuf,
    /// The only place the agent may read or write: the active shell
    /// directory, read at every request.
    root: FileRoot,
    /// Sent as `_meta.systemPrompt.append` of `session/new`, if any.
    system_prompt_append: Option<String>,
    /// The MCP server sent in `session/new`; `None` when the tool is not
    /// offered (another server, or the socket could not be set up).
    mcp: Option<McpEntry>,
    /// Set when the MCP helper said hello with the right token.
    mcp_hello: AtomicBool,
    /// How long after `Ready` the hello may take.
    hello_timeout: Duration,
    /// Closed when the session thread ends (never sent to).
    ended: async_channel::Receiver<()>,
    /// Set (under the generation lock) when the session ends: from then on
    /// the `run_in_terminal` calls send nothing to the sidebar.
    calls_closed: AtomicBool,
    /// The server process.
    process: ServerProcess,
    /// Stops the session when the events receiver is gone.
    stop: async_channel::Sender<()>,
    /// Set once the loss of the events receiver was logged.
    receiver_gone: AtomicBool,
    /// The tool calls known to be `execute` calls (see [`ExecuteCalls`]).
    execute_calls: Mutex<ExecuteCalls>,
    /// The model and effort options last sent to the GTK side, sent again
    /// after a refused `SetConfig`.
    config_options: Mutex<Vec<ConfigOption>>,
}

impl SessionEnv {
    /// Sends `event` to the GTK side unless a newer session replaced this
    /// one (checked and sent under the generation lock, so a stale event
    /// cannot land after the next session's `Starting`). A closed channel
    /// is logged once and stops the session. Returns whether it was sent.
    fn emit(&self, event: AgentEvent) -> bool {
        let current = _lock(&self.generation);
        self._send_locked(*current, event)
    }

    /// Like [`SessionEnv::emit`], for the events of a `run_in_terminal`
    /// call: refused (logged) once [`SessionEnv::close_calls`] ran. The check
    /// and the send happen under the generation lock, so no call event can
    /// follow the session's last event.
    fn emit_call(&self, event: AgentEvent) -> bool {
        let current = _lock(&self.generation);
        if self.calls_closed.load(Ordering::SeqCst) {
            opusdm_ipc::err_log!(TAG, "agent: the {} event of a run_in_terminal call came after the session ended, dropped", _event_name(&event));
            return false;
        }
        self._send_locked(*current, event)
    }

    /// Stops every later `run_in_terminal` call event (see
    /// [`SessionEnv::emit_call`]).
    fn close_calls(&self) {
        let _current = _lock(&self.generation);
        self.calls_closed.store(true, Ordering::SeqCst);
    }

    /// The send of `emit`, with `current` the generation read under the
    /// lock the caller holds.
    fn _send_locked(&self, current: u64, event: AgentEvent) -> bool {
        if current != self.session_generation {
            opusdm_ipc::debug_log!(TAG, "agent: event of a replaced session dropped");
            return false;
        }
        let Err(err) = self.events.try_send(event) else { return true };
        if !self.receiver_gone.swap(true, Ordering::Relaxed) {
            opusdm_ipc::err_log!(TAG, "agent: the event receiver is gone ({err}), stopping the session");
            if self.stop.try_send(()).is_err() { opusdm_ipc::err_log!(TAG, "agent: cannot signal the stop, the session is ending already"); }
        }
        false
    }

    /// Remembers `options` as the options in use and sends them.
    fn emit_options(&self, options: Vec<ConfigOption>) {
        *_lock(&self.config_options) = options.clone();
        self.emit(AgentEvent::ConfigOptions(options));
    }

    /// Reports a failed or refused `SetConfig`: the error, then the options
    /// in use, unchanged (so the sidebar shows the value really in use).
    fn config_failed(&self, message: String) {
        opusdm_ipc::err_log!(TAG, "agent: {message}");
        self.emit(AgentEvent::ConfigError(message));
        let options = _lock(&self.config_options).clone();
        self.emit(AgentEvent::ConfigOptions(options));
    }

    /// Reports a failure that ends the session before it ran: logs it and
    /// sends `Error` and `Disconnected`.
    fn fail(&self, message: String) {
        opusdm_ipc::err_log!(TAG, "agent: {message}");
        self.emit(AgentEvent::Error(message));
        self.emit(AgentEvent::Status(AgentStatus::Disconnected));
    }

    /// Shows a permission request and returns the decision to await. A
    /// request that cannot be shown is cancelled at once, so the agent is
    /// not left waiting on a prompt nobody sees.
    fn open_permission(&self, title: String, options: Vec<PermissionChoice>) -> oneshot::Receiver<Option<String>> {
        let (id, decision) = self.broker.register();
        if !self.emit(AgentEvent::Permission { id, title, options }) { self.broker.reply(id, None); }
        decision
    }

    /// Serves `fs/read_text_file` inside the current root: a regular
    /// UTF-8 file of at most `MAX_READ_BYTES` (see [`read_in_cwd`]).
    fn read_file(&self, req: &ReadTextFileRequest) -> Result<String, String> {
        read_in_cwd(&self.root.get(), &req.path, req.line, req.limit)
    }

    /// Serves `fs/write_text_file` inside the current root, creating
    /// the missing parent directories.
    fn write_file(&self, req: &WriteTextFileRequest) -> Result<(), String> {
        write_in_cwd(&self.root.get(), &req.path, &req.content).map(|_| ())
    }

    /// Sends a terminal request built by `make` to the GTK side and returns
    /// the receiver of its reply.
    fn terminal<T>(&self, what: &str, make: impl FnOnce(async_channel::Sender<Result<T, String>>) -> TerminalRequest) -> Result<async_channel::Receiver<Result<T, String>>, AcpError> {
        let (reply, answer) = async_channel::bounded(1);
        if self.emit(AgentEvent::Terminal(make(reply))) { return Ok(answer); }
        Err(_refusal(format!("the terminal {what} request could not reach the sidebar")))
    }
}

/// Logs `message` and turns it into the ACP error answered to the agent.
fn _refusal(message: String) -> AcpError {
    opusdm_ipc::err_log!(TAG, "agent: request refused: {message}");
    AcpError::invalid_params().data(message)
}

/// Waits for the GTK side's reply to a terminal request.
async fn _terminal_reply<T>(answer: async_channel::Receiver<Result<T, String>>, what: &str) -> Result<T, AcpError> {
    match answer.recv().await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(message)) => Err(_refusal(message)),
        Err(_) => Err(_refusal(format!("the sidebar dropped the terminal {what} request"))),
    }
}

/// The numeric id behind an ACP terminal id.
fn _terminal_id(id: &TerminalId) -> Result<u64, AcpError> {
    id.0.parse().map_err(|_| _refusal(format!("unknown terminal id {id}")))
}

/// The ACP exit status of an exit code (a negative code has no ACP form).
fn _exit_status(code: i32) -> TerminalExitStatus {
    let Ok(code) = u32::try_from(code) else {
        opusdm_ipc::err_log!(TAG, "agent: negative exit code {code} sent without a code");
        return TerminalExitStatus::new();
    };
    TerminalExitStatus::new().exit_code(code)
}

/// The text of a content block, `None` for other content.
fn _block_text(block: ContentBlock) -> Option<String> {
    match block {
        ContentBlock::Text(text) => Some(text.text),
        _ => None,
    }
}

/// The choice shown for an ACP permission option. An unknown kind counts
/// as a refusal, so it can never be picked as an automatic "allow".
fn _permission_choice(option: &PermissionOption) -> PermissionChoice {
    let allow = match option.kind {
        PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways => true,
        PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways => false,
        _ => false,
    };
    PermissionChoice { id: option.option_id.to_string(), label: option.name.clone(), allow }
}

/// The name of a tool call status, as sent in [`AgentEvent::ToolCall`].
fn _status_name(status: ToolCallStatus) -> String {
    match status {
        ToolCallStatus::Pending => "pending",
        ToolCallStatus::InProgress => "in_progress",
        ToolCallStatus::Completed => "completed",
        _ => "failed",
    }
    .to_string()
}

/// The generic titles servers give to their shell tool calls before the
/// command is known ("Terminal" for claude-agent-acp, the tool name "bash"
/// for pi-acp): they say nothing about the command, so they are never taken
/// for one. Compared case-insensitively, after trimming.
const GENERIC_TITLES: [&str; 2] = ["terminal", "bash"];

/// Most execute tool calls remembered by [`ExecuteCalls`] at once.
const MAX_EXECUTE_CALLS: usize = 256;

/// The tool calls of the session known to be `execute` calls. Newer
/// claude-agent-acp (0.113.0) sends `kind` only on the first `tool_call` and
/// drops it from the updates that follow, so an update without a kind takes
/// the kind remembered for its id. An id is forgotten when its call ends
/// (completed or failed); when more than `MAX_EXECUTE_CALLS` are open the
/// whole set is cleared (a call that never ends cannot grow it without
/// bound; the worst effect is a row without buttons).
#[derive(Default)]
pub struct ExecuteCalls {
    ids: std::collections::HashSet<String>,
    /// The ids of the calls of our own `run_in_terminal` tool, with the
    /// command last seen in their `raw_input` (see [`ExecuteCalls::run_call`]).
    run_ids: HashMap<String, Option<String>>,
}

impl ExecuteCalls {
    /// The kind to use for an update of call `id`: `kind` when the update
    /// carries one (and then remembered or forgotten as it says), else
    /// `Execute` when `id` is a known execute call. `ended` forgets `id`
    /// after this update.
    pub fn kind_for(&mut self, id: &str, kind: Option<ToolKind>, ended: bool) -> Option<ToolKind> {
        let resolved = match kind {
            Some(kind) => Some(kind),
            None if self.ids.contains(id) => Some(ToolKind::Execute),
            None => None,
        };
        if resolved == Some(ToolKind::Execute) && !ended {
            if self.ids.len() >= MAX_EXECUTE_CALLS && !self.ids.contains(id) { self.ids.clear(); }
            self.ids.insert(id.to_string());
        } else {
            self.ids.remove(id);
        }
        resolved
    }

    /// Tells whether call `id` is a call of our `run_in_terminal` tool: true
    /// when `meta` or `title` say so (see [`_is_run_in_terminal`]) or `id` was
    /// seen as ours before. Then returns the command of the call: the one in
    /// `raw_input` when it has one, else the one remembered for `id`. The
    /// memory is bounded like the execute one (cleared when full).
    pub fn run_call(&mut self, id: &str, meta: Option<&serde_json::Map<String, serde_json::Value>>, title: Option<&str>, raw_input: Option<&serde_json::Value>) -> Option<Option<String>> {
        if !_is_run_in_terminal(meta, title) && !self.run_ids.contains_key(id) { return None; }
        if self.run_ids.len() >= MAX_EXECUTE_CALLS && !self.run_ids.contains_key(id) { self.run_ids.clear(); }
        let entry = self.run_ids.entry(id.to_string()).or_default();
        if let Some(command) = raw_input.and_then(_run_command) { *entry = Some(command.to_string()); }
        Some(entry.clone())
    }

    /// Forgets call `id` of our tool (and its command) once it ended.
    pub fn forget_run(&mut self, id: &str) {
        self.run_ids.remove(id);
    }

    /// How many calls are remembered.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.ids.len()
    }
}

/// A command found in an execute tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerCommand {
    /// The command text, whole and unchecked (untrusted).
    pub text: String,
    /// True when it came from the `raw_input` of the call (the server's
    /// finished arguments); false when it is the title, which a server may
    /// still be streaming.
    pub from_raw_input: bool,
}

/// True for the status names of a call that ended.
fn _is_ended(status: Option<ToolCallStatus>) -> bool {
    matches!(status, Some(ToolCallStatus::Completed | ToolCallStatus::Failed))
}

/// The string under `key` of the JSON object `value`, when it is a string.
fn _string_field<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

/// The command text found in the `raw_input` of a tool call: a string
/// `command` or `cmd`, at the top or one level deep in `args` or `input`
/// (as pi-acp extracts it). Empty strings and non-strings are ignored.
fn _raw_command(raw: &serde_json::Value) -> Option<&str> {
    _direct_command(raw).or_else(|| ["args", "input"].iter().find_map(|key| raw.get(key).and_then(_direct_command)))
}

/// A non-blank string `command` or `cmd` of the JSON object `value`.
fn _direct_command(value: &serde_json::Value) -> Option<&str> {
    ["command", "cmd"].iter().filter_map(|key| _string_field(value, key)).find(|c| !c.trim().is_empty())
}

/// The shell command of a tool call that the server runs in its own process
/// (it never calls `terminal/create`): `None` unless `kind` is `Execute`;
/// else the command found in `raw_input` (see [`_raw_command`]), else the
/// `title` when it is not empty and not the generic "Terminal". The text is
/// returned whole and unchecked: the caller must treat it as untrusted.
pub fn execute_command(kind: Option<ToolKind>, title: Option<&str>, raw_input: Option<&serde_json::Value>) -> Option<ServerCommand> {
    if kind != Some(ToolKind::Execute) { return None; }
    if let Some(command) = raw_input.and_then(_raw_command) { return Some(ServerCommand { text: command.to_string(), from_raw_input: true }); }
    let title = title.filter(|t| !t.trim().is_empty() && !GENERIC_TITLES.iter().any(|g| t.trim().eq_ignore_ascii_case(g)))?;
    Some(ServerCommand { text: title.to_string(), from_raw_input: false })
}

/// True when a tool call is one of our `run_in_terminal` tool: the adapter
/// puts the full tool name in `_meta.claudeCode.toolName`, and a server that
/// sends no meta may use the full name as the title.
fn _is_run_in_terminal(meta: Option<&serde_json::Map<String, serde_json::Value>>, title: Option<&str>) -> bool {
    let named = meta.and_then(|m| m.get("claudeCode")).and_then(|c| c.get("toolName")).and_then(|n| n.as_str());
    named == Some(MCP_TOOL_FULL_NAME) || title == Some(MCP_TOOL_FULL_NAME)
}

/// A short name of an event for the logs of the refused call events.
fn _event_name(event: &AgentEvent) -> &'static str {
    match event {
        AgentEvent::McpUnavailable { .. } => "McpUnavailable",
        AgentEvent::Terminal(_) => "terminal",
        _ => "other",
    }
}

/// The string `command` (not blank) of the `raw_input` of our tool.
fn _run_command(raw: &serde_json::Value) -> Option<&str> {
    _string_field(raw, "command").filter(|c| !c.trim().is_empty())
}

/// The title of the sidebar row of a `run_in_terminal` call.
fn _run_title(command: Option<&str>) -> String {
    match command {
        Some(command) => format!("Run in terminal: {command}"),
        None => "Run in terminal".to_string(),
    }
}

/// The event of a `run_in_terminal` tool call report of the adapter: none
/// unless it failed (our own terminal row shows the command, its phases and
/// buttons, so the adapter's row would be a duplicate); a failed one is a
/// row titled with the command so a refused call is never invisible.
fn _run_call_event(id: String, status: Option<ToolCallStatus>, command: Option<String>) -> Option<AgentEvent> {
    if status != Some(ToolCallStatus::Failed) {
        opusdm_ipc::debug_log!(TAG, "agent: tool call {id} of run_in_terminal folded into the terminal row");
        return None;
    }
    Some(AgentEvent::ToolCall { id, title: _run_title(command.as_deref()), status: _status_name(ToolCallStatus::Failed), command: None })
}

/// The title of a permission request: for our `run_in_terminal` tool
/// `Run in terminal: <command>` (when `raw_input.command` is a string), else
/// the title of the adapter, else the default.
fn _permission_title(call: &ToolCallUpdate, calls: &mut ExecuteCalls) -> String {
    let title = call.fields.title.as_deref();
    let ours = calls.run_call(&call.tool_call_id.to_string(), call.meta.as_ref(), title, call.fields.raw_input.as_ref());
    if let Some(Some(command)) = ours { return _run_title(Some(&command)); }
    title.map(str::to_string).unwrap_or_else(|| DEFAULT_PERMISSION_TITLE.to_string())
}

/// Maps a session update to an event; updates the sidebar does not show give `None`.
fn _map_update(update: SessionUpdate, calls: &mut ExecuteCalls) -> Option<AgentEvent> {
    match update {
        SessionUpdate::AgentMessageChunk(chunk) => _block_text(chunk.content).map(AgentEvent::Text),
        SessionUpdate::AgentThoughtChunk(chunk) => _block_text(chunk.content).map(AgentEvent::Thought),
        SessionUpdate::ToolCall(call) => {
            let id = call.tool_call_id.to_string();
            if let Some(command) = calls.run_call(&id, call.meta.as_ref(), Some(&call.title), call.raw_input.as_ref()) {
                if _is_ended(Some(call.status)) { calls.forget_run(&id); }
                return _run_call_event(id, Some(call.status), command);
            }
            let kind = calls.kind_for(&call.tool_call_id.to_string(), Some(call.kind), _is_ended(Some(call.status)));
            let command = execute_command(kind, Some(&call.title), call.raw_input.as_ref());
            Some(AgentEvent::ToolCall { id: call.tool_call_id.to_string(), title: call.title, status: _status_name(call.status), command })
        }
        SessionUpdate::ConfigOptionUpdate(update) => Some(AgentEvent::ConfigOptions(map_config_options(&update.config_options))),
        SessionUpdate::ToolCallUpdate(update) => {
            let fields = update.fields;
            let id = update.tool_call_id.to_string();
            if let Some(command) = calls.run_call(&id, update.meta.as_ref(), fields.title.as_deref(), fields.raw_input.as_ref()) {
                if _is_ended(fields.status) { calls.forget_run(&id); }
                return _run_call_event(id, fields.status, command);
            }
            let kind = calls.kind_for(&update.tool_call_id.to_string(), fields.kind, _is_ended(fields.status));
            let command = execute_command(kind, fields.title.as_deref(), fields.raw_input.as_ref());
            Some(AgentEvent::ToolCall {
                id: update.tool_call_id.to_string(),
                title: fields.title.unwrap_or_default(),
                status: fields.status.map(_status_name).unwrap_or_default(),
                command,
            })
        }
        _ => None,
    }
}

/// Serves the ACP connection over `transport`: the handshake, then one turn
/// per prompt, until `Shutdown` or a closed command channel.
async fn _connect(
    transport: impl agent_client_protocol::ConnectTo<Client> + 'static,
    env: Arc<SessionEnv>,
    mut inputs: Inputs,
) -> Result<(), AcpError> {
    Client
        .builder()
        .on_receive_notification(
            {
                let env = env.clone();
                async move |notification: SessionNotification, _cx| {
                    let event = _map_update(notification.update, &mut _lock(&env.execute_calls));
                    match event {
                        Some(AgentEvent::ConfigOptions(options)) => env.emit_options(options),
                        Some(event) => {
                            env.emit(event);
                        }
                        None => opusdm_ipc::debug_log!(TAG, "agent: session update not shown"),
                    }
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            {
                let env = env.clone();
                async move |req: ReadTextFileRequest, responder, _cx| match env.read_file(&req) {
                    Ok(content) => responder.respond(ReadTextFileResponse::new(content)),
                    Err(message) => responder.respond_with_error(_refusal(message)),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let env = env.clone();
                async move |req: WriteTextFileRequest, responder, _cx| match env.write_file(&req) {
                    Ok(()) => responder.respond(WriteTextFileResponse::new()),
                    Err(message) => responder.respond_with_error(_refusal(message)),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let env = env.clone();
                async move |req: RequestPermissionRequest, responder, cx| {
                    // Never await the user inside a handler: it would stop the connection.
                    let title = _permission_title(&req.tool_call, &mut _lock(&env.execute_calls));
                    let options = req.options.iter().map(_permission_choice).collect();
                    let decision = env.open_permission(title, options);
                    cx.spawn(async move {
                        let outcome = match decision.await {
                            Ok(Some(option_id)) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
                            _ => RequestPermissionOutcome::Cancelled,
                        };
                        responder.respond(RequestPermissionResponse::new(outcome))
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let env = env.clone();
                async move |req: CreateTerminalRequest, responder, cx| {
                    if !req.env.is_empty() { opusdm_ipc::err_log!(TAG, "agent: environment of terminal/create ignored ({} variables)", req.env.len()); }
                    let command = _terminal_command(&req.command, &req.args);
                    let output_byte_limit = req.output_byte_limit;
                    let answer = match env.terminal("create", |reply| TerminalRequest::Create { command, cwd: req.cwd, output_byte_limit, reply }) {
                        Ok(answer) => answer,
                        Err(err) => return responder.respond_with_error(err),
                    };
                    cx.spawn(async move {
                        match _terminal_reply(answer, "create").await {
                            Ok(id) => responder.respond(CreateTerminalResponse::new(id.to_string())),
                            Err(err) => responder.respond_with_error(err),
                        }
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let env = env.clone();
                async move |req: TerminalOutputRequest, responder, cx| {
                    let answer = _terminal_id(&req.terminal_id).and_then(|terminal_id| env.terminal("output", |reply| TerminalRequest::Output { terminal_id, reply }));
                    let answer = match answer {
                        Ok(answer) => answer,
                        Err(err) => return responder.respond_with_error(err),
                    };
                    cx.spawn(async move {
                        match _terminal_reply(answer, "output").await {
                            Ok(out) => responder.respond(TerminalOutputResponse::new(out.output, out.truncated).exit_status(out.exit_code.map(_exit_status))),
                            Err(err) => responder.respond_with_error(err),
                        }
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let env = env.clone();
                async move |req: WaitForTerminalExitRequest, responder, cx| {
                    let answer = _terminal_id(&req.terminal_id).and_then(|terminal_id| env.terminal("wait", |reply| TerminalRequest::WaitForExit { terminal_id, reply }));
                    let answer = match answer {
                        Ok(answer) => answer,
                        Err(err) => return responder.respond_with_error(err),
                    };
                    cx.spawn(async move {
                        match _terminal_reply(answer, "wait").await {
                            Ok(code) => responder.respond(WaitForTerminalExitResponse::new(_exit_status(code))),
                            Err(err) => responder.respond_with_error(err),
                        }
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let env = env.clone();
                async move |req: KillTerminalRequest, responder, _cx| {
                    let sent = _terminal_id(&req.terminal_id).and_then(|terminal_id| _notify_terminal(&env, "kill", TerminalRequest::Kill { terminal_id }));
                    match sent {
                        Ok(()) => responder.respond(KillTerminalResponse::new()),
                        Err(err) => responder.respond_with_error(err),
                    }
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let env = env.clone();
                async move |req: ReleaseTerminalRequest, responder, _cx| {
                    let sent = _terminal_id(&req.terminal_id).and_then(|terminal_id| _notify_terminal(&env, "release", TerminalRequest::Release { terminal_id }));
                    match sent {
                        Ok(()) => responder.respond(ReleaseTerminalResponse::new()),
                        Err(err) => responder.respond_with_error(err),
                    }
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(transport, async move |connection: ConnectionTo<Agent>| _serve(&connection, &env, &mut inputs).await)
        .await
}

/// Sends a terminal request that has no reply.
fn _notify_terminal(env: &SessionEnv, what: &str, request: TerminalRequest) -> Result<(), AcpError> {
    if env.emit(AgentEvent::Terminal(request)) { return Ok(()); }
    Err(_refusal(format!("the terminal {what} request could not reach the sidebar")))
}

/// Handles a command that does not depend on the session state. Returns
/// `false` for `Shutdown`.
fn _side_command(env: &SessionEnv, command: AgentCommand) -> bool {
    match command {
        AgentCommand::Permission { id, option_id } => env.broker.reply(id, option_id),
        AgentCommand::Shutdown => return false,
        AgentCommand::Cancel => opusdm_ipc::err_log!(TAG, "agent: cancel with no turn running ignored"),
        AgentCommand::Prompt(_) => {
            opusdm_ipc::err_log!(TAG, "agent: prompt during a turn refused");
            env.emit(AgentEvent::Error(BUSY_MESSAGE.to_string()));
        }
        AgentCommand::SetConfig { config_id, value } => env.config_failed(format!("{CONFIG_BUSY_MESSAGE} ({config_id} {value:?} not set)")),
    }
    true
}

/// A command read while the session could not run it yet, run in order
/// once the session is idle.
enum Queued {
    /// A prompt (from the handshake or while a `SetConfig` waited).
    Prompt(String),
    /// A config change asked while an earlier one waited for its answer.
    SetConfig { config_id: String, value: String },
}

/// Sends `session/set_config_option` and reports its answer as
/// `ConfigOptions` (or `ConfigError` and the unchanged options). The
/// commands that arrive meanwhile are watched: prompts and config changes
/// are queued, a Cancel drops the queued prompts (and ends their turn), the
/// rest is handled as usual. Returns `false` when the session must end
/// (`Shutdown`, closed commands); a closed connection is returned as the
/// error, for the session end to report.
async fn _set_config(
    connection: &ConnectionTo<Agent>,
    env: &SessionEnv,
    session_id: &SessionId,
    inputs: &mut Inputs,
    queued: &mut VecDeque<Queued>,
    config_id: String,
    value: String,
) -> Result<bool, AcpError> {
    opusdm_ipc::debug_log!(TAG, "agent: setting {config_id} to {value:?}");
    let request = SetSessionConfigOptionRequest::new(session_id.clone(), config_id.clone(), SessionConfigOptionValue::value_id(value.clone()));
    let answer = connection.send_request(request).block_task().fuse();
    futures::pin_mut!(answer);
    let result = loop {
        select! {
            res = answer => break res,
            command = inputs.next() => match command {
                Some(AgentCommand::Prompt(text)) => queued.push_back(Queued::Prompt(text)),
                Some(AgentCommand::SetConfig { config_id, value }) => queued.push_back(Queued::SetConfig { config_id, value }),
                Some(AgentCommand::Cancel) => _cancel_queued_prompts(env, queued),
                Some(command) => if !_side_command(env, command) { return Ok(false) },
                None => return Ok(false),
            },
        }
    };
    match result {
        Ok(response) => {
            opusdm_ipc::debug_log!(TAG, "agent: {config_id} set to {value:?}");
            env.emit_options(map_config_options(&response.config_options));
        }
        Err(err) if is_incoming_transport_closed(&err) => {
            opusdm_ipc::debug_log!(TAG, "agent: the config change ended with the closed connection, the session end reports it");
            return Err(err);
        }
        Err(err) => env.config_failed(format!("The agent did not set {config_id} to {value:?}: {err}")),
    }
    Ok(true)
}

/// A Cancel while no turn runs: drops the queued prompts and ends their turn
/// (the sidebar counts a sent prompt as a running turn); logged when there
/// is none.
fn _cancel_queued_prompts(env: &SessionEnv, queued: &mut VecDeque<Queued>) {
    let before = queued.len();
    queued.retain(|q| !matches!(q, Queued::Prompt(_)));
    if queued.len() == before {
        opusdm_ipc::err_log!(TAG, "agent: cancel with no turn running ignored");
        return;
    }
    env.emit(AgentEvent::TurnEnded(CANCELLED_STOP_REASON.to_string()));
}

/// The handshake and the turns of one connection.
async fn _serve(connection: &ConnectionTo<Agent>, env: &Arc<SessionEnv>, inputs: &mut Inputs) -> Result<(), AcpError> {
    let capabilities = ClientCapabilities::new().terminal(true).fs(FileSystemCapabilities::new().read_text_file(true).write_text_file(true));
    let cwd = env.cwd.clone();
    let handshake = async {
        connection.send_request(InitializeRequest::new(ProtocolVersion::V1).client_capabilities(capabilities)).block_task().await?;
        let session = connection.send_request(_new_session_request(cwd, env.system_prompt_append.as_deref(), env.mcp.as_ref())).block_task().await?;
        Ok::<_, AcpError>((session.session_id, session.config_options))
    }
    .fuse();
    futures::pin_mut!(handshake);
    // Commands are watched during the handshake too, so Shutdown can stop a
    // server that never answers. No timeout: a first `npx` download is slow.
    let mut queued = VecDeque::new();
    let (session_id, config_options) = loop {
        select! {
            res = handshake => break res?,
            command = inputs.next() => match command {
                Some(AgentCommand::Prompt(text)) => queued.push_back(Queued::Prompt(text)),
                Some(AgentCommand::Cancel) if !queued.is_empty() => {
                    queued.clear();
                    env.emit(AgentEvent::TurnEnded(CANCELLED_STOP_REASON.to_string()));
                }
                Some(command) => if !_side_command(env, command) { return Ok(()) },
                None => return Ok(()),
            },
        }
    };
    env.emit(AgentEvent::Status(AgentStatus::Ready));
    // Dropped when this function returns, which ends the hello wait.
    let _hello_guard = if env.mcp.is_some() { _start_hello_wait(env) } else { None };
    match config_options {
        Some(options) => env.emit_options(map_config_options(&options)),
        None => opusdm_ipc::debug_log!(TAG, "agent: the server offers no config options"),
    }
    loop {
        let next = match queued.pop_front() {
            Some(next) => next,
            None => match inputs.next().await {
                Some(AgentCommand::Prompt(text)) => Queued::Prompt(text),
                Some(AgentCommand::SetConfig { config_id, value }) => Queued::SetConfig { config_id, value },
                Some(command) => {
                    if !_side_command(env, command) { return Ok(()); }
                    continue;
                }
                None => return Ok(()),
            },
        };
        let text = match next {
            Queued::Prompt(text) => text,
            Queued::SetConfig { config_id, value } => {
                if !_set_config(connection, env, &session_id, inputs, &mut queued, config_id, value).await? { return Ok(()); }
                continue;
            }
        };
        let turn = connection.send_request(PromptRequest::new(session_id.clone(), vec![ContentBlock::Text(TextContent::new(text))])).block_task().fuse();
        futures::pin_mut!(turn);
        let outcome: Result<StopReason, AcpError> = loop {
            select! {
                res = turn => break res.map(|response| response.stop_reason),
                command = inputs.next() => match command {
                    Some(AgentCommand::Cancel) => {
                        env.broker.cancel_all();
                        connection.send_notification(CancelNotification::new(session_id.clone()))?;
                    }
                    Some(command) => if !_side_command(env, command) { return Ok(()) },
                    None => return Ok(()),
                },
            }
        };
        match outcome {
            Ok(stop) => {
                env.emit(AgentEvent::TurnEnded(format!("{stop:?}")));
            }
            // The connection is gone (the server died): the session end
            // reports it once, with the exit status and the stderr tail.
            Err(err) if is_incoming_transport_closed(&err) => {
                opusdm_ipc::debug_log!(TAG, "agent: the prompt ended with the closed connection, the session end reports it");
                return Err(err);
            }
            Err(err) => {
                opusdm_ipc::err_log!(TAG, "agent: prompt failed: {err}");
                env.emit(AgentEvent::Error(format!("The agent failed the prompt: {err}")));
                env.emit(AgentEvent::TurnEnded(FAILED_STOP_REASON.to_string()));
            }
        }
    }
}

/// Starts the hello wait of an MCP session: a detached thread that holds
/// only a `Weak<SessionEnv>`. When `hello_timeout` passes without a hello,
/// it logs and sends `McpUnavailable { restart: true }` once. Returns its
/// guard: dropping it (the end of `_serve`) ends the thread at once. A
/// thread that cannot start is logged and the wait is skipped.
fn _start_hello_wait(env: &Arc<SessionEnv>) -> Option<std::sync::mpsc::Sender<()>> {
    let (guard, stopped) = std::sync::mpsc::channel::<()>();
    let weak = Arc::downgrade(env);
    let timeout = env.hello_timeout;
    let spawned = std::thread::Builder::new().name(HELLO_THREAD_NAME.to_string()).spawn(move || {
        if stopped.recv_timeout(timeout) != Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            return opusdm_ipc::debug_log!(TAG, "agent: the session ended during the MCP hello wait");
        }
        _hello_timed_out(&weak, timeout);
    });
    match spawned {
        Ok(_) => Some(guard),
        Err(err) => {
            opusdm_ipc::err_log!(TAG, "agent: cannot start the MCP hello wait, a missing hello will not be noticed: {err}");
            None
        }
    }
}

/// The end of the hello wait: reports a missing hello of the session in
/// `weak` (a session gone meanwhile is logged).
fn _hello_timed_out(weak: &Weak<SessionEnv>, timeout: Duration) {
    let Some(env) = weak.upgrade() else {
        return opusdm_ipc::err_log!(TAG, "agent: the session was gone at the end of the MCP hello wait");
    };
    if env.mcp_hello.load(Ordering::SeqCst) { return opusdm_ipc::debug_log!(TAG, "agent: the MCP helper said hello in time"); }
    opusdm_ipc::err_log!(TAG, "agent: the MCP helper did not say hello within {}s of Ready", timeout.as_secs());
    let message = format!("The run in terminal tool did not start: {MCP_FALLBACK_NOTE}");
    env.emit_call(AgentEvent::McpUnavailable { message, restart: true });
}

/// How a wait of a `run_in_terminal` call ended.
enum Wake<T> {
    /// The GTK side answered (an error when it refused or dropped the request).
    Reply(Result<T, String>),
    /// The helper cancelled the call (closed its connection).
    Cancelled,
    /// The session thread ended.
    Ended,
}

/// Blocks until `answer` gets a reply, `cancelled` fires (when given) or
/// the session ends. A closed `answer` (the sidebar dropped the request) is
/// an error reply, logged.
fn _wait_reply<T>(answer: &async_channel::Receiver<Result<T, String>>, cancelled: Option<&async_channel::Receiver<()>>, ended: &async_channel::Receiver<()>, what: &str) -> Wake<T> {
    futures::executor::block_on(async {
        let reply = answer.recv().fuse();
        let cancel = match cancelled {
            Some(cancelled) => cancelled.recv().map(|_| ()).boxed(),
            None => futures::future::pending::<()>().boxed(),
        }
        .fuse();
        let end = ended.recv().fuse();
        futures::pin_mut!(reply, cancel, end);
        select! {
            res = reply => match res {
                Ok(res) => Wake::Reply(res),
                Err(_) => {
                    opusdm_ipc::err_log!(TAG, "agent: the sidebar dropped the {what} request of a run_in_terminal call");
                    Wake::Reply(Err(format!("the sidebar dropped the terminal {what} request")))
                }
            },
            () = cancel => Wake::Cancelled,
            _ = end => Wake::Ended,
        }
    })
}

/// Why a `run_in_terminal` call stopped after its terminal was created.
enum Stop {
    /// The helper cancelled the call.
    Cancelled,
    /// The session ended.
    Ended,
    /// A request failed; the message goes back to the helper.
    Failed(String),
}

/// The terminal side of the MCP socket for one session: runs the calls
/// through the same terminal requests as `terminal/create` (so the sidebar
/// runs them on the same path). Holds only a `Weak<SessionEnv>`: the
/// listener owns it, the session thread owns the listener.
struct SessionCallHandler {
    /// The session, gone once its thread ended.
    env: Weak<SessionEnv>,
}

impl SessionCallHandler {
    /// The session, or the logged error of a call whose session is gone.
    fn _env(&self) -> Result<Arc<SessionEnv>, String> {
        self.env.upgrade().ok_or_else(|| {
            opusdm_ipc::err_log!(TAG, "agent: a run_in_terminal call came for a session that is gone");
            SESSION_ENDED.to_string()
        })
    }

    /// Sends a terminal request built by `make` and returns the receiver
    /// of its reply. The `Arc` of the session is not kept while waiting.
    fn _request<T>(&self, what: &str, make: impl FnOnce(async_channel::Sender<Result<T, String>>) -> TerminalRequest) -> Result<async_channel::Receiver<Result<T, String>>, String> {
        let env = self._env()?;
        let (reply, answer) = async_channel::bounded(1);
        if env.emit_call(AgentEvent::Terminal(make(reply))) { return Ok(answer); }
        opusdm_ipc::err_log!(TAG, "agent: the {what} request of a run_in_terminal call could not reach the sidebar");
        Err(format!("the terminal {what} request could not reach the sidebar"))
    }

    /// Sends a terminal request that has no reply; a failure is logged.
    fn _notify(&self, what: &str, request: TerminalRequest) {
        let Ok(env) = self._env() else { return };
        if !env.emit_call(AgentEvent::Terminal(request)) { opusdm_ipc::err_log!(TAG, "agent: the {what} of a run_in_terminal call could not reach the sidebar"); }
    }

    /// Waits for the end of terminal `id`, then reads its output (cut to
    /// [`MCP_OUTPUT_LIMIT`]): the reply of the call.
    fn _drive(&self, id: u64, cancelled: &async_channel::Receiver<()>, ended: &async_channel::Receiver<()>) -> Result<CallReply, Stop> {
        let wait = self._request("wait", |reply| TerminalRequest::WaitForExit { terminal_id: id, reply }).map_err(Stop::Failed)?;
        let exit_code = match _wait_reply(&wait, Some(cancelled), ended, "wait") {
            Wake::Reply(res) => res.map_err(Stop::Failed)?,
            Wake::Cancelled => return Err(Stop::Cancelled),
            Wake::Ended => return Err(Stop::Ended),
        };
        let output = self._request("output", |reply| TerminalRequest::Output { terminal_id: id, reply }).map_err(Stop::Failed)?;
        let out = match _wait_reply(&output, Some(cancelled), ended, "output") {
            Wake::Reply(res) => res.map_err(Stop::Failed)?,
            Wake::Cancelled => return Err(Stop::Cancelled),
            Wake::Ended => return Err(Stop::Ended),
        };
        let out = limit_output(out, Some(MCP_OUTPUT_LIMIT));
        Ok(CallReply { output: out.output, truncated: out.truncated, exit_code })
    }

    /// A cancel that came before the create was answered: waits for the
    /// answer (or the session end) and interrupts and forgets the terminal.
    fn _cancel_pending_create(&self, created: &async_channel::Receiver<Result<u64, String>>, ended: &async_channel::Receiver<()>) -> String {
        opusdm_ipc::debug_log!(TAG, "agent: a run_in_terminal call was cancelled before its terminal existed");
        // On purpose: the create answer is awaited (not dropped) so a terminal
        // created after the cancel is still interrupted and forgotten. The
        // wait is bounded by the session end (`ended`), never forever.
        match _wait_reply(created, None, ended, "create") {
            Wake::Reply(Ok(id)) => {
                self._notify("kill", TerminalRequest::Kill { terminal_id: id });
                self._notify("release", TerminalRequest::Release { terminal_id: id });
            }
            Wake::Reply(Err(message)) => opusdm_ipc::debug_log!(TAG, "agent: the cancelled call's terminal was refused: {message}"),
            Wake::Cancelled | Wake::Ended => opusdm_ipc::err_log!(TAG, "agent: the session ended before the cancelled call's terminal existed"),
        }
        CALL_CANCELLED.to_string()
    }
}

impl CallHandler for SessionCallHandler {
    /// The helper started: records the hello (a session gone is logged).
    fn hello(&self) {
        let Ok(env) = self._env() else { return };
        opusdm_ipc::debug_log!(TAG, "agent: the MCP helper said hello");
        env.mcp_hello.store(true, Ordering::SeqCst);
    }

    /// Runs `command` in the target terminal: `Create` (with
    /// [`MCP_OUTPUT_LIMIT`]), `WaitForExit`, `Output`, `Release`. A cancel
    /// sends `Kill` and `Release` and returns `Err("cancelled")`; the end of
    /// the session returns `Err("the agent session ended")`. Every error is
    /// logged. Blocks the calling connection thread.
    fn run(&self, command: String, cancelled: async_channel::Receiver<()>) -> Result<CallReply, String> {
        let ended = self._env()?.ended.clone();
        opusdm_ipc::debug_log!(TAG, "agent: run_in_terminal call ({} bytes)", command.len());
        let created = self._request("create", |reply| TerminalRequest::Create { command, cwd: None, output_byte_limit: Some(MCP_OUTPUT_LIMIT), reply })?;
        let id = match _wait_reply(&created, Some(&cancelled), &ended, "create") {
            Wake::Reply(Ok(id)) => id,
            Wake::Reply(Err(message)) => {
                opusdm_ipc::err_log!(TAG, "agent: a run_in_terminal call was refused: {message}");
                return Err(message);
            }
            Wake::Cancelled => return Err(self._cancel_pending_create(&created, &ended)),
            Wake::Ended => {
                opusdm_ipc::err_log!(TAG, "agent: the session ended while a run_in_terminal call waited for its terminal");
                return Err(SESSION_ENDED.to_string());
            }
        };
        match self._drive(id, &cancelled, &ended) {
            Ok(reply) => {
                self._notify("release", TerminalRequest::Release { terminal_id: id });
                Ok(reply)
            }
            Err(Stop::Cancelled) => {
                opusdm_ipc::debug_log!(TAG, "agent: run_in_terminal call on terminal {id} cancelled, interrupting it");
                self._notify("kill", TerminalRequest::Kill { terminal_id: id });
                self._notify("release", TerminalRequest::Release { terminal_id: id });
                Err(CALL_CANCELLED.to_string())
            }
            Err(Stop::Ended) => {
                opusdm_ipc::err_log!(TAG, "agent: the session ended while the run_in_terminal call on terminal {id} ran");
                Err(SESSION_ENDED.to_string())
            }
            Err(Stop::Failed(message)) => {
                opusdm_ipc::err_log!(TAG, "agent: the run_in_terminal call on terminal {id} failed: {message}");
                self._notify("release", TerminalRequest::Release { terminal_id: id });
                Err(message)
            }
        }
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod client_tests;

#[cfg(test)]
mod execute_command_tests {
    use super::*;
    use serde_json::json;

    const EXEC: Option<ToolKind> = Some(ToolKind::Execute);

    /// The command text only.
    fn cmd(kind: Option<ToolKind>, title: Option<&str>, raw: Option<&serde_json::Value>) -> Option<String> {
        execute_command(kind, title, raw).map(|c| c.text)
    }

    /// The command text only.
    fn text(command: Option<ServerCommand>) -> Option<String> {
        command.map(|c| c.text)
    }

    #[test]
    fn claude_shape_takes_raw_input_command() {
        assert_eq!(cmd(EXEC, Some("ls -la"), Some(&json!({"command": "ls -la", "description": "list"}))), Some("ls -la".into()));
    }

    #[test]
    fn pi_shape_takes_cmd_over_the_generic_title() {
        assert_eq!(cmd(EXEC, Some("bash"), Some(&json!({"cmd": "git status"}))), Some("git status".into()));
    }

    #[test]
    fn nested_args_or_input_command_is_found() {
        assert_eq!(cmd(EXEC, Some("bash"), Some(&json!({"args": {"command": "a"}}))), Some("a".into()));
        assert_eq!(cmd(EXEC, Some("bash"), Some(&json!({"input": {"cmd": "b"}}))), Some("b".into()));
    }

    #[test]
    fn the_title_is_the_fallback() {
        assert_eq!(cmd(EXEC, Some("make test"), None), Some("make test".into()));
        assert_eq!(cmd(EXEC, Some("make test"), Some(&json!({"other": 1}))), Some("make test".into()));
    }

    #[test]
    fn the_generic_or_empty_title_is_ignored() {
        assert_eq!(cmd(EXEC, Some("Terminal"), None), None);
        assert_eq!(cmd(EXEC, Some(""), None), None);
        assert_eq!(cmd(EXEC, None, None), None);
        assert_eq!(cmd(EXEC, Some("Terminal"), Some(&json!({"command": "ls"}))), Some("ls".into()));
    }

    #[test]
    fn pi_bash_title_is_generic_any_case() {
        for title in ["bash", "Bash", " BASH ", "terminal", "TERMINAL"] {
            assert_eq!(execute_command(EXEC, Some(title), None), None, "{title}");
        }
        assert_eq!(text(execute_command(EXEC, Some("bash -c ls"), None)), Some("bash -c ls".into()));
    }

    #[test]
    fn the_source_tells_a_finished_command_from_a_title() {
        let raw = execute_command(EXEC, Some("x"), Some(&json!({"command": "ls"}))).unwrap();
        let title = execute_command(EXEC, Some("ls"), None).unwrap();
        assert!(raw.from_raw_input);
        assert!(!title.from_raw_input);
    }

    #[test]
    fn an_update_without_a_kind_keeps_the_execute_kind_of_its_call() {
        let mut calls = ExecuteCalls::default();
        assert_eq!(calls.kind_for("a", Some(ToolKind::Execute), false), Some(ToolKind::Execute));
        assert_eq!(calls.kind_for("a", None, false), Some(ToolKind::Execute));
        assert_eq!(calls.kind_for("b", None, false), None);
        assert_eq!(calls.kind_for("c", Some(ToolKind::Read), false), Some(ToolKind::Read));
        assert_eq!(calls.kind_for("c", None, false), None);
        // The end of the call forgets it.
        assert_eq!(calls.kind_for("a", None, true), Some(ToolKind::Execute));
        assert_eq!(calls.kind_for("a", None, false), None);
        assert_eq!(calls.len(), 0);
    }

    #[test]
    fn the_remembered_calls_are_bounded() {
        let mut calls = ExecuteCalls::default();
        for n in 0..(MAX_EXECUTE_CALLS * 3) {
            calls.kind_for(&n.to_string(), Some(ToolKind::Execute), false);
            assert!(calls.len() <= MAX_EXECUTE_CALLS);
        }
    }

    #[test]
    fn a_kind_other_than_execute_gives_none() {
        for kind in [None, Some(ToolKind::Read), Some(ToolKind::Edit), Some(ToolKind::Search), Some(ToolKind::Other)] {
            assert_eq!(cmd(kind, Some("ls"), Some(&json!({"command": "ls"}))), None, "{kind:?}");
        }
    }

    #[test]
    fn a_non_string_or_empty_command_is_ignored() {
        assert_eq!(cmd(EXEC, None, Some(&json!({"command": 5}))), None);
        assert_eq!(cmd(EXEC, None, Some(&json!({"command": ["ls"]}))), None);
        assert_eq!(cmd(EXEC, None, Some(&json!({"command": ""}))), None);
        assert_eq!(cmd(EXEC, None, Some(&json!({"command": "  ", "cmd": "ls"}))), Some("ls".into()));
        assert_eq!(cmd(EXEC, None, Some(&json!("ls"))), None);
    }

    #[test]
    fn a_very_long_command_is_kept_whole() {
        let long = "x".repeat(100_000);
        assert_eq!(cmd(EXEC, None, Some(&json!({"command": long}))), Some(long));
    }

    #[test]
    fn control_characters_are_returned_as_they_are() {
        assert_eq!(cmd(EXEC, None, Some(&json!({"command": "echo \u{7}x"}))), Some("echo \u{7}x".into()));
    }

    /// The `_meta` an adapter puts on the calls of `name`.
    fn meta_of(name: &str) -> agent_client_protocol::schema::v1::Meta {
        json!({"claudeCode": {"toolName": name}}).as_object().unwrap().clone()
    }

    /// A tool call update report of the adapter for `name`.
    fn report(id: &str, name: &str, status: ToolCallStatus, raw: serde_json::Value) -> SessionUpdate {
        let fields = agent_client_protocol::schema::v1::ToolCallUpdateFields::new().status(status).raw_input(raw);
        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id.to_string(), fields).meta(meta_of(name)))
    }

    #[test]
    fn run_in_terminal_tool_calls_are_folded_into_our_row() {
        let mut calls = ExecuteCalls::default();
        let raw = json!({"command": "ls"});
        for status in [ToolCallStatus::Pending, ToolCallStatus::InProgress] {
            assert!(_map_update(report("t1", MCP_TOOL_FULL_NAME, status, raw.clone()), &mut calls).is_none(), "{status:?}");
        }
        // The first report, a ToolCall, with the title only.
        let call = agent_client_protocol::schema::v1::ToolCall::new("t2".to_string(), MCP_TOOL_FULL_NAME).kind(ToolKind::Execute);
        assert!(_map_update(SessionUpdate::ToolCall(call), &mut calls).is_none());
        // An update that lost its meta still belongs to a remembered id.
        let fields = agent_client_protocol::schema::v1::ToolCallUpdateFields::new().status(ToolCallStatus::InProgress);
        assert!(_map_update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("t1".to_string(), fields)), &mut calls).is_none());
        assert!(_map_update(report("t1", MCP_TOOL_FULL_NAME, ToolCallStatus::Completed, raw), &mut calls).is_none());
    }

    #[test]
    fn a_failed_run_in_terminal_call_is_shown() {
        let mut calls = ExecuteCalls::default();
        assert!(_map_update(report("t1", MCP_TOOL_FULL_NAME, ToolCallStatus::InProgress, json!({"command": "make test"})), &mut calls).is_none());
        let fields = agent_client_protocol::schema::v1::ToolCallUpdateFields::new().status(ToolCallStatus::Failed);
        match _map_update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("t1".to_string(), fields)), &mut calls) {
            Some(AgentEvent::ToolCall { id, title, status, command }) => {
                assert_eq!((id.as_str(), title.as_str(), status.as_str()), ("t1", "Run in terminal: make test", "failed"));
                assert!(command.is_none());
            }
            other => panic!("{other:?}"),
        }
        match _map_update(report("t9", MCP_TOOL_FULL_NAME, ToolCallStatus::Failed, json!({})), &mut calls) {
            Some(AgentEvent::ToolCall { title, .. }) => assert_eq!(title, "Run in terminal"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_permission_title_shows_the_command() {
        let mut calls = ExecuteCalls::default();
        let fields = |raw: serde_json::Value| agent_client_protocol::schema::v1::ToolCallUpdateFields::new().title("adapter title").raw_input(raw);
        let with_meta = ToolCallUpdate::new("p1".to_string(), fields(json!({"command": "ls -la"}))).meta(meta_of(MCP_TOOL_FULL_NAME));
        assert_eq!(_permission_title(&with_meta, &mut calls), "Run in terminal: ls -la");
        // Without meta: the id seen as ours before, and the full name as title.
        let no_meta = ToolCallUpdate::new("p1".to_string(), fields(json!({"command": "pwd"})));
        assert_eq!(_permission_title(&no_meta, &mut calls), "Run in terminal: pwd");
        let by_title = agent_client_protocol::schema::v1::ToolCallUpdateFields::new().title(MCP_TOOL_FULL_NAME).raw_input(json!({"command": "id"}));
        assert_eq!(_permission_title(&ToolCallUpdate::new("p2".to_string(), by_title), &mut calls), "Run in terminal: id");
        // No string command: the adapter's title.
        let odd = ToolCallUpdate::new("p3".to_string(), fields(json!({"command": 5}))).meta(meta_of(MCP_TOOL_FULL_NAME));
        assert_eq!(_permission_title(&odd, &mut calls), "adapter title");
    }

    #[test]
    fn other_mcp_tools_are_shown_as_today() {
        let mut calls = ExecuteCalls::default();
        let other = "mcp__other__tool";
        match _map_update(report("o1", other, ToolCallStatus::Pending, json!({"command": "ls"})), &mut calls) {
            Some(AgentEvent::ToolCall { id, status, .. }) => assert_eq!((id.as_str(), status.as_str()), ("o1", "pending")),
            other => panic!("{other:?}"),
        }
        let fields = agent_client_protocol::schema::v1::ToolCallUpdateFields::new().title("Other").raw_input(json!({"command": "ls"}));
        let plain = ToolCallUpdate::new("o2".to_string(), fields).meta(meta_of(other));
        assert_eq!(_permission_title(&plain, &mut calls), "Other");
        let none = ToolCallUpdate::new("o3".to_string(), agent_client_protocol::schema::v1::ToolCallUpdateFields::new());
        assert_eq!(_permission_title(&none, &mut calls), DEFAULT_PERMISSION_TITLE);
        // An execute row keeps its command and buttons.
        let call = agent_client_protocol::schema::v1::ToolCall::new("e1".to_string(), "ls").kind(ToolKind::Execute).raw_input(json!({"command": "ls"}));
        match _map_update(SessionUpdate::ToolCall(call), &mut calls) {
            Some(AgentEvent::ToolCall { command: Some(c), .. }) => assert_eq!(c.text, "ls"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_remembered_run_calls_are_bounded() {
        let mut calls = ExecuteCalls::default();
        for n in 0..(MAX_EXECUTE_CALLS * 3) {
            calls.run_call(&n.to_string(), Some(&meta_of(MCP_TOOL_FULL_NAME)), None, None);
            assert!(calls.run_ids.len() <= MAX_EXECUTE_CALLS);
        }
    }

    #[test]
    fn an_ended_run_call_is_forgotten_and_a_running_one_survives() {
        let mut calls = ExecuteCalls::default();
        assert!(_map_update(report("long", MCP_TOOL_FULL_NAME, ToolCallStatus::InProgress, json!({"command": "sleep 9"})), &mut calls).is_none());
        for n in 0..(MAX_EXECUTE_CALLS * 3) {
            let id = format!("c{n}");
            assert!(_map_update(report(&id, MCP_TOOL_FULL_NAME, ToolCallStatus::Completed, json!({"command": "ls"})), &mut calls).is_none());
            assert!(calls.run_call(&id, None, None, None).is_none(), "{id} must be forgotten");
        }
        assert_eq!(calls.run_ids.len(), 1);
        let fields = agent_client_protocol::schema::v1::ToolCallUpdateFields::new().status(ToolCallStatus::Failed);
        match _map_update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("long".to_string(), fields)), &mut calls) {
            Some(AgentEvent::ToolCall { title, .. }) => assert_eq!(title, "Run in terminal: sleep 9"),
            other => panic!("{other:?}"),
        }
        assert!(calls.run_ids.is_empty());
    }

    #[test]
    fn a_huge_or_control_character_command_passes_through_the_permission_title() {
        let mut calls = ExecuteCalls::default();
        for command in ["x".repeat(100_000), "echo \u{7}\u{1b}[31m\nx".to_string()] {
            let fields = agent_client_protocol::schema::v1::ToolCallUpdateFields::new().raw_input(json!({"command": command}));
            let call = ToolCallUpdate::new("h".to_string(), fields).meta(meta_of(MCP_TOOL_FULL_NAME));
            assert_eq!(_permission_title(&call, &mut calls), format!("Run in terminal: {command}"));
        }
    }
}
