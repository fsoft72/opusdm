//! The agent session of one terminal window: the glue between the sidebar
//! (`agent::sidebar`, UI only), the ACP client (`agent::client`) and the
//! terminal bridge (`agent::exec`).
//!
//! The session starts with the sidebar (on the first toggle of the window)
//! in the directory of the target terminal. It turns the user's actions
//! (prompt, Stop, Restart, permission answers) into `AgentCommand`s and the
//! `AgentEvent`s of the client into sidebar content, and serves the
//! agent's terminal requests by typing the commands into the target
//! terminal through the bridge. Closing the sidebar does not stop it;
//! closing the window does.
//!
//! # Ownership
//!
//! - The window owns the session: `start` stores the `Rc<Session>` as
//!   GObject data of the `gtk::ApplicationWindow` (key `SESSION_KEY`), next
//!   to the sidebar, and the window is owned by the `gtk::Application`
//!   while it is open. Closed terminal windows are not finalized today, so
//!   the session is stopped explicitly on the window's `close-request` (and
//!   on the application's `shutdown`): `shutdown` sends `Shutdown`, drops
//!   the `AgentHandle` (which kills the server's process group at once),
//!   drops the terminal tasks and closes both channels.
//! - The session owns the `AgentHandle`, the terminal slots (with the GTK
//!   task of each command) and holds the sidebar strongly (the sidebar does
//!   not know the session: no cycle) and the window weakly.
//! - Two loops run on the GTK main context, each holding only a
//!   `Weak<Session>` and one channel receiver: the event loop (a clone of
//!   `AgentHandle::events`) and the output loop (the sidebar's
//!   `SidebarOutput`). A failed upgrade and a channel that closes while the
//!   session is open are logged with `err_log!`; both channels are closed by
//!   `shutdown`, which ends the loops (logged as a debug line).
//! - Each command runs in a task of its own (`glib::spawn_future_local`)
//!   that holds the bridge, the target terminal and a `Weak<Session>`; its
//!   `JoinHandle` is kept in the slot, and aborted on kill, release, restart,
//!   end of the server and window close.
//! - The session owns the `PromptContext` of its agent session (plain data,
//!   no handle, no callback): created with the session for the configured
//!   server, replaced by Restart (for the server configured then), reset
//!   (same server) by a Stop while the server starts (the client then drops
//!   the queued prompts), and re-armed by an `Error` (a failed prompt may
//!   not have reached the model: the directory line again, and the rule too
//!   while no turn ended normally). It goes away with the session.
//!
//! - The session keeps the model and effort options of its agent session
//!   (plain data: the last `ConfigOptions`, the restore of the saved
//!   choices, the pick waiting for the server's answer). They are cleared at
//!   every `Starting` and `Disconnected`, so a replaced session never shows
//!   nor saves the options of the one before. A pick is saved (only its own
//!   field of `terminal.json`, see `Shared::set_agent_choice`) once the
//!   server's options show it in use.
//!
//! - The file root of the client session (`AgentHandle::file_root`) is moved
//!   by the session to the active shell directory when a prompt is sent and
//!   when an agent command ends; it is asked from the handle each time, so a
//!   Restart (a new root at the new start directory) is followed at once.
//!
//! # What the agent is told
//!
//! The chat shows only what the owner typed. The text sent to the agent may
//! carry, before it, the working directory rule (first prompt of a session,
//! servers without a system prompt field) and an `Active shell directory`
//! line when the active terminal's directory changed (see `agent::guard`).

use crate::agent::command_row::command_heading;
use crate::agent::client::{self, AgentCommand, AgentEvent, AgentHandle, AgentStatus, PermissionChoice, TerminalRequest};
use crate::agent::exec::{self, RunPhase, RunResult};
use crate::agent::guard::PromptContext;
use crate::agent::options::{dropdown_state, option_of, saved_choice_to_apply, ConfigOption, OptionKind};
use crate::agent::sidebar::{self, PermissionButton, Sidebar, SidebarOutput, SidebarState};
use crate::agent::slots::{limit_output, KillAction, Phase, Slots, NOT_CAPTURABLE_TEXT};
use crate::pane;
use crate::shared::Shared;
use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

/// Key of the session in the GObject data of its window. Only
/// `Rc<Session>` is ever stored under it.
const SESSION_KEY: &str = "opusdm-agent-session";

/// Key of the "Allow always for this session" button of a permission row.
/// Starts with a control character, which no ACP option id of a real
/// server uses.
const ALLOW_ALWAYS_KEY: &str = "\u{1}allow-always-for-this-session";

/// Key of the "Deny" button, shown when the agent offers no reject option.
const DENY_KEY: &str = "\u{1}deny";

/// Label of the "Allow always for this session" button.
const ALLOW_ALWAYS_LABEL: &str = "Allow always for this session";

/// Label of the "Deny" button.
const DENY_LABEL: &str = "Deny";

/// Prefix of the tool rows of the terminal commands (the agent's own tool
/// call ids never start with it).
const TERMINAL_TOOL_PREFIX: &str = "opusdm-terminal-";

/// Stop reason of a turn that ended normally (not shown).
const END_TURN: &str = "EndTurn";

/// Main context iterations after the first `TurnEnded` before the
/// lifetime self-check runs.
const TURN_CHECK_ITERATIONS: u32 = 100;

/// Log tag of this module.
const TAG: &str = "opusdm-terminal";

/// Whether this sidebar session already fell back to running without the
/// run in terminal MCP tool. The automatic restart happens once; a manual
/// Restart tries the tool again.
#[derive(Debug, Default)]
pub struct McpFallback {
    /// True after the automatic restart without MCP.
    off: bool,
}

impl McpFallback {
    /// The helper never said hello. True: restart without MCP now (the
    /// first time only).
    pub fn on_missing(&mut self) -> bool {
        if self.off { return false; }
        self.off = true;
        true
    }

    /// The owner restarted the agent: re-arm the fallback and return the
    /// `mcp_allowed` value for the restart (always true).
    pub fn manual_restart(&mut self) -> bool {
        self.off = false;
        true
    }
}

/// What a permission answer sends back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The option id for `AgentCommand::Permission` (`None` cancels).
    pub option_id: Option<String>,
    /// What the conversation shows about the answer.
    pub label: String,
}

/// The decisions of a session that do not need GTK: which events belong
/// to the current session, whether a turn runs, and the permission policy.
#[derive(Debug, Default)]
pub struct Flow {
    /// Set by a restart: events are of the replaced session until the next
    /// `Status(Starting)`.
    awaiting_start: bool,
    /// A prompt was sent and its turn did not end yet.
    turn_running: bool,
    /// "Allow always for this session" was chosen: later permission
    /// requests of this session get the first allow option at once. Never
    /// stored; reset by a restart and by every new session.
    allow_always: bool,
    /// The first `TurnEnded` was seen (the lifetime check runs once).
    first_turn_seen: bool,
    /// The connection state of the current session, `None` after a restart
    /// until its `Starting`.
    status: Option<AgentStatus>,
}

impl Flow {
    /// True when an event belongs to the current session. After a restart
    /// every event is dropped until the next `Starting` (which is admitted).
    pub fn admit(&mut self, is_starting: bool) -> bool {
        if !self.awaiting_start { return true; }
        if is_starting { self.awaiting_start = false; }
        is_starting
    }

    /// A restart was asked. `expect_starting` is false when the new
    /// session cannot spawn (empty command): the client then sends an
    /// `Error` and no `Starting`, and that error must be shown.
    pub fn restarting(&mut self, expect_starting: bool) {
        self.awaiting_start = expect_starting;
        self.turn_running = false;
        self.allow_always = false;
        self.status = None;
    }

    /// The current session reported `status`.
    pub fn set_status(&mut self, status: AgentStatus) {
        self.status = Some(status);
    }

    /// True when the model and effort dropdowns can be used (see
    /// `options::dropdown_state`).
    pub fn pickers_enabled(&self) -> bool {
        self.status.is_some_and(|status| dropdown_state(self.turn_running, status))
    }

    /// A session (re)starts: no turn, no automatic permission.
    pub fn new_session(&mut self) {
        self.turn_running = false;
        self.allow_always = false;
    }

    /// A prompt was sent.
    pub fn prompt_sent(&mut self) {
        self.turn_running = true;
    }

    /// The turn ended (or the session failed, which ends it too). True the
    /// first time a turn ended normally (`first_turn`).
    pub fn turn_ended(&mut self, first_turn: bool) -> bool {
        self.turn_running = false;
        if !first_turn || self.first_turn_seen { return false; }
        self.first_turn_seen = true;
        true
    }

    /// True while a turn runs.
    pub fn turn_running(&self) -> bool {
        self.turn_running
    }

    /// The answer given at once to a request with `options`, when "Allow
    /// always for this session" was chosen: the first allow option. `None`
    /// when the user must answer.
    pub fn auto_answer(&self, options: &[PermissionChoice]) -> Option<String> {
        if !self.allow_always { return None; }
        options.iter().find(|o| o.allow).map(|o| o.id.clone())
    }

    /// The answer for the button `key` of a request with `options`. The
    /// "Allow always" button answers with the first allow option and turns
    /// the automatic answer on; "Deny" and an unknown key cancel.
    pub fn answer(&mut self, key: &str, options: &[PermissionChoice]) -> Answer {
        if key == DENY_KEY { return Answer { option_id: None, label: "denied".into() }; }
        if key == ALLOW_ALWAYS_KEY {
            let Some(first) = options.iter().find(|o| o.allow) else { return Answer { option_id: None, label: "denied (no allow option)".into() } };
            self.allow_always = true;
            return Answer { option_id: Some(first.id.clone()), label: format!("{} (always, for this session)", first.label) };
        }
        match options.iter().find(|o| o.id == key) {
            Some(option) => Answer { option_id: Some(option.id.clone()), label: option.label.clone() },
            None => Answer { option_id: None, label: "denied (unknown answer)".into() },
        }
    }
}

/// Applying the saved model and effort choices once per agent session.
#[derive(Debug, Default)]
pub struct Restore {
    /// The kinds still to check, model first.
    left: Vec<OptionKind>,
    /// The session's options arrived (a server that offers none is never
    /// restored).
    seen_options: bool,
    /// A `SetConfig` of the restore waits for its answer.
    waiting: bool,
}

impl Restore {
    /// A new agent session: every kind is checked again.
    pub fn reset(&mut self) {
        *self = Restore { left: OptionKind::ALL.to_vec(), seen_options: false, waiting: false };
    }

    /// The options of the session arrived (or changed): the answer of a
    /// restore change came.
    pub fn options_arrived(&mut self) {
        self.seen_options = true;
        self.waiting = false;
    }

    /// A change failed: the restore goes on with the next kind.
    pub fn change_failed(&mut self) {
        self.waiting = false;
    }

    /// The next change to send for the `saved` choices, given the `options`
    /// in use, when `enabled` (the session is Ready and idle): `(config id,
    /// value)`, and the restore then waits for its answer. Kinds with
    /// nothing to apply are skipped (debug log: nothing saved, already in
    /// use, or not offered by this server). `None` when there is nothing
    /// (more) to do or it is not the moment.
    pub fn next_change(&mut self, enabled: bool, options: &[ConfigOption], saved: impl Fn(OptionKind) -> Option<String>) -> Option<(String, String)> {
        if self.waiting || !self.seen_options || !enabled { return None; }
        while !self.left.is_empty() {
            let kind = self.left.remove(0);
            let saved = saved(kind);
            let Some(option) = option_of(options, kind) else {
                if saved.is_some() { opusdm_ipc::debug_log!(TAG, "agent: the server offers no {} option, the saved {saved:?} is not applied", kind.label()); }
                continue;
            };
            match saved_choice_to_apply(saved.as_deref(), option) {
                Some(value) => {
                    self.waiting = true;
                    return Some((option.id.clone(), value));
                }
                None if saved.as_deref().is_some_and(|v| !option.offers(v)) => {
                    opusdm_ipc::debug_log!(TAG, "agent: the saved {} {saved:?} is not offered by this server, its default {:?} is kept", kind.label(), option.current);
                }
                None => opusdm_ipc::debug_log!(TAG, "agent: the saved {} {saved:?} needs no change", kind.label()),
            }
        }
        None
    }
}

/// The buttons of a permission row: the agent's options, then "Allow
/// always for this session" when one option allows, then "Deny" when no
/// option rejects (the request is then cancelled).
pub fn permission_buttons(options: &[PermissionChoice]) -> Vec<PermissionButton> {
    let mut buttons: Vec<PermissionButton> = options.iter().map(|o| PermissionButton { key: o.id.clone(), label: o.label.clone() }).collect();
    if options.iter().any(|o| o.allow) { buttons.push(PermissionButton { key: ALLOW_ALWAYS_KEY.into(), label: ALLOW_ALWAYS_LABEL.into() }); }
    if !options.iter().any(|o| !o.allow) { buttons.push(PermissionButton { key: DENY_KEY.into(), label: DENY_LABEL.into() }); }
    buttons
}

/// The state shown for `status`, given the one shown now: a disconnection
/// right after an error keeps the error.
pub fn status_state(shown: SidebarState, status: AgentStatus) -> SidebarState {
    match status {
        AgentStatus::Starting => SidebarState::Starting,
        AgentStatus::Ready => SidebarState::Ready,
        AgentStatus::Disconnected if shown == SidebarState::Error => SidebarState::Error,
        AgentStatus::Disconnected => SidebarState::Disconnected,
    }
}

/// Status and detail of the tool row of a finished command.
pub fn result_row(result: &Result<RunResult, String>) -> (String, String) {
    let r = match result {
        Ok(r) => r,
        Err(e) => return ("failed".into(), e.clone()),
    };
    let mut detail = if !r.capturable {
        NOT_CAPTURABLE_TEXT.to_string()
    } else if r.output.is_empty() {
        "(no output)".to_string()
    } else {
        r.output.clone()
    };
    if r.truncated { detail.push_str("\n[the start of the output was lost]"); }
    (format!("exit {}", r.exit_code), detail)
}

/// Status shown in the tool row of a command in `phase`.
fn _phase_status(phase: Phase) -> &'static str {
    match phase {
        Phase::Queued => "queued",
        Phase::Waiting => "waiting for the prompt",
        Phase::Typed => "running",
        Phase::Ended => "ended, reading the output",
    }
}

/// The note added to a command whose requested directory is not the one
/// of the terminal (`None` when they match or none was requested): the
/// command runs where the shell is, it is never changed behind the owner.
pub fn cwd_note(requested: Option<&Path>, terminal: Option<&Path>) -> Option<String> {
    let requested = requested?;
    if terminal == Some(requested) { return None; }
    Some(format!("The agent asked for the directory {}; the command runs in the current directory of the terminal.", requested.display()))
}

/// A permission request shown in the sidebar.
struct PendingPermission {
    title: String,
    options: Vec<PermissionChoice>,
}

/// The GTK side of one command: its terminal and the task running it.
struct SlotTask {
    term: glib::WeakRef<vte4::Terminal>,
    task: Option<glib::JoinHandle<()>>,
    /// The `output_byte_limit` of the `terminal/create` request.
    output_limit: Option<u64>,
}

impl SlotTask {
    /// Abort the task, if it still runs (dropping its future cancels the
    /// run safely, see `Bridge::run`).
    fn abort(&mut self) {
        if let Some(task) = self.task.take() { task.abort(); }
    }
}

/// The agent session of one window.
pub struct Session {
    shared: Rc<Shared>,
    window: glib::WeakRef<gtk::ApplicationWindow>,
    sidebar: Rc<Sidebar>,
    /// The client; `None` once the session was shut down.
    handle: RefCell<Option<AgentHandle>>,
    flow: RefCell<Flow>,
    slots: RefCell<Slots<SlotTask>>,
    permissions: RefCell<HashMap<u64, PendingPermission>>,
    /// What this agent session was already told (rule, last directory).
    prompt_context: RefCell<PromptContext>,
    /// The model and effort options of the agent session, as last received.
    config_options: RefCell<Vec<ConfigOption>>,
    /// The restore of the saved choices for this agent session.
    restore: RefCell<Restore>,
    /// The owner's pick waiting for the server: saved once the options show
    /// it in use, dropped on a `ConfigError` or a new session.
    pending_pick: RefCell<Option<(OptionKind, String)>>,
    /// Whether the session already fell back to running without MCP.
    mcp_fallback: RefCell<McpFallback>,
    /// Clones of the receivers of the two loops, closed by `shutdown`.
    events_rx: async_channel::Receiver<AgentEvent>,
    output_rx: async_channel::Receiver<SidebarOutput>,
    /// Set by `shutdown`.
    closed: Cell<bool>,
}

/// The session of `window`, if one was started.
pub fn attached(window: &gtk::ApplicationWindow) -> Option<Rc<Session>> {
    // SAFETY: SESSION_KEY only ever holds an `Rc<Session>` (set in `start`),
    // and the pointer is used at once on the GTK thread while `window` keeps
    // the data alive.
    unsafe { window.data::<Rc<Session>>(SESSION_KEY).map(|p| p.as_ref().clone()) }
}

/// Start the agent session of `window` for its freshly built `sidebar`:
/// spawn the server in the directory of the target terminal, store the
/// session in the window, start both loops and stop it all when the
/// window closes. `None` (logged) when the sidebar's output was taken.
pub fn start(shared: &Rc<Shared>, window: &gtk::ApplicationWindow, sidebar: &Rc<Sidebar>) -> Option<Rc<Session>> {
    let Some(output_rx) = sidebar.take_output() else {
        opusdm_ipc::err_log!(TAG, "agent: the sidebar output was already taken, no session started");
        return None;
    };
    let config = shared.config().agent;
    sidebar.set_server(&config);
    let cwd = _start_cwd(sidebar);
    opusdm_ipc::debug_log!(TAG, "agent: starting {:?} in {}", config.resolved().0, cwd.display());
    let handle = client::start(&config, cwd);
    let events_rx = handle.events.clone();
    let session = Rc::new(Session {
        shared: shared.clone(),
        window: window.downgrade(),
        sidebar: sidebar.clone(),
        handle: RefCell::new(Some(handle)),
        flow: RefCell::new(Flow::default()),
        slots: RefCell::new(Slots::default()),
        permissions: RefCell::new(HashMap::new()),
        prompt_context: RefCell::new(PromptContext::new(config.server)),
        config_options: RefCell::new(Vec::new()),
        restore: RefCell::new(Restore::default()),
        pending_pick: RefCell::new(None),
        mcp_fallback: RefCell::new(McpFallback::default()),
        events_rx: events_rx.clone(),
        output_rx: output_rx.clone(),
        closed: Cell::new(false),
    });
    // SAFETY: SESSION_KEY is private to this module and only holds this type.
    unsafe { window.set_data(SESSION_KEY, session.clone()) };
    _spawn_event_loop(&session, events_rx);
    _spawn_output_loop(&session, output_rx);
    let weak = Rc::downgrade(&session);
    window.connect_close_request(move |_| {
        match weak.upgrade() {
            Some(session) => session.shutdown("the window was closed"),
            None => opusdm_ipc::err_log!(TAG, "agent: window closed but its session is already gone, nothing to stop"),
        }
        glib::Propagation::Proceed
    });
    let weak = Rc::downgrade(&session);
    shared.app.connect_shutdown(move |_| match weak.upgrade() {
        Some(session) => session.shutdown("the application is shutting down"),
        None => opusdm_ipc::err_log!(TAG, "agent: application shutdown but a session is already gone, nothing to stop"),
    });
    Some(session)
}

/// The directory the session starts in: the one of the target terminal,
/// else `$HOME`, else the directory of this process. Logged.
fn _start_cwd(sidebar: &Sidebar) -> PathBuf {
    if let Some(dir) = sidebar.target_terminal().and_then(|t| pane::working_directory(&t)) {
        opusdm_ipc::debug_log!(TAG, "agent: session directory {} (target terminal)", dir.display());
        return dir;
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        opusdm_ipc::err_log!(TAG, "agent: no directory known for the target terminal, the session starts in $HOME");
        return PathBuf::from(home);
    }
    let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    opusdm_ipc::err_log!(TAG, "agent: no target terminal directory and no $HOME, the session starts in {}", dir.display());
    dir
}

/// Read the client's events until the channel closes.
fn _spawn_event_loop(session: &Rc<Session>, events: async_channel::Receiver<AgentEvent>) {
    let weak = Rc::downgrade(session);
    glib::spawn_future_local(async move {
        while let Ok(event) = events.recv().await {
            let Some(session) = weak.upgrade() else {
                opusdm_ipc::err_log!(TAG, "agent: the session is gone, event {event:?} dropped and the event loop ends");
                return;
            };
            session._on_event(event);
        }
        _loop_ended(&weak, "event");
    });
}

/// Read the user's actions until the channel closes.
fn _spawn_output_loop(session: &Rc<Session>, output: async_channel::Receiver<SidebarOutput>) {
    let weak = Rc::downgrade(session);
    glib::spawn_future_local(async move {
        while let Ok(action) = output.recv().await {
            let Some(session) = weak.upgrade() else {
                opusdm_ipc::err_log!(TAG, "agent: the session is gone, {action:?} dropped and the sidebar loop ends");
                return;
            };
            session._on_output(action);
        }
        _loop_ended(&weak, "sidebar");
    });
}

/// Log the end of a loop: expected after `shutdown`, an error otherwise.
fn _loop_ended(session: &Weak<Session>, which: &str) {
    match session.upgrade() {
        Some(s) if s.closed.get() => opusdm_ipc::debug_log!(TAG, "agent: the {which} loop ended with its session"),
        Some(_) => opusdm_ipc::err_log!(TAG, "agent: the {which} channel closed while the session is open, the {which} loop ends"),
        None => opusdm_ipc::err_log!(TAG, "agent: the {which} loop ended and its session is gone"),
    }
}

impl Session {
    /// Stop the session for good: `Shutdown` to the client, the handle
    /// dropped (the server's process group is killed at once), the command
    /// tasks dropped, both loops ended. A second call does nothing.
    pub fn shutdown(&self, reason: &str) {
        if self.closed.replace(true) { return; }
        let handle = self.handle.borrow_mut().take();
        if let Some(handle) = handle {
            let pid = handle.server_pid();
            if handle.commands.try_send(AgentCommand::Shutdown).is_err() { opusdm_ipc::debug_log!(TAG, "agent: the session had already ended"); }
            drop(handle);
            opusdm_ipc::debug_log!(TAG, "agent: session stopped ({reason}), server group {pid:?} killed");
        }
        self._forget_slots("the agent session was stopped");
        self.permissions.borrow_mut().clear();
        self.events_rx.close();
        self.output_rx.close();
    }

    /// True once `shutdown` ran.
    pub fn is_closed(&self) -> bool {
        self.closed.get()
    }

    /// Send `command` to the client. False (shown and logged) when the
    /// session was shut down or its thread ended.
    fn _send(&self, command: AgentCommand) -> bool {
        let sent = match self.handle.borrow().as_ref() {
            Some(handle) => handle.commands.try_send(command).map_err(|e| format!("{e}")),
            None => Err("the session was stopped".to_string()),
        };
        let Err(e) = sent else { return true };
        opusdm_ipc::err_log!(TAG, "agent: command not delivered ({e})");
        self.sidebar.show_error("The agent is not running: press Restart");
        false
    }

    /// Handle one action of the user.
    fn _on_output(self: &Rc<Self>, action: SidebarOutput) {
        match action {
            SidebarOutput::Prompt(text) => {
                // The chat already shows `text` as typed; the agent gets the
                // context in front of it. The context changes only once the
                // prompt is on its way.
                let mut context = self.prompt_context.borrow().clone();
                let dir = self._active_directory("a prompt");
                let sent = context.build(&text, dir.as_deref());
                self._follow_root(dir.as_deref(), "a prompt");
                if !self._send(AgentCommand::Prompt(sent)) { return; }
                *self.prompt_context.borrow_mut() = context;
                self.flow.borrow_mut().prompt_sent();
                self.sidebar.set_turn_running(true);
                self._refresh_pickers();
            }
            SidebarOutput::Stop => {
                if !self.flow.borrow().turn_running() { return; }
                if self.sidebar.state() == SidebarState::Starting {
                    // The client drops the prompts queued during the
                    // handshake: the next prompt must carry the context again.
                    opusdm_ipc::debug_log!(TAG, "agent: Stop while the server starts, the rule and the directory are sent again");
                    self.prompt_context.borrow_mut().reset();
                }
                self._send(AgentCommand::Cancel);
            }
            SidebarOutput::Restart => {
                let mcp_allowed = self.mcp_fallback.borrow_mut().manual_restart();
                self._restart(mcp_allowed, "Restarting the agent");
            }
            SidebarOutput::Permission { id, key } => self._answer_permission(id, &key),
            SidebarOutput::SetConfig { config_id, value } => self._pick_config(config_id, value),
        }
    }

    /// The owner picked `value` for the option `config_id`: sent when the
    /// session is Ready and idle (otherwise the dropdown goes back to the
    /// value in use, logged), and remembered to be saved once the server
    /// shows it in use.
    fn _pick_config(&self, config_id: String, value: String) {
        let kind = self.config_options.borrow().iter().find(|o| o.id == config_id).map(|o| o.kind);
        let Some(kind) = kind else {
            opusdm_ipc::err_log!(TAG, "agent: pick of {value:?} for the unknown option {config_id}, ignored");
            self.sidebar.set_config_options(&self.config_options.borrow());
            return;
        };
        if !self.flow.borrow().pickers_enabled() {
            opusdm_ipc::err_log!(TAG, "agent: {} {value:?} picked while the agent is not ready or busy, not sent", kind.label());
            self.sidebar.set_config_options(&self.config_options.borrow());
            return;
        }
        opusdm_ipc::debug_log!(TAG, "agent: the owner picked {} {value:?}", kind.label());
        if !self._send(AgentCommand::SetConfig { config_id, value: value.clone() }) {
            self.sidebar.set_config_options(&self.config_options.borrow());
            return;
        }
        *self.pending_pick.borrow_mut() = Some((kind, value));
    }

    /// The server's model and effort options now: shown, a waiting pick
    /// saved once it is in use, and the restore of the saved choices goes on.
    fn _on_config_options(&self, options: Vec<ConfigOption>) {
        self.sidebar.set_config_options(&options);
        let pick = self.pending_pick.borrow().clone();
        if let Some((kind, value)) = pick {
            if option_of(&options, kind).is_some_and(|o| o.current == value) {
                self.pending_pick.borrow_mut().take();
                // A failed save is logged by the config module; the choice stays for this run.
                let _saved = self.shared.set_agent_choice(kind, &value);
            }
        }
        *self.config_options.borrow_mut() = options;
        self.restore.borrow_mut().options_arrived();
        self._continue_restore();
    }

    /// Send the next saved choice the server offers and does not use yet,
    /// once the session is Ready and idle (see [`Restore::next_change`]).
    fn _continue_restore(&self) {
        let enabled = self.flow.borrow().pickers_enabled();
        let saved = self.shared.config().agent;
        let change = self.restore.borrow_mut().next_change(enabled, &self.config_options.borrow(), |kind| saved.saved_choice(kind).map(String::from));
        let Some((config_id, value)) = change else { return };
        opusdm_ipc::debug_log!(TAG, "agent: applying the saved choice {config_id} = {value:?}");
        if !self._send(AgentCommand::SetConfig { config_id, value }) { self.restore.borrow_mut().change_failed(); }
    }

    /// The dropdowns follow the session: usable only while it is Ready and idle.
    fn _refresh_pickers(&self) {
        self.sidebar.set_config_sensitive(self.flow.borrow().pickers_enabled());
    }

    /// Forget the options of the agent session (a new one starts, or it ended).
    fn _clear_config(&self) {
        self.config_options.borrow_mut().clear();
        self.pending_pick.borrow_mut().take();
        self.restore.borrow_mut().reset();
        self.sidebar.set_config_options(&[]);
    }

    /// Replace the session with a new one (same window, new server).
    /// `mcp_allowed` false starts it without the run in terminal tool;
    /// `note` is the row that tells the owner.
    fn _restart(&self, mcp_allowed: bool, note: &str) {
        let config = self.shared.config().agent;
        let cwd = _start_cwd(&self.sidebar);
        let mut handle = self.handle.borrow_mut();
        let Some(handle) = handle.as_mut() else {
            opusdm_ipc::err_log!(TAG, "agent: Restart on a session that was stopped, ignored");
            return;
        };
        self.sidebar.set_server(&config);
        self.flow.borrow_mut().restarting(!config.resolved().0.trim().is_empty());
        self._end_turn_ui();
        self._forget_slots("the agent was restarted");
        self.sidebar.append_note(note);
        opusdm_ipc::debug_log!(TAG, "agent: restarting in {}", cwd.display());
        *self.prompt_context.borrow_mut() = PromptContext::new(config.server);
        handle.restart(&config, cwd, mcp_allowed);
    }

    /// Move the file root of the agent to the active shell directory `dir`
    /// (`why` names the moment, for the log). An unknown or unsafe
    /// directory keeps the last root, logged.
    fn _follow_root(&self, dir: Option<&Path>, why: &str) {
        let Some(root) = self.handle.borrow().as_ref().map(AgentHandle::file_root) else {
            opusdm_ipc::debug_log!(TAG, "agent: no client, the file root is not moved ({why})");
            return;
        };
        match root.follow(dir) {
            Ok(true) => opusdm_ipc::debug_log!(TAG, "agent: the file root follows the active shell to {} ({why})", root.get().display()),
            Ok(false) => {}
            Err(e) if dir.is_none() => opusdm_ipc::debug_log!(TAG, "agent: {e}, the file root stays {} ({why})", root.get().display()),
            Err(e) => opusdm_ipc::err_log!(TAG, "agent: {e}, the file root stays {} ({why})", root.get().display()),
        }
    }

    /// The directory of the active terminal right now, `None` (logged, with
    /// `why`, the moment it is asked for) when the window has no terminal
    /// or its directory is not known.
    fn _active_directory(&self, why: &str) -> Option<PathBuf> {
        let Some(term) = self.sidebar.target_terminal() else {
            opusdm_ipc::err_log!(TAG, "agent: no terminal in the window, the active shell directory is unknown ({why})");
            return None;
        };
        let dir = pane::working_directory(&term);
        if dir.is_none() { opusdm_ipc::err_log!(TAG, "agent: the directory of the active terminal is not known ({why})"); }
        dir
    }

    /// Answer permission request `id` with the button `key`.
    fn _answer_permission(&self, id: u64, key: &str) {
        self.sidebar.remove_permission(id);
        let Some(pending) = self.permissions.borrow_mut().remove(&id) else {
            opusdm_ipc::err_log!(TAG, "agent: answer to permission request {id} that is no longer pending, ignored");
            return;
        };
        let answer = self.flow.borrow_mut().answer(key, &pending.options);
        self.sidebar.append_note(&format!("{}: {}", pending.title, answer.label));
        self._send(AgentCommand::Permission { id, option_id: answer.option_id });
    }

    /// The turn is over for the UI: input enabled, Stop insensitive, open
    /// permission rows removed, the text block closed.
    fn _end_turn_ui(&self) {
        self.sidebar.set_turn_running(false);
        self.sidebar.end_agent_block();
        self.sidebar.clear_permissions();
        self.permissions.borrow_mut().clear();
        self._refresh_pickers();
    }

    /// Handle one event of the client.
    fn _on_event(self: &Rc<Self>, event: AgentEvent) {
        let starting = matches!(event, AgentEvent::Status(AgentStatus::Starting));
        if !self.flow.borrow_mut().admit(starting) {
            opusdm_ipc::debug_log!(TAG, "agent: event of a replaced session ignored: {event:?}");
            return;
        }
        match event {
            AgentEvent::Status(status) => self._on_status(status),
            AgentEvent::Text(text) => self.sidebar.append_agent_text(&text),
            AgentEvent::Thought(text) => self.sidebar.append_thought_text(&text),
            AgentEvent::ToolCall { id, title, status, command } => {
                self.sidebar.set_tool_call(&id, &title, &status);
                if let Some(command) = command { self.sidebar.set_server_command(&id, &command); }
            }
            AgentEvent::Permission { id, title, options } => self._on_permission(id, title, options),
            AgentEvent::TurnEnded(reason) => {
                opusdm_ipc::debug_log!(TAG, "agent: turn ended ({reason}); {} conversation rows, {} terminals", self.sidebar.row_count(), self.slots.borrow().len());
                let first = self.flow.borrow_mut().turn_ended(true);
                self._end_turn_ui();
                if reason != END_TURN { self.sidebar.append_note(&format!("Turn ended: {reason}")); }
                if reason == END_TURN { self.prompt_context.borrow_mut().turn_ended_normally(); }
                if first { self._schedule_turn_check(); }
                self._continue_restore();
            }
            AgentEvent::Error(message) => {
                opusdm_ipc::err_log!(TAG, "agent: {message}");
                // A failed prompt may never have reached the model.
                if self.prompt_context.borrow_mut().turn_failed() {
                    opusdm_ipc::err_log!(TAG, "agent: no turn of this session ended normally yet, the rule and the directory are sent again with the next prompt");
                } else {
                    opusdm_ipc::debug_log!(TAG, "agent: the directory is sent again with the next prompt");
                }
                self.flow.borrow_mut().turn_ended(false);
                self._end_turn_ui();
                self.sidebar.show_error(&message);
                self._continue_restore();
            }
            AgentEvent::ConfigOptions(options) => self._on_config_options(options),
            AgentEvent::ConfigError(message) => {
                // Not a session error: the session goes on; the options that
                // follow put the dropdown back to the value in use. The
                // client already logged it as an error.
                opusdm_ipc::debug_log!(TAG, "agent: config change error shown: {message}");
                self.pending_pick.borrow_mut().take();
                self.restore.borrow_mut().change_failed();
                self.sidebar.append_error(&message);
            }
            AgentEvent::Terminal(request) => self._on_terminal(request),
            AgentEvent::McpUnavailable { message, restart } => self._on_mcp_unavailable(&message, restart),
        }
    }

    /// The run in terminal tool is not available. `restart` false: the
    /// session already runs without it, only tell the owner. `restart`
    /// true: the helper never said hello, so this session has no working
    /// command tool; restart it without MCP, once per sidebar session.
    /// A prompt typed before this point is not re-sent: the prompt state is
    /// reset like a manual restart and the error row tells the owner.
    fn _on_mcp_unavailable(&self, message: &str, restart: bool) {
        opusdm_ipc::err_log!(TAG, "agent: run_in_terminal unavailable (restart {restart}): {message}");
        if !restart {
            self.sidebar.append_error(message);
            return;
        }
        if !self.mcp_fallback.borrow_mut().on_missing() {
            opusdm_ipc::err_log!(TAG, "agent: run_in_terminal missing again after the fallback restart, not restarting a second time");
            return;
        }
        self.sidebar.append_error(message);
        self._restart(false, "Restarting the agent without the run in terminal tool");
    }

    /// A status change: a new session or a disconnection ends what was
    /// running (the client sends no `TurnEnded` when the server dies).
    fn _on_status(&self, status: AgentStatus) {
        self.flow.borrow_mut().set_status(status);
        match status {
            AgentStatus::Starting => {
                self.flow.borrow_mut().new_session();
                self._clear_config();
                self._end_turn_ui();
                self._forget_slots("a new agent session started");
            }
            AgentStatus::Ready => {}
            AgentStatus::Disconnected => {
                opusdm_ipc::debug_log!(TAG, "agent: disconnected");
                self.flow.borrow_mut().turn_ended(false);
                self._clear_config();
                self._end_turn_ui();
                self._forget_slots("the agent disconnected");
            }
        }
        self.sidebar.set_state(status_state(self.sidebar.state(), status));
        self._refresh_pickers();
    }

    /// A permission request: answered at once after "Allow always for this
    /// session" (and said so in the conversation), else shown.
    fn _on_permission(&self, id: u64, title: String, options: Vec<PermissionChoice>) {
        let auto = self.flow.borrow().auto_answer(&options);
        if let Some(option_id) = auto {
            self.sidebar.append_note(&format!("{title}: allowed (always, for this session)"));
            self._send(AgentCommand::Permission { id, option_id: Some(option_id) });
            return;
        }
        self.sidebar.add_permission(id, &title, &permission_buttons(&options));
        self.permissions.borrow_mut().insert(id, PendingPermission { title, options });
    }

    /// Forget every command (the session they belong to is over): tasks
    /// aborted, waiters answered with `reason`. A command already typed
    /// keeps running in its terminal, in front of the owner (said so).
    fn _forget_slots(&self, reason: &str) {
        if self.slots.borrow().is_empty() { return; }
        let drained = self.slots.borrow_mut().drain(reason);
        for (id, mut task, action) in drained {
            task.abort();
            if action == KillAction::Interrupt {
                self.sidebar.set_tool_call(&_tool_id(id), "", "left running in the terminal");
                opusdm_ipc::err_log!(TAG, "agent: terminal {id} forgotten while its command runs ({reason}); it keeps running in the terminal");
            } else if action == KillAction::Abort {
                self.sidebar.set_tool_call(&_tool_id(id), "", "not run");
            }
        }
        self.sidebar.set_waiting(false);
    }

    /// Serve a terminal request of the agent.
    fn _on_terminal(self: &Rc<Self>, request: TerminalRequest) {
        match request {
            TerminalRequest::Create { command, cwd, output_byte_limit, reply } => {
                let result = self._create(command, cwd, output_byte_limit);
                if let Err(e) = &result {
                    opusdm_ipc::err_log!(TAG, "agent: terminal request refused: {e}");
                    self.sidebar.append_error(&format!("Command not run: {e}"));
                }
                if reply.try_send(result).is_err() { opusdm_ipc::err_log!(TAG, "agent: the terminal/create request was gone before its answer"); }
            }
            TerminalRequest::Output { terminal_id, reply } => {
                let result = {
                    let mut slots = self.slots.borrow_mut();
                    let limit = slots.data_mut(terminal_id).and_then(|task| task.output_limit);
                    slots.output(terminal_id).map(|out| limit_output(out, limit))
                };
                if let Err(e) = &result { opusdm_ipc::err_log!(TAG, "agent: terminal/output of {terminal_id}: {e}"); }
                if reply.try_send(result).is_err() { opusdm_ipc::err_log!(TAG, "agent: the terminal/output request was gone before its answer"); }
            }
            TerminalRequest::WaitForExit { terminal_id, reply } => self.slots.borrow_mut().wait(terminal_id, reply),
            TerminalRequest::Kill { terminal_id } => {
                let action = self.slots.borrow_mut().kill(terminal_id);
                self._stop_slot(terminal_id, action, "killed");
            }
            TerminalRequest::Release { terminal_id } => {
                let released = self.slots.borrow_mut().release(terminal_id);
                match released {
                    Ok((mut task, action)) => {
                        if action == KillAction::Interrupt { self._interrupt(terminal_id, &task.term); }
                        task.abort();
                        if action == KillAction::Abort { self.sidebar.set_tool_call(&_tool_id(terminal_id), "", "released before it ran"); }
                        self._refresh_waiting();
                    }
                    Err(e) => opusdm_ipc::err_log!(TAG, "agent: terminal/release: {e}"),
                }
            }
        }
    }

    /// Act on the kill of slot `id`.
    fn _stop_slot(&self, id: u64, action: Result<KillAction, String>, what: &str) {
        match action {
            Ok(KillAction::Nothing) => opusdm_ipc::debug_log!(TAG, "agent: terminal {id} {what} after it ended"),
            Ok(KillAction::Interrupt) => {
                let term = self.slots.borrow_mut().data_mut(id).map(|t| t.term.clone());
                match term {
                    Some(term) => self._interrupt(id, &term),
                    None => opusdm_ipc::err_log!(TAG, "agent: terminal {id} vanished while it was {what}"),
                }
            }
            Ok(KillAction::Abort) => {
                if let Some(task) = self.slots.borrow_mut().data_mut(id) { task.abort(); }
                self.sidebar.set_tool_call(&_tool_id(id), "", "killed before it ran");
                self._refresh_waiting();
            }
            Err(e) => {
                opusdm_ipc::err_log!(TAG, "agent: terminal/kill: {e}");
                self.sidebar.append_error(&format!("Kill refused: {e}"));
            }
        }
    }

    /// Send Ctrl+C to the terminal of slot `id`.
    fn _interrupt(&self, id: u64, term: &glib::WeakRef<vte4::Terminal>) {
        let Some(term) = term.upgrade() else {
            opusdm_ipc::err_log!(TAG, "agent: the terminal of command {id} is gone, nothing to interrupt");
            return;
        };
        match self.shared.bridge() {
            Ok(bridge) => bridge.interrupt(&term),
            Err(e) => opusdm_ipc::err_log!(TAG, "agent: cannot interrupt command {id}: {e}"),
        }
        self.sidebar.set_tool_call(&_tool_id(id), "", "interrupted (Ctrl+C)");
    }

    /// `terminal/create`: check the command, pick the target terminal now,
    /// allocate the id and queue the run. The id is returned at once; the
    /// command runs when the prompt of the terminal is free.
    fn _create(self: &Rc<Self>, command: String, cwd: Option<PathBuf>, output_limit: Option<u64>) -> Result<u64, String> {
        exec::check_command(&command)?;
        let term = self.sidebar.target_terminal().ok_or("this window has no terminal to run the command in")?;
        let bridge = self.shared.bridge()?;
        let id = self.slots.borrow_mut().create(&command, SlotTask { term: term.downgrade(), task: None, output_limit });
        let tool = _tool_id(id);
        self.sidebar.set_tool_call(&tool, &command_heading(&command), _phase_status(Phase::Queued));
        self.sidebar.set_tool_command(&tool, &command);
        if let Some(note) = cwd_note(cwd.as_deref(), pane::working_directory(&term).as_deref()) {
            opusdm_ipc::debug_log!(TAG, "agent: {note}");
            self.sidebar.set_tool_call_detail(&tool, &note);
        }
        let weak = Rc::downgrade(self);
        let task = glib::spawn_future_local(async move {
            let report = {
                let weak = weak.clone();
                move |phase: RunPhase| match weak.upgrade() {
                    Some(session) => session._on_phase(id, phase),
                    None => opusdm_ipc::err_log!(TAG, "agent: command {id} reached {phase:?} but its session is gone"),
                }
            };
            let result = bridge.run(&term, &command, &report).await;
            match weak.upgrade() {
                Some(session) => session._on_finished(id, result),
                None => opusdm_ipc::err_log!(TAG, "agent: command {id} ended but its session is gone, result dropped"),
            }
        });
        match self.slots.borrow_mut().data_mut(id) {
            Some(slot) => slot.task = Some(task),
            None => {
                opusdm_ipc::err_log!(TAG, "agent: terminal {id} vanished right after its creation, its run is stopped");
                task.abort();
            }
        }
        Ok(id)
    }

    /// A command moved to `phase`.
    fn _on_phase(&self, id: u64, phase: RunPhase) {
        let phase = match phase {
            RunPhase::Waiting => Phase::Waiting,
            RunPhase::Typed => Phase::Typed,
            RunPhase::Ended => Phase::Ended,
        };
        if !self.slots.borrow_mut().set_phase(id, phase) { opusdm_ipc::err_log!(TAG, "agent: phase {phase:?} of terminal {id}, which is unknown or finished"); }
        self.sidebar.set_tool_call(&_tool_id(id), "", _phase_status(phase));
        self._refresh_waiting();
    }

    /// A command ended: record it, show its result (an error also as an
    /// error row; the bridge logged it).
    fn _on_finished(&self, id: u64, result: Result<RunResult, String>) {
        // Before the waiters hear of the end: a `cd` run by the agent is
        // followed by its next file request.
        self._follow_root(self._active_directory("the end of an agent command").as_deref(), "the end of an agent command");
        let (status, detail) = result_row(&result);
        let tool = _tool_id(id);
        self.sidebar.set_tool_call(&tool, "", &status);
        self.sidebar.set_tool_call_detail(&tool, &detail);
        if let Err(e) = &result {
            let command = self.slots.borrow().command(id).unwrap_or_default().to_string();
            self.sidebar.append_command_error(&command, e);
        }
        let used = self.slots.borrow_mut().finish(id, result);
        if !used { opusdm_ipc::err_log!(TAG, "agent: terminal {id} ended after it was killed or released, its result is not used"); }
        if let Some(slot) = self.slots.borrow_mut().data_mut(id) { slot.task = None; }
        self._refresh_waiting();
    }

    /// Show the "waiting for the prompt" note while a command waits.
    fn _refresh_waiting(&self) {
        let waiting = self.slots.borrow().waiting_count() > 0;
        self.sidebar.set_waiting(waiting);
    }

    /// After the first turn and `TURN_CHECK_ITERATIONS` main context
    /// iterations, check that the window, the sidebar and the session are
    /// still alive and connected (the lesson of commit `5be25d9`); log
    /// loudly otherwise, and the pass with `OPUSDM_DEBUG`.
    fn _schedule_turn_check(self: &Rc<Self>) {
        let window = self.window.clone();
        let sidebar = Rc::downgrade(&self.sidebar);
        let session = Rc::downgrade(self);
        let mut left = TURN_CHECK_ITERATIONS;
        glib::idle_add_local(move || {
            left -= 1;
            if left > 0 { return glib::ControlFlow::Continue; }
            match _turn_check(&window, &sidebar, &session) {
                Ok(note) => opusdm_ipc::debug_log!(TAG, "agent session self-check after the first turn passed: {note}"),
                Err(e) => opusdm_ipc::err_log!(TAG, "agent session self-check after the first turn FAILED: {e}"),
            }
            glib::ControlFlow::Break
        });
    }
}

/// The check of `_schedule_turn_check`: the sidebar check, plus the window
/// still owning this live session, which still has its client.
fn _turn_check(window: &glib::WeakRef<gtk::ApplicationWindow>, sidebar: &Weak<Sidebar>, session: &Weak<Session>) -> Result<&'static str, String> {
    let note = sidebar::self_check(window, sidebar)?;
    if note != sidebar::SELF_CHECK_ALIVE { return Ok(note); }
    let window = window.upgrade().ok_or("the window is gone")?;
    let session = session.upgrade().ok_or("the window is open but its agent session was dropped")?;
    let owned = attached(&window).ok_or("the window does not own an agent session any more")?;
    if !Rc::ptr_eq(&owned, &session) { return Err("the window owns a different agent session".into()); }
    if session.is_closed() { return Err("the agent session was stopped while its window is open".into()); }
    if session.handle.borrow().is_none() { return Err("the agent session lost its client".into()); }
    Ok("window, sidebar, slot and agent session alive and connected")
}

/// Id of the tool row of terminal `id`.
fn _tool_id(id: u64) -> String {
    format!("{TERMINAL_TOOL_PREFIX}{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A permission option.
    fn choice(id: &str, label: &str, allow: bool) -> PermissionChoice {
        PermissionChoice { id: id.into(), label: label.into(), allow }
    }

    /// The options of a typical request.
    fn options() -> Vec<PermissionChoice> {
        vec![choice("reject", "Reject", false), choice("once", "Allow", true), choice("always", "Always allow", true)]
    }

    #[test]
    fn the_buttons_are_the_options_plus_allow_always() {
        let keys: Vec<String> = permission_buttons(&options()).into_iter().map(|b| b.key).collect();
        assert_eq!(keys, ["reject", "once", "always", ALLOW_ALWAYS_KEY]);
    }

    #[test]
    fn a_request_with_no_reject_option_gets_a_deny_button_and_no_allow_gets_no_allow_always() {
        let keys: Vec<String> = permission_buttons(&[choice("ok", "Allow", true)]).into_iter().map(|b| b.key).collect();
        assert_eq!(keys, ["ok", ALLOW_ALWAYS_KEY, DENY_KEY]);
        let keys: Vec<String> = permission_buttons(&[choice("no", "Reject", false)]).into_iter().map(|b| b.key).collect();
        assert_eq!(keys, ["no"]);
    }

    #[test]
    fn the_fallback_happens_once_and_a_manual_restart_rearms_it() {
        let mut fallback = McpFallback::default();
        assert!(fallback.on_missing(), "the first missing helper restarts the session");
        assert!(!fallback.on_missing(), "never a second automatic restart");
        assert!(fallback.manual_restart(), "a manual restart allows MCP again");
        assert!(fallback.on_missing(), "after a manual restart the fallback is armed again");
        assert!(!fallback.on_missing());
    }

    #[test]
    fn a_button_answers_with_its_option_and_deny_cancels() {
        let mut flow = Flow::default();
        assert_eq!(flow.answer("once", &options()).option_id.as_deref(), Some("once"));
        assert_eq!(flow.answer("reject", &options()).option_id.as_deref(), Some("reject"));
        assert_eq!(flow.answer(DENY_KEY, &options()).option_id, None);
        assert_eq!(flow.answer("bogus", &options()).option_id, None);
        assert_eq!(flow.auto_answer(&options()), None, "no plain answer turns the automatic answer on");
    }

    #[test]
    fn allow_always_answers_with_the_first_allow_option_now_and_later() {
        let mut flow = Flow::default();
        let answer = flow.answer(ALLOW_ALWAYS_KEY, &options());
        assert_eq!(answer.option_id.as_deref(), Some("once"));
        assert_eq!(flow.auto_answer(&options()).as_deref(), Some("once"));
        let other = [choice("r", "Reject", false), choice("a", "Yes", true)];
        assert_eq!(flow.auto_answer(&other).as_deref(), Some("a"));
        assert_eq!(flow.auto_answer(&[choice("r", "Reject", false)]), None, "a request with no allow option still asks");
    }

    #[test]
    fn allow_always_is_forgotten_on_restart_and_on_a_new_session() {
        let mut flow = Flow::default();
        flow.answer(ALLOW_ALWAYS_KEY, &options());
        flow.restarting(true);
        assert_eq!(flow.auto_answer(&options()), None);
        flow.answer(ALLOW_ALWAYS_KEY, &options());
        flow.new_session();
        assert_eq!(flow.auto_answer(&options()), None);
    }

    #[test]
    fn allow_always_with_no_allow_option_cancels_and_stays_off() {
        let mut flow = Flow::default();
        assert_eq!(flow.answer(ALLOW_ALWAYS_KEY, &[choice("r", "Reject", false)]).option_id, None);
        assert_eq!(flow.auto_answer(&options()), None);
    }

    #[test]
    fn after_a_restart_events_wait_for_the_next_starting() {
        let mut flow = Flow::default();
        assert!(flow.admit(false), "the first session is admitted from its first event");
        flow.restarting(true);
        assert!(!flow.admit(false), "a stale event of the replaced session");
        assert!(flow.admit(true), "the new session's Starting");
        assert!(flow.admit(false));
    }

    #[test]
    fn a_restart_that_cannot_spawn_keeps_its_error_visible() {
        let mut flow = Flow::default();
        flow.restarting(false);
        assert!(flow.admit(false), "the Error of an empty command comes with no Starting");
    }

    #[test]
    fn the_turn_runs_from_the_prompt_to_its_end_or_a_failure() {
        let mut flow = Flow::default();
        flow.prompt_sent();
        assert!(flow.turn_running());
        assert!(!flow.turn_ended(false), "a failure is not the first turn");
        assert!(!flow.turn_running());
        flow.prompt_sent();
        assert!(flow.turn_ended(true), "the first normal end");
        flow.prompt_sent();
        assert!(!flow.turn_ended(true), "only once");
        flow.prompt_sent();
        flow.restarting(true);
        assert!(!flow.turn_running(), "a restart ends the turn");
    }

    #[test]
    fn the_pickers_work_only_while_the_session_is_ready_and_idle() {
        let mut flow = Flow::default();
        assert!(!flow.pickers_enabled(), "no status yet");
        flow.set_status(AgentStatus::Starting);
        assert!(!flow.pickers_enabled());
        flow.set_status(AgentStatus::Ready);
        assert!(flow.pickers_enabled());
        flow.prompt_sent();
        assert!(!flow.pickers_enabled(), "a turn runs");
        flow.turn_ended(true);
        assert!(flow.pickers_enabled());
        flow.restarting(true);
        assert!(!flow.pickers_enabled(), "a restart waits for the new session");
        flow.set_status(AgentStatus::Ready);
        flow.set_status(AgentStatus::Disconnected);
        assert!(!flow.pickers_enabled());
    }

    /// Options as the mock's Claude shape: model `default`, effort `default`.
    fn claude_options(model: &str, effort: Option<&str>) -> Vec<ConfigOption> {
        use crate::agent::options::ConfigChoice;
        let choices = |values: &[&str]| values.iter().map(|v| ConfigChoice { value: v.to_string(), name: v.to_string(), description: None, group: None }).collect();
        let mut options = vec![ConfigOption { id: "model".into(), name: "Model".into(), kind: OptionKind::Model, current: model.into(), choices: choices(&["default", "opus", "haiku"]) }];
        if let Some(effort) = effort {
            options.push(ConfigOption { id: "effort".into(), name: "Effort".into(), kind: OptionKind::Effort, current: effort.into(), choices: choices(&["default", "low", "high"]) });
        }
        options
    }

    /// Saved choices `model` and `effort`.
    fn saved(model: Option<&'static str>, effort: Option<&'static str>) -> impl Fn(OptionKind) -> Option<String> {
        move |kind| match kind {
            OptionKind::Model => model.map(String::from),
            OptionKind::Effort => effort.map(String::from),
        }
    }

    #[test]
    fn the_restore_sets_the_model_first_then_the_effort_after_the_answer() {
        let mut restore = Restore::default();
        restore.reset();
        let saved = saved(Some("opus"), Some("high"));
        assert_eq!(restore.next_change(true, &[], &saved), None, "no options yet");
        restore.options_arrived();
        let options = claude_options("default", Some("default"));
        assert_eq!(restore.next_change(true, &options, &saved), Some(("model".into(), "opus".into())));
        assert_eq!(restore.next_change(true, &options, &saved), None, "waits for the answer");
        restore.options_arrived();
        let options = claude_options("opus", Some("default"));
        assert_eq!(restore.next_change(true, &options, &saved), Some(("effort".into(), "high".into())));
        restore.options_arrived();
        assert_eq!(restore.next_change(true, &claude_options("opus", Some("high")), &saved), None, "done");
    }

    #[test]
    fn the_restore_waits_for_an_idle_session_and_runs_once() {
        let mut restore = Restore::default();
        restore.reset();
        restore.options_arrived();
        let saved = saved(None, Some("low"));
        let options = claude_options("default", Some("default"));
        assert_eq!(restore.next_change(false, &options, &saved), None, "a turn runs");
        assert_eq!(restore.next_change(true, &options, &saved), Some(("effort".into(), "low".into())));
        restore.change_failed();
        assert_eq!(restore.next_change(true, &options, &saved), None, "a failed change is not tried again");
        restore.reset();
        restore.options_arrived();
        assert_eq!(restore.next_change(true, &options, &saved), Some(("effort".into(), "low".into())), "a new session tries again");
    }

    #[test]
    fn the_restore_skips_what_is_not_offered_or_already_in_use() {
        let mut restore = Restore::default();
        restore.reset();
        restore.options_arrived();
        // A pi model saved, a Claude server; an effort option missing (haiku).
        assert_eq!(restore.next_change(true, &claude_options("haiku", None), saved(Some("openai/gpt-5"), Some("high"))), None);
        restore.reset();
        restore.options_arrived();
        assert_eq!(restore.next_change(true, &claude_options("opus", Some("high")), saved(Some("opus"), Some("high"))), None);
    }

    #[test]
    fn a_disconnection_after_an_error_keeps_the_error_state() {
        assert_eq!(status_state(SidebarState::Error, AgentStatus::Disconnected), SidebarState::Error);
        assert_eq!(status_state(SidebarState::Ready, AgentStatus::Disconnected), SidebarState::Disconnected);
        assert_eq!(status_state(SidebarState::Error, AgentStatus::Starting), SidebarState::Starting);
        assert_eq!(status_state(SidebarState::Starting, AgentStatus::Ready), SidebarState::Ready);
    }

    #[test]
    fn a_result_row_shows_the_exit_code_and_the_output() {
        let ok = |output: &str, truncated, capturable| Ok(RunResult { output: output.into(), truncated, exit_code: 2, capturable });
        assert_eq!(result_row(&ok("x", false, true)), ("exit 2".into(), "x".into()));
        assert_eq!(result_row(&ok("", false, true)).1, "(no output)");
        assert_eq!(result_row(&ok("", false, false)).1, NOT_CAPTURABLE_TEXT);
        assert!(result_row(&ok("tail", true, true)).1.ends_with("[the start of the output was lost]"));
        assert_eq!(result_row(&Err("the terminal was closed".into())), ("failed".into(), "the terminal was closed".into()));
    }

    #[test]
    fn a_requested_directory_other_than_the_terminals_is_noted() {
        assert_eq!(cwd_note(None, Some(Path::new("/tmp"))), None);
        assert_eq!(cwd_note(Some(Path::new("/tmp")), Some(Path::new("/tmp"))), None);
        assert!(cwd_note(Some(Path::new("/srv")), Some(Path::new("/tmp"))).unwrap().contains("/srv"));
        assert!(cwd_note(Some(Path::new("/srv")), None).is_some());
    }
}
