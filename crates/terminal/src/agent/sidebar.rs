//! The agent sidebar of a terminal window: a status line, the conversation,
//! a multi-line input and the Stop / Restart buttons.
//!
//! The sidebar is built on the first toggle of a window and put into the
//! window's agent slot (the `gtk::Revealer` of `window::agent_slot`). A
//! window that never toggles it has no sidebar and runs no code of this
//! module.
//!
//! # Ownership
//!
//! The window owns its sidebar: `attach` stores the `Rc<Sidebar>` as GObject
//! data of the `gtk::ApplicationWindow` (key `SIDEBAR_KEY`), and the window
//! itself is owned by the `gtk::Application` while it is open. The data is
//! dropped when the window is finalized, and the sidebar with it. Closed
//! terminal windows are not finalized today (a handler of their notebook
//! holds the window strongly), so a closed window keeps its sidebar until
//! the process ends: whatever must stop with the window (the agent session)
//! has to be stopped on its `close-request`, not in a `Drop`. The sidebar holds its
//! widgets strongly and the window only through a `glib::WeakRef`, so there
//! is no cycle. Widget closures hold a `Weak<Sidebar>` (or only plain data:
//! a channel sender, a `Rc<Cell<bool>>`); a failed upgrade is logged with
//! `err_log!`.
//!
//! # Talking to the owner
//!
//! What the user does (send a prompt, press Stop or Restart, answer a
//! permission request) goes out as a [`SidebarOutput`] over an unbounded
//! `async_channel`. The owner takes the receiving end once with
//! [`Sidebar::take_output`] and drives the sidebar back through its content
//! methods (`append_agent_text`, `set_tool_call`, `set_state`, ...). In this
//! task the owner is a stub ([`spawn_stub_owner`]) that answers every prompt
//! with a fixed text; the ACP owner replaces it.

use crate::actions::Action;
use crate::agent::config::{AgentConfig, AgentServer};
use crate::layout;
use crate::shared::Shared;
use crate::window;
use gtk4 as gtk;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;
use vte4::prelude::*;

/// CSS class of the sidebar root box (left border, see `TERMINAL_CSS`).
pub const SIDEBAR_CLASS: &str = "agent-sidebar";

/// Width the sidebar asks for, in pixels.
const SIDEBAR_WIDTH: i32 = 380;

/// Key of the sidebar in the GObject data of its window. Only
/// `Rc<Sidebar>` is ever stored under it.
const SIDEBAR_KEY: &str = "opusdm-agent-sidebar";

/// Reply of the stub owner until the sidebar talks to an agent.
const NOT_CONNECTED_REPLY: &str = "Agent not connected yet (Task 8b)";

/// Text of the "waiting for the prompt" note.
const WAITING_TEXT: &str = "Waiting for the prompt of the terminal (finish or clear the line you are typing)";

/// Delay of the self-check after the sidebar was attached.
const SELF_CHECK_DELAY: Duration = Duration::from_secs(2);

/// Distance from the bottom, in pixels, under which the conversation still
/// counts as "at the bottom" and follows new content.
const FOLLOW_SLACK: f64 = 16.0;

/// Smallest and largest height of the input, in pixels.
const INPUT_HEIGHT: (i32, i32) = (56, 160);

/// Log tag of this module.
const TAG: &str = "opusdm-terminal";

/// What the user did in the sidebar, for its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarOutput {
    /// A prompt was sent (already sanitised and shown as a user message).
    Prompt(String),
    /// The Stop button was pressed.
    Stop,
    /// The Restart button was pressed.
    Restart,
    /// Permission request `id` was answered with the choice `key`.
    Permission { id: u64, key: String },
}

/// Connection state shown in the status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarState {
    /// Nothing talks to an agent.
    NotConnected,
    /// The agent server is starting.
    Starting,
    /// The session is ready for prompts.
    Ready,
    /// The session failed (see the error row).
    Error,
    /// The session ended.
    Disconnected,
}

impl SidebarState {
    /// Text of the state in the status line.
    pub fn text(self) -> &'static str {
        match self {
            Self::NotConnected => "not connected",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Error => "error",
            Self::Disconnected => "disconnected",
        }
    }
}

/// One button of a permission row: `key` goes back in
/// [`SidebarOutput::Permission`], `label` is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionChoice {
    pub key: String,
    pub label: String,
}

/// What a key press in the input does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputKey {
    /// Send the message (Enter without Shift).
    Send,
    /// Let the text view handle it (Shift+Enter inserts a newline).
    Default,
}

/// A clipboard hotkey of the terminal applied to the input instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditKey {
    Copy,
    Paste,
    SelectAll,
}

/// A tool call row: the expander and the parts shown in its label.
struct ToolRow {
    expander: gtk::Expander,
    detail: gtk::Label,
    title: String,
    status: String,
}

/// The sidebar of one terminal window.
pub struct Sidebar {
    shared: Rc<Shared>,
    /// The window owning this sidebar (weak: the window owns us).
    window: glib::WeakRef<gtk::ApplicationWindow>,
    /// The agent slot the sidebar lives in.
    slot: gtk::Revealer,
    /// Root of the sidebar widgets, child of `slot`.
    root: gtk::Box,
    status: gtk::Label,
    state: Cell<SidebarState>,
    conversation: gtk::Box,
    scroller: gtk::ScrolledWindow,
    input: gtk::TextView,
    stop: gtk::Button,
    restart: gtk::Button,
    /// The agent text block that `append_agent_text` extends, and its text.
    agent_block: RefCell<Option<(gtk::Label, String)>>,
    tool_calls: RefCell<HashMap<String, ToolRow>>,
    permissions: RefCell<HashMap<u64, gtk::Box>>,
    waiting: RefCell<Option<gtk::Label>>,
    /// True while the conversation follows new content (the user did not
    /// scroll up).
    follow: Rc<Cell<bool>>,
    output_tx: async_channel::Sender<SidebarOutput>,
    /// Taken once by the owner.
    output_rx: RefCell<Option<async_channel::Receiver<SidebarOutput>>>,
}

impl Sidebar {
    /// Build the sidebar widgets of `window`, closed, not yet in the slot
    /// (see [`toggle_for`], which attaches it). `None` (logged) when the
    /// window has no agent slot.
    pub fn new(shared: &Rc<Shared>, window: &gtk::ApplicationWindow) -> Option<Rc<Sidebar>> {
        let Some(slot) = window::agent_slot(window.upcast_ref()) else {
            opusdm_ipc::err_log!(TAG, "agent sidebar: the window has no agent slot, no sidebar");
            return None;
        };
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class(SIDEBAR_CLASS);
        root.set_width_request(SIDEBAR_WIDTH);
        // Set explicitly: the expanding children inside (status, hint)
        // would otherwise make the slot expand too, and a closed slot would
        // keep a share of the window width.
        root.set_hexpand(false);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.add_css_class("agent-header");
        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_hexpand(true);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.add_css_class("agent-status");
        let restart = gtk::Button::with_label("Restart");
        restart.set_visible(false);
        restart.set_tooltip_text(Some("Start the agent again"));
        header.append(&status);
        header.append(&restart);

        let conversation = gtk::Box::new(gtk::Orientation::Vertical, 8);
        conversation.add_css_class("agent-conversation");
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        scroller.set_vexpand(true);
        scroller.set_child(Some(&conversation));

        let input = gtk::TextView::new();
        input.set_wrap_mode(gtk::WrapMode::WordChar);
        input.set_accepts_tab(false);
        input.add_css_class("agent-input");
        let input_scroller = gtk::ScrolledWindow::new();
        input_scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        input_scroller.set_min_content_height(INPUT_HEIGHT.0);
        input_scroller.set_max_content_height(INPUT_HEIGHT.1);
        input_scroller.set_propagate_natural_height(true);
        input_scroller.set_child(Some(&input));

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let hint = gtk::Label::new(Some("Enter sends, Shift+Enter new line"));
        hint.set_xalign(0.0);
        hint.set_hexpand(true);
        hint.add_css_class("dim-label");
        let stop = gtk::Button::with_label("Stop");
        stop.set_sensitive(false);
        stop.set_tooltip_text(Some("Stop the running answer"));
        footer.append(&hint);
        footer.append(&stop);

        root.append(&header);
        root.append(&scroller);
        root.append(&input_scroller);
        root.append(&footer);

        let (output_tx, output_rx) = async_channel::unbounded();
        let sidebar = Rc::new(Sidebar {
            shared: shared.clone(),
            window: window.downgrade(),
            slot,
            root,
            status,
            state: Cell::new(SidebarState::NotConnected),
            conversation,
            scroller,
            input,
            stop,
            restart,
            agent_block: RefCell::new(None),
            tool_calls: RefCell::new(HashMap::new()),
            permissions: RefCell::new(HashMap::new()),
            waiting: RefCell::new(None),
            follow: Rc::new(Cell::new(true)),
            output_tx,
            output_rx: RefCell::new(Some(output_rx)),
        });
        sidebar.set_state(SidebarState::NotConnected);
        sidebar._connect_buttons();
        sidebar._connect_follow();
        sidebar._connect_input();
        Some(sidebar)
    }

    /// The root widget of the sidebar.
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// The receiving end of the user's actions. Returns it once; later
    /// calls get `None`.
    pub fn take_output(&self) -> Option<async_channel::Receiver<SidebarOutput>> {
        self.output_rx.borrow_mut().take()
    }

    /// True while the sidebar is shown (or sliding in).
    pub fn is_open(&self) -> bool {
        self.slot.reveals_child()
    }

    /// Open the sidebar and focus its input, or close it and give the focus
    /// back to the target terminal.
    pub fn toggle(&self) {
        if self.is_open() { self.close() } else { self.open() }
    }

    /// Show the sidebar and focus the input.
    pub fn open(&self) {
        self.slot.set_reveal_child(true);
        if self.input.grab_focus() { return; }
        // The revealer may map its child only on the next frame.
        let input = self.input.downgrade();
        glib::idle_add_local_once(move || match input.upgrade() {
            Some(input) => {
                if !input.grab_focus() { opusdm_ipc::err_log!(TAG, "agent sidebar: the input refused the focus after opening"); }
            }
            None => opusdm_ipc::err_log!(TAG, "agent sidebar: the input is gone before it could get the focus"),
        });
    }

    /// Hide the sidebar and give the focus back to the target terminal.
    pub fn close(&self) {
        match self.target_terminal() {
            Some(term) => {
                term.grab_focus();
            }
            None => opusdm_ipc::err_log!(TAG, "agent sidebar: closed, but the window has no terminal to give the focus to"),
        }
        self.slot.set_reveal_child(false);
    }

    /// The terminal of this window the agent works on: the one used last
    /// (never anything inside the sidebar), the next most recent when that
    /// one was closed, the first terminal of the current tab when none was
    /// ever focused, `None` when the window has no terminal.
    pub fn target_terminal(&self) -> Option<vte4::Terminal> {
        let Some(window) = self.window.upgrade() else {
            opusdm_ipc::err_log!(TAG, "agent sidebar: the window is gone, no target terminal");
            return None;
        };
        let history = self.shared.focus_history();
        let slot = self.slot.clone();
        _choose_target(
            &history,
            |t| t.is_ancestor(&window) && !t.is_ancestor(&slot),
            || {
                let notebook = window::notebook_of(window.upcast_ref())?;
                let page = notebook.nth_page(notebook.current_page())?;
                layout::terminals_in(&page).into_iter().next()
            },
        )
    }

    /// Show `state` (and the server name) in the status line. Starting and
    /// Ready hide the Restart button.
    pub fn set_state(&self, state: SidebarState) {
        self.state.set(state);
        let text = format!("{}: {}", _server_name(&self.shared.config().agent), state.text());
        self.status.set_text(&text);
        self.status.set_tooltip_text(Some(&text));
        if matches!(state, SidebarState::Starting | SidebarState::Ready) { self.restart.set_visible(false); }
    }

    /// The state shown in the status line.
    pub fn state(&self) -> SidebarState {
        self.state.get()
    }

    /// Make the Stop button sensitive while a turn runs.
    pub fn set_turn_running(&self, running: bool) {
        self.stop.set_sensitive(running);
    }

    /// Add a message of the user to the conversation.
    pub fn append_user_message(&self, text: &str) {
        let label = _message_label(text, "agent-user");
        self._push_row(&label);
    }

    /// Add `chunk` to the agent text block at the end of the conversation,
    /// or start a new block when the last row is something else.
    pub fn append_agent_text(&self, chunk: &str) {
        if let Some((label, text)) = self.agent_block.borrow_mut().as_mut() {
            text.push_str(chunk);
            label.set_text(text);
            return;
        }
        let label = _message_label(chunk, "agent-text");
        self._push_row(&label);
        *self.agent_block.borrow_mut() = Some((label, chunk.to_string()));
    }

    /// End the current agent text block: the next chunk starts a new one.
    pub fn end_agent_block(&self) {
        self.agent_block.borrow_mut().take();
    }

    /// Add tool call `id` or update it; an empty `title` or `status` keeps
    /// the one shown.
    pub fn set_tool_call(&self, id: &str, title: &str, status: &str) {
        if let Some(row) = self.tool_calls.borrow_mut().get_mut(id) {
            if !title.is_empty() { row.title = title.to_string(); }
            if !status.is_empty() { row.status = status.to_string(); }
            row.expander.set_label(Some(&_tool_label(&row.title, &row.status)));
            return;
        }
        let expander = gtk::Expander::new(Some(&_tool_label(title, status)));
        expander.add_css_class("agent-tool");
        let detail = gtk::Label::new(None);
        detail.set_xalign(0.0);
        detail.set_wrap(true);
        detail.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        detail.set_selectable(true);
        expander.set_child(Some(&detail));
        self._push_row(&expander);
        let row = ToolRow { expander, detail, title: title.to_string(), status: status.to_string() };
        self.tool_calls.borrow_mut().insert(id.to_string(), row);
    }

    /// Set the text shown when tool call `id` is expanded (its command or
    /// output). Logged when the tool call is unknown.
    pub fn set_tool_call_detail(&self, id: &str, detail: &str) {
        match self.tool_calls.borrow().get(id) {
            Some(row) => row.detail.set_text(detail),
            None => opusdm_ipc::err_log!(TAG, "agent sidebar: detail for unknown tool call {id}, not shown"),
        }
    }

    /// Show an error row, set the Error state and show the Restart button.
    pub fn show_error(&self, message: &str) {
        let label = _message_label(message, "agent-error");
        self._push_row(&label);
        self.set_state(SidebarState::Error);
        self.restart.set_visible(true);
    }

    /// Add a permission row for request `id` with one button per choice.
    /// A pressed button disables the row and sends
    /// [`SidebarOutput::Permission`]; the owner removes the row.
    pub fn add_permission(&self, id: u64, title: &str, choices: &[PermissionChoice]) {
        let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
        row.add_css_class("agent-permission");
        row.append(&_message_label(title, "agent-permission-title"));
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        for choice in choices {
            let button = gtk::Button::with_label(&choice.label);
            let tx = self.output_tx.clone();
            let key = choice.key.clone();
            let row_weak = row.downgrade();
            button.connect_clicked(move |_| {
                match row_weak.upgrade() {
                    Some(row) => row.set_sensitive(false),
                    None => opusdm_ipc::err_log!(TAG, "agent sidebar: permission row {id} is gone, answer sent anyway"),
                }
                _send(&tx, SidebarOutput::Permission { id, key: key.clone() });
            });
            buttons.append(&button);
        }
        row.append(&buttons);
        self._push_row(&row);
        if let Some(old) = self.permissions.borrow_mut().insert(id, row) {
            opusdm_ipc::err_log!(TAG, "agent sidebar: permission request {id} shown twice, the old row is removed");
            self.conversation.remove(&old);
        }
    }

    /// Remove the permission row of request `id` (nothing when it is not
    /// shown).
    pub fn remove_permission(&self, id: u64) {
        let Some(row) = self.permissions.borrow_mut().remove(&id) else { return };
        self.conversation.remove(&row);
    }

    /// Show or remove the "waiting for the prompt" note.
    pub fn set_waiting(&self, waiting: bool) {
        let current = self.waiting.borrow_mut().take();
        if let Some(label) = current {
            if waiting {
                *self.waiting.borrow_mut() = Some(label);
                return;
            }
            self.conversation.remove(&label);
            return;
        }
        if !waiting { return; }
        let label = _message_label(WAITING_TEXT, "agent-waiting");
        self._push_row(&label);
        *self.waiting.borrow_mut() = Some(label);
    }

    /// Append `widget` to the conversation; it ends the agent text block.
    fn _push_row(&self, widget: &impl IsA<gtk::Widget>) {
        self.end_agent_block();
        self.conversation.append(widget);
    }

    /// Send the text of the input, if it holds a message: show it, clear the
    /// input and hand it to the owner.
    fn _send_input(&self) {
        let buffer = self.input.buffer();
        let (start, end) = buffer.bounds();
        let Some(message) = _sanitize_message(&buffer.text(&start, &end, false)) else { return };
        buffer.set_text("");
        // The user's own message is always shown, even when scrolled up.
        self.follow.set(true);
        self.append_user_message(&message);
        _send(&self.output_tx, SidebarOutput::Prompt(message));
    }

    /// Wire Stop and Restart to the output channel.
    fn _connect_buttons(&self) {
        let tx = self.output_tx.clone();
        self.stop.connect_clicked(move |_| _send(&tx, SidebarOutput::Stop));
        let tx = self.output_tx.clone();
        self.restart.connect_clicked(move |_| _send(&tx, SidebarOutput::Restart));
    }

    /// Keep the conversation at its bottom when content arrives, unless the
    /// user scrolled up.
    fn _connect_follow(&self) {
        let follow = self.follow.clone();
        let adjustment = self.scroller.vadjustment();
        {
            let follow = follow.clone();
            adjustment.connect_value_changed(move |adj| {
                follow.set(_at_bottom(adj.value(), adj.upper(), adj.page_size()));
            });
        }
        adjustment.connect_changed(move |adj| {
            if !follow.get() { return; }
            // `changed` comes during the size allocation of the viewport: a
            // value set there is not drawn until the next frame (the newest
            // row stayed hidden), so scroll from an idle callback.
            let adj = adj.clone();
            glib::idle_add_local_once(move || adj.set_value(adj.upper() - adj.page_size()));
        });
    }

    /// Enter sends, Shift+Enter inserts a newline, the terminal clipboard
    /// hotkeys work on the input. Capture phase, so the text view does not
    /// insert the newline of a plain Enter first.
    fn _connect_input(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak: Weak<Sidebar> = Rc::downgrade(self);
        keys.connect_key_pressed(move |controller, key, _, mods| {
            let Some(sidebar) = weak.upgrade() else {
                opusdm_ipc::err_log!(TAG, "agent sidebar: key in the input of a sidebar that is gone");
                return glib::Propagation::Proceed;
            };
            if _input_key(key, mods) == InputKey::Send {
                sidebar._send_input();
                return glib::Propagation::Stop;
            }
            let event = controller.current_event().and_then(|e| e.downcast::<gdk::KeyEvent>().ok());
            let action = event.and_then(|e| window::matching_action(&sidebar.shared, &e));
            let Some(edit) = action.and_then(_edit_key) else { return glib::Propagation::Proceed };
            let input = &sidebar.input;
            match edit {
                EditKey::Copy => input.emit_copy_clipboard(),
                EditKey::Paste => input.emit_paste_clipboard(),
                EditKey::SelectAll => {
                    let buffer = input.buffer();
                    let (start, end) = buffer.bounds();
                    buffer.select_range(&start, &end);
                }
            }
            glib::Propagation::Stop
        });
        self.input.add_controller(keys);
    }
}

/// The sidebar of `window`, if it was ever opened.
pub fn attached(window: &gtk::ApplicationWindow) -> Option<Rc<Sidebar>> {
    // SAFETY: SIDEBAR_KEY only ever holds an `Rc<Sidebar>` (set in
    // `_attach`), and the pointer is used at once on the GTK thread while
    // `window` keeps the data alive.
    unsafe { window.data::<Rc<Sidebar>>(SIDEBAR_KEY).map(|p| p.as_ref().clone()) }
}

/// Toggle the sidebar of `window`, building and attaching it on the first
/// call.
pub fn toggle_for(shared: &Rc<Shared>, window: &gtk::ApplicationWindow) {
    let sidebar = match attached(window) {
        Some(sidebar) => sidebar,
        None => match _attach(shared, window) {
            Some(sidebar) => sidebar,
            None => return,
        },
    };
    sidebar.toggle();
}

/// Build the sidebar of `window`, put it into the agent slot, make the
/// window its owner, start the stub owner and schedule the self-check.
/// `None` (logged by `Sidebar::new`) when the window has no slot.
fn _attach(shared: &Rc<Shared>, window: &gtk::ApplicationWindow) -> Option<Rc<Sidebar>> {
    let sidebar = Sidebar::new(shared, window)?;
    sidebar.slot.set_child(Some(&sidebar.root));
    // SAFETY: SIDEBAR_KEY is private to this module and only holds this type.
    unsafe { window.set_data(SIDEBAR_KEY, sidebar.clone()) };
    spawn_stub_owner(&sidebar, window);
    schedule_self_check(window, &sidebar);
    Some(sidebar)
}

/// The owner of a sidebar until it talks to an agent: every prompt gets
/// the fixed `NOT_CONNECTED_REPLY`, Stop ends the turn, a permission answer
/// removes its row. Holds weak references to the sidebar and the window; it
/// ends when the sidebar is dropped with its window.
pub fn spawn_stub_owner(sidebar: &Rc<Sidebar>, window: &gtk::ApplicationWindow) {
    let Some(rx) = sidebar.take_output() else {
        opusdm_ipc::err_log!(TAG, "agent sidebar: its output was already taken, the stub owner does not start");
        return;
    };
    let sidebar_weak = Rc::downgrade(sidebar);
    let window_weak = window.downgrade();
    glib::spawn_future_local(async move {
        while let Ok(output) = rx.recv().await {
            let Some(sidebar) = sidebar_weak.upgrade() else {
                opusdm_ipc::err_log!(TAG, "agent sidebar: gone while its output was read, {output:?} dropped");
                return;
            };
            match output {
                SidebarOutput::Prompt(_) => {
                    sidebar.append_agent_text(NOT_CONNECTED_REPLY);
                    sidebar.end_agent_block();
                }
                SidebarOutput::Stop => sidebar.set_turn_running(false),
                SidebarOutput::Restart => sidebar.set_state(SidebarState::NotConnected),
                SidebarOutput::Permission { id, .. } => sidebar.remove_permission(id),
            }
        }
        // The sender lives in the sidebar: a closed channel means the
        // sidebar was dropped, which must only happen with its window.
        match window_weak.upgrade() {
            Some(_) => opusdm_ipc::err_log!(TAG, "agent sidebar: dropped while its window is still open, the stub owner stops"),
            None => opusdm_ipc::debug_log!(TAG, "agent sidebar: window closed, the stub owner ends"),
        }
    });
}

/// After `SELF_CHECK_DELAY`, check that the window still owns a live
/// sidebar that sits in its agent slot (the lesson of commit `5be25d9`);
/// log loudly otherwise. With `OPUSDM_DEBUG` set a passing check is logged
/// too.
pub fn schedule_self_check(window: &gtk::ApplicationWindow, sidebar: &Rc<Sidebar>) {
    let window = window.downgrade();
    let sidebar = Rc::downgrade(sidebar);
    glib::timeout_add_local_once(SELF_CHECK_DELAY, move || match self_check(&window, &sidebar) {
        Ok(note) => opusdm_ipc::debug_log!(TAG, "agent sidebar self-check passed: {note}"),
        Err(e) => opusdm_ipc::err_log!(TAG, "agent sidebar self-check FAILED: {e}"),
    });
}

/// The self-check itself: `Ok` with a note, or what is wrong. A window
/// closed before the check passes: a closed window is no longer one of the
/// application's windows (it may stay alive: closed terminal windows are
/// not finalized, see `CHANGES.md`).
pub fn self_check(window: &glib::WeakRef<gtk::ApplicationWindow>, sidebar: &Weak<Sidebar>) -> Result<&'static str, String> {
    let Some(window) = window.upgrade() else { return Ok("the window was closed before the check") };
    let open = window.application().is_some_and(|app| app.windows().iter().any(|w| w == window.upcast_ref::<gtk::Window>()));
    if !open { return Ok("the window was closed before the check"); }
    let Some(sidebar) = sidebar.upgrade() else { return Err("the window is open but its sidebar was dropped".into()) };
    let Some(owned) = attached(&window) else { return Err("the window does not own a sidebar any more".into()) };
    if !Rc::ptr_eq(&owned, &sidebar) { return Err("the window owns a different sidebar".into()); }
    let Some(slot) = window::agent_slot(window.upcast_ref()) else { return Err("the agent slot is not in the window any more".into()) };
    if slot != sidebar.slot { return Err("the sidebar points to a slot that is not the window's".into()); }
    if sidebar.root.parent().as_ref() != Some(slot.upcast_ref()) { return Err("the sidebar is not the child of the agent slot".into()); }
    Ok("window, sidebar and slot alive and connected")
}

/// Push `output` to the owner; a closed channel (owner gone) is logged.
fn _send(tx: &async_channel::Sender<SidebarOutput>, output: SidebarOutput) {
    if let Err(e) = tx.try_send(output) {
        opusdm_ipc::err_log!(TAG, "agent sidebar: nobody reads the sidebar output, {:?} dropped", e.into_inner());
    }
}

/// A wrapping, selectable label for a conversation row.
fn _message_label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_selectable(true);
    label.add_css_class(class);
    label
}

/// Label of a tool call row.
fn _tool_label(title: &str, status: &str) -> String {
    let title = if title.is_empty() { "Tool call" } else { title };
    if status.is_empty() { return title.to_string(); }
    format!("{title} [{status}]")
}

/// Name of the agent server in the status line.
fn _server_name(config: &AgentConfig) -> String {
    match config.server {
        AgentServer::ClaudeCode => "Claude Code".to_string(),
        AgentServer::Pi => "Pi".to_string(),
        AgentServer::Custom => {
            let name = config.command.rsplit('/').next().unwrap_or_default().trim();
            if name.is_empty() { "Custom agent".to_string() } else { name.to_string() }
        }
    }
}

/// What a key press in the input does: Enter (main or keypad) without
/// Shift sends, everything else is left to the text view.
fn _input_key(key: gdk::Key, mods: gdk::ModifierType) -> InputKey {
    let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter);
    if enter && !mods.contains(gdk::ModifierType::SHIFT_MASK) { return InputKey::Send; }
    InputKey::Default
}

/// The input edit matching a terminal clipboard hotkey, if any.
fn _edit_key(action: Action) -> Option<EditKey> {
    match action {
        Action::Copy => Some(EditKey::Copy),
        Action::Paste => Some(EditKey::Paste),
        Action::SelectAll => Some(EditKey::SelectAll),
        _ => None,
    }
}

/// The message to send for the input `text`: control characters other
/// than newline and tab removed, surrounding blank space trimmed, `None`
/// when nothing is left.
fn _sanitize_message(text: &str) -> Option<String> {
    let clean: String = text.chars().filter(|&c| !c.is_control() || c == '\n' || c == '\t').collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() { return None; }
    Some(trimmed.to_string())
}

/// True when a scroll position is at the bottom (within `FOLLOW_SLACK`).
fn _at_bottom(value: f64, upper: f64, page_size: f64) -> bool {
    value + page_size >= upper - FOLLOW_SLACK
}

/// The target among `history` (newest first): the first `eligible` one,
/// else `fallback`.
fn _choose_target<T: Clone>(history: &[T], eligible: impl Fn(&T) -> bool, fallback: impl FnOnce() -> Option<T>) -> Option<T> {
    history.iter().find(|t| eligible(t)).cloned().or_else(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_sends_and_shift_enter_does_not() {
        let none = gdk::ModifierType::empty();
        assert_eq!(_input_key(gdk::Key::Return, none), InputKey::Send);
        assert_eq!(_input_key(gdk::Key::KP_Enter, none), InputKey::Send);
        assert_eq!(_input_key(gdk::Key::Return, gdk::ModifierType::SHIFT_MASK), InputKey::Default);
        assert_eq!(_input_key(gdk::Key::KP_Enter, gdk::ModifierType::SHIFT_MASK), InputKey::Default);
        assert_eq!(_input_key(gdk::Key::a, none), InputKey::Default);
    }

    #[test]
    fn only_the_clipboard_hotkeys_edit_the_input() {
        assert_eq!(_edit_key(Action::Copy), Some(EditKey::Copy));
        assert_eq!(_edit_key(Action::Paste), Some(EditKey::Paste));
        assert_eq!(_edit_key(Action::SelectAll), Some(EditKey::SelectAll));
        assert_eq!(_edit_key(Action::ClosePane), None);
        assert_eq!(_edit_key(Action::ToggleAgent), None);
    }

    #[test]
    fn an_empty_or_blank_message_is_not_sent() {
        assert_eq!(_sanitize_message(""), None);
        assert_eq!(_sanitize_message(" \n\t \n"), None);
        assert_eq!(_sanitize_message("\x07\x1b"), None);
    }

    #[test]
    fn a_message_keeps_inner_newlines_and_loses_control_characters() {
        assert_eq!(_sanitize_message("  list files\nin /tmp \n"), Some("list files\nin /tmp".to_string()));
        assert_eq!(_sanitize_message("a\x1b[31mb\tc"), Some("a[31mb\tc".to_string()));
    }

    #[test]
    fn the_bottom_is_found_within_the_slack() {
        assert!(_at_bottom(900.0, 1000.0, 100.0));
        assert!(_at_bottom(890.0, 1000.0, 100.0));
        assert!(!_at_bottom(500.0, 1000.0, 100.0));
        assert!(_at_bottom(0.0, 50.0, 100.0));
    }

    #[test]
    fn the_target_is_the_newest_eligible_terminal() {
        let history = ["sidebar", "other-window", "b", "a"];
        let eligible = |t: &&str| *t == "a" || *t == "b";
        assert_eq!(_choose_target(&history, eligible, || Some("first")), Some("b"));
    }

    #[test]
    fn a_closed_target_falls_to_the_next_most_recent() {
        let history = ["a"];
        assert_eq!(_choose_target(&history, |t: &&str| *t == "a", || None), Some("a"));
        let history: [&str; 0] = [];
        assert_eq!(_choose_target(&history, |_: &&str| true, || Some("first")), Some("first"));
    }

    #[test]
    fn no_terminal_gives_no_target() {
        let history = ["other-window"];
        assert_eq!(_choose_target(&history, |_: &&str| false, || None), None);
    }

    #[test]
    fn the_status_names_the_server() {
        let mut config = AgentConfig::default();
        assert_eq!(_server_name(&config), "Claude Code");
        config.server = AgentServer::Pi;
        assert_eq!(_server_name(&config), "Pi");
        config.server = AgentServer::Custom;
        assert_eq!(_server_name(&config), "Custom agent");
        config.command = "/usr/local/bin/my-agent".into();
        assert_eq!(_server_name(&config), "my-agent");
    }

    #[test]
    fn a_tool_label_shows_title_and_status() {
        assert_eq!(_tool_label("Run ls", "pending"), "Run ls [pending]");
        assert_eq!(_tool_label("", ""), "Tool call");
        assert_eq!(_tool_label("Read", ""), "Read");
    }
}
