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
//! Mirrors lapce `goldenide-proxy/src/agent/session.rs` and `process.rs`.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use agent_client_protocol::schema::v1::{
    CancelNotification, ClientCapabilities, ContentBlock, CreateTerminalRequest, CreateTerminalResponse, FileSystemCapabilities, InitializeRequest,
    KillTerminalRequest, KillTerminalResponse, NewSessionRequest, PermissionOption, PermissionOptionKind, PromptRequest, ReadTextFileRequest, ReadTextFileResponse, ReleaseTerminalRequest,
    ReleaseTerminalResponse, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse, SelectedPermissionOutcome,
    SessionConfigOptionValue, SessionId, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest, StopReason, TerminalExitStatus, TerminalId, TerminalOutputRequest, TerminalOutputResponse, TextContent,
    ToolCallStatus, ToolKind, WaitForTerminalExitRequest, WaitForTerminalExitResponse, WriteTextFileRequest, WriteTextFileResponse,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::{is_incoming_transport_closed, AcpAgent, AcpAgentConfig, Agent, ByteStreams, Client, ConnectionTo, Error as AcpError};
use futures::channel::oneshot;
use futures::future::FusedFuture;
use futures::stream::{BoxStream, StreamExt};
use futures::{select, AsyncRead, AsyncReadExt, FutureExt};

use super::config::AgentConfig;
use super::guard::system_prompt_append;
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
    /// (beginning with `Starting`) on the same channel.
    pub fn restart(&mut self, config: &AgentConfig, cwd: PathBuf) {
        let next = {
            let mut current = _lock(&self.generation);
            *current += 1;
            *current
        };
        if self.commands.try_send(AgentCommand::Shutdown).is_err() {
            opusdm_ipc::debug_log!(TAG, "agent: the replaced session had already ended");
        }
        self.process.kill();
        let (commands, process, root) = _spawn_session(_launch(config), cwd, self.events_tx.clone(), self.generation.clone(), next);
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
/// [`system_prompt_append`]); the other servers get no `_meta`. Never
/// panics: a server that cannot start (or an empty `Custom` command, which
/// spawns nothing) is reported as `Error` followed by
/// `Status(Disconnected)` on the events channel, and logged.
pub fn start(config: &AgentConfig, cwd: PathBuf) -> AgentHandle {
    _start(_launch(config), cwd)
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
}

/// The launch of the server chosen in `config`: the one place that maps a
/// config to what is spawned and to the system prompt append.
fn _launch(config: &AgentConfig) -> ServerLaunch {
    let (program, args) = config.resolved();
    ServerLaunch { program, args, system_prompt_append: system_prompt_append(config.server) }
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
/// adds to its standard system prompt; the string form would replace it),
/// with no `_meta` at all when `append` is `None`.
fn _new_session_request(cwd: PathBuf, append: Option<&str>) -> NewSessionRequest {
    let request = NewSessionRequest::new(cwd);
    let Some(append) = append else { return request };
    let mut system_prompt = serde_json::Map::new();
    system_prompt.insert("append".to_string(), serde_json::Value::String(append.to_string()));
    let mut meta = serde_json::Map::new();
    meta.insert("systemPrompt".to_string(), serde_json::Value::Object(system_prompt));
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
    let ServerLaunch { program, args, system_prompt_append } = launch;
    let (commands_tx, commands_rx) = async_channel::unbounded();
    let (stop_tx, stop_rx) = async_channel::unbounded();
    let process = ServerProcess::default();
    let root = FileRoot::new(cwd.clone());
    let env = Arc::new(SessionEnv {
        events,
        generation,
        session_generation,
        broker: PermissionBroker::default(),
        cwd,
        root: root.clone(),
        system_prompt_append,
        process: process.clone(),
        stop: stop_tx,
        receiver_gone: AtomicBool::new(false),
        execute_calls: Mutex::new(ExecuteCalls::default()),
        config_options: Mutex::new(Vec::new()),
    });
    if program.trim().is_empty() {
        env.fail("The agent server command is empty: choose a server or set the command in Preferences".to_string());
        return (commands_tx, process, root);
    }
    env.emit(AgentEvent::Status(AgentStatus::Starting));
    let inputs = _inputs(commands_rx, stop_rx);
    let thread_env = env.clone();
    let spawned = std::thread::Builder::new().name(THREAD_NAME.to_string()).spawn(move || _session_thread(thread_env, program, args, inputs));
    if let Err(err) = spawned { env.fail(format!("Cannot start the agent thread: {err}")); }
    (commands_tx, process, root)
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

/// Body of the session thread: runs the session, then kills what is left
/// of the server and reports the end.
fn _session_thread(env: Arc<SessionEnv>, program: String, args: Vec<String>, inputs: Inputs) {
    let result = futures::executor::block_on(_run_session(&env, &program, args, inputs));
    env.process.release();
    env.broker.cancel_all();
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

/// Spawns the server and serves the connection until a `Shutdown`, a closed
/// command channel or the end of the server. The error carries the tail of
/// the server's stderr.
async fn _run_session(env: &Arc<SessionEnv>, program: &str, args: Vec<String>, inputs: Inputs) -> Result<(), String> {
    let agent = AcpAgent::new(AcpAgentConfig::new(program).args(args));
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
    system_prompt_append: Option<&'static str>,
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
        if *current != self.session_generation {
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

/// Maps a session update to an event; updates the sidebar does not show give `None`.
fn _map_update(update: SessionUpdate, calls: &mut ExecuteCalls) -> Option<AgentEvent> {
    match update {
        SessionUpdate::AgentMessageChunk(chunk) => _block_text(chunk.content).map(AgentEvent::Text),
        SessionUpdate::AgentThoughtChunk(chunk) => _block_text(chunk.content).map(AgentEvent::Thought),
        SessionUpdate::ToolCall(call) => {
            let kind = calls.kind_for(&call.tool_call_id.to_string(), Some(call.kind), _is_ended(Some(call.status)));
            let command = execute_command(kind, Some(&call.title), call.raw_input.as_ref());
            Some(AgentEvent::ToolCall { id: call.tool_call_id.to_string(), title: call.title, status: _status_name(call.status), command })
        }
        SessionUpdate::ConfigOptionUpdate(update) => Some(AgentEvent::ConfigOptions(map_config_options(&update.config_options))),
        SessionUpdate::ToolCallUpdate(update) => {
            let fields = update.fields;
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
                    let title = req.tool_call.fields.title.clone().unwrap_or_else(|| DEFAULT_PERMISSION_TITLE.to_string());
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
        let session = connection.send_request(_new_session_request(cwd, env.system_prompt_append)).block_task().await?;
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
}
