//! The agent sidebar of a terminal window: a status line, the model and
//! effort dropdowns (only for the options the server offers), the
//! conversation, a multi-line input and the Stop / Restart buttons.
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
//! `err_log!`. The model and effort dropdowns are owned by the sidebar (as
//! widgets of its root and in its `pickers`); their `selected` handlers hold
//! a `Weak<Sidebar>` and the shared `updating` flag, which is set while the
//! sidebar changes a dropdown itself, so a programmatic update never sends a
//! change to the server.
//!
//! # Talking to the owner
//!
//! What the user does (send a prompt, press Stop or Restart, answer a
//! permission request) goes out as a [`SidebarOutput`] over an unbounded
//! `async_channel`. The owner takes the receiving end once with
//! [`Sidebar::take_output`] and drives the sidebar back through its content
//! methods (`append_agent_text`, `set_tool_call`, `set_state`, ...). The
//! owner is the agent session of the window (`agent::session`), started
//! when the sidebar is attached.

use crate::actions::Action;
use crate::agent::client::ServerCommand;
use crate::agent::command_row::{command_heading, is_writing, CommandActions, COMMAND_CLASS};
use crate::agent::config::{AgentConfig, AgentServer, SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH, TERMINAL_MIN_WIDTH};
use crate::agent::markdown_block::MarkdownBlock;
use crate::agent::options::{option_of, ConfigOption, OptionKind};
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

/// CSS class of the sidebar root (the drag handle and the body side by side).
pub const SIDEBAR_ROOT_CLASS: &str = "agent-sidebar-root";

/// CSS class of the drag handle on the left edge of the sidebar.
const HANDLE_CLASS: &str = "agent-sidebar-handle";

/// CSS class of the handle while the owner drags it.
const HANDLE_DRAGGING_CLASS: &str = "dragging";

/// Width of the drag handle strip, in pixels.
const HANDLE_WIDTH: i32 = 6;

/// Characters an ellipsized label of the sidebar asks for: one, so its text
/// never sets the narrowest (or natural) width of the column.
const ELLIPSIZED_WIDTH_CHARS: i32 = 1;

/// Most rows the conversation keeps; past it the oldest rows that are not
/// in use (a pending permission row, the waiting note, the text block being
/// written) are removed, so a long session does not grow without end.
pub const MAX_ROWS: usize = 500;

/// Key of the sidebar in the GObject data of its window. Only
/// `Rc<Sidebar>` is ever stored under it.
const SIDEBAR_KEY: &str = "opusdm-agent-sidebar";

/// Hint under the input while no turn runs.
const HINT_IDLE: &str = "Enter sends, Shift+Enter new line";

/// Hint under the input while a turn runs (Enter does not send then).
const HINT_BUSY: &str = "The agent is answering: Stop interrupts it";

/// Text of the "waiting for the prompt" note.
const WAITING_TEXT: &str = "Waiting for the prompt of the terminal (finish or clear the line you are typing)";

/// Note of a passing self-check when everything is alive.
pub const SELF_CHECK_ALIVE: &str = "window, sidebar and slot alive and connected";

/// Delay of the self-check after the sidebar was attached.
const SELF_CHECK_DELAY: Duration = Duration::from_secs(2);

/// Distance from the bottom, in pixels, under which the conversation still
/// counts as "at the bottom" and follows new content.
const FOLLOW_SLACK: f64 = 16.0;

/// Most buttons on one line of a permission row.
const PERMISSION_BUTTONS_PER_LINE: u32 = 2;

/// Characters after which the label of a permission button wraps.
const CHOICE_LABEL_MAX_CHARS: i32 = 24;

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
    /// The owner picked `value` in the dropdown of the config option `config_id`.
    SetConfig { config_id: String, value: String },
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
pub struct PermissionButton {
    pub key: String,
    pub label: String,
}

/// The kind of a streamed text block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    /// The agent's answer.
    Answer,
    /// The agent's reasoning (shown dimmed).
    Thought,
}

impl BlockKind {
    /// CSS class of a block of this kind.
    fn css_class(self) -> &'static str {
        match self {
            Self::Answer => "agent-text",
            Self::Thought => "agent-thought",
        }
    }
}

/// Text chunks waiting to be written into the conversation. Chunks of a
/// streamed answer arrive one by one (often dozens per main loop
/// iteration); they are collected here and written once per iteration, so
/// the label of the block is laid out once per iteration instead of once
/// per chunk.
#[derive(Debug, Default)]
struct Coalescer {
    /// Pending text by block kind, in arrival order; neighbours of the same
    /// kind are merged.
    pending: Vec<(BlockKind, String)>,
}

impl Coalescer {
    /// Add `chunk`. True when the coalescer was empty, so the caller must
    /// schedule a flush.
    fn push(&mut self, kind: BlockKind, chunk: &str) -> bool {
        let was_empty = self.pending.is_empty();
        match self.pending.last_mut() {
            Some((last, text)) if *last == kind => text.push_str(chunk),
            _ => self.pending.push((kind, chunk.to_string())),
        }
        was_empty
    }

    /// Take every pending segment, oldest first.
    fn take(&mut self) -> Vec<(BlockKind, String)> {
        std::mem::take(&mut self.pending)
    }
}

/// What a key press in the input does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputKey {
    /// Send the message (Enter without Shift, no input method composing).
    Send,
    /// Let the text view handle it (Shift+Enter inserts a newline, Enter
    /// while composing confirms the composition).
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
    /// The title in the expander header: ellipsized, so a long title never
    /// widens the column.
    heading: gtk::Label,
    /// The header of the expander: the heading, and the "copy" and "show"
    /// buttons of a command row.
    header: gtk::Box,
    detail: gtk::Label,
    title: String,
    status: String,
    /// The buttons of a command row (`None` for any other tool call).
    command: Option<CommandActions>,
    /// True once the server gave the command in the `raw_input` of the call
    /// (a finished command, unlike a title that may still be streaming).
    raw_command_seen: bool,
}

/// The dropdown of one option kind (model or effort).
struct Picker {
    /// What it chooses.
    kind: OptionKind,
    dropdown: gtk::DropDown,
    /// The names shown, one per choice of `option`.
    list: gtk::StringList,
    /// The option shown, `None` while the server offers none (hidden).
    option: RefCell<Option<ConfigOption>>,
}

impl Picker {
    /// A hidden dropdown for `kind`, empty, that never widens the column.
    fn new(kind: OptionKind) -> Picker {
        let list = gtk::StringList::new(&[]);
        let dropdown = gtk::DropDown::new(Some(list.clone()), None::<gtk::Expression>);
        dropdown.set_factory(Some(&_picker_factory(true)));
        dropdown.set_list_factory(Some(&_picker_factory(false)));
        dropdown.set_enable_search(false);
        dropdown.set_hexpand(true);
        dropdown.set_visible(false);
        dropdown.set_tooltip_text(Some(kind.label()));
        dropdown.add_css_class("agent-option");
        Picker { kind, dropdown, list, option: RefCell::new(None) }
    }

    /// Show `option` (or hide the dropdown for `None`), its current value
    /// selected. The caller sets the `updating` flag around it.
    fn show(&self, option: Option<&ConfigOption>) {
        let Some(option) = option else {
            self.dropdown.set_visible(false);
            *self.option.borrow_mut() = None;
            return;
        };
        let same_choices = self.option.borrow().as_ref().is_some_and(|shown| shown.choices == option.choices);
        if !same_choices {
            let names: Vec<String> = option.choices.iter().map(|c| display_text(&c.name).into_owned()).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            self.list.splice(0, self.list.n_items(), &names);
        }
        let index = option.current_index().and_then(|i| u32::try_from(i).ok()).unwrap_or(gtk::INVALID_LIST_POSITION);
        if self.dropdown.selected() != index { self.dropdown.set_selected(index); }
        self.dropdown.set_tooltip_text(Some(&_picker_tooltip(self.kind, option)));
        self.dropdown.set_visible(true);
        *self.option.borrow_mut() = Some(option.clone());
    }
}

/// The streamed text block at the end of the conversation.
struct TextBlock {
    kind: BlockKind,
    content: BlockContent,
}

/// What shows a text block.
enum BlockContent {
    /// A thought: a label (not a `TextView`, whose height is computed
    /// lazily: a new block was once seen with no height until the next
    /// layout) and its whole text.
    Plain { label: gtk::Label, text: String },
    /// An answer, rendered as Markdown. Owned here while it is the block
    /// being written; `TextBlock::finish` renders its last chunks.
    Markdown(Rc<MarkdownBlock>),
}

impl TextBlock {
    /// A new block of `kind` showing `text` (already sanitised).
    fn new(kind: BlockKind, text: &str) -> TextBlock {
        let content = match kind {
            BlockKind::Answer => {
                let block = MarkdownBlock::new();
                block.widget().add_css_class(kind.css_class());
                block.append(text);
                BlockContent::Markdown(block)
            }
            BlockKind::Thought => BlockContent::Plain { label: _message_label(text, kind.css_class()), text: text.to_string() },
        };
        TextBlock { kind, content }
    }

    /// The row of the block in the conversation.
    fn widget(&self) -> gtk::Widget {
        match &self.content {
            BlockContent::Plain { label, .. } => label.clone().upcast(),
            BlockContent::Markdown(block) => block.widget().clone().upcast(),
        }
    }

    /// Add `text` (already sanitised) to the block.
    fn extend(&mut self, text: &str) {
        match &mut self.content {
            BlockContent::Plain { label, text: whole } => {
                whole.push_str(text);
                label.set_text(whole);
            }
            BlockContent::Markdown(block) => block.append(text),
        }
    }

    /// The block is complete: a Markdown block renders what it did not show
    /// yet and drops its pending refresh.
    fn finish(&self) {
        if let BlockContent::Markdown(block) = &self.content { block.finish(); }
    }
}

/// The sidebar of one terminal window.
pub struct Sidebar {
    /// This sidebar, for the callbacks it schedules itself.
    this: Weak<Sidebar>,
    shared: Rc<Shared>,
    /// The window owning this sidebar (weak: the window owns us).
    window: glib::WeakRef<gtk::ApplicationWindow>,
    /// The agent slot the sidebar lives in.
    slot: gtk::Revealer,
    /// Root of the sidebar widgets, child of `slot`.
    root: gtk::Box,
    /// True while the owner drags the handle: the live width of the drag
    /// must not be overwritten by `_apply_width`.
    dragging: Cell<bool>,
    status: gtk::Label,
    state: Cell<SidebarState>,
    /// The row of the model and effort dropdowns, hidden when neither is shown.
    pickers_row: gtk::Box,
    /// The model and effort dropdowns, in that order.
    pickers: Vec<Picker>,
    /// Set while the sidebar changes a dropdown itself: its `selected`
    /// handler then sends nothing.
    updating: Rc<Cell<bool>>,
    /// Name of the server shown in the status line: the one the running
    /// session was started with, not the one saved in Preferences since
    /// (see [`Sidebar::set_server`]).
    server_name: RefCell<String>,
    conversation: gtk::Box,
    scroller: gtk::ScrolledWindow,
    input: gtk::TextView,
    /// True while an input method composes text in the input (preedit).
    composing: Rc<Cell<bool>>,
    /// True while a turn runs: Enter does not send then.
    turn_running: Cell<bool>,
    hint: gtk::Label,
    /// "Stop" while a turn runs, "Send" otherwise (see `action_button`).
    action: gtk::Button,
    restart: gtk::Button,
    /// The text block that streamed chunks extend.
    block: RefCell<Option<TextBlock>>,
    /// Chunks not yet written into `block`.
    pending: RefCell<Coalescer>,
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
        // The root is the handle and the body side by side. Its width
        // request (set only by `_apply_width`) is the width of the column.
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.add_css_class(SIDEBAR_ROOT_CLASS);
        // Set explicitly: the expanding children inside (status, hint)
        // would otherwise make the slot expand too, and a closed slot would
        // keep a share of the window width.
        root.set_hexpand(false);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.add_css_class(SIDEBAR_CLASS);
        body.set_hexpand(true);
        let handle = gtk::Box::new(gtk::Orientation::Vertical, 0);
        handle.add_css_class(HANDLE_CLASS);
        handle.set_width_request(HANDLE_WIDTH);
        handle.set_hexpand(false);
        handle.set_cursor_from_name(Some("col-resize"));
        handle.set_tooltip_text(Some("Drag to resize the agent column"));
        root.append(&handle);
        root.append(&body);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.add_css_class("agent-header");
        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_hexpand(true);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.set_max_width_chars(ELLIPSIZED_WIDTH_CHARS);
        status.add_css_class("agent-status");
        let restart = gtk::Button::with_label("Restart");
        restart.set_visible(false);
        restart.set_tooltip_text(Some("Start the agent again"));
        header.append(&status);
        header.append(&restart);

        // The model and effort dropdowns share the row equally and never
        // widen it (their labels are ellipsized, see `_picker_factory`).
        let pickers_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        pickers_row.add_css_class("agent-options");
        pickers_row.set_homogeneous(true);
        pickers_row.set_visible(false);
        let pickers: Vec<Picker> = OptionKind::ALL.iter().map(|kind| Picker::new(*kind)).collect();
        for picker in &pickers {
            pickers_row.append(&picker.dropdown);
        }

        let conversation = gtk::Box::new(gtk::Orientation::Vertical, 8);
        conversation.add_css_class("agent-conversation");
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        scroller.set_vexpand(true);
        scroller.set_child(Some(&conversation));
        // The scroller wraps the box in a viewport that scrolls to a newly
        // focused child: a click into an answer taller than the view (it
        // takes the focus, so Ctrl+C copies its selection) made the
        // conversation jump.
        match scroller.child().and_downcast::<gtk::Viewport>() {
            Some(viewport) => viewport.set_scroll_to_focus(false),
            None => opusdm_ipc::err_log!(TAG, "agent sidebar: the conversation has no viewport, a click into a long answer may scroll it"),
        }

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
        let hint = gtk::Label::new(Some(HINT_IDLE));
        hint.set_xalign(0.0);
        hint.set_hexpand(true);
        // Ellipsized, so the hint does not set the narrowest sidebar width.
        hint.set_ellipsize(gtk::pango::EllipsizeMode::End);
        hint.set_max_width_chars(ELLIPSIZED_WIDTH_CHARS);
        hint.add_css_class("dim-label");
        let idle = action_button(false, true);
        let action = gtk::Button::with_label(idle.label);
        action.set_sensitive(idle.sensitive);
        action.set_tooltip_text(Some(idle.tooltip));
        footer.append(&hint);
        footer.append(&action);

        body.append(&header);
        body.append(&pickers_row);
        body.append(&scroller);
        body.append(&input_scroller);
        body.append(&footer);

        let (output_tx, output_rx) = async_channel::unbounded();
        let sidebar = Rc::new_cyclic(|this| Sidebar {
            this: this.clone(),
            shared: shared.clone(),
            window: window.downgrade(),
            slot,
            root,
            dragging: Cell::new(false),
            status,
            state: Cell::new(SidebarState::NotConnected),
            pickers_row,
            pickers,
            updating: Rc::new(Cell::new(false)),
            server_name: RefCell::new(_server_name(&shared.config().agent)),
            conversation,
            scroller,
            input,
            composing: Rc::new(Cell::new(false)),
            turn_running: Cell::new(false),
            hint,
            action,
            restart,
            block: RefCell::new(None),
            pending: RefCell::new(Coalescer::default()),
            tool_calls: RefCell::new(HashMap::new()),
            permissions: RefCell::new(HashMap::new()),
            waiting: RefCell::new(None),
            follow: Rc::new(Cell::new(true)),
            output_tx,
            output_rx: RefCell::new(Some(output_rx)),
        });
        sidebar.set_state(SidebarState::NotConnected);
        sidebar._apply_width();
        sidebar._connect_handle(&handle);
        sidebar._connect_window_resize(window);
        sidebar._connect_buttons();
        sidebar._connect_pickers();
        sidebar._connect_follow();
        sidebar._connect_input();
        sidebar._connect_input_changes();
        Some(sidebar)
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

    /// Show the sidebar and focus the input. The width is the stored one,
    /// limited by the current window width (see `effective_width`).
    pub fn open(&self) {
        self._apply_width();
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

    /// Set the width of the column from the stored width and the current
    /// window width. The only place that sets the width request of the
    /// root, besides the live feedback of a drag. A window that is gone is
    /// logged and the width stays as it is.
    fn _apply_width(&self) {
        if self.dragging.get() { return; }
        let Some(window) = self.window.upgrade() else {
            opusdm_ipc::err_log!(TAG, "agent sidebar: the window is gone, width unchanged");
            return;
        };
        let stored = self.shared.config().agent.sidebar_width;
        self.root.set_width_request(effective_width(stored, window.width()));
    }

    /// Re-apply the width when the window is resized while the sidebar is
    /// open (a drag of the window edge, maximize, tiling). The handler lives
    /// in the surface of the window and holds the sidebar weakly: a failed
    /// upgrade (the window is still alive, so the sidebar was dropped) is
    /// logged. The width is applied on the next idle, because the window
    /// reports its new width only after its next layout.
    fn _connect_window_resize(&self, window: &gtk::ApplicationWindow) {
        let Some(surface) = window.surface() else {
            opusdm_ipc::err_log!(TAG, "agent sidebar: the window has no surface, the width is not updated when the window is resized");
            return;
        };
        let this = self.this.clone();
        let last_width = Cell::new(0);
        surface.connect_layout(move |_, width, _| {
            // A relayout of the same size (the width request changed) is not a resize.
            if last_width.replace(width) == width { return; }
            let this = this.clone();
            glib::idle_add_local_once(move || match this.upgrade() {
                Some(sidebar) => {
                    if sidebar.is_open() { sidebar._apply_width(); }
                }
                None => opusdm_ipc::err_log!(TAG, "agent sidebar: the window was resized but its sidebar is gone, width not updated"),
            });
        });
    }

    /// Connect the drag gesture of the handle. The gesture and its closures
    /// belong to the handle (owned by the root, owned by the sidebar) and
    /// hold the sidebar weakly; a failed upgrade is logged. The pointer is
    /// measured in window coordinates, because the handle itself moves while
    /// the column changes width.
    fn _connect_handle(&self, handle: &gtk::Box) {
        let drag = gtk::GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        let start_width = Rc::new(Cell::new(0));
        let start_x = Rc::new(Cell::new(0.0_f64));
        let width_now = Rc::new(Cell::new(0));
        {
            let this = self.this.clone();
            let handle = handle.downgrade();
            let (start_width, start_x, width_now) = (start_width.clone(), start_x.clone(), width_now.clone());
            drag.connect_drag_begin(move |_, x, y| {
                let (Some(sidebar), Some(handle)) = (this.upgrade(), handle.upgrade()) else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: drag started but the sidebar is gone");
                    return;
                };
                let Some(window_x) = _window_x(&handle, x, y) else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: drag started but the handle is not in a window, no resize");
                    return;
                };
                sidebar.dragging.set(true);
                start_width.set(sidebar.root.width());
                start_x.set(window_x);
                width_now.set(sidebar.root.width());
                handle.add_css_class(HANDLE_DRAGGING_CLASS);
            });
        }
        {
            let this = self.this.clone();
            let handle = handle.downgrade();
            let (start_width, start_x, width_now) = (start_width.clone(), start_x.clone(), width_now.clone());
            drag.connect_drag_update(move |gesture, offset_x, offset_y| {
                let (Some(sidebar), Some(handle)) = (this.upgrade(), handle.upgrade()) else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: drag update but the sidebar is gone");
                    return;
                };
                let Some((x, y)) = gesture.start_point().map(|(x, y)| (x + offset_x, y + offset_y)) else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: drag update without a start point, this move is ignored");
                    return;
                };
                let Some(window_x) = _window_x(&handle, x, y) else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: drag update but the handle is not in a window");
                    return;
                };
                let Some(window) = sidebar.window.upgrade() else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: drag update but the window is gone");
                    return;
                };
                // What is on screen is what is saved: the dragged width limited by the window.
                let shown = effective_width(dragged_width(start_width.get(), window_x - start_x.get()), window.width());
                width_now.set(shown);
                sidebar.root.set_width_request(shown);
            });
        }
        {
            let this = self.this.clone();
            let handle = handle.downgrade();
            drag.connect_drag_end(move |_, _, _| {
                if let Some(handle) = handle.upgrade() { handle.remove_css_class(HANDLE_DRAGGING_CLASS); }
                let Some(sidebar) = this.upgrade() else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: drag ended but the sidebar is gone, width not saved");
                    return;
                };
                sidebar.dragging.set(false);
                // A drag that never moved keeps the stored width.
                if width_now.get() != start_width.get() {
                    // A failed save is already logged by the config module.
                    let _saved = sidebar.shared.set_agent_sidebar_width(width_now.get());
                }
                sidebar._apply_width();
            });
        }
        handle.add_controller(drag);
    }

    /// Hide the sidebar and give the focus back to the target terminal (the
    /// first terminal of the current tab when that one refuses it).
    pub fn close(&self) {
        match self.target_terminal() {
            Some(term) => {
                if !term.grab_focus() {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: the target terminal refused the focus, trying the current tab");
                    self._focus_current_tab();
                }
            }
            None => opusdm_ipc::err_log!(TAG, "agent sidebar: closed, but the window has no terminal to give the focus to"),
        }
        self.slot.set_reveal_child(false);
    }

    /// Give the focus to the first terminal of the current tab; log when
    /// there is none or it refuses.
    fn _focus_current_tab(&self) {
        let Some(window) = self.window.upgrade() else {
            opusdm_ipc::err_log!(TAG, "agent sidebar: the window is gone, no terminal to focus");
            return;
        };
        let term = window::notebook_of(window.upcast_ref())
            .and_then(|nb| nb.nth_page(nb.current_page()))
            .and_then(|page| layout::terminals_in(&page).into_iter().next());
        match term {
            Some(term) if term.grab_focus() => {}
            Some(_) => opusdm_ipc::err_log!(TAG, "agent sidebar: the terminal of the current tab refused the focus too"),
            None => opusdm_ipc::err_log!(TAG, "agent sidebar: the current tab has no terminal to focus"),
        }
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

    /// Name the server of `config` in the status line from now on. Called
    /// when a session starts or restarts, so saving other options in
    /// Preferences does not rename the session that still runs.
    pub fn set_server(&self, config: &AgentConfig) {
        *self.server_name.borrow_mut() = _server_name(config);
        self.set_state(self.state.get());
    }

    /// Show `state` (and the server name) in the status line. Starting and
    /// Ready hide the Restart button, Error and Disconnected show it.
    pub fn set_state(&self, state: SidebarState) {
        self.state.set(state);
        let text = display_text(&format!("{}: {}", self.server_name.borrow(), state.text())).into_owned();
        self.status.set_text(&text);
        self.status.set_tooltip_text(Some(&text));
        match state {
            SidebarState::Starting | SidebarState::Ready => self.restart.set_visible(false),
            SidebarState::Error | SidebarState::Disconnected => self.restart.set_visible(true),
            SidebarState::NotConnected => {}
        }
    }

    /// The state shown in the status line.
    pub fn state(&self) -> SidebarState {
        self.state.get()
    }

    /// Show the model and effort `options` the server offers now: a
    /// dropdown per kind offered, with its current value selected; a kind not
    /// offered is hidden, and so is the row when none is. Never sends a
    /// change (the `updating` flag is set meanwhile), so it also puts a
    /// dropdown back to the server's value after a refused change.
    pub fn set_config_options(&self, options: &[ConfigOption]) {
        self.updating.set(true);
        for picker in &self.pickers {
            picker.show(option_of(options, picker.kind));
        }
        self.updating.set(false);
        // Not `is_visible()`: that is false while the row itself is hidden.
        self.pickers_row.set_visible(self.pickers.iter().any(|p| p.option.borrow().is_some()));
    }

    /// Let the owner use the dropdowns (`true` only while the session is
    /// Ready and no turn runs, see `options::dropdown_state`).
    pub fn set_config_sensitive(&self, sensitive: bool) {
        for picker in &self.pickers {
            picker.dropdown.set_sensitive(sensitive);
        }
        opusdm_ipc::debug_log!(TAG, "agent sidebar: model and effort dropdowns sensitive {sensitive}");
    }

    /// Send the owner's pick of a dropdown as [`SidebarOutput::SetConfig`].
    /// Each `selected` handler holds the sidebar weakly (a failed upgrade is
    /// logged) and the shared `updating` flag: a change made by the sidebar
    /// itself sends nothing, and so does a pick of the value in use.
    fn _connect_pickers(&self) {
        for (index, picker) in self.pickers.iter().enumerate() {
            let this = self.this.clone();
            let updating = self.updating.clone();
            let tx = self.output_tx.clone();
            picker.dropdown.connect_selected_notify(move |dropdown| {
                if updating.get() { return; }
                let Some(sidebar) = this.upgrade() else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: a model or effort dropdown changed after its sidebar is gone");
                    return;
                };
                let Some(picker) = sidebar.pickers.get(index) else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: dropdown {index} is not known, the pick is ignored");
                    return;
                };
                let option = picker.option.borrow().clone();
                let Some(option) = option else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: the {} dropdown changed while it shows no option, ignored", picker.kind.label());
                    return;
                };
                let choice = usize::try_from(dropdown.selected()).ok().and_then(|i| option.choices.get(i));
                let Some(choice) = choice else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: the {} dropdown selected nothing known, ignored", picker.kind.label());
                    return;
                };
                if choice.value == option.current { return; }
                _send(&tx, SidebarOutput::SetConfig { config_id: option.id.clone(), value: choice.value.clone() });
            });
        }
    }

    /// While a turn runs the action button is Stop and Enter does not
    /// send (the text stays in the input; the hint says why).
    pub fn set_turn_running(&self, running: bool) {
        self.turn_running.set(running);
        self._refresh_action();
        self.hint.set_text(if running { HINT_BUSY } else { HINT_IDLE });
    }

    /// Apply `action_button` to the action button: the one place that sets
    /// its label, tooltip, sensitivity and style.
    fn _refresh_action(&self) {
        let buffer = self.input.buffer();
        let (start, end) = buffer.bounds();
        let state = action_button(self.turn_running.get(), input_is_blank(&buffer.text(&start, &end, false)));
        self.action.set_label(state.label);
        self.action.set_tooltip_text(Some(state.tooltip));
        self.action.set_sensitive(state.sensitive);
        opusdm_ipc::debug_log!(TAG, "agent sidebar: action button {:?} (sensitive {})", state.kind, self.action.is_sensitive());
        let stopping = state.kind == ActionKind::Stop;
        if stopping { self.action.add_css_class("destructive-action"); } else { self.action.remove_css_class("destructive-action"); }
        if stopping { self.action.remove_css_class("suggested-action"); } else { self.action.add_css_class("suggested-action"); }
    }

    /// Add a message of the user to the conversation.
    pub fn append_user_message(&self, text: &str) {
        let label = _message_label(text, "agent-user");
        self._push_row(&label);
    }

    /// Add `chunk` to the agent text block at the end of the conversation,
    /// or start a new block when the last row is something else. Written
    /// on the next main loop iteration, together with the other chunks
    /// that arrived meanwhile.
    pub fn append_agent_text(&self, chunk: &str) {
        self._queue_text(BlockKind::Answer, chunk);
    }

    /// Add `chunk` of the agent's reasoning, like `append_agent_text`, in a
    /// dimmed block of its own.
    pub fn append_thought_text(&self, chunk: &str) {
        self._queue_text(BlockKind::Thought, chunk);
    }

    /// End the current text block: the next chunk starts a new one.
    pub fn end_agent_block(&self) {
        self._flush_text();
        let ended = self.block.borrow_mut().take();
        if let Some(block) = ended { block.finish(); }
    }

    /// Add a short note to the conversation (an automatic answer, a
    /// command that waits, ...).
    pub fn append_note(&self, text: &str) {
        let label = _message_label(text, "agent-note");
        self._push_row(&label);
    }

    /// Queue `chunk` and schedule a flush when none is pending.
    fn _queue_text(&self, kind: BlockKind, chunk: &str) {
        if chunk.is_empty() { return; }
        if !self.pending.borrow_mut().push(kind, &display_text(chunk)) { return; }
        let this = self.this.clone();
        glib::idle_add_local_once(move || match this.upgrade() {
            Some(sidebar) => sidebar._flush_text(),
            None => opusdm_ipc::err_log!(TAG, "agent sidebar: gone before its streamed text was written, text dropped"),
        });
    }

    /// Write the pending chunks into the text blocks, in order: one
    /// `set_text` per block and flush.
    fn _flush_text(&self) {
        let segments = self.pending.borrow_mut().take();
        for (kind, text) in segments {
            let extended = match self.block.borrow_mut().as_mut() {
                Some(block) if block.kind == kind => {
                    block.extend(&text);
                    true
                }
                _ => false,
            };
            if extended { continue; }
            let block = TextBlock::new(kind, &text);
            self._push_row(&block.widget());
            *self.block.borrow_mut() = Some(block);
        }
    }

    /// Add tool call `id` or update it; an empty `title` or `status` keeps
    /// the one shown.
    pub fn set_tool_call(&self, id: &str, title: &str, status: &str) {
        if let Some(row) = self.tool_calls.borrow_mut().get_mut(id) {
            // A command row keeps its command heading: a later title ("bash") must not replace it.
            if !title.is_empty() && row.command.is_none() { row.title = title.to_string(); }
            if !status.is_empty() { row.status = status.to_string(); }
            _set_heading(&row.heading, &_tool_label(&row.title, &row.status));
            if let Some(actions) = &row.command { actions.set_writing(is_writing(&row.status, row.raw_command_seen)); }
            return;
        }
        let heading = gtk::Label::new(None);
        heading.set_xalign(0.0);
        heading.set_hexpand(true);
        heading.set_ellipsize(gtk::pango::EllipsizeMode::End);
        heading.set_max_width_chars(ELLIPSIZED_WIDTH_CHARS);
        _set_heading(&heading, &_tool_label(title, status));
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        header.set_hexpand(true);
        header.append(&heading);
        let expander = gtk::Expander::new(None);
        expander.set_label_widget(Some(&header));
        expander.add_css_class("agent-tool");
        let detail = gtk::Label::new(None);
        detail.set_xalign(0.0);
        detail.set_wrap(true);
        detail.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        detail.set_selectable(true);
        expander.set_child(Some(&detail));
        self._push_row(&expander);
        let row = ToolRow { expander, heading, header, detail, title: title.to_string(), status: status.to_string(), command: None, raw_command_seen: false };
        self.tool_calls.borrow_mut().insert(id.to_string(), row);
    }

    /// Mark tool call `id` as a shell command: its heading and detail use a
    /// monospace font, the heading shows the first line of `command`, and the
    /// row gets a "copy" and a "show" button that act on the whole `command`,
    /// byte for byte (the command check refuses control characters other
    /// than tab and newline, so the text drawn is the text sent; for the
    /// server's own commands the "copy" button refuses a command with control
    /// characters, see `copy_allowed`). Called again for the same row (an
    /// update of the same tool call) it only replaces the stored command and
    /// the heading: the buttons are never rebuilt nor duplicated. Logged when
    /// the tool call is unknown.
    pub fn set_tool_command(&self, id: &str, command: &str) {
        let mut rows = self.tool_calls.borrow_mut();
        let Some(row) = rows.get_mut(id) else {
            opusdm_ipc::err_log!(TAG, "agent sidebar: command for unknown tool call {id}, no copy or show button");
            return;
        };
        row.title = command_heading(command);
        _set_heading(&row.heading, &_tool_label(&row.title, &row.status));
        row.heading.add_css_class(COMMAND_CLASS);
        row.detail.add_css_class(COMMAND_CLASS);
        match &row.command {
            Some(actions) => actions.set_command(command),
            None => row.command = Some(CommandActions::new(&row.header, command)),
        }
    }

    /// Mark tool call `id` as a command the server runs in its own process
    /// (see [`Sidebar::set_tool_command`]). The copy button stays insensitive
    /// while the command may still be streaming: the call is pending or in
    /// progress and no `raw_input` command has been seen (see `is_writing`).
    /// Logged when the tool call is unknown.
    pub fn set_server_command(&self, id: &str, command: &ServerCommand) {
        self.set_tool_command(id, &command.text);
        let mut rows = self.tool_calls.borrow_mut();
        let Some(row) = rows.get_mut(id) else { return };
        row.raw_command_seen |= command.from_raw_input;
        if let Some(actions) = &row.command { actions.set_writing(is_writing(&row.status, row.raw_command_seen)); }
    }

    /// Set the text shown when tool call `id` is expanded (its command or
    /// output). Logged when the tool call is unknown.
    pub fn set_tool_call_detail(&self, id: &str, detail: &str) {
        match self.tool_calls.borrow().get(id) {
            Some(row) => row.detail.set_text(&display_text(detail)),
            None => opusdm_ipc::err_log!(TAG, "agent sidebar: detail for unknown tool call {id}, not shown"),
        }
    }

    /// Show an error row that does not end the session (a refused or
    /// failed command); the state stays as it is.
    pub fn append_error(&self, message: &str) {
        let label = _message_label(message, "agent-error");
        self._push_row(&label);
    }

    /// Show an error row for a failed command: like [`Self::append_error`],
    /// with the command in a monospace font.
    pub fn append_command_error(&self, command: &str, error: &str) {
        let label = _message_label("", "agent-error");
        label.set_markup(&_command_error_markup(command, error));
        self._push_row(&label);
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
    pub fn add_permission(&self, id: u64, title: &str, choices: &[PermissionButton]) {
        let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
        row.add_css_class("agent-permission");
        row.append(&_message_label(title, "agent-permission-title"));
        // Wrapping, so a row with many or long answers never widens the
        // sidebar (which would narrow the terminals).
        let buttons = gtk::FlowBox::new();
        buttons.set_selection_mode(gtk::SelectionMode::None);
        buttons.set_column_spacing(6);
        buttons.set_row_spacing(4);
        buttons.set_max_children_per_line(PERMISSION_BUTTONS_PER_LINE);
        for choice in choices {
            let button = _choice_button(&choice.label);
            let tx = self.output_tx.clone();
            let key = choice.key.clone();
            let row_weak = row.downgrade();
            let input = self.input.downgrade();
            button.connect_clicked(move |_| {
                // The row goes away: give the focus back to the input first.
                _focus_input(&input);
                match row_weak.upgrade() {
                    Some(row) => row.set_sensitive(false),
                    None => opusdm_ipc::err_log!(TAG, "agent sidebar: permission row {id} is gone, answer sent anyway"),
                }
                _send(&tx, SidebarOutput::Permission { id, key: key.clone() });
            });
            buttons.insert(&button, -1);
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

    /// Remove every permission row (the requests ended with the turn or
    /// the session).
    pub fn clear_permissions(&self) {
        let rows: Vec<gtk::Box> = self.permissions.borrow_mut().drain().map(|(_, row)| row).collect();
        for row in rows {
            self.conversation.remove(&row);
        }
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

    /// Append `widget` to the conversation after the pending text; it ends
    /// the text block. Then trim the conversation to `MAX_ROWS`.
    fn _push_row(&self, widget: &impl IsA<gtk::Widget>) {
        self.end_agent_block();
        self.conversation.append(widget);
        self._trim_rows();
    }

    /// Remove the oldest rows beyond `MAX_ROWS`, keeping the rows still in
    /// use (pending permission rows, the waiting note, the text block).
    fn _trim_rows(&self) {
        let mut rows = Vec::new();
        let mut child = self.conversation.first_child();
        while let Some(w) = child {
            child = w.next_sibling();
            rows.push(w);
        }
        if rows.len() <= MAX_ROWS { return; }
        let protected: Vec<bool> = rows.iter().map(|w| self._row_in_use(w)).collect();
        for index in _rows_to_drop(&protected, MAX_ROWS) {
            let row = &rows[index];
            self.tool_calls.borrow_mut().retain(|_, tool| tool.expander.upcast_ref::<gtk::Widget>() != row);
            self.conversation.remove(row);
        }
    }

    /// True when `row` must not be trimmed.
    fn _row_in_use(&self, row: &gtk::Widget) -> bool {
        let permission = self.permissions.borrow().values().any(|p| p.upcast_ref::<gtk::Widget>() == row);
        let waiting = self.waiting.borrow().as_ref().is_some_and(|w| w.upcast_ref::<gtk::Widget>() == row);
        let block = self.block.borrow().as_ref().is_some_and(|b| &b.widget() == row);
        permission || waiting || block
    }

    /// Number of rows in the conversation (for checks and tests by hand).
    pub fn row_count(&self) -> usize {
        let mut count = 0;
        let mut child = self.conversation.first_child();
        while let Some(w) = child {
            count += 1;
            child = w.next_sibling();
        }
        count
    }

    /// Send the text of the input, if it holds a message and no turn runs:
    /// show it, clear the input and hand it to the owner.
    fn _send_input(&self) {
        if self.turn_running.get() {
            opusdm_ipc::debug_log!(TAG, "agent sidebar: Enter while a turn runs, the input is kept");
            return;
        }
        let buffer = self.input.buffer();
        let (start, end) = buffer.bounds();
        let Some(message) = _sanitize_message(&buffer.text(&start, &end, false)) else { return };
        buffer.set_text("");
        // The user's own message is always shown, even when scrolled up.
        self.follow.set(true);
        self.append_user_message(&message);
        _send(&self.output_tx, SidebarOutput::Prompt(message));
    }

    /// Wire the action button (Stop while a turn runs, else the same send
    /// as Enter) and Restart to the output channel. The buttons hide or go
    /// insensitive right after, so the focus goes back to the input.
    fn _connect_buttons(&self) {
        {
            let tx = self.output_tx.clone();
            let input = self.input.downgrade();
            let this = self.this.clone();
            self.action.connect_clicked(move |_| {
                let Some(sidebar) = this.upgrade() else {
                    opusdm_ipc::err_log!(TAG, "agent sidebar: the action button was clicked after its sidebar is gone");
                    return;
                };
                _focus_input(&input);
                if sidebar.turn_running.get() {
                    _send(&tx, SidebarOutput::Stop);
                } else {
                    sidebar._send_input();
                }
            });
        }
        let tx = self.output_tx.clone();
        let input = self.input.downgrade();
        self.restart.connect_clicked(move |_| {
            _focus_input(&input);
            _send(&tx, SidebarOutput::Restart);
        });
    }

    /// Refresh the action button on every change of the input text (Send is
    /// sensitive only for a non-blank input). The handler holds a weak
    /// reference: the sidebar owns the buffer through its input.
    fn _connect_input_changes(&self) {
        let this = self.this.clone();
        self.input.buffer().connect_changed(move |_| {
            match this.upgrade() {
                Some(sidebar) => sidebar._refresh_action(),
                None => opusdm_ipc::err_log!(TAG, "agent sidebar: the input changed after its sidebar is gone"),
            }
        });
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

    /// Enter sends, Shift+Enter inserts a newline, Enter while an input
    /// method composes is left to it, the terminal clipboard hotkeys work on
    /// the input. Capture phase, so the text view does not insert the
    /// newline of a plain Enter first.
    fn _connect_input(self: &Rc<Self>) {
        let composing = self.composing.clone();
        self.input.connect_preedit_changed(move |_, preedit| composing.set(!preedit.is_empty()));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak: Weak<Sidebar> = Rc::downgrade(self);
        keys.connect_key_pressed(move |controller, key, _, mods| {
            let Some(sidebar) = weak.upgrade() else {
                opusdm_ipc::err_log!(TAG, "agent sidebar: key in the input of a sidebar that is gone");
                return glib::Propagation::Proceed;
            };
            if _input_key(key, mods, sidebar.composing.get()) == InputKey::Send {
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
/// window its owner, start the agent session and schedule the self-check.
/// `None` (logged by `Sidebar::new`) when the window has no slot. A session
/// that cannot start is logged by `session::start`; the sidebar then shows
/// it is not connected.
fn _attach(shared: &Rc<Shared>, window: &gtk::ApplicationWindow) -> Option<Rc<Sidebar>> {
    let sidebar = Sidebar::new(shared, window)?;
    sidebar.slot.set_child(Some(&sidebar.root));
    // SAFETY: SIDEBAR_KEY is private to this module and only holds this type.
    unsafe { window.set_data(SIDEBAR_KEY, sidebar.clone()) };
    if crate::agent::session::start(shared, window, &sidebar).is_none() { sidebar.show_error("The agent session could not start (see the log)"); }
    schedule_self_check(window, &sidebar);
    Some(sidebar)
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
    Ok(SELF_CHECK_ALIVE)
}

/// Give the focus to the input (after a button that goes away was
/// pressed); a refusal or a dead input is logged.
fn _focus_input(input: &glib::WeakRef<gtk::TextView>) {
    match input.upgrade() {
        Some(input) => {
            if !input.grab_focus() { opusdm_ipc::err_log!(TAG, "agent sidebar: the input refused the focus after a button press"); }
        }
        None => opusdm_ipc::err_log!(TAG, "agent sidebar: the input is gone, the focus stays on the button"),
    }
}

/// Push `output` to the owner; a closed channel (owner gone) is logged.
fn _send(tx: &async_channel::Sender<SidebarOutput>, output: SidebarOutput) {
    if let Err(e) = tx.try_send(output) {
        opusdm_ipc::err_log!(TAG, "agent sidebar: nobody reads the sidebar output, {:?} dropped", e.into_inner());
    }
}

/// The x coordinate, in the window of `handle`, of the point (`x`, `y`) given
/// in the coordinates of `handle`. `None` when the handle is in no window.
fn _window_x(handle: &gtk::Box, x: f64, y: f64) -> Option<f64> {
    let window = handle.root()?;
    let point = handle.compute_point(&window, &gtk::graphene::Point::new(x as f32, y as f32))?;
    Some(f64::from(point.x()))
}

/// A button for a permission choice. The label comes from the server, so it
/// wraps by character (a long name, even without spaces, never widens the
/// column) and the whole text is the tooltip.
fn _choice_button(text: &str) -> gtk::Button {
    let text = display_text(text);
    let label = gtk::Label::new(Some(&text));
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_justify(gtk::Justification::Center);
    label.set_max_width_chars(CHOICE_LABEL_MAX_CHARS);
    let button = gtk::Button::new();
    button.set_child(Some(&label));
    button.set_tooltip_text(Some(&text));
    button
}

/// The item factory of a model or effort dropdown: one label per choice,
/// ellipsized (`ellipsize`, for the button, so a long name never widens the
/// column) or at its natural width (for the list in the popover, which is a
/// surface of its own). A list item of an unexpected type is logged.
fn _picker_factory(ellipsize: bool) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            opusdm_ipc::err_log!(TAG, "agent sidebar: a dropdown item is not a list item, left empty");
            return;
        };
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        if ellipsize {
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(ELLIPSIZED_WIDTH_CHARS);
            label.set_hexpand(true);
        }
        item.set_child(Some(&label));
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            opusdm_ipc::err_log!(TAG, "agent sidebar: a dropdown item is not a list item, not shown");
            return;
        };
        let label = item.child().and_downcast::<gtk::Label>();
        let text = item.item().and_downcast::<gtk::StringObject>();
        let (Some(label), Some(text)) = (label, text) else {
            opusdm_ipc::err_log!(TAG, "agent sidebar: a dropdown item has no label or no text, not shown");
            return;
        };
        label.set_text(&text.string());
    });
    factory
}

/// The tooltip of the dropdown of `kind` showing `option`: the kind, the
/// name of the current value and, when known, its description and group.
fn _picker_tooltip(kind: OptionKind, option: &ConfigOption) -> String {
    let Some(choice) = option.current_index().and_then(|i| option.choices.get(i)) else { return kind.label().to_string() };
    let mut text = format!("{}: {}", kind.label(), choice.name);
    if let Some(group) = &choice.group { text.push_str(&format!(" ({group})")); }
    if let Some(description) = &choice.description { text.push_str(&format!("\n{description}")); }
    display_text(&text).into_owned()
}

/// Show `text` (made safe for GTK) in the tool heading `label`, with the
/// whole text as its tooltip for when it is cut by the ellipsis.
fn _set_heading(label: &gtk::Label, text: &str) {
    let text = display_text(text);
    label.set_text(&text);
    label.set_tooltip_text(Some(&text));
}

/// Pango markup of "Command `x` failed: e": the command part in monospace,
/// everything escaped and cleaned like the other rows.
fn _command_error_markup(command: &str, error: &str) -> String {
    let command = glib::markup_escape_text(&display_text(command));
    let error = glib::markup_escape_text(&display_text(error));
    format!("Command <tt>{command}</tt> failed: {error}")
}

/// A wrapping, selectable label for a conversation row.
fn _message_label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(&display_text(text)));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_selectable(true);
    label.add_css_class(class);
    label
}

/// The width the sidebar takes in a window `window_width` pixels wide when
/// the owner stored `stored`: the stored value (clamped to the allowed
/// range) in a window wide enough, otherwise limited so that
/// `TERMINAL_MIN_WIDTH` pixels stay for the terminals, but never below
/// `SIDEBAR_MIN_WIDTH`. The clamped stored value when the window width is
/// not known yet (`window_width <= 0`). Pure: the stored value is never
/// changed by this.
pub fn effective_width(stored: i32, window_width: i32) -> i32 {
    let stored = stored.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
    if window_width <= 0 { return stored; }
    stored.min((window_width - TERMINAL_MIN_WIDTH).max(SIDEBAR_MIN_WIDTH))
}

/// The width of a drag that started at `start` pixels and moved the pointer
/// `offset_x` pixels to the right: dragging left widens the sidebar (it is
/// the right column), dragging right narrows it. Rounded and clamped to
/// `SIDEBAR_MIN_WIDTH..=SIDEBAR_MAX_WIDTH`. A NaN or infinite offset gives
/// the start width.
pub fn dragged_width(start: i32, offset_x: f64) -> i32 {
    // A NaN or infinite offset counts as no movement.
    let offset_x = if offset_x.is_finite() { offset_x } else { 0.0 };
    let width = (f64::from(start) - offset_x).round();
    width.clamp(f64::from(SIDEBAR_MIN_WIDTH), f64::from(SIDEBAR_MAX_WIDTH)) as i32
}

/// Indexes of the rows to remove so that at most `cap` rows stay: the
/// oldest ones whose `protected` flag is false. Fewer when too many rows
/// are protected.
fn _rows_to_drop(protected: &[bool], cap: usize) -> Vec<usize> {
    let excess = protected.len().saturating_sub(cap);
    protected.iter().enumerate().filter(|(_, &p)| !p).map(|(i, _)| i).take(excess).collect()
}

/// `text` made safe for GTK: every character of
/// [`crate::agent::text::is_unsafe_char`] becomes U+FFFD: NUL (which GTK
/// cannot take: a debug build panics, a release build cuts the text) and
/// every other C0 control but tab and newline, DEL, the C1 controls and the
/// bidirectional overrides (they would reorder what the owner reads). Every
/// text the agent sends goes through it before reaching a widget.
pub fn display_text(text: &str) -> std::borrow::Cow<'_, str> {
    let unsafe_char = crate::agent::text::is_unsafe_char;
    if !text.chars().any(unsafe_char) { return std::borrow::Cow::Borrowed(text); }
    std::borrow::Cow::Owned(text.chars().map(|c| if unsafe_char(c) { char::REPLACEMENT_CHARACTER } else { c }).collect())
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
/// Shift sends, unless an input method is `composing` (its Enter confirms
/// the composition); everything else is left to the text view.
fn _input_key(key: gdk::Key, mods: gdk::ModifierType, composing: bool) -> InputKey {
    if composing { return InputKey::Default; }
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

/// What the action button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    /// Send the typed message (same as Enter).
    Send,
    /// Stop the running answer.
    Stop,
}

/// How the action button looks and whether it can be pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionButton {
    /// The button label.
    pub label: &'static str,
    /// The tooltip.
    pub tooltip: &'static str,
    /// Whether a click is possible.
    pub sensitive: bool,
    /// What a click does.
    pub kind: ActionKind,
}

/// The action button for the current state: Stop (always sensitive) while a
/// turn runs, else Send, sensitive only when the input is not blank.
pub fn action_button(turn_running: bool, input_blank: bool) -> ActionButton {
    if turn_running {
        return ActionButton { label: "Stop", tooltip: "Stop the running answer", sensitive: true, kind: ActionKind::Stop };
    }
    ActionButton { label: "Send", tooltip: "Send the message (Enter)", sensitive: !input_blank, kind: ActionKind::Send }
}

/// True when `text` would send nothing (the same rule as Enter).
pub fn input_is_blank(text: &str) -> bool {
    _sanitize_message(text).is_none()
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
    fn the_action_button_is_stop_while_a_turn_runs_whatever_the_input() {
        for blank in [true, false] {
            let b = action_button(true, blank);
            assert_eq!(b.kind, ActionKind::Stop);
            assert_eq!(b.label, "Stop");
            assert_eq!(b.tooltip, "Stop the running answer");
            assert!(b.sensitive);
        }
    }

    #[test]
    fn the_action_button_is_send_when_idle_and_needs_text() {
        let with_text = action_button(false, false);
        assert_eq!((with_text.kind, with_text.label, with_text.sensitive), (ActionKind::Send, "Send", true));
        assert_eq!(with_text.tooltip, "Send the message (Enter)");
        let blank = action_button(false, true);
        assert_eq!((blank.kind, blank.label, blank.sensitive), (ActionKind::Send, "Send", false));
    }

    #[test]
    fn whitespace_and_controls_count_as_a_blank_input() {
        assert!(input_is_blank(""));
        assert!(input_is_blank("  \n\t "));
        assert!(input_is_blank("\u{1b}\u{7}"));
        assert!(!input_is_blank(" a "));
    }

    #[test]
    fn enter_sends_and_shift_enter_does_not() {
        let none = gdk::ModifierType::empty();
        assert_eq!(_input_key(gdk::Key::Return, none, false), InputKey::Send);
        assert_eq!(_input_key(gdk::Key::KP_Enter, none, false), InputKey::Send);
        assert_eq!(_input_key(gdk::Key::Return, gdk::ModifierType::SHIFT_MASK, false), InputKey::Default);
        assert_eq!(_input_key(gdk::Key::KP_Enter, gdk::ModifierType::SHIFT_MASK, false), InputKey::Default);
        assert_eq!(_input_key(gdk::Key::a, none, false), InputKey::Default);
    }

    #[test]
    fn server_text_loses_nul_and_controls_but_keeps_newlines_tabs_and_unicode() {
        assert_eq!(display_text("plain è 日本\n\tok"), "plain è 日本\n\tok");
        assert!(matches!(display_text("plain"), std::borrow::Cow::Borrowed(_)));
        assert_eq!(display_text("a\0b"), "a\u{fffd}b");
        assert_eq!(display_text("\x1b[31mred\r"), "\u{fffd}[31mred\u{fffd}");
        assert_eq!(display_text("x\x7fy\u{85}z\u{9f}"), "x\u{fffd}y\u{fffd}z\u{fffd}");
        assert_eq!(display_text("\u{a0}"), "\u{a0}");
    }

    #[test]
    fn a_failed_command_is_marked_up_in_monospace_and_escaped() {
        assert_eq!(_command_error_markup("echo '<b>&'", "no <shell>"), "Command <tt>echo &apos;&lt;b&gt;&amp;&apos;</tt> failed: no &lt;shell&gt;");
        assert_eq!(_command_error_markup("a\u{1b}b", "x"), "Command <tt>a\u{fffd}b</tt> failed: x");
    }

    #[test]
    fn bidi_overrides_are_replaced_on_screen() {
        assert_eq!(display_text("$ echo \u{202e}cba\u{202c} \u{2066}x\u{2069}"), "$ echo \u{fffd}cba\u{fffd} \u{fffd}x\u{fffd}");
        assert_eq!(display_text("tab\tkept"), "tab\tkept");
    }

    #[test]
    fn enter_while_an_input_method_composes_does_not_send() {
        let none = gdk::ModifierType::empty();
        assert_eq!(_input_key(gdk::Key::Return, none, true), InputKey::Default);
        assert_eq!(_input_key(gdk::Key::KP_Enter, none, true), InputKey::Default);
    }

    #[test]
    fn chunks_of_one_kind_are_merged_and_a_flush_is_asked_once() {
        let mut c = Coalescer::default();
        assert!(c.push(BlockKind::Answer, "Hel"));
        assert!(!c.push(BlockKind::Answer, "lo"));
        assert!(!c.push(BlockKind::Thought, "hmm"));
        assert!(!c.push(BlockKind::Answer, "!"));
        assert_eq!(c.take(), vec![(BlockKind::Answer, "Hello".to_string()), (BlockKind::Thought, "hmm".to_string()), (BlockKind::Answer, "!".to_string())]);
        assert!(c.take().is_empty());
        assert!(c.push(BlockKind::Answer, "again"), "an emptied coalescer asks for a new flush");
    }

    #[test]
    fn many_chunks_become_one_segment() {
        let mut c = Coalescer::default();
        let flushes = (0..1000).filter(|i| c.push(BlockKind::Answer, &format!("w{i} "))).count();
        assert_eq!(flushes, 1);
        assert_eq!(c.take().len(), 1);
    }

    #[test]
    fn the_oldest_unprotected_rows_are_dropped_over_the_cap() {
        assert_eq!(_rows_to_drop(&[false; 3], 5), Vec::<usize>::new());
        assert_eq!(_rows_to_drop(&[false; 7], 5), vec![0, 1]);
        assert_eq!(_rows_to_drop(&[true, false, true, false, false, false, false], 5), vec![1, 3]);
        assert_eq!(_rows_to_drop(&[true, true, true], 1), Vec::<usize>::new());
        assert_eq!(_rows_to_drop(&vec![false; MAX_ROWS + 1], MAX_ROWS), vec![0]);
    }

    #[test]
    fn effective_width_keeps_the_stored_value_in_a_wide_window() {
        assert_eq!(effective_width(380, 1600), 380);
        assert_eq!(effective_width(700, 1600), 700);
        assert_eq!(effective_width(380, 580), 380);
        assert_eq!(effective_width(99999, 5000), SIDEBAR_MAX_WIDTH);
    }

    #[test]
    fn effective_width_leaves_room_for_the_terminal() {
        assert_eq!(effective_width(380, 500), 300);
        assert_eq!(effective_width(700, 800), 600);
        assert_eq!(effective_width(380, 579), 379);
    }

    #[test]
    fn effective_width_never_below_the_minimum() {
        assert_eq!(effective_width(380, 300), SIDEBAR_MIN_WIDTH);
        assert_eq!(effective_width(380, 1), SIDEBAR_MIN_WIDTH);
        assert_eq!(effective_width(0, 1600), SIDEBAR_MIN_WIDTH);
        assert_eq!(effective_width(-7, 1600), SIDEBAR_MIN_WIDTH);
    }

    #[test]
    fn effective_width_without_a_window_width_gives_the_stored_value() {
        assert_eq!(effective_width(380, 0), 380);
        assert_eq!(effective_width(512, -1), 512);
        assert_eq!(effective_width(5, 0), SIDEBAR_MIN_WIDTH);
    }

    #[test]
    fn dragged_width_grows_when_dragging_left() {
        assert_eq!(dragged_width(380, -50.0), 430);
        assert_eq!(dragged_width(380, -0.4), 380);
        assert_eq!(dragged_width(380, -0.6), 381);
    }

    #[test]
    fn dragged_width_shrinks_when_dragging_right() {
        assert_eq!(dragged_width(380, 80.0), 300);
        assert_eq!(dragged_width(380, 0.0), 380);
    }

    #[test]
    fn dragged_width_ignores_a_non_finite_offset() {
        assert_eq!(dragged_width(380, f64::NAN), 380);
        assert_eq!(dragged_width(380, f64::INFINITY), 380);
        assert_eq!(dragged_width(380, f64::NEG_INFINITY), 380);
    }

    #[test]
    fn dragged_width_is_clamped() {
        assert_eq!(dragged_width(380, 5000.0), SIDEBAR_MIN_WIDTH);
        assert_eq!(dragged_width(380, -5000.0), SIDEBAR_MAX_WIDTH);
        assert_eq!(dragged_width(380, f64::MAX), SIDEBAR_MIN_WIDTH);
        assert_eq!(dragged_width(380, f64::MIN), SIDEBAR_MAX_WIDTH);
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
    fn the_dropdown_tooltip_names_the_kind_the_value_its_group_and_description() {
        use crate::agent::options::ConfigChoice;
        let choice = |value: &str, group: Option<&str>, description: Option<&str>| ConfigChoice { value: value.into(), name: value.to_uppercase(), description: description.map(String::from), group: group.map(String::from) };
        let option = ConfigOption { id: "model".into(), name: "Model".into(), kind: OptionKind::Model, current: "b".into(), choices: vec![choice("a", None, None), choice("b", Some("Grp"), Some("Fast\u{1b}"))] };
        assert_eq!(_picker_tooltip(OptionKind::Model, &option), "Model: B (Grp)\nFast\u{fffd}");
        let plain = ConfigOption { current: "a".into(), ..option.clone() };
        assert_eq!(_picker_tooltip(OptionKind::Effort, &plain), "Effort: A");
        let unknown = ConfigOption { current: "zz".into(), ..option };
        assert_eq!(_picker_tooltip(OptionKind::Model, &unknown), "Model");
    }

    #[test]
    fn a_tool_label_shows_title_and_status() {
        assert_eq!(_tool_label("Run ls", "pending"), "Run ls [pending]");
        assert_eq!(_tool_label("", ""), "Tool call");
        assert_eq!(_tool_label("Read", ""), "Read");
    }
}
