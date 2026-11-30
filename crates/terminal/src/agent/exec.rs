//! The terminal bridge of the agent: tracking of the shell and of the typed
//! input of every terminal, used to know when its prompt is free.

use std::cell::{Cell, RefCell};
use std::os::fd::AsRawFd;
use std::rc::Rc;
use vte4::prelude::*;

/// Key of the per-terminal agent state in the GObject data of the terminal.
/// Only `Rc<TermState>` is ever stored under it.
const STATE_KEY: &str = "opusdm-agent-term-state";

/// Log tag of this module.
const TAG: &str = "opusdm-terminal";

/// Tracks whether the owner left something on the shell input line since the
/// last Enter, from the text the terminal sends to its child (the VTE
/// `commit` signal).
///
/// Conservative on purpose: any byte other than Enter, Ctrl+J or Ctrl+C
/// (arrows, Tab, a paste, a lone Backspace) marks the line dirty, and only
/// those three clear it. A wrongly dirty line only makes the agent wait; a
/// wrongly clean one would type into the owner's half-written command.
#[derive(Debug, Default, Clone)]
pub struct InputTracker {
    dirty: bool,
}

impl InputTracker {
    /// Account for `text`, sent to the child by a key press or a paste.
    pub fn on_commit(&mut self, text: &str) {
        for c in text.chars() {
            self.dirty = !matches!(c, '\r' | '\n' | '\x03');
        }
    }

    /// True when the input line may hold text typed by the owner.
    pub fn dirty(&self) -> bool {
        self.dirty
    }
}

/// What the bridge knows about one terminal.
#[derive(Default)]
pub struct TermState {
    /// Pid of the user's shell run by the terminal; `None` before the spawn
    /// completed, after the child exited, or when the terminal runs a
    /// command instead of the shell.
    shell_pid: Cell<Option<i32>>,
    /// Program of that shell, as spawned (decides the wrapping syntax).
    shell_program: RefCell<String>,
    /// Typed input since the last Enter.
    input: RefCell<InputTracker>,
}

/// The agent state of `term`, `None` when `attach` was never called on it.
pub fn state(term: &vte4::Terminal) -> Option<Rc<TermState>> {
    // SAFETY: STATE_KEY only ever holds an `Rc<TermState>` (set in `attach`),
    // and the pointer is used at once on the GTK thread, while `term` keeps
    // the data alive.
    unsafe { term.data::<Rc<TermState>>(STATE_KEY).map(|p| p.as_ref().clone()) }
}

/// Give `term` its agent state and keep it up to date: the typed input from
/// the `commit` signal (read only, the input itself is not touched) and the
/// end of the child from `child-exited`.
pub fn attach(term: &vte4::Terminal) {
    let state = Rc::new(TermState::default());
    {
        let state = state.clone();
        term.connect_commit(move |_, text, _| state.input.borrow_mut().on_commit(text));
    }
    {
        let state = state.clone();
        term.connect_child_exited(move |_, _| state.shell_pid.set(None));
    }
    // SAFETY: STATE_KEY is private to this module and only holds this type.
    unsafe { term.set_data(STATE_KEY, state) };
}

/// Record that `term` runs the user's shell `program` as process `pid`.
pub fn set_shell(term: &vte4::Terminal, pid: i32, program: &str) {
    let Some(state) = state(term) else {
        opusdm_ipc::err_log!(TAG, "agent: shell pid {pid} of a terminal with no agent state, not recorded");
        return;
    };
    state.shell_pid.set(Some(pid));
    *state.shell_program.borrow_mut() = program.to_string();
}

/// Pid of the user's shell running in `term`, while it runs.
pub fn shell_pid(term: &vte4::Terminal) -> Option<i32> {
    state(term)?.shell_pid.get()
}

/// Program of the user's shell running in `term` (empty when unknown).
pub fn shell_program(term: &vte4::Terminal) -> String {
    state(term).map(|s| s.shell_program.borrow().clone()).unwrap_or_default()
}

/// True when the owner may have left text on the input line of `term`. A
/// terminal with no agent state counts as dirty.
pub fn input_is_dirty(term: &vte4::Terminal) -> bool {
    state(term).is_none_or(|s| s.input.borrow().dirty())
}

/// The foreground process group of the pty of `term`.
fn _foreground_pgrp(term: &vte4::Terminal) -> Option<i32> {
    let pty = term.pty()?;
    // SAFETY: tcgetpgrp only reads the process group of a valid open fd.
    let pgrp = unsafe { libc::tcgetpgrp(pty.fd().as_raw_fd()) };
    if pgrp <= 0 { return None; }
    Some(pgrp)
}

/// True when the shell of `term` waits at its prompt with an empty line:
/// the foreground process group of the pty is the shell's own and the owner
/// typed nothing since the last Enter.
pub fn is_at_prompt(term: &vte4::Terminal) -> bool {
    let Some(pid) = shell_pid(term) else { return false };
    _foreground_pgrp(term) == Some(pid) && !input_is_dirty(term)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_tracker_is_clean() {
        assert!(!InputTracker::default().dirty());
    }

    #[test]
    fn typing_makes_it_dirty_and_enter_clears_it() {
        let mut t = InputTracker::default();
        t.on_commit("l");
        t.on_commit("s");
        assert!(t.dirty());
        t.on_commit("\r");
        assert!(!t.dirty());
    }

    #[test]
    fn a_line_typed_and_entered_in_one_commit_is_clean() {
        let mut t = InputTracker::default();
        t.on_commit("ls\r");
        assert!(!t.dirty());
        t.on_commit("ls\rpw");
        assert!(t.dirty());
    }

    #[test]
    fn a_bracketed_paste_makes_it_dirty_even_with_a_newline_inside() {
        let mut t = InputTracker::default();
        t.on_commit("\x1b[200~echo a\recho b\x1b[201~");
        assert!(t.dirty());
    }

    #[test]
    fn a_plain_paste_without_final_newline_is_dirty() {
        let mut t = InputTracker::default();
        t.on_commit("echo pasted");
        assert!(t.dirty());
    }

    #[test]
    fn ctrl_c_and_ctrl_j_discard_the_line() {
        let mut t = InputTracker::default();
        t.on_commit("half typed");
        t.on_commit("\x03");
        assert!(!t.dirty());
        t.on_commit("again");
        t.on_commit("\n");
        assert!(!t.dirty());
    }

    #[test]
    fn a_history_key_makes_it_dirty() {
        let mut t = InputTracker::default();
        t.on_commit("\x1b[A");
        assert!(t.dirty());
    }

    #[test]
    fn an_empty_commit_changes_nothing() {
        let mut t = InputTracker::default();
        t.on_commit("");
        assert!(!t.dirty());
        t.on_commit("x");
        t.on_commit("");
        assert!(t.dirty());
    }
}
