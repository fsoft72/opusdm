//! The "copy" and "show" buttons of a command row of the agent sidebar, and
//! the pure helpers behind them.
//!
//! Ownership: a [`CommandActions`] is only the pair of buttons. The buttons
//! belong to the header of their row (a GTK parent), the closures belong to
//! the buttons. The "show" popover is created on the first click, is a child
//! of the "show" button (GTK4 requires it to be unparented before the button
//! is finalised: the `destroy` handler of the button does it) and the pending
//! "copied" timer is cancelled by the same `destroy` handler. Nothing here
//! keeps a row, the sidebar or the window alive.

use crate::agent::sidebar::display_text;
use crate::agent::text::is_unsafe_char;
use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// Tag of the log lines.
const TAG: &str = "opusdm-terminal";

/// CSS class of the monospace parts of a command row.
pub const COMMAND_CLASS: &str = "agent-command";

/// Label of the copy button.
const COPY_LABEL: &str = "copy";

/// Label of the copy button while it confirms.
const COPIED_LABEL: &str = "copied";

/// Label of the show button.
const SHOW_LABEL: &str = "show";

/// Tooltip (and accessible description) of the copy button.
const COPY_TOOLTIP: &str = "Copy the command";

/// Tooltip of the copy button of a command that holds control characters.
const COPY_REFUSED_TOOLTIP: &str = "The command contains control characters and cannot be copied";

/// Tooltip of the copy button while the server is still writing the command.
const COPY_WRITING_TOOLTIP: &str = "The command is still being written";

/// Tooltip (and accessible description) of the show button.
const SHOW_TOOLTIP: &str = "Show the whole command";

/// How long the copy button says "copied".
const COPIED_FOR: Duration = Duration::from_secs(1);

/// Largest width of the popover, in pixels.
const POPOVER_MAX_WIDTH: i32 = 520;

/// Largest height of the popover, in pixels.
const POPOVER_MAX_HEIGHT: i32 = 320;

/// Smallest width of the popover, in pixels.
const POPOVER_MIN_WIDTH: i32 = 160;

/// Smallest height of the popover, in pixels.
const POPOVER_MIN_HEIGHT: i32 = 48;

/// Approximate width of one monospace character, in pixels.
const CHAR_WIDTH: i64 = 9;

/// Approximate height of one text line, in pixels.
const LINE_HEIGHT: i64 = 20;

/// Padding around the text of the popover, in pixels.
const POPOVER_PADDING: i64 = 24;

/// The heading of a command row: `$ ` and the first line of `command`, and
/// ` ...` when more lines follow. A long line is kept whole: the label
/// ellipsizes it.
pub fn command_heading(command: &str) -> String {
    let trimmed = command.trim_end_matches('\n');
    let (first, more) = match trimmed.split_once('\n') {
        Some((first, _)) => (first, true),
        None => (trimmed, false),
    };
    match (more, first.is_empty()) {
        (false, _) => format!("$ {first}"),
        (true, true) => "$ ...".to_string(),
        (true, false) => format!("$ {first} ..."),
    }
}

/// True when `command` may be put in the clipboard: it holds no character of
/// [`is_unsafe_char`] (a pasted escape sequence or CR could act in a terminal).
/// Commands of our own `terminal/create` path were already checked by
/// `exec::check_command`; the server's own tool calls were not.
pub fn copy_allowed(command: &str) -> bool {
    !command.chars().any(is_unsafe_char)
}

/// Whether the copy button may copy, and if not why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyState {
    /// The command may be copied byte for byte.
    Allowed,
    /// The command holds control characters ([`copy_allowed`] is false).
    Unsafe,
    /// The server may still be streaming the command (see [`is_writing`]).
    Writing,
}

/// True while the command of a server's own tool call may be incomplete: the
/// call is `pending` or `in_progress` and no finished `raw_input` command has
/// been seen (a title can hold a half-streamed command). A call that ended,
/// or that gave its `raw_input` command, is final.
pub fn is_writing(status: &str, raw_input_seen: bool) -> bool {
    !raw_input_seen && matches!(status, "pending" | "in_progress")
}

/// The state of the copy button for `command`: [`CopyState::Writing`] first
/// (a half-written command is never copied), then [`CopyState::Unsafe`].
pub fn copy_state(command: &str, writing: bool) -> CopyState {
    if writing { return CopyState::Writing; }
    if !copy_allowed(command) { return CopyState::Unsafe; }
    CopyState::Allowed
}

/// The size (width, height) in pixels of the popover that shows `text`:
/// grown with the longest line and the number of lines, clamped to
/// 520x320 (and never below a small minimum), so a long text scrolls.
pub fn popover_size(text: &str) -> (i32, i32) {
    let longest = text.lines().map(|l| l.chars().count()).max().unwrap_or(0) as i64;
    let lines = text.lines().count().max(1) as i64;
    let width = (longest * CHAR_WIDTH + POPOVER_PADDING).clamp(POPOVER_MIN_WIDTH as i64, POPOVER_MAX_WIDTH as i64);
    let height = (lines * LINE_HEIGHT + POPOVER_PADDING).clamp(POPOVER_MIN_HEIGHT as i64, POPOVER_MAX_HEIGHT as i64);
    (width as i32, height as i32)
}

/// The "copy" and "show" buttons of one command row.
pub struct CommandActions {
    /// The command the buttons act on: the exact text the agent sent.
    command: Rc<RefCell<String>>,
    /// The copy button, insensitive while the command cannot be copied.
    copy: gtk::Button,
    /// True while the server may still be writing the command.
    writing: Rc<Cell<bool>>,
}

impl CommandActions {
    /// Create the two buttons for `command` and append them to `header`.
    pub fn new(header: &gtk::Box, command: &str) -> Self {
        let command = Rc::new(RefCell::new(command.to_string()));
        let writing = Rc::new(Cell::new(false));
        let copy = _copy_button(&command, &writing);
        header.append(&copy);
        header.append(&_show_button(&command));
        let actions = Self { command, copy, writing };
        actions._refresh_copy();
        actions
    }

    /// Replace the command the buttons act on. The buttons are the same ones:
    /// none is added.
    pub fn set_command(&self, command: &str) {
        *self.command.borrow_mut() = command.to_string();
        self._refresh_copy();
    }

    /// Say whether the server may still be writing the command (see
    /// [`is_writing`]); the copy button follows.
    pub fn set_writing(&self, writing: bool) {
        self.writing.set(writing);
        self._refresh_copy();
    }

    /// Make the copy button sensitive (with its normal tooltip) or not (with
    /// the matching refusal tooltip) according to [`copy_state`].
    fn _refresh_copy(&self) {
        let state = copy_state(&self.command.borrow(), self.writing.get());
        self.copy.set_sensitive(state == CopyState::Allowed);
        self.copy.set_tooltip_text(Some(match state {
            CopyState::Allowed => COPY_TOOLTIP,
            CopyState::Unsafe => COPY_REFUSED_TOOLTIP,
            CopyState::Writing => COPY_WRITING_TOOLTIP,
        }));
    }
}

/// A small flat button with `tooltip`.
fn _small_button(label: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button.add_css_class("agent-command-button");
    button.set_valign(gtk::Align::Center);
    button.set_focus_on_click(false);
    button
}

/// The "copy" button: puts the exact command in the clipboard and says
/// "copied" for a second. Its pending timer is cancelled when it is destroyed.
fn _copy_button(command: &Rc<RefCell<String>>, writing: &Rc<Cell<bool>>) -> gtk::Button {
    let button = _small_button(COPY_LABEL, COPY_TOOLTIP);
    let timer: Rc<Cell<Option<glib::SourceId>>> = Rc::new(Cell::new(None));
    let command = Rc::clone(command);
    let writing = Rc::clone(writing);
    let pending = Rc::clone(&timer);
    button.connect_clicked(move |button| {
        if copy_state(&command.borrow(), writing.get()) != CopyState::Allowed {
            opusdm_ipc::err_log!(TAG, "agent sidebar: copy refused, the command holds control characters or is still being written");
            return;
        }
        button.display().clipboard().set_text(&command.borrow());
        button.set_label(COPIED_LABEL);
        if let Some(old) = pending.take() { old.remove(); }
        let weak = button.downgrade();
        let done = Rc::clone(&pending);
        let id = glib::timeout_add_local_once(COPIED_FOR, move || {
            // The source is gone once it ran: forget its id first.
            done.set(None);
            match weak.upgrade() {
                Some(button) => button.set_label(COPY_LABEL),
                None => opusdm_ipc::err_log!(TAG, "agent sidebar: the copy button is gone before its confirmation ended"),
            }
        });
        pending.set(Some(id));
    });
    button.connect_destroy(move |_| {
        if let Some(id) = timer.take() { id.remove(); }
    });
    button
}

/// The "show" button: opens a popover with the whole command. The popover is
/// made on the first click and unparented when the button is destroyed.
fn _show_button(command: &Rc<RefCell<String>>) -> gtk::Button {
    let button = _small_button(SHOW_LABEL, SHOW_TOOLTIP);
    let popover: Rc<RefCell<Option<gtk::Popover>>> = Rc::new(RefCell::new(None));
    let command = Rc::clone(command);
    let slot = Rc::clone(&popover);
    button.connect_clicked(move |button| {
        let text = display_text(&command.borrow()).into_owned();
        let mut slot = slot.borrow_mut();
        let popover = slot.get_or_insert_with(|| _make_popover(button));
        _fill_popover(popover, &text);
        popover.popup();
    });
    button.connect_destroy(move |_| {
        if let Some(popover) = popover.borrow_mut().take() { popover.unparent(); }
    });
    button
}

/// An empty popover anchored on `button`: a read-only, selectable monospace
/// text view in a scrolled window.
fn _make_popover(button: &gtk::Button) -> gtk::Popover {
    let view = gtk::TextView::new();
    view.set_editable(false);
    view.set_cursor_visible(false);
    view.set_monospace(true);
    view.set_wrap_mode(gtk::WrapMode::None);
    view.add_css_class(COMMAND_CLASS);
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    scrolled.set_child(Some(&view));
    let popover = gtk::Popover::new();
    popover.set_autohide(true);
    popover.set_child(Some(&scrolled));
    popover.set_parent(button);
    popover
}

/// Put `text` in the popover and size it for the text.
fn _fill_popover(popover: &gtk::Popover, text: &str) {
    let Some(scrolled) = popover.child().and_then(|c| c.downcast::<gtk::ScrolledWindow>().ok()) else {
        opusdm_ipc::err_log!(TAG, "agent sidebar: the show popover has no scrolled window, nothing shown");
        return;
    };
    let Some(view) = scrolled.child().and_then(|c| c.downcast::<gtk::TextView>().ok()) else {
        opusdm_ipc::err_log!(TAG, "agent sidebar: the show popover has no text view, nothing shown");
        return;
    };
    view.buffer().set_text(text);
    let (width, height) = popover_size(text);
    scrolled.set_min_content_width(width);
    scrolled.set_max_content_width(POPOVER_MAX_WIDTH);
    scrolled.set_min_content_height(height);
    scrolled.set_max_content_height(POPOVER_MAX_HEIGHT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_line_gets_the_prompt_mark_only() {
        assert_eq!(command_heading("ls -la"), "$ ls -la");
        assert_eq!(command_heading("ls\n"), "$ ls");
    }

    #[test]
    fn a_multi_line_command_shows_its_first_line_and_a_mark() {
        assert_eq!(command_heading("echo a\necho b\necho c"), "$ echo a ...");
    }

    #[test]
    fn an_empty_first_line_still_marks_the_missing_lines() {
        assert_eq!(command_heading("\nls"), "$ ...");
        assert_eq!(command_heading(""), "$ ");
    }

    #[test]
    fn tabs_and_unicode_are_kept() {
        assert_eq!(command_heading("echo\ta\tb"), "$ echo\ta\tb");
        assert_eq!(command_heading("echo \"è 日本 \u{1f600}\"\nx"), "$ echo \"è 日本 \u{1f600}\" ...");
    }

    #[test]
    fn a_very_long_line_is_left_whole() {
        let long = "x".repeat(10_000);
        assert_eq!(command_heading(&long), format!("$ {long}"));
    }

    #[test]
    fn a_safe_command_may_be_copied() {
        assert!(copy_allowed("ls -la"));
        assert!(copy_allowed("echo a\n\tb\n"));
        assert!(copy_allowed("echo \"è 日本 \u{1f600}\""));
        assert!(copy_allowed(""));
    }

    #[test]
    fn a_command_with_control_characters_may_not_be_copied() {
        for bad in ["echo \u{7}x", "a\rb", "\u{1b}[2J", "a\0b", "a\u{7f}", "a\u{85}", "a\u{202e}b", "ok\nbut\u{8}"] {
            assert!(!copy_allowed(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_command_is_written_until_its_raw_input_or_its_end() {
        assert!(is_writing("pending", false));
        assert!(is_writing("in_progress", false));
        assert!(!is_writing("pending", true));
        assert!(!is_writing("completed", false));
        assert!(!is_writing("failed", false));
        assert!(!is_writing("", false));
    }

    #[test]
    fn copy_waits_for_the_command_then_checks_it() {
        assert_eq!(copy_state("ls", false), CopyState::Allowed);
        assert_eq!(copy_state("ls", true), CopyState::Writing);
        assert_eq!(copy_state("a\u{7}", false), CopyState::Unsafe);
        assert_eq!(copy_state("a\u{7}", true), CopyState::Writing);
    }

    #[test]
    fn a_small_text_gets_a_small_popover() {
        let (w, h) = popover_size("ls");
        assert!((POPOVER_MIN_WIDTH..200).contains(&w), "{w}");
        assert!((POPOVER_MIN_HEIGHT..100).contains(&h), "{h}");
    }

    #[test]
    fn many_lines_grow_the_height_up_to_the_maximum() {
        let (_, h10) = popover_size(&"a\n".repeat(10));
        let (_, h5) = popover_size(&"a\n".repeat(5));
        assert!(h10 > h5);
        assert_eq!(popover_size(&"a\n".repeat(5000)).1, POPOVER_MAX_HEIGHT);
    }

    #[test]
    fn one_huge_line_is_clamped_in_width() {
        assert_eq!(popover_size(&"x".repeat(100_000)), (POPOVER_MAX_WIDTH, POPOVER_MIN_HEIGHT.max(LINE_HEIGHT as i32 + POPOVER_PADDING as i32)));
    }

    #[test]
    fn an_empty_text_gets_the_minimum() {
        assert_eq!(popover_size(""), (POPOVER_MIN_WIDTH, POPOVER_MIN_HEIGHT.max(LINE_HEIGHT as i32 + POPOVER_PADDING as i32)));
    }
}
