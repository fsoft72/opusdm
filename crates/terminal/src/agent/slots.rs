//! The terminals of one agent session, as the agent sees them: every ACP
//! `terminal/create` gets an id and a slot here, and the later
//! `terminal/output`, `wait_for_exit`, `kill` and `release` requests are
//! answered from that slot.
//!
//! Pure state, no GTK: the session controller (`agent::session`) keeps the
//! GTK parts (the target terminal, the task running `Bridge::run`) in the
//! slot's `data` and acts on what these methods return (abort the task,
//! send Ctrl+C).
//!
//! Life of a slot: `Queued` (created, waiting for its turn on the
//! terminal), `Waiting` (the prompt of the terminal is not free), `Typed`
//! (the command was typed and runs), `Ended` (its end was seen, the screen
//! is being read: the prompt is the owner's again), then finished with the
//! `RunResult` or the error of the bridge. `release` forgets it.

use crate::agent::client::TerminalOutput;
use crate::agent::exec::RunResult;
use std::collections::HashMap;

/// Output text of a command run by a full screen program (alternate screen).
pub const NOT_CAPTURABLE_TEXT: &str = "[output not capturable: full screen program]";

/// Error of a command killed before it was typed.
pub const KILLED_BEFORE_RUN: &str = "the command was killed before it ran (it was still waiting for the prompt of the terminal)";

/// Log tag of this module.
const TAG: &str = "opusdm-terminal";

/// Where the exit code (or error) of a `wait_for_exit` goes.
pub type ExitReply = async_channel::Sender<Result<i32, String>>;

/// Where a command is, before it finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Created, waiting for its turn on the terminal.
    Queued,
    /// The prompt of the terminal is not free (the owner is typing, a
    /// program runs).
    Waiting,
    /// Typed into the terminal; it runs.
    Typed,
    /// It ended; the result is being read. Never interrupted from here on:
    /// a Ctrl+C would reach the owner's prompt.
    Ended,
}

/// What the caller must do to stop a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillAction {
    /// Nothing: it already finished.
    Nothing,
    /// Drop the task: the command was never typed, nothing reached the
    /// terminal.
    Abort,
    /// Send Ctrl+C to the terminal: the command was typed and runs.
    Interrupt,
}

/// One terminal of the agent.
struct Slot<T> {
    /// The command line, as typed.
    command: String,
    phase: Phase,
    /// The result once finished.
    outcome: Option<Result<RunResult, String>>,
    /// Ctrl+C was already sent for it (by a kill or a release): never twice.
    interrupted: bool,
    /// `wait_for_exit` requests waiting for the end.
    waiters: Vec<ExitReply>,
    /// The caller's data (the GTK side keeps its task and terminal here).
    data: T,
}

impl<T> Slot<T> {
    /// What stopping this slot needs: nothing once it ended or was already
    /// interrupted, Ctrl+C while it runs, dropping the task before it was
    /// typed.
    fn kill_action(&self) -> KillAction {
        if self.outcome.is_some() { return KillAction::Nothing; }
        match self.phase {
            Phase::Ended => KillAction::Nothing,
            Phase::Typed if self.interrupted => KillAction::Nothing,
            Phase::Typed => KillAction::Interrupt,
            Phase::Queued | Phase::Waiting => KillAction::Abort,
        }
    }

    /// Answer every waiter with `answer`.
    fn answer_waiters(&mut self, id: u64, answer: &Result<i32, String>) {
        for waiter in self.waiters.drain(..) {
            if waiter.try_send(answer.clone()).is_err() { opusdm_ipc::err_log!(TAG, "agent: the wait_for_exit of terminal {id} was gone when it ended"); }
        }
    }
}

/// Applies the `output_byte_limit` of `terminal/create` to `out`: when the
/// text is longer than `limit` bytes only its tail is kept, cut on a char
/// boundary (so possibly a little under the limit), and `truncated` is set.
/// No limit, or a text within it, leaves `out` as it is.
pub fn limit_output(mut out: TerminalOutput, limit: Option<u64>) -> TerminalOutput {
    let Some(limit) = limit else { return out };
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    if out.output.len() <= limit { return out; }
    let mut start = out.output.len() - limit;
    while !out.output.is_char_boundary(start) {
        start += 1;
    }
    out.output = out.output.split_off(start);
    out.truncated = true;
    out
}

/// The exit code (or error) a `wait_for_exit` gets for `outcome`.
fn _exit_answer(outcome: &Result<RunResult, String>) -> Result<i32, String> {
    outcome.as_ref().map(|r| r.exit_code).map_err(Clone::clone)
}

/// The terminals of one agent session, by id.
pub struct Slots<T> {
    /// Id of the next slot. Never reset, so an id is never reused, even
    /// across sessions (a late result of a forgotten slot cannot land in a
    /// new one).
    next_id: u64,
    slots: HashMap<u64, Slot<T>>,
}

impl<T> Default for Slots<T> {
    /// No slot; the first id is 1.
    fn default() -> Self {
        Self { next_id: 1, slots: HashMap::new() }
    }
}

impl<T> Slots<T> {
    /// Add a slot for `command` in the `Queued` phase and return its id.
    pub fn create(&mut self, command: &str, data: T) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.slots.insert(id, Slot { command: command.to_string(), phase: Phase::Queued, outcome: None, interrupted: false, waiters: Vec::new(), data });
        id
    }

    /// The caller's data of slot `id`.
    pub fn data_mut(&mut self, id: u64) -> Option<&mut T> {
        self.slots.get_mut(&id).map(|s| &mut s.data)
    }

    /// The command of slot `id`.
    pub fn command(&self, id: u64) -> Option<&str> {
        self.slots.get(&id).map(|s| s.command.as_str())
    }

    /// Move slot `id` to `phase`. False when it is unknown or finished.
    pub fn set_phase(&mut self, id: u64, phase: Phase) -> bool {
        match self.slots.get_mut(&id) {
            Some(slot) if slot.outcome.is_none() => {
                slot.phase = phase;
                true
            }
            _ => false,
        }
    }

    /// Record the end of slot `id` and answer its waiters. False when the
    /// slot is unknown (released) or already finished (killed before it
    /// ran): the result is then not used.
    pub fn finish(&mut self, id: u64, result: Result<RunResult, String>) -> bool {
        let Some(slot) = self.slots.get_mut(&id) else { return false };
        if slot.outcome.is_some() { return false; }
        slot.answer_waiters(id, &_exit_answer(&result));
        slot.outcome = Some(result);
        true
    }

    /// Serve `wait_for_exit` of slot `id`: answered at once when it
    /// finished, else when it finishes. An unknown id is answered with an
    /// error.
    pub fn wait(&mut self, id: u64, reply: ExitReply) {
        let answer = match self.slots.get_mut(&id) {
            None => Err(_unknown(id)),
            Some(slot) => match &slot.outcome {
                Some(outcome) => _exit_answer(outcome),
                None => {
                    slot.waiters.push(reply);
                    return;
                }
            },
        };
        if reply.try_send(answer).is_err() { opusdm_ipc::err_log!(TAG, "agent: the wait_for_exit of terminal {id} was gone before its answer"); }
    }

    /// Serve `terminal/output` of slot `id`. Before the end: no output yet,
    /// not truncated, no exit code (the agent is expected to call
    /// `wait_for_exit` first: the text is read from the screen only once
    /// the command ended). After the end: the captured text, its truncated
    /// flag and the exit code; `NOT_CAPTURABLE_TEXT` when a full screen
    /// program hid it. The error of a failed command; an error for an
    /// unknown id.
    pub fn output(&self, id: u64) -> Result<TerminalOutput, String> {
        let slot = self.slots.get(&id).ok_or_else(|| _unknown(id))?;
        let Some(outcome) = &slot.outcome else { return Ok(TerminalOutput { output: String::new(), truncated: false, exit_code: None }) };
        let result = outcome.as_ref().map_err(Clone::clone)?;
        let output = if result.capturable { result.output.clone() } else { NOT_CAPTURABLE_TEXT.to_string() };
        Ok(TerminalOutput { output, truncated: result.truncated, exit_code: Some(result.exit_code) })
    }

    /// Serve `terminal/kill` of slot `id`. A command still waiting for its
    /// turn or the prompt ends at once with `KILLED_BEFORE_RUN` (the caller
    /// drops its task); a typed one is interrupted once (the caller sends
    /// Ctrl+C) and ends with its exit code as usual; an ended or already
    /// interrupted one needs nothing.
    pub fn kill(&mut self, id: u64) -> Result<KillAction, String> {
        let slot = self.slots.get_mut(&id).ok_or_else(|| _unknown(id))?;
        let action = slot.kill_action();
        if action == KillAction::Interrupt { slot.interrupted = true; }
        if action == KillAction::Abort {
            let outcome = Err(KILLED_BEFORE_RUN.to_string());
            slot.answer_waiters(id, &_exit_answer(&outcome));
            slot.outcome = Some(outcome);
        }
        Ok(action)
    }

    /// Serve `terminal/release` of slot `id`: forget it and return its data
    /// and what stopping it needs (ACP: a release kills a command that
    /// still runs). Waiters get an error.
    pub fn release(&mut self, id: u64) -> Result<(T, KillAction), String> {
        let mut slot = self.slots.remove(&id).ok_or_else(|| _unknown(id))?;
        let action = slot.kill_action();
        slot.answer_waiters(id, &Err(format!("terminal {id} was released")));
        Ok((slot.data, action))
    }

    /// Forget every slot (the session ended or was replaced), answering
    /// their waiters with `reason`. Returns each id with its data and what
    /// stopping it needs.
    pub fn drain(&mut self, reason: &str) -> Vec<(u64, T, KillAction)> {
        let mut ids: Vec<u64> = self.slots.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .filter_map(|id| {
                let mut slot = self.slots.remove(&id)?;
                let action = slot.kill_action();
                slot.answer_waiters(id, &Err(reason.to_string()));
                Some((id, slot.data, action))
            })
            .collect()
    }

    /// Number of slots waiting for a free prompt.
    pub fn waiting_count(&self) -> usize {
        self.slots.values().filter(|s| s.outcome.is_none() && s.phase == Phase::Waiting).count()
    }

    /// Number of slots.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// True when there is no slot.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// Error for an id the session does not know.
fn _unknown(id: u64) -> String {
    format!("unknown terminal id {id} (never created, or released)")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A finished run.
    fn result(output: &str, exit_code: i32) -> RunResult {
        RunResult { output: output.to_string(), truncated: false, exit_code, capturable: true }
    }

    /// A `wait_for_exit` reply channel.
    fn waiter() -> (ExitReply, async_channel::Receiver<Result<i32, String>>) {
        async_channel::bounded(1)
    }

    /// A finished output with `text`, for the limit tests.
    fn _out(text: &str) -> TerminalOutput {
        TerminalOutput { output: text.into(), truncated: false, exit_code: Some(0) }
    }

    #[test]
    fn no_output_limit_keeps_everything() {
        assert_eq!(limit_output(_out("abcdef"), None), _out("abcdef"));
    }

    #[test]
    fn an_output_limit_smaller_than_the_output_keeps_the_tail() {
        assert_eq!(limit_output(_out("abcdef"), Some(2)), TerminalOutput { output: "ef".into(), truncated: true, exit_code: Some(0) });
        assert_eq!(limit_output(_out("abcdef"), Some(0)), TerminalOutput { output: String::new(), truncated: true, exit_code: Some(0) });
    }

    #[test]
    fn an_output_exactly_at_the_limit_is_not_truncated() {
        assert_eq!(limit_output(_out("abcdef"), Some(6)), _out("abcdef"));
        assert_eq!(limit_output(_out(""), Some(0)), _out(""));
    }

    #[test]
    fn an_output_limit_on_a_multibyte_char_cuts_on_a_boundary() {
        // U+00E8 is 2 bytes in UTF-8: a cut inside it moves forward to the next char.
        let out = limit_output(_out("ab\u{e8}"), Some(1));
        assert_eq!(out, TerminalOutput { output: String::new(), truncated: true, exit_code: Some(0) });
        let out = limit_output(_out("a\u{e8}z"), Some(2));
        assert_eq!(out, TerminalOutput { output: "z".into(), truncated: true, exit_code: Some(0) });
        let out = limit_output(_out("a\u{e8}z"), Some(3));
        assert_eq!(out, TerminalOutput { output: "\u{e8}z".into(), truncated: true, exit_code: Some(0) });
    }

    #[test]
    fn an_output_limit_keeps_an_earlier_truncated_flag() {
        let out = TerminalOutput { output: "tail".into(), truncated: true, exit_code: Some(1) };
        assert_eq!(limit_output(out.clone(), Some(10)), out);
    }

    #[test]
    fn ids_start_at_one_and_are_never_reused() {
        let mut slots = Slots::default();
        assert_eq!(slots.create("a", ()), 1);
        assert_eq!(slots.create("b", ()), 2);
        slots.release(2).unwrap();
        slots.drain("gone");
        assert_eq!(slots.create("c", ()), 3);
        assert_eq!(slots.command(3), Some("c"));
    }

    #[test]
    fn output_before_the_end_is_empty_with_no_exit_code() {
        let mut slots = Slots::default();
        let id = slots.create("sleep 5", ());
        assert!(slots.set_phase(id, Phase::Typed));
        assert_eq!(slots.output(id), Ok(TerminalOutput { output: String::new(), truncated: false, exit_code: None }));
    }

    #[test]
    fn wait_resolves_when_the_command_finishes_then_output_has_the_text() {
        let mut slots = Slots::default();
        let id = slots.create("echo hi", ());
        let (tx, rx) = waiter();
        slots.wait(id, tx);
        assert!(rx.try_recv().is_err(), "no answer before the end");
        assert!(slots.finish(id, Ok(result("hi", 0))));
        assert_eq!(rx.try_recv(), Ok(Ok(0)));
        assert_eq!(slots.output(id), Ok(TerminalOutput { output: "hi".into(), truncated: false, exit_code: Some(0) }));
        let (tx, rx) = waiter();
        slots.wait(id, tx);
        assert_eq!(rx.try_recv(), Ok(Ok(0)), "a wait after the end is answered at once");
    }

    #[test]
    fn a_truncated_or_hidden_output_says_so() {
        let mut slots = Slots::default();
        let id = slots.create("seq 1 9999", ());
        slots.finish(id, Ok(RunResult { output: "tail".into(), truncated: true, exit_code: 0, capturable: true }));
        assert_eq!(slots.output(id).unwrap(), TerminalOutput { output: "tail".into(), truncated: true, exit_code: Some(0) });
        let id = slots.create("less x", ());
        slots.finish(id, Ok(RunResult { output: String::new(), truncated: false, exit_code: 0, capturable: false }));
        assert_eq!(slots.output(id).unwrap().output, NOT_CAPTURABLE_TEXT);
    }

    #[test]
    fn a_bridge_error_reaches_wait_and_output() {
        let mut slots = Slots::default();
        let id = slots.create("ls", ());
        let (tx, rx) = waiter();
        slots.wait(id, tx);
        slots.finish(id, Err("the terminal was closed".into()));
        assert_eq!(rx.try_recv(), Ok(Err("the terminal was closed".into())));
        assert_eq!(slots.output(id), Err("the terminal was closed".into()));
    }

    #[test]
    fn unknown_ids_are_errors_everywhere() {
        let mut slots: Slots<()> = Slots::default();
        assert!(slots.output(9).is_err());
        assert!(slots.kill(9).is_err());
        assert!(slots.release(9).is_err());
        assert!(!slots.finish(9, Ok(result("", 0))));
        assert!(!slots.set_phase(9, Phase::Typed));
        let (tx, rx) = waiter();
        slots.wait(9, tx);
        assert!(matches!(rx.try_recv(), Ok(Err(m)) if m.contains("unknown terminal id 9")));
    }

    #[test]
    fn kill_interrupts_only_a_typed_running_command() {
        let mut slots = Slots::default();
        let id = slots.create("sleep 30", ());
        slots.set_phase(id, Phase::Typed);
        assert_eq!(slots.kill(id), Ok(KillAction::Interrupt));
        assert_eq!(slots.output(id).unwrap().exit_code, None, "still running until its exit code arrives");
        slots.finish(id, Ok(result("^C", 130)));
        assert_eq!(slots.kill(id), Ok(KillAction::Nothing), "a finished command is not interrupted again");
    }

    #[test]
    fn kill_before_the_command_was_typed_aborts_it_and_never_sends_ctrl_c() {
        for phase in [Phase::Queued, Phase::Waiting] {
            let mut slots = Slots::default();
            let id = slots.create("ls", ());
            slots.set_phase(id, phase);
            let (tx, rx) = waiter();
            slots.wait(id, tx);
            assert_eq!(slots.kill(id), Ok(KillAction::Abort), "{phase:?}");
            assert_eq!(rx.try_recv(), Ok(Err(KILLED_BEFORE_RUN.to_string())));
            assert!(!slots.finish(id, Ok(result("late", 0))), "a late result is not used");
            assert_eq!(slots.output(id), Err(KILLED_BEFORE_RUN.to_string()));
        }
    }

    #[test]
    fn kill_after_the_end_was_seen_sends_nothing() {
        let mut slots = Slots::default();
        let id = slots.create("echo hi", ());
        slots.set_phase(id, Phase::Typed);
        slots.set_phase(id, Phase::Ended);
        assert_eq!(slots.kill(id), Ok(KillAction::Nothing));
        assert_eq!(slots.release(id), Ok(((), KillAction::Nothing)), "release of an ended slot sends nothing");
    }

    #[test]
    fn kill_twice_sends_one_ctrl_c() {
        let mut slots = Slots::default();
        let id = slots.create("sleep 30", ());
        slots.set_phase(id, Phase::Typed);
        assert_eq!(slots.kill(id), Ok(KillAction::Interrupt));
        assert_eq!(slots.kill(id), Ok(KillAction::Nothing));
    }

    #[test]
    fn kill_then_release_sends_one_ctrl_c() {
        let mut slots = Slots::default();
        let id = slots.create("sleep 30", ());
        slots.set_phase(id, Phase::Typed);
        assert_eq!(slots.kill(id), Ok(KillAction::Interrupt));
        assert_eq!(slots.release(id), Ok(((), KillAction::Nothing)));
    }

    #[test]
    fn release_forgets_the_slot_and_says_how_to_stop_it() {
        let mut slots = Slots::default();
        let queued = slots.create("a", "q");
        let typed = slots.create("b", "t");
        slots.set_phase(typed, Phase::Typed);
        let done = slots.create("c", "d");
        slots.finish(done, Ok(result("", 0)));
        let (tx, rx) = waiter();
        slots.wait(typed, tx);
        assert_eq!(slots.release(queued), Ok(("q", KillAction::Abort)));
        assert_eq!(slots.release(typed), Ok(("t", KillAction::Interrupt)));
        assert!(matches!(rx.try_recv(), Ok(Err(m)) if m.contains("released")));
        assert_eq!(slots.release(done), Ok(("d", KillAction::Nothing)));
        assert!(slots.is_empty());
        assert!(slots.output(typed).is_err());
    }

    #[test]
    fn drain_forgets_every_slot_and_answers_the_waiters() {
        let mut slots = Slots::default();
        let a = slots.create("a", 1);
        let b = slots.create("b", 2);
        slots.set_phase(b, Phase::Typed);
        let (tx, rx) = waiter();
        slots.wait(a, tx);
        assert_eq!(slots.drain("the agent disconnected"), vec![(a, 1, KillAction::Abort), (b, 2, KillAction::Interrupt)]);
        assert_eq!(rx.try_recv(), Ok(Err("the agent disconnected".into())));
        assert_eq!(slots.len(), 0);
    }

    #[test]
    fn only_unfinished_slots_in_the_waiting_phase_count_as_waiting() {
        let mut slots = Slots::default();
        let a = slots.create("a", ());
        let b = slots.create("b", ());
        assert_eq!(slots.waiting_count(), 0);
        slots.set_phase(a, Phase::Waiting);
        slots.set_phase(b, Phase::Waiting);
        assert_eq!(slots.waiting_count(), 2);
        slots.set_phase(a, Phase::Typed);
        slots.finish(b, Err("closed".into()));
        assert_eq!(slots.waiting_count(), 0);
        assert!(!slots.set_phase(b, Phase::Waiting), "a finished slot keeps its phase");
    }
}
