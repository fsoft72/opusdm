//! The edit / apply / confirm / revert state machine behind the Screens
//! window. No GTK here: the window runs the confirmation timer and calls
//! `confirm` or `revert`.

use std::path::Path;

use crate::backend::{Applied, ScreenBackend};
use crate::parse::Parsed;
use crate::{store, Layout, Monitor, ScreenError};

/// Where the session is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Nothing is waiting for an answer.
    Idle,
    /// A layout was applied and the user has not said yet whether to keep it.
    Pending,
}

/// Monitors being edited: what is set now (committed), what the user is
/// building (edited) and, after Apply, the layout to go back to.
pub struct Session<B: ScreenBackend> {
    backend: B,
    monitors: Vec<Monitor>,
    committed: Layout,
    edited: Layout,
    previous: Option<Layout>,
    state: State,
}

impl<B: ScreenBackend> Session<B> {
    /// Start a session on what the system has now.
    pub fn open(backend: B) -> Result<Self, ScreenError> {
        let parsed = backend.query()?;
        Ok(Self::from_parsed(backend, parsed))
    }

    /// Start a session on `parsed`, a query of `backend` made elsewhere
    /// (on a worker thread).
    pub fn from_parsed(backend: B, parsed: Parsed) -> Self {
        Self { backend, monitors: parsed.monitors, committed: parsed.layout.clone(), edited: parsed.layout, previous: None, state: State::Idle }
    }

    /// The backend, for running its calls on another thread with the
    /// two-step methods (`start_apply` / `finish_apply` and the like).
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// The connected monitors.
    pub fn monitors(&self) -> &[Monitor] {
        &self.monitors
    }

    /// The layout the system has (the last one confirmed or found at start).
    pub fn committed(&self) -> &Layout {
        &self.committed
    }

    /// The layout being built in the window.
    pub fn edited(&self) -> &Layout {
        &self.edited
    }

    /// Whether an applied layout waits for an answer.
    pub fn state(&self) -> State {
        self.state
    }

    /// Whether the edited layout differs from the one in use.
    pub fn is_dirty(&self) -> bool {
        self.edited != self.committed
    }

    /// Replace the layout being built.
    pub fn edit(&mut self, layout: Layout) {
        self.edited = layout;
    }

    /// Throw the edits away.
    pub fn reset(&mut self) {
        self.edited = self.committed.clone();
    }

    /// Apply the edited layout. On success it waits for `confirm` or
    /// `revert`; on failure nothing changed on the session.
    pub fn apply(&mut self) -> Result<(), ScreenError> {
        let layout = self.start_apply()?;
        let result = self.backend.apply_reporting(&layout);
        self.finish_apply_reporting(result).map(drop)
    }

    /// First step of `apply`: check and place the edited layout and return
    /// it, for the caller to hand to the backend. The session changes state
    /// only in `finish_apply`.
    pub fn start_apply(&mut self) -> Result<Layout, ScreenError> {
        if self.state == State::Pending { return Err(ScreenError::Session("a layout is waiting for an answer".to_string())); }
        let layout = self.edited.shifted_to_origin();
        layout.validate(&self.monitors)?;
        self.edited = layout.clone();
        Ok(layout)
    }

    /// Second step of `apply`, with what the backend said about the layout
    /// of `start_apply`: on success it waits for `confirm` or `revert`.
    pub fn finish_apply(&mut self, result: Result<(), ScreenError>) -> Result<(), ScreenError> {
        self.finish_apply_reporting(result.map(|()| Applied::default())).map(drop)
    }

    /// `finish_apply` for a backend that may adjust the layout. An adjusted
    /// apply took effect: it waits for `confirm` or `revert` too, the
    /// layout to go back to is the one before the apply, and when the
    /// backend read the system again (`actual`) the monitors, the committed
    /// and the edited layouts are what it found. Returns the warning.
    pub fn finish_apply_reporting(&mut self, result: Result<Applied, ScreenError>) -> Result<Option<String>, ScreenError> {
        let applied = result?;
        let now = match applied.actual {
            Some(parsed) => {
                self.monitors = parsed.monitors;
                self.edited = parsed.layout.clone();
                parsed.layout
            }
            None => self.edited.clone(),
        };
        self.previous = Some(std::mem::replace(&mut self.committed, now));
        self.state = State::Pending;
        Ok(applied.warning)
    }

    /// Keep the applied layout. With `profiles` it is also saved for these
    /// monitors; a failed save is returned but the layout stays kept.
    pub fn confirm(&mut self, profiles: Option<&Path>) -> Result<(), ScreenError> {
        if self.state != State::Pending { return Ok(()); }
        self.previous = None;
        self.state = State::Idle;
        match profiles {
            Some(path) => store::remember(path, &self.monitors, self.committed.clone()),
            None => Ok(()),
        }
    }

    /// Put the previous layout back (the user said no, or did not answer). If
    /// that fails the applied layout stays and the error says so.
    pub fn revert(&mut self) -> Result<(), ScreenError> {
        let Some(previous) = self.revert_target() else { return Ok(()) };
        let result = self.backend.apply_reporting(&previous);
        self.finish_revert_reporting(result)
    }

    /// The layout a revert puts back, or `None` when nothing waits for an
    /// answer.
    pub fn revert_target(&self) -> Option<Layout> {
        self.previous.clone()
    }

    /// Second step of `revert`, with what the backend said about the layout
    /// of `revert_target`. If it failed the applied layout stays.
    pub fn finish_revert(&mut self, result: Result<(), ScreenError>) -> Result<(), ScreenError> {
        self.finish_revert_reporting(result.map(|()| Applied::default()))
    }

    /// `finish_revert` for a backend that may adjust the layout: what it
    /// read back (`actual`) is the committed layout, else the previous one.
    pub fn finish_revert_reporting(&mut self, result: Result<Applied, ScreenError>) -> Result<(), ScreenError> {
        let applied = result?;
        let Some(previous) = self.previous.take() else { return Ok(()) };
        let now = match applied.actual {
            Some(parsed) => {
                self.monitors = parsed.monitors;
                parsed.layout
            }
            None => previous,
        };
        self.committed = now.clone();
        self.edited = now;
        self.state = State::Idle;
        Ok(())
    }

    /// Read the system again (a monitor was plugged in or removed). Edits
    /// are dropped. Not allowed while a layout waits for an answer.
    pub fn refresh(&mut self) -> Result<(), ScreenError> {
        self.start_refresh()?;
        let parsed = self.backend.query()?;
        self.finish_refresh(parsed);
        Ok(())
    }

    /// First step of `refresh`: whether the system may be read again now.
    pub fn start_refresh(&self) -> Result<(), ScreenError> {
        if self.state == State::Pending { return Err(ScreenError::Session("a layout is waiting for an answer".to_string())); }
        Ok(())
    }

    /// Second step of `refresh`, with a new query of the backend.
    pub fn finish_refresh(&mut self, parsed: Parsed) {
        self.monitors = parsed.monitors;
        self.committed = parsed.layout.clone();
        self.edited = parsed.layout;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{two_monitor_system, FakeBackend};
    use crate::modes;

    fn session() -> Session<FakeBackend> {
        Session::open(FakeBackend::new(two_monitor_system())).unwrap()
    }

    /// A backend that adjusts every layout it is given: it sets the layout
    /// with the first monitor moved to the right and says so.
    struct AdjustingBackend(FakeBackend);

    impl AdjustingBackend {
        /// `layout` as the adjusting backend really sets it.
        fn adjusted(layout: &Layout) -> Layout {
            let mut actual = layout.clone();
            if let Some(m) = actual.monitors.first_mut() { m.pos.0 += 7; }
            actual
        }
    }

    impl ScreenBackend for AdjustingBackend {
        fn query(&self) -> Result<Parsed, ScreenError> {
            self.0.query()
        }

        fn apply(&self, layout: &Layout) -> Result<(), ScreenError> {
            self.0.apply(layout)
        }

        fn apply_reporting(&self, layout: &Layout) -> Result<Applied, ScreenError> {
            let actual = Self::adjusted(layout);
            self.0.apply(&actual)?;
            let parsed = Parsed { monitors: self.0.query()?.monitors, layout: actual };
            Ok(Applied { warning: Some("adjusted".to_string()), actual: Some(parsed) })
        }
    }

    #[test]
    fn an_adjusted_apply_waits_for_an_answer_and_reverts_to_the_layout_before() {
        let mut s = Session::open(AdjustingBackend(FakeBackend::new(two_monitor_system()))).unwrap();
        let old = s.committed().clone();
        let mirrored = modes::mirror(s.monitors(), &old).unwrap();
        s.edit(mirrored.clone());
        let layout = s.start_apply().unwrap();
        let result = s.backend().apply_reporting(&layout);
        assert_eq!(s.finish_apply_reporting(result).unwrap(), Some("adjusted".to_string()));
        assert_eq!(s.state(), State::Pending);
        assert_eq!(s.revert_target(), Some(old.clone()), "the way back is the layout before the apply");
        assert_eq!(s.committed(), &AdjustingBackend::adjusted(&layout), "the model shows what the screen has");
        assert_eq!(s.edited(), s.committed());
        assert!(s.apply().is_err(), "a second apply waits for the answer");
        s.revert().unwrap();
        assert_eq!(s.state(), State::Idle);
        assert_eq!(s.committed().monitors.len(), old.monitors.len());
    }

    #[test]
    fn an_adjusted_apply_can_be_kept() {
        let mut s = Session::open(AdjustingBackend(FakeBackend::new(two_monitor_system()))).unwrap();
        s.edit(modes::mirror(s.monitors(), s.committed()).unwrap());
        s.apply().unwrap();
        let kept = s.committed().clone();
        s.confirm(None).unwrap();
        assert_eq!((s.state(), s.committed()), (State::Idle, &kept));
    }

    #[test]
    fn opens_on_the_layout_of_the_system() {
        let s = session();
        assert_eq!(s.monitors().len(), 2);
        assert_eq!(s.edited(), s.committed());
        assert!(!s.is_dirty());
        assert_eq!(s.state(), State::Idle);
    }

    #[test]
    fn apply_then_confirm_keeps_the_layout() {
        let mut s = session();
        let mirrored = modes::mirror(s.monitors(), s.committed()).unwrap();
        s.edit(mirrored.clone());
        assert!(s.is_dirty());
        s.apply().unwrap();
        assert_eq!(s.state(), State::Pending);
        s.confirm(None).unwrap();
        assert_eq!(s.state(), State::Idle);
        assert_eq!(s.committed(), &mirrored);
        assert!(!s.is_dirty());
        assert_eq!(s.revert(), Ok(()), "nothing to go back to after confirm");
    }

    #[test]
    fn apply_then_revert_puts_the_old_layout_back() {
        let mut s = session();
        let old = s.committed().clone();
        s.edit(modes::mirror(s.monitors(), &old).unwrap());
        s.apply().unwrap();
        s.revert().unwrap();
        assert_eq!(s.state(), State::Idle);
        assert_eq!(s.committed(), &old);
        assert_eq!(s.edited(), &old);
    }

    #[test]
    fn a_failed_revert_is_reported_and_keeps_the_state() {
        let mut s = session();
        s.edit(modes::mirror(s.monitors(), s.committed()).unwrap());
        s.apply().unwrap();
        s.backend.set_failing(true);
        assert!(s.revert().is_err());
        assert_eq!(s.state(), State::Pending);
    }

    #[test]
    fn a_failed_apply_changes_nothing() {
        let mut s = session();
        let old = s.committed().clone();
        s.edit(modes::mirror(s.monitors(), &old).unwrap());
        s.backend.set_failing(true);
        assert!(s.apply().is_err());
        assert_eq!(s.state(), State::Idle);
        assert_eq!(s.committed(), &old);
    }

    #[test]
    fn an_invalid_layout_is_not_sent_to_the_backend() {
        let mut s = session();
        let mut bad = s.committed().clone();
        bad.monitors.iter_mut().for_each(|m| m.enabled = false);
        s.edit(bad);
        assert!(matches!(s.apply(), Err(ScreenError::Invalid(_))));
        assert!(s.backend.applied().is_empty());
    }

    #[test]
    fn a_second_apply_waits_for_the_first_answer() {
        let mut s = session();
        s.edit(modes::mirror(s.monitors(), s.committed()).unwrap());
        s.apply().unwrap();
        assert!(s.apply().is_err());
        assert!(s.refresh().is_err());
    }

    #[test]
    fn apply_moves_the_layout_to_the_origin() {
        let mut s = session();
        let mut moved = s.committed().clone();
        moved.monitors.iter_mut().for_each(|m| m.pos.0 -= 500);
        s.edit(moved);
        s.apply().unwrap();
        assert_eq!(s.committed().monitors[0].pos, (0, 0));
        assert_eq!(s.committed().monitors[1].pos, (2560, 0));
    }

    #[test]
    fn a_two_step_apply_waits_for_the_backend_result() {
        let mut s = session();
        let old = s.committed().clone();
        s.edit(modes::mirror(s.monitors(), &old).unwrap());
        let layout = s.start_apply().unwrap();
        assert_eq!(s.state(), State::Idle, "nothing is pending before the backend answered");
        assert!(s.finish_apply(Err(ScreenError::Session("no".into()))).is_err());
        assert_eq!(s.state(), State::Idle);
        assert_eq!(s.committed(), &old);
        s.start_apply().unwrap();
        s.finish_apply(Ok(())).unwrap();
        assert_eq!(s.state(), State::Pending);
        assert_eq!(s.committed(), &layout);
        assert_eq!(s.revert_target(), Some(old.clone()));
        assert!(s.finish_revert(Err(ScreenError::Session("no".into()))).is_err());
        assert_eq!(s.state(), State::Pending);
        s.finish_revert(Ok(())).unwrap();
        assert_eq!(s.state(), State::Idle);
        assert_eq!(s.committed(), &old);
        assert_eq!(s.revert_target(), None);
    }

    #[test]
    fn a_two_step_refresh_is_refused_while_pending() {
        let mut s = session();
        assert!(s.start_refresh().is_ok());
        s.edit(modes::mirror(s.monitors(), s.committed()).unwrap());
        s.apply().unwrap();
        assert!(s.start_refresh().is_err());
        s.confirm(None).unwrap();
        let mut one = two_monitor_system();
        one.monitors.truncate(1);
        one.layout.monitors.truncate(1);
        s.finish_refresh(one);
        assert_eq!(s.monitors().len(), 1);
        assert!(!s.is_dirty());
    }

    #[test]
    fn reset_drops_the_edits() {
        let mut s = session();
        s.edit(modes::mirror(s.monitors(), s.committed()).unwrap());
        s.reset();
        assert!(!s.is_dirty());
    }

    #[test]
    fn confirm_can_save_a_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("screens.json");
        let mut s = session();
        let mirrored = modes::mirror(s.monitors(), s.committed()).unwrap();
        s.edit(mirrored.clone());
        s.apply().unwrap();
        s.confirm(Some(&path)).unwrap();
        assert_eq!(store::load_from(&path).unwrap().find(s.monitors()), Some(mirrored));
    }

    #[test]
    fn refresh_reads_a_new_set_of_monitors() {
        let mut s = session();
        let mut one = two_monitor_system();
        one.monitors.truncate(1);
        one.layout.monitors.truncate(1);
        s.backend.set_state(one);
        s.refresh().unwrap();
        assert_eq!(s.monitors().len(), 1);
        assert_eq!(s.committed().monitors.len(), 1);
    }
}
