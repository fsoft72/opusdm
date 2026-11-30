//! The terminal bridge of the agent: tracking of the shell and of the typed
//! input of every terminal, used to know when its prompt is free, and the
//! `Bridge` that types an agent command into a terminal and reads back its
//! exit code and output.
//!
//! # Row coordinates of the VTE buffer (measured on VTE 0.80.3)
//!
//! - `cursor_position()` returns `(column, row)` where `row` is an ABSOLUTE
//!   buffer row: it counts every row since the terminal started, scrollback
//!   included, and does not move when the view is scrolled. It keeps growing
//!   after `clear` and after the scrollback limit dropped old rows.
//! - `text_range_format(start_row, start_col, end_row, end_col)` takes rows
//!   in the same absolute system. A row the scrollback dropped (or `clear`
//!   erased) reads back as an empty line, not as an error.
//! - The vertical adjustment is NOT absolute: `lower` stays 0 and `upper` is
//!   the number of rows kept (scrollback plus screen); `page_size` is the
//!   screen height and `value` the scroll position, relative to the oldest
//!   kept row. With the cursor on the last screen row (always the case once
//!   an output was long enough to drop rows), the oldest kept absolute row is
//!   `cursor_row + 1 - (upper - lower)` (`_first_kept_row`), so "all rows
//!   from the top of the scrollback to the cursor row" is
//!   `text_range_format(that row, 0, cursor_row, column_count)`.
//! - A change of width makes VTE rewrap the buffer and RENUMBER every row:
//!   a mark row taken before a resize means nothing after it.
//! - The alternate screen (vim, less) has its own buffer with its own row
//!   numbers, unrelated to those of the normal screen, and no scrollback.
//! - The text API puts `\n` only at HARD line ends: a soft-wrapped logical
//!   line (a long trailer in a narrow terminal) comes back as one line.
//!
//! The bridge reads from the row of its start mark, so the lines it splits
//! are the logical lines from the typed command onwards (from the oldest
//! kept row after a resize).

use crate::agent::done::{socket_path, DoneListener};
use crate::agent::screen::{extract_output, Captured, StartMark, OUTPUT_LINE_CAP};
use crate::agent::wrap::{helper_marker, wrap_command, ShellKind};
use crate::agent::text;
use futures::channel::oneshot;
use gtk4 as gtk;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use vte4::prelude::*;

/// How long `Bridge::run` waits for a free prompt before giving up. Only the
/// wait for the prompt counts, never the running time of the command.
pub const PROMPT_WAIT: Duration = Duration::from_secs(60);

/// How often the prompt, the terminal and the screen are looked at while
/// waiting.
const POLL: Duration = Duration::from_millis(200);

/// How often the screen is looked at after the exit code arrived, while the
/// shell prints its prompt.
const SETTLE_POLL: Duration = Duration::from_millis(50);

/// Longest wait for the new prompt after the exit code arrived; after it the
/// screen is read anyway (and that is logged).
const SETTLE_MAX: Duration = Duration::from_secs(2);

/// Most rows read back from the screen for one command. More than enough for
/// `OUTPUT_LINE_CAP` lines unless they wrap many times; past it the start is
/// lost and the result is the truncated tail.
const READ_ROW_CAP: i64 = 50_000;

/// Longest command the agent may type, in bytes (64 KiB): more is no
/// command a person could check in the terminal.
pub const MAX_COMMAND_BYTES: usize = 64 * 1024;

/// Polls in a row with the prompt free again, after the command was seen
/// running, before a run with no exit code counts as abandoned (see
/// `RunWatch`). Three polls of `POLL` (200 ms): the third free poll comes
/// 400 ms after the first one, so the shortest wait is about 400 ms from
/// the first poll that saw the prompt free (up to 600 ms from the moment it
/// became free), well after the helper's message of a command that ended
/// normally.
const ABANDON_POLLS: u32 = 3;

/// Exit code given to an abandoned run: what `$?` is after Ctrl+C in bash.
pub const ABANDONED_EXIT_CODE: i32 = 130;

/// Line added to the output of an abandoned run.
pub const ABANDONED_NOTE: &str = "[the shell gave the prompt back without an exit code: the command was interrupted (Ctrl+C) or abandoned; 130 assumed]";

/// Polls in a row with the prompt free, counted from the first poll after
/// `Bridge::interrupt`, before a killed run with no exit code ends: the
/// two-poll rule of the prompt (400 ms), then `_settle` as for every run.
/// The prompt need not have been seen busy: a line the shell abandoned at
/// once (an open quote left in PS2, a syntax error) never looks busy.
const KILLED_POLLS: u32 = 2;

/// Line added to the output of a killed run that gave no exit code.
pub const KILLED_NOTE: &str = "[the command was interrupted (Ctrl+C sent by the agent's kill); the shell gave no exit code, 130 assumed]";

/// Rows after the expected end of the echo where the helper marker may still
/// be found (a shell may break the echo in a different place).
const ECHO_SLACK: usize = 2;

/// Text of a start mark that matches no row (rows never hold a newline), so
/// `extract_output` returns the truncated tail.
const NO_ROW: &str = "\n";

/// Key of the per-terminal agent state in the GObject data of the terminal.
/// Only `Rc<TermState>` is ever stored under it.
const STATE_KEY: &str = "opusdm-agent-term-state";

/// What VTE sends to the child when the terminal gains or loses the focus
/// while the program asked for focus reports (mode 1004). Each one comes in
/// a `commit` signal of its own.
const FOCUS_REPORTS: [&str; 2] = ["\x1b[I", "\x1b[O"];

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
    /// Account for `text`, sent to the child by a key press or a paste. A
    /// focus report (`ESC [ I` / `ESC [ O`, sent when the program turned
    /// mode 1004 on and the focus moves, for example to the agent sidebar)
    /// leaves the line as it was; it comes in a commit of its own.
    pub fn on_commit(&mut self, text: &str) {
        if FOCUS_REPORTS.contains(&text) { return; }
        for c in text.chars() {
            self.dirty = !matches!(c, '\r' | '\n' | '\x03');
        }
    }

    /// The line was cleared without a `commit` (Ctrl+C fed to the child by
    /// `Bridge::interrupt`): nothing is left on it.
    pub fn clear(&mut self) {
        self.dirty = false;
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
    /// Held by the `Bridge::run` of this terminal for its whole run, so runs
    /// on one terminal take turns.
    run_lock: futures::lock::Mutex<()>,
    /// Set by `Bridge::interrupt` while a run is typed; cleared when the
    /// next run is typed. Only the run holding `run_lock` reads it.
    interrupted: Cell<bool>,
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

/// True when the terminal of the pty master `fd` is in canonical (cooked)
/// mode. Line editors (readline, zle, fish) switch ICANON off while they wait
/// at the prompt; a shell running a loop, or waiting in the `read` builtin,
/// has it on.
fn _is_canonical(fd: std::os::fd::RawFd) -> Result<bool, String> {
    // SAFETY: tcgetattr only fills the local struct; a bad fd is an error.
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut t) } != 0 {
        return Err(format!("tcgetattr on the pty failed: {}", std::io::Error::last_os_error()));
    }
    Ok(t.c_lflag & libc::ICANON != 0)
}

/// Canonical mode of the pty of `term`; `None` (logged) when it cannot be read.
fn _pty_canonical(term: &vte4::Terminal) -> Option<bool> {
    let Some(pty) = term.pty() else {
        opusdm_ipc::err_log!(TAG, "agent: the terminal has no pty, its mode cannot be read");
        return None;
    };
    _is_canonical(pty.fd().as_raw_fd()).inspect_err(|e| opusdm_ipc::err_log!(TAG, "agent: {e}")).ok()
}

/// How a typed run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunEnd {
    /// The helper reported this exit code.
    Done(i32),
    /// No exit code: the shell gave the prompt back after the command was
    /// seen running (the owner's Ctrl+C makes bash drop the rest of the
    /// typed list, helper included).
    Abandoned,
    /// No exit code after `Bridge::interrupt` (the agent's kill).
    Killed,
}

/// Decides, poll after poll, when a typed run ended.
///
/// - An exit code ends it at once, whatever else is seen (it wins).
/// - Interrupted (the agent's kill): ends after `KILLED_POLLS` free polls
///   counted from the first poll after the interrupt, busy or not before.
/// - Otherwise: ends as abandoned once the prompt was seen busy (the
///   command ran) and then free on `ABANDON_POLLS` polls in a row. A run
///   never seen busy does not end (a slow command can look quiet: a shell
///   builtin, a prompt that is still being read).
#[derive(Debug, Default)]
struct RunWatch {
    seen_busy: bool,
    streak: u32,
    /// The interrupt was seen; `streak` counts from there.
    kill_seen: bool,
}

impl RunWatch {
    /// Account for one poll: `done` is the exit code if it came, `free`
    /// whether the prompt is free now, `interrupted` whether the run was
    /// interrupted. `Some` once the run ended.
    fn poll(&mut self, done: Option<i32>, free: bool, interrupted: bool) -> Option<RunEnd> {
        if let Some(code) = done { return Some(RunEnd::Done(code)); }
        if interrupted && !self.kill_seen {
            // The Ctrl+C may not be handled yet: count from the next poll.
            self.kill_seen = true;
            self.streak = 0;
            return None;
        }
        if !free {
            self.seen_busy = true;
            self.streak = 0;
            return None;
        }
        self.streak += 1;
        if self.kill_seen && self.streak >= KILLED_POLLS { return Some(RunEnd::Killed); }
        if self.seen_busy && self.streak >= ABANDON_POLLS { return Some(RunEnd::Abandoned); }
        None
    }
}

/// The prompt is free when the shell owns the terminal, the owner left
/// nothing on the line and a line editor is waiting (canonical mode off).
///
/// Not caught: a PS2 continuation (the owner pressed Enter on an unfinished
/// `for ... do`): the line editor waits there too, with a clean line, so a
/// command would be added to the owner's compound command. Shells with no
/// line editor (dash, `sh`) keep canonical mode on and are never free.
fn _prompt_free(shell_in_foreground: bool, dirty: bool, canonical: bool) -> bool {
    shell_in_foreground && !dirty && !canonical
}

/// Requires the prompt to be free on two polls in a row: a shell running a
/// loop of programs takes the terminal back for an instant between them.
#[derive(Debug, Default)]
struct PromptWatch {
    streak: u32,
}

impl PromptWatch {
    /// Account for one poll; true once the prompt was free on this poll and
    /// on the one before.
    fn observe(&mut self, free: bool) -> bool {
        self.streak = if free { self.streak + 1 } else { 0 };
        self.streak >= 2
    }
}

/// True when, right now, the shell of `term` waits at its prompt with an
/// empty line (see `_prompt_free`). `Bridge::run` also wants it on two
/// polls in a row.
pub fn is_at_prompt(term: &vte4::Terminal) -> bool {
    let Some(pid) = shell_pid(term) else { return false };
    if _foreground_pgrp(term) != Some(pid) || input_is_dirty(term) { return false; }
    let Some(canonical) = _pty_canonical(term) else { return false };
    _prompt_free(true, false, canonical)
}

/// What `Bridge::run` reports while it works, for the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPhase {
    /// The prompt of the terminal was found busy (the owner is typing, a
    /// program runs): the command waits. Reported once per run.
    Waiting,
    /// The command was typed into the terminal and runs.
    Typed,
    /// The command ended (its exit code came, or the shell gave the prompt
    /// back without one); the screen is being read. Reported before the
    /// wait for the new prompt, so a kill from now on sends nothing.
    Ended,
}

/// What an agent command gave back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    /// The output lines (stdout and stderr as shown), joined with `\n`.
    pub output: String,
    /// True when lines were lost (over the cap, start of the output gone).
    pub truncated: bool,
    /// Exit status of the command, as `$?` (`$status` in fish).
    pub exit_code: i32,
    /// False when the screen could not be read (a full screen program used
    /// the alternate screen); `output` is then empty.
    pub capturable: bool,
}

/// Where a run started: the absolute row of the cursor at the free prompt,
/// the text of that row up to the cursor (the prompt, trailing blanks cut)
/// and the width of the terminal then.
#[derive(Debug, Clone)]
struct Mark {
    row: i64,
    prompt: String,
    cols: i64,
}

/// What was seen on the screen while the command ran.
#[derive(Debug, Clone, Copy, Default)]
struct Seen {
    /// The alternate screen was in use (before any resize).
    alternate: bool,
    /// The width changed: VTE rewrapped the buffer and renumbered its rows,
    /// so the mark row no longer means anything.
    resized: bool,
}

/// The pending runs: the exit code of run `id` goes to its sender.
#[derive(Default)]
struct Waiters {
    senders: RefCell<HashMap<u64, oneshot::Sender<i32>>>,
}

/// Removes its waiter when dropped, so a cancelled run leaves nothing behind.
struct WaiterGuard {
    waiters: Rc<Waiters>,
    id: u64,
}

impl Drop for WaiterGuard {
    /// Forget the waiter (already gone when its code was delivered).
    fn drop(&mut self) {
        self.waiters.senders.borrow_mut().remove(&self.id);
    }
}

impl Waiters {
    /// Wait for the exit code of run `id`: the receiver gets it, the guard
    /// removes the waiter when the run ends or is dropped.
    fn register(waiters: &Rc<Waiters>, id: u64) -> (oneshot::Receiver<i32>, WaiterGuard) {
        let (tx, rx) = oneshot::channel();
        waiters.senders.borrow_mut().insert(id, tx);
        (rx, WaiterGuard { waiters: waiters.clone(), id })
    }

    /// Hand `code` to the waiter of `id`. False when nobody waits for it.
    fn deliver(&self, id: u64, code: i32) -> bool {
        let Some(tx) = self.senders.borrow_mut().remove(&id) else { return false };
        tx.send(code).is_ok()
    }

    /// True when no run waits.
    fn is_empty(&self) -> bool {
        self.senders.borrow().is_empty()
    }
}

/// Types agent commands into terminals and reads back their exit code and
/// output. One per process (it owns the one done socket of the process):
/// get it from `Shared::bridge`.
pub struct Bridge {
    /// The done socket, until `close` (or the drop of the bridge) stops its
    /// thread and removes the file.
    listener: RefCell<Option<DoneListener>>,
    /// Path of that socket, typed in every trailer.
    socket: PathBuf,
    /// Id of the next run.
    next_id: Cell<u64>,
    /// Runs waiting for their exit code.
    waiters: Rc<Waiters>,
}

impl Bridge {
    /// Bind the done socket of this process under `$XDG_RUNTIME_DIR` and
    /// start handing the exit codes to the runs.
    pub fn new() -> Result<Bridge, String> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|d| !d.is_empty())
            .ok_or("XDG_RUNTIME_DIR is not set: the agent has nowhere to put its socket")?;
        let socket = socket_path(Path::new(&dir), std::process::id())?;
        let listener = DoneListener::bind(&socket)?;
        let waiters = Rc::new(Waiters::default());
        _spawn_dispatch(listener.rx(), waiters.clone());
        Ok(Bridge { listener: RefCell::new(Some(listener)), socket, next_id: Cell::new(1), waiters })
    }

    /// Stop the done socket and remove its file (at application shutdown).
    /// Runs still waiting for their exit code then wait forever; later runs
    /// fail. Closing twice is harmless.
    pub fn close(&self) {
        let listener = self.listener.borrow_mut().take();
        if listener.is_none() { return; }
        drop(listener);
        opusdm_ipc::debug_log!(TAG, "agent: done socket {} closed", self.socket.display());
    }

    /// Send Ctrl+C to `term` (to stop a command started by `run`).
    /// The run typed on `term` then ends after a few free polls even if the
    /// shell never looked busy (see `RunWatch`).
    pub fn interrupt(&self, term: &vte4::Terminal) {
        match state(term) {
            Some(state) => {
                state.interrupted.set(true);
                // `feed_child` emits no `commit`: tell the tracker the line is clean.
                state.input.borrow_mut().clear();
            }
            None => opusdm_ipc::err_log!(TAG, "agent: interrupt of a terminal with no agent state, Ctrl+C sent anyway"),
        }
        term.feed_child(b"\x03");
    }

    /// Run `command` in the shell of `term` as if the owner typed it, and
    /// return its exit code and output.
    ///
    /// Waits (up to `PROMPT_WAIT`) for the prompt to be free, types the
    /// wrapped command and Enter, waits for the exit code from the helper,
    /// then reads the screen. Runs on one terminal take turns. A command
    /// that never ends (it ends in `\`, an open quote or heredoc, or it just
    /// runs) keeps the future pending: the caller drops it (and may call
    /// `interrupt`). Dropping the future at any point is safe: its waiter is
    /// removed and the next run works. Every error is also logged.
    ///
    /// `report` hears when the command starts waiting for a busy prompt
    /// and when it was typed (see [`RunPhase`]).
    pub async fn run(&self, term: &vte4::Terminal, command: &str, report: &dyn Fn(RunPhase)) -> Result<RunResult, String> {
        let result = self._run(term, command, report).await;
        if let Err(e) = &result {
            opusdm_ipc::err_log!(TAG, "agent: command ({}) not run to the end: {e}", text::log_excerpt(command));
        }
        result
    }

    /// `run` without the error log.
    async fn _run(&self, term: &vte4::Terminal, command: &str, report: &dyn Fn(RunPhase)) -> Result<RunResult, String> {
        check_command(command)?;
        if self.listener.borrow().is_none() { return Err("the terminal bridge is closed (the application is shutting down)".into()); }
        let state = state(term).ok_or("the terminal has no agent state")?;
        let _turn = state.run_lock.lock().await;
        _wait_prompt(term, report).await?;
        let exe = _helper_exe()?;
        let kind = ShellKind::detect(&shell_program(term));
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let (rx, _waiter) = Waiters::register(&self.waiters, id);
        let mark = _mark(term);
        let typed = wrap_command(kind, command, &exe, &self.socket, id);
        // `paste_text` brackets the text when the shell enabled bracketed
        // paste and turns `\n` into `\r` otherwise, like a paste by the owner.
        // `check_command` refused every control character but tab and
        // newline, so the text holds no ESC: an embedded bracketed-paste end
        // (`ESC [ 201 ~`) never reaches `paste_text`, whatever VTE 0.80 does
        // with one (not checked, moot), and no `\r` or Ctrl+C either.
        state.interrupted.set(false);
        term.paste_text(&typed);
        term.feed_child(b"\r");
        state.input.borrow_mut().on_commit("\r");
        report(RunPhase::Typed);
        let (end, seen) = _wait_done(term, &state, rx, &mark).await?;
        // Before the wait for the new prompt: from now on the prompt is the
        // owner's again, and a kill must send nothing.
        report(RunPhase::Ended);
        _settle(term).await;
        let marker = helper_marker(id);
        let (exit_code, note) = match end {
            RunEnd::Done(code) => (code, None),
            RunEnd::Abandoned => (ABANDONED_EXIT_CODE, Some(ABANDONED_NOTE)),
            RunEnd::Killed => (ABANDONED_EXIT_CODE, Some(KILLED_NOTE)),
        };
        let mut result = _read_result(term, &mark, &marker, typed.lines().count(), exit_code, seen);
        if let Some(note) = note {
            opusdm_ipc::err_log!(TAG, "agent: command ({}) ended with no exit code ({end:?}), {ABANDONED_EXIT_CODE} assumed", text::log_excerpt(command));
            result.output = _with_note(&result.output, note);
        }
        Ok(result)
    }
}

/// Hand every `(id, code)` of the done socket to its waiter, until the
/// listener is dropped (its thread ends and closes the channel).
fn _spawn_dispatch(rx: async_channel::Receiver<(u64, i32)>, waiters: Rc<Waiters>) {
    glib::spawn_future_local(async move {
        while let Ok((id, code)) = rx.recv().await {
            if !waiters.deliver(id, code) {
                opusdm_ipc::err_log!(TAG, "agent: exit code {code} of run {id} arrived but nobody waits for it (cancelled run?)");
            }
        }
        if waiters.is_empty() {
            opusdm_ipc::debug_log!(TAG, "agent: done channel closed");
        } else {
            opusdm_ipc::err_log!(TAG, "agent: done channel closed while runs still wait for their exit code");
        }
    });
}

/// Refuse a command that cannot be typed safely into the owner's shell:
/// empty or only blanks (`{ \n}` is a syntax error), longer than
/// `MAX_COMMAND_BYTES`, or holding a character of
/// [`text::is_unsafe_char`]: a NUL, a C0 control other than tab and newline
/// (`\r` would end the line early, Ctrl+C would discard it, ESC starts
/// terminal sequences such as the bracketed-paste end), DEL, a C1 control
/// (U+0080 to U+009F) or a bidirectional override (the "$ cmd" row would
/// look different from what is typed). Used by `Bridge::run` itself and
/// early by the agent session, so the agent gets the error at once.
pub fn check_command(command: &str) -> Result<(), String> {
    if command.trim().is_empty() { return Err("empty command".into()); }
    if command.len() > MAX_COMMAND_BYTES {
        return Err(format!("the command is {} bytes long, more than the {MAX_COMMAND_BYTES} allowed", command.len()));
    }
    let bad = command.char_indices().find(|&(_, c)| text::is_unsafe_char(c));
    let Some((at, c)) = bad else { return Ok(()) };
    if text::is_bidi_control(c) {
        return Err(format!("the command holds the bidirectional override U+{:04X} at byte {at}; it could make the shown command differ from the typed one", c as u32));
    }
    Err(format!("the command holds the control character U+{:04X} at byte {at}; control characters other than tab and newline are refused", c as u32))
}

/// `Err` when `term` can no longer run the command: closed or its shell gone.
fn _check_alive(term: &vte4::Terminal) -> Result<(), String> {
    if term.root().is_none() { return Err("the terminal was closed".into()); }
    if shell_pid(term).is_none() { return Err("the terminal runs no shell (it exited, or it runs a command)".into()); }
    Ok(())
}

/// Wait for the prompt of `term` to be free, polling every `POLL`, up to
/// `PROMPT_WAIT`. The first poll that finds it busy reports
/// `RunPhase::Waiting`.
async fn _wait_prompt(term: &vte4::Terminal, report: &dyn Fn(RunPhase)) -> Result<(), String> {
    let start = Instant::now();
    let mut watch = PromptWatch::default();
    let mut reported = false;
    loop {
        _check_alive(term)?;
        let free = is_at_prompt(term);
        if watch.observe(free) { return Ok(()); }
        if !free && !reported {
            reported = true;
            report(RunPhase::Waiting);
        }
        if start.elapsed() >= PROMPT_WAIT {
            return Err(format!(
                "the prompt was not free within {} s: a program or the shell is busy, the shell has no line editor (dash, sh), or text is typed on the line (press Enter or Ctrl+C on the line)",
                PROMPT_WAIT.as_secs()
            ));
        }
        glib::timeout_future(POLL).await;
    }
}

/// Record where the run starts: the cursor row and the prompt before it.
fn _mark(term: &vte4::Terminal) -> Mark {
    let (col, row) = term.cursor_position();
    let prompt = _read_text(term, row, 0, row, col);
    let prompt = prompt.lines().next().unwrap_or("").trim_end().to_string();
    opusdm_ipc::debug_log!(TAG, "agent: mark row {row} col {col} prompt {prompt:?} {}", _coords(term));
    Mark { row, prompt, cols: term.column_count() }
}

/// The adjustment and cursor coordinates of `term`, for debug lines.
fn _coords(term: &vte4::Terminal) -> String {
    let adj = term.vadjustment();
    let (lower, upper, page, value) = adj.map_or((0.0, 0.0, 0.0, 0.0), |a| (a.lower(), a.upper(), a.page_size(), a.value()));
    let (col, row) = term.cursor_position();
    format!("lower {lower} upper {upper} page {page} value {value} cursor {row}:{col} cols {}", term.column_count())
}

/// The text between two absolute positions of `term` (empty when VTE gives
/// nothing).
fn _read_text(term: &vte4::Terminal, start_row: i64, start_col: i64, end_row: i64, end_col: i64) -> String {
    let (text, _) = term.text_range_format(vte4::Format::Text, start_row as _, start_col as _, end_row as _, end_col as _);
    text.map(|t| t.to_string()).unwrap_or_default()
}

/// Wait for the end of the run, checking every `POLL` that the terminal is
/// still there, whether it was resized, whether the alternate screen is in
/// use, and whether the run ended with no exit code (see `RunWatch`).
async fn _wait_done(term: &vte4::Terminal, state: &TermState, mut rx: oneshot::Receiver<i32>, mark: &Mark) -> Result<(RunEnd, Seen), String> {
    let mut seen = Seen::default();
    let mut watch = RunWatch::default();
    loop {
        let done = match futures::future::select(&mut rx, glib::timeout_future(POLL)).await {
            futures::future::Either::Left((Ok(code), _)) => Some(code),
            futures::future::Either::Left((Err(_), _)) => return Err("the exit code channel was dropped".into()),
            futures::future::Either::Right(_) => {
                _check_alive(term).map_err(|e| format!("{e} while the command ran"))?;
                _look(term, mark, &mut seen);
                None
            }
        };
        let free = done.is_none() && is_at_prompt(term);
        if let Some(end) = watch.poll(done, free, state.interrupted.get()) { return Ok((end, seen)); }
    }
}

/// `output` with `note` on a line of its own at the end.
fn _with_note(output: &str, note: &str) -> String {
    if output.is_empty() { return note.to_string(); }
    format!("{output}\n{note}")
}

/// Update `seen` from the screen of `term` now. After a resize the row
/// numbers changed, so the alternate screen check is no longer done.
fn _look(term: &vte4::Terminal, mark: &Mark, seen: &mut Seen) {
    seen.resized |= term.column_count() != mark.cols;
    if !seen.resized { seen.alternate |= _on_alternate_screen(term, mark); }
}

/// After the exit code arrived, wait (up to `SETTLE_MAX`) for the shell to
/// print its prompt: the shell is in the foreground again, the cursor is
/// past the start of a row, and the cursor row did not change for one poll.
async fn _settle(term: &vte4::Terminal) {
    let start = Instant::now();
    let mut last = None;
    while start.elapsed() < SETTLE_MAX {
        let (col, row) = term.cursor_position();
        let at_shell = shell_pid(term).is_some_and(|pid| _foreground_pgrp(term) == Some(pid));
        let now = (row, col, _read_text(term, row, 0, row, term.column_count()));
        if at_shell && col > 0 && last.as_ref() == Some(&now) { return; }
        last = Some(now);
        glib::timeout_future(SETTLE_POLL).await;
    }
    opusdm_ipc::err_log!(TAG, "agent: no new prompt seen within {} ms after the command ended, reading the screen anyway", SETTLE_MAX.as_millis());
}

/// True when `term` seems to show the alternate screen (see
/// `_alternate_screen_likely`).
fn _on_alternate_screen(term: &vte4::Terminal, mark: &Mark) -> bool {
    let Some(adj) = term.vadjustment() else { return false };
    let (_, row) = term.cursor_position();
    _alternate_screen_likely(adj.lower(), adj.upper(), adj.page_size(), row, mark.row)
}

/// VTE 0.80 has no public getter for the alternate screen (vim, less), nor
/// for the DEC modes 47 / 1047 / 1049, and the output of the child is parsed
/// by VTE before any of our code sees it. The alternate screen has its own
/// buffer: no scrollback (`upper - lower == page_size`) and its own row
/// numbers, which start low and only grow as that buffer is used. On the
/// normal screen, without a resize, the cursor never goes above the row
/// where the command started (absolute rows only grow, even after `clear`),
/// so a cursor above it means the alternate screen.
///
/// A heuristic, best effort: a full screen program that homes its cursor
/// (less, vim, top) is caught while the alternate buffer's rows are still
/// below the mark, which is the usual case; once that buffer has grown past
/// the mark (much use of full screen programs, `clear` inside them) it is
/// missed. Missed while the program runs: it ends and restores the normal
/// screen, the output read is what it left there (usually nothing). Missed
/// at read time (a command left the alternate screen on): the start is not
/// found and the result is the truncated tail of what the screen shows.
fn _alternate_screen_likely(lower: f64, upper: f64, page: f64, cursor_row: i64, mark_row: i64) -> bool {
    upper - lower <= page + 0.5 && cursor_row < mark_row
}

/// Read the result of the run from the screen of `term`.
fn _read_result(term: &vte4::Terminal, mark: &Mark, marker: &str, echo_lines: usize, exit_code: i32, mut seen: Seen) -> RunResult {
    _look(term, mark, &mut seen);
    if seen.alternate {
        opusdm_ipc::debug_log!(TAG, "agent: alternate screen used, output not capturable: {}", _coords(term));
        return RunResult { output: String::new(), truncated: false, exit_code, capturable: false };
    }
    let (_, cursor_row) = term.cursor_position();
    let first_kept = term.vadjustment().map_or(0, |a| _first_kept_row(a.lower(), a.upper(), cursor_row));
    // After a resize the start is searched in every kept row (the marker is
    // unique to this run); otherwise the reading starts at the mark.
    let from = if seen.resized { first_kept } else { mark.row.max(first_kept) }.max(cursor_row - READ_ROW_CAP).max(0);
    let rows = _split_rows(&_read_text(term, from, 0, cursor_row, term.column_count()));
    let prompt = (seen.resized || from == mark.row).then_some(mark.prompt.as_str());
    let captured = _capture(&rows, prompt, marker, echo_lines, OUTPUT_LINE_CAP);
    opusdm_ipc::debug_log!(TAG, "agent: read rows {from}..={cursor_row} ({} lines), resized {}, truncated {}: {}", rows.len(), seen.resized, captured.truncated, _coords(term));
    RunResult { output: captured.text, truncated: captured.truncated, exit_code, capturable: true }
}

/// The oldest absolute row still kept, from the vertical adjustment (which
/// counts the kept rows: `upper - lower`) and the absolute cursor row. Exact
/// when the cursor is on the last screen row (the case after an output long
/// enough to drop rows); otherwise the result is lower than the real one and
/// the extra rows read back as blank lines.
fn _first_kept_row(lower: f64, upper: f64, cursor_row: i64) -> i64 {
    cursor_row + 1 - (upper - lower).round() as i64
}

/// Split the text of a range into its lines; the final newline ends the last
/// line and does not start an empty one.
fn _split_rows(text: &str) -> Vec<String> {
    text.strip_suffix('\n').unwrap_or(text).split('\n').filter(|_| !text.is_empty()).map(str::to_string).collect()
}

/// The first row that starts with `prompt` and is followed, within the echo
/// (`echo_lines` rows plus `ECHO_SLACK`), by a row holding `marker`.
fn _locate_start(rows: &[String], prompt: &str, marker: &str, echo_lines: usize) -> Option<usize> {
    (0..rows.len()).find(|&i| {
        let end = rows.len().min(i + echo_lines + ECHO_SLACK);
        rows[i].starts_with(prompt) && rows[i..end].iter().any(|r| r.contains(marker))
    })
}

/// The output of a run from `rows` (read from the start mark to the cursor):
/// after the echo, before the new prompt. `prompt` is `None` when the start
/// row is known to be lost; a start not found gives the truncated tail.
fn _capture(rows: &[String], prompt: Option<&str>, marker: &str, echo_lines: usize, cap: usize) -> Captured {
    if let Some(i) = prompt.and_then(|p| _locate_start(rows, p, marker, echo_lines)) {
        return extract_output(rows, &StartMark { row: i, text: rows[i].clone() }, marker, cap);
    }
    // Rows dropped by the scrollback (or by `clear`) read back as blank lines.
    let first = rows.iter().position(|r| !r.trim().is_empty()).unwrap_or(rows.len());
    let mut captured = extract_output(&rows[first..], &StartMark { row: rows.len(), text: NO_ROW.to_string() }, marker, cap);
    captured.truncated = true;
    captured
}

/// The helper to type in the trailer: this executable. When it was replaced
/// on disk while running (an update), `/proc` names it `<path> (deleted)`;
/// the new file at `<path>` is used then.
fn _helper_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find the terminal executable: {e}"))?;
    let exe = _strip_deleted(&exe, |p| p.is_file());
    if !exe.is_file() { return Err(format!("the terminal executable {} is gone", exe.display())); }
    Ok(exe)
}

/// `path` without the ` (deleted)` suffix of `/proc/self/exe` when the path
/// without it `exists`; `path` unchanged otherwise.
fn _strip_deleted(path: &Path, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_suffix(" (deleted)") {
        Some(base) if exists(Path::new(base)) => PathBuf::from(base),
        _ => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh pty pair (master, slave), closed when dropped.
    fn pty_pair() -> (std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
        use std::os::fd::FromRawFd;
        let (mut master, mut slave) = (0, 0);
        // SAFETY: openpty writes two new fds; the other pointers may be null.
        let rc = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) };
        assert_eq!(rc, 0, "openpty failed");
        // SAFETY: both fds were just opened and are owned by nobody else.
        unsafe { (std::os::fd::OwnedFd::from_raw_fd(master), std::os::fd::OwnedFd::from_raw_fd(slave)) }
    }

    /// Switch ICANON on the slave side on or off, as a line editor does.
    fn set_canonical(fd: &std::os::fd::OwnedFd, on: bool) {
        // SAFETY: tcgetattr / tcsetattr on a valid open fd with a local struct.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(fd.as_raw_fd(), &mut t), 0);
            if on { t.c_lflag |= libc::ICANON } else { t.c_lflag &= !libc::ICANON }
            assert_eq!(libc::tcsetattr(fd.as_raw_fd(), libc::TCSANOW, &t), 0);
        }
    }

    #[test]
    fn canonical_mode_follows_the_pty_seen_from_the_master() {
        let (master, slave) = pty_pair();
        set_canonical(&slave, true);
        assert_eq!(_is_canonical(master.as_raw_fd()), Ok(true));
        set_canonical(&slave, false);
        assert_eq!(_is_canonical(master.as_raw_fd()), Ok(false));
        set_canonical(&slave, true);
        assert_eq!(_is_canonical(master.as_raw_fd()), Ok(true));
    }

    #[test]
    fn canonical_mode_of_a_bad_fd_is_an_error() {
        assert!(_is_canonical(-1).is_err());
    }

    #[test]
    fn the_prompt_is_free_only_for_an_idle_line_editor() {
        // Shell in the foreground, clean line, line editor active.
        assert!(_prompt_free(true, false, false));
        // A program in the foreground.
        assert!(!_prompt_free(false, false, false));
        // Owner's text on the line.
        assert!(!_prompt_free(true, true, false));
        // Shell busy (loop of builtins, `read`, gap in a loop): canonical mode.
        assert!(!_prompt_free(true, false, true));
    }

    #[test]
    fn the_prompt_must_be_free_on_two_polls_in_a_row() {
        let mut watch = PromptWatch::default();
        assert!(!watch.observe(true));
        assert!(watch.observe(true));
        assert!(!watch.observe(false));
        assert!(!watch.observe(true));
        assert!(watch.observe(true));
    }

    #[test]
    fn a_run_is_abandoned_only_after_it_was_seen_busy_then_free_for_three_polls() {
        let mut watch = RunWatch::default();
        // Free before the command was seen running: the shell has not read it yet.
        for _ in 0..10 { assert_eq!(watch.poll(None, true, false), None); }
        assert_eq!(watch.poll(None, false, false), None);
        assert_eq!(watch.poll(None, true, false), None);
        assert_eq!(watch.poll(None, true, false), None);
        assert_eq!(watch.poll(None, false, false), None, "busy again resets the streak");
        assert_eq!(watch.poll(None, true, false), None);
        assert_eq!(watch.poll(None, true, false), None);
        assert_eq!(watch.poll(None, true, false), Some(RunEnd::Abandoned));
    }

    #[test]
    fn a_killed_run_never_seen_busy_ends_after_two_free_polls_from_the_kill() {
        // An open quote (PS2) or a syntax error: the prompt never looks busy.
        let mut watch = RunWatch::default();
        for _ in 0..20 { assert_eq!(watch.poll(None, true, false), None, "not killed: must not end"); }
        assert_eq!(watch.poll(None, true, true), None, "the poll right after the kill does not count");
        assert_eq!(watch.poll(None, true, true), None);
        assert_eq!(watch.poll(None, true, true), Some(RunEnd::Killed));
    }

    #[test]
    fn a_killed_run_seen_busy_ends_once_the_prompt_is_free() {
        let mut watch = RunWatch::default();
        assert_eq!(watch.poll(None, false, false), None);
        assert_eq!(watch.poll(None, false, true), None);
        assert_eq!(watch.poll(None, false, true), None, "still running after the Ctrl+C");
        assert_eq!(watch.poll(None, true, true), None);
        assert_eq!(watch.poll(None, true, true), Some(RunEnd::Killed));
    }

    #[test]
    fn the_exit_code_wins_over_everything_else() {
        let mut watch = RunWatch::default();
        assert_eq!(watch.poll(Some(0), true, false), Some(RunEnd::Done(0)));
        let mut watch = RunWatch::default();
        watch.poll(None, false, false);
        watch.poll(None, true, true);
        watch.poll(None, true, true);
        assert_eq!(watch.poll(Some(130), true, true), Some(RunEnd::Done(130)), "a done message that arrives first wins");
    }

    #[test]
    fn the_abandoned_note_ends_the_output() {
        assert_eq!(_with_note("", "n"), "n");
        assert_eq!(_with_note("^C", "n"), "^C\nn");
    }

    #[test]
    fn clear_makes_a_dirty_line_clean() {
        let mut t = InputTracker::default();
        t.on_commit("ls");
        assert!(t.dirty());
        t.clear();
        assert!(!t.dirty());
        t.on_commit("a");
        assert!(t.dirty(), "typing after the clear is tracked again");
    }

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
    fn focus_reports_leave_the_line_as_it_was() {
        let mut t = InputTracker::default();
        t.on_commit("\x1b[O");
        t.on_commit("\x1b[I");
        assert!(!t.dirty());
        t.on_commit("ls");
        t.on_commit("\x1b[O");
        t.on_commit("\x1b[I");
        assert!(t.dirty());
    }

    #[test]
    fn a_focus_report_glued_to_other_text_still_counts() {
        let mut t = InputTracker::default();
        t.on_commit("\x1b[Ix");
        assert!(t.dirty());
    }

    #[test]
    fn a_history_key_makes_it_dirty() {
        let mut t = InputTracker::default();
        t.on_commit("\x1b[A");
        assert!(t.dirty());
    }

    fn rows(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    const MARKER: &str = "--agent-done 7 ";

    #[test]
    fn an_empty_or_blank_command_is_rejected() {
        assert!(check_command("").is_err());
        assert!(check_command("  \n\t ").is_err());
        assert!(check_command("ls").is_ok());
    }

    #[test]
    fn a_normal_command_with_tabs_newlines_and_unicode_passes() {
        assert_eq!(check_command("for f in *.txt; do\n\techo \"$f è 日本\"\ndone"), Ok(()));
        assert_eq!(check_command("printf '%s\\n' ok # comment"), Ok(()));
    }

    #[test]
    fn nul_and_c0_controls_other_than_tab_and_newline_are_refused() {
        for bad in ["echo a\0b", "echo a\rrm -rf x", "sleep 1\x03", "\x1b[201~echo pwned", "echo \x07", "a\x1fb"] {
            let err = check_command(bad).unwrap_err();
            assert!(err.contains("control character"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn bidi_overrides_are_refused() {
        for bad in ["echo safe \u{202e}fr- mr", "ls \u{202a}x", "ls \u{202d}x", "ls \u{2066}x\u{2069}", "ls \u{2068}x"] {
            let err = check_command(bad).unwrap_err();
            assert!(err.contains("bidirectional"), "{bad:?}: {err}");
        }
        assert_eq!(check_command("echo \u{200f}"), Ok(()), "a plain direction mark is not an override");
    }

    #[test]
    fn del_and_c1_controls_are_refused() {
        assert!(check_command("echo \x7f").is_err());
        assert!(check_command("echo \u{80}").is_err());
        assert!(check_command("echo \u{9b}31m").is_err());
        assert!(check_command("echo \u{9f}").is_err());
        assert_eq!(check_command("echo \u{a0}"), Ok(()), "U+00A0 is not a control");
    }

    #[test]
    fn the_command_length_limit_is_inclusive() {
        let at_limit = "x".repeat(MAX_COMMAND_BYTES);
        assert_eq!(check_command(&at_limit), Ok(()));
        let over = "x".repeat(MAX_COMMAND_BYTES + 1);
        assert!(check_command(&over).unwrap_err().contains("bytes long"));
    }

    #[test]
    fn split_rows_drops_only_the_final_newline() {
        assert_eq!(_split_rows("a\nb\n"), rows(&["a", "b"]));
        assert_eq!(_split_rows("a\n\nb"), rows(&["a", "", "b"]));
        assert_eq!(_split_rows(""), Vec::<String>::new());
    }

    #[test]
    fn the_output_is_found_after_the_echo() {
        let r = rows(&["me$ { echo hi", "}; /x --agent-done 7 /s $?", "hi", "me$ "]);
        let c = _capture(&r, Some("me$"), MARKER, 2, 100);
        assert_eq!(c.text, "hi");
        assert!(!c.truncated);
    }

    #[test]
    fn a_start_row_that_moved_down_is_found() {
        let r = rows(&["junk", "me$ { echo hi", "> }; /x --agent-done 7 /s $?", "hi", "me$ "]);
        let c = _capture(&r, Some("me$"), MARKER, 2, 100);
        assert_eq!(c.text, "hi");
        assert!(!c.truncated);
    }

    #[test]
    fn a_prompt_line_without_the_marker_is_not_the_start() {
        // The new prompt matches the prompt text but has no marker after it.
        let r = rows(&["me$ { a", "> }; /x --agent-done 7 /s $?", "me$ fake", "out", "me$ "]);
        let c = _capture(&r, Some("me$"), MARKER, 2, 100);
        assert_eq!(c.text, "me$ fake\nout");
    }

    #[test]
    fn a_missing_marker_gives_the_tail_truncated() {
        let r = rows(&["me$ { echo hi", "}; /x --agent-do", "ne 7 /s $?", "hi", "me$ "]);
        let c = _capture(&r, Some("me$"), MARKER, 2, 100);
        assert!(c.truncated);
        assert!(c.text.ends_with("hi"), "{c:?}");
    }

    #[test]
    fn a_lost_start_gives_the_tail_truncated() {
        let r = rows(&["l1", "l2", "l3", "me$ "]);
        let c = _capture(&r, None, MARKER, 2, 2);
        assert_eq!(c.text, "l2\nl3");
        assert!(c.truncated);
    }

    #[test]
    fn a_lost_start_skips_the_blank_rows_the_scrollback_dropped() {
        let r = rows(&["", "", "501", "502", "me$ "]);
        let c = _capture(&r, Some("me$"), MARKER, 2, 3);
        assert_eq!(c.text, "501\n502");
        assert!(c.truncated);
    }

    #[test]
    fn the_first_kept_row_comes_from_the_rows_the_adjustment_counts() {
        // 2000 rows kept, cursor on absolute row 2503: rows 504.. are kept.
        assert_eq!(_first_kept_row(0.0, 2000.0, 2503), 504);
        // Nothing dropped yet.
        assert_eq!(_first_kept_row(0.0, 26.0, 4), -21);
    }

    #[test]
    fn a_deleted_executable_path_is_mapped_to_the_new_file() {
        let exists = |p: &Path| p == Path::new("/opt/o/bin/term");
        assert_eq!(_strip_deleted(Path::new("/opt/o/bin/term (deleted)"), exists), PathBuf::from("/opt/o/bin/term"));
        assert_eq!(_strip_deleted(Path::new("/opt/o/bin/term"), exists), PathBuf::from("/opt/o/bin/term"));
        let none = |_: &Path| false;
        assert_eq!(_strip_deleted(Path::new("/x (deleted)"), none), PathBuf::from("/x (deleted)"));
    }

    #[test]
    fn the_alternate_screen_needs_no_scrollback_and_a_cursor_above_the_mark() {
        // Normal screen with scrollback.
        assert!(!_alternate_screen_likely(0.0, 100.0, 24.0, 99, 50));
        // Normal screen right after `clear` (no scrollback, cursor below the mark).
        assert!(!_alternate_screen_likely(76.0, 100.0, 24.0, 77, 50));
        // Alternate screen: its own short buffer, cursor rows far above.
        assert!(_alternate_screen_likely(0.0, 24.0, 24.0, 23, 50));
    }

    #[test]
    fn waiters_deliver_by_id_and_forget_dropped_ones() {
        let waiters = Rc::new(Waiters::default());
        let (mut rx7, guard7) = Waiters::register(&waiters, 7);
        let (_rx8, guard8) = Waiters::register(&waiters, 8);
        assert!(waiters.deliver(7, 3));
        assert_eq!(rx7.try_recv().unwrap(), Some(3));
        drop(guard7);
        drop(guard8);
        assert!(!waiters.deliver(8, 0), "a dropped waiter must be gone");
        assert!(waiters.is_empty());
    }

    /// A future that is pending once (waking itself), so other tasks run.
    struct YieldOnce(bool);

    impl std::future::Future for YieldOnce {
        type Output = ();

        fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
            if self.0 { return std::task::Poll::Ready(()); }
            self.0 = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }

    #[test]
    fn runs_on_one_terminal_take_turns() {
        use futures::task::LocalSpawnExt;
        let state = Rc::new(TermState::default());
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut pool = futures::executor::LocalPool::new();
        for n in 0..2 {
            let (state, log) = (state.clone(), log.clone());
            pool.spawner()
                .spawn_local(async move {
                    let _turn = state.run_lock.lock().await;
                    log.borrow_mut().push(format!("start {n}"));
                    YieldOnce(false).await;
                    log.borrow_mut().push(format!("end {n}"));
                })
                .unwrap();
        }
        pool.run_until_stalled();
        assert_eq!(*log.borrow(), ["start 0", "end 0", "start 1", "end 1"]);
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
