//! State machine of the drop-down window, without GTK: what to do on a hotkey
//! press, a focus loss, a hide request and the end of a slide. All times are
//! milliseconds of a monotonic clock given by the caller.

/// Time the window must stay without focus before the loss counts. The
/// controller waits this long, then calls [`Machine::focus_lost`].
// Used once the window hides on focus loss (next step of the plan).
#[allow(dead_code)]
pub const FOCUS_LOSS_DELAY_MS: u64 = 150;

/// A toggle closer than this to a focus loss hide does nothing. On X11 the
/// grab of the hotkey can take the focus away for a moment, so the hide starts
/// just before the toggle of the same key press: the user pressed to hide.
pub const FOCUS_TOGGLE_GRACE_MS: u64 = 400;

/// A toggle closer than this to the previous request is the repeat of a held
/// key and is ignored.
pub const TOGGLE_REPEAT_MS: u64 = 100;

/// Where the window is: a new [`Machine`] is `Hidden`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Not mapped.
    Hidden,
    /// Sliding down.
    Showing,
    /// Completely down.
    Shown,
    /// Sliding up, still mapped.
    Hiding,
}

/// What the controller must do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Nothing.
    None,
    /// Map the window if needed and slide it down from where it is.
    SlideDown,
    /// Move the mapped window to the current virtual desktop, then as
    /// [`Effect::SlideDown`].
    BringHere,
    /// Slide the window up from where it is.
    SlideUp,
    /// Unmap the window: it is completely up.
    Unmap,
}

/// Decides what the drop-down window does; it only tracks the phase and the
/// times, the caller carries out every returned [`Effect`].
pub struct Machine {
    phase: Phase,
    /// Time of the last toggle, ignored ones included.
    last_toggle_ms: Option<u64>,
    /// Time of the last hide started by a focus loss.
    focus_hide_ms: Option<u64>,
}

impl Machine {
    /// A machine in the `Hidden` phase, with no request seen yet.
    pub fn new() -> Self {
        Self { phase: Phase::Hidden, last_toggle_ms: None, focus_hide_ms: None }
    }

    /// The current phase.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Hotkey press: show a hidden or hiding window, hide a shown or showing
    /// one. Does nothing for the repeat of a held key (less than
    /// [`TOGGLE_REPEAT_MS`] after the previous toggle) and right after a focus
    /// loss hide (less than [`FOCUS_TOGGLE_GRACE_MS`]).
    pub fn toggle(&mut self, now_ms: u64) -> Effect {
        if !self._accepts_toggle(now_ms) { return Effect::None; }

        match self.phase {
            Phase::Hidden | Phase::Hiding => {
                self.phase = Phase::Showing;
                Effect::SlideDown
            }
            Phase::Showing | Phase::Shown => self._start_hiding(),
        }
    }

    /// Hotkey press while the window is mapped on another virtual desktop: it
    /// comes here instead of hiding where nobody sees it. Ignored in the same
    /// cases as [`Machine::toggle`].
    pub fn toggle_elsewhere(&mut self, now_ms: u64) -> Effect {
        if !self._accepts_toggle(now_ms) { return Effect::None; }
        self.phase = Phase::Showing;
        Effect::BringHere
    }

    /// Record a hotkey press; false when it must be ignored (see
    /// [`Machine::toggle`]).
    fn _accepts_toggle(&mut self, now_ms: u64) -> bool {
        let repeated = _is_within(self.last_toggle_ms, now_ms, TOGGLE_REPEAT_MS);
        self.last_toggle_ms = Some(now_ms);
        !repeated && !_is_within(self.focus_hide_ms, now_ms, FOCUS_TOGGLE_GRACE_MS)
    }

    /// Explicit hide (Alt+F4, last tab closed): slide up a shown or showing
    /// window, nothing when hidden or hiding.
    pub fn hide(&mut self) -> Effect {
        if matches!(self.phase, Phase::Hidden | Phase::Hiding) { return Effect::None; }
        self._start_hiding()
    }

    /// A focus loss already debounced and allowed by the caller: like
    /// [`Machine::hide`], and starts the grace time of [`Machine::toggle`].
    // Used once the window hides on focus loss (next step of the plan).
    #[allow(dead_code)]
    pub fn focus_lost(&mut self, now_ms: u64) -> Effect {
        if matches!(self.phase, Phase::Hidden | Phase::Hiding) { return Effect::None; }
        self.focus_hide_ms = Some(now_ms);
        self._start_hiding()
    }

    /// The current slide reached its end: a showing window is now `Shown`, a
    /// hiding one is now `Hidden` and must be unmapped. Nothing otherwise.
    pub fn slide_ended(&mut self) -> Effect {
        match self.phase {
            Phase::Showing => {
                self.phase = Phase::Shown;
                Effect::None
            }
            Phase::Hiding => {
                self.phase = Phase::Hidden;
                Effect::Unmap
            }
            Phase::Hidden | Phase::Shown => Effect::None,
        }
    }

    /// Enter the `Hiding` phase and ask for the slide up.
    fn _start_hiding(&mut self) -> Effect {
        self.phase = Phase::Hiding;
        Effect::SlideUp
    }
}

/// True when `now_ms` is less than `window_ms` after `since_ms`. A time before
/// `since_ms` counts as no time passed; no `since_ms` is never within.
fn _is_within(since_ms: Option<u64>, now_ms: u64, window_ms: u64) -> bool {
    since_ms.is_some_and(|since| now_ms.saturating_sub(since) < window_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A machine whose window was asked for at time 0 and is completely down.
    fn shown() -> Machine {
        let mut machine = Machine::new();
        machine.toggle(0);
        machine.slide_ended();
        machine
    }

    #[test]
    fn a_toggle_from_another_desktop_brings_the_window_here() {
        let mut machine = shown();
        assert_eq!(machine.toggle_elsewhere(1000), Effect::BringHere);
        assert_eq!(machine.phase(), Phase::Showing);
        assert_eq!(machine.toggle(1050), Effect::None, "the repeat of the same key press");
        assert_eq!(machine.slide_ended(), Effect::None);
        assert_eq!(machine.phase(), Phase::Shown);
        assert_eq!(machine.toggle(1200), Effect::SlideUp);

        // Going up over there: it comes back down here.
        assert_eq!(machine.toggle_elsewhere(1400), Effect::BringHere);
        assert_eq!(machine.focus_lost(2000), Effect::SlideUp);
        assert_eq!(machine.toggle_elsewhere(2000 + FOCUS_TOGGLE_GRACE_MS - 1), Effect::None);
    }

    #[test]
    fn a_toggle_shows_then_hides() {
        let mut machine = Machine::new();
        assert_eq!(machine.phase(), Phase::Hidden);
        assert_eq!(machine.slide_ended(), Effect::None);
        assert_eq!(machine.toggle(1000), Effect::SlideDown);
        assert_eq!(machine.phase(), Phase::Showing);
        assert_eq!(machine.slide_ended(), Effect::None);
        assert_eq!(machine.phase(), Phase::Shown);
        assert_eq!(machine.slide_ended(), Effect::None);
        assert_eq!(machine.toggle(2000), Effect::SlideUp);
        assert_eq!(machine.phase(), Phase::Hiding);
        assert_eq!(machine.slide_ended(), Effect::Unmap);
        assert_eq!(machine.phase(), Phase::Hidden);
    }

    #[test]
    fn a_toggle_during_a_slide_reverses_it() {
        let mut machine = Machine::new();
        assert_eq!(machine.toggle(1000), Effect::SlideDown);
        assert_eq!(machine.toggle(1200), Effect::SlideUp);
        assert_eq!(machine.phase(), Phase::Hiding);
        assert_eq!(machine.toggle(1400), Effect::SlideDown);
        assert_eq!(machine.phase(), Phase::Showing);
        assert_eq!(machine.slide_ended(), Effect::None);
        assert_eq!(machine.phase(), Phase::Shown);
    }

    #[test]
    fn a_toggle_right_after_a_focus_loss_hide_keeps_hiding() {
        let mut machine = shown();
        assert_eq!(machine.focus_lost(1000), Effect::SlideUp);
        assert_eq!(machine.toggle(1399), Effect::None);
        assert_eq!(machine.phase(), Phase::Hiding);

        let mut machine = shown();
        machine.focus_lost(1000);
        assert_eq!(machine.slide_ended(), Effect::Unmap);
        assert_eq!(machine.toggle(1399), Effect::None);
        assert_eq!(machine.phase(), Phase::Hidden);

        let mut machine = shown();
        machine.focus_lost(1000);
        assert_eq!(machine.toggle(1400), Effect::SlideDown);
        assert_eq!(machine.phase(), Phase::Showing);
    }

    #[test]
    fn a_hide_that_is_not_a_focus_loss_has_no_grace() {
        let mut machine = shown();
        assert_eq!(machine.hide(), Effect::SlideUp);
        assert_eq!(machine.toggle(1000), Effect::SlideDown);
        assert_eq!(machine.toggle(1100), Effect::SlideUp);
        assert_eq!(machine.toggle(1200), Effect::SlideDown);
    }

    #[test]
    fn a_hide_or_a_focus_loss_reverses_a_slide_down() {
        let mut machine = Machine::new();
        machine.toggle(1000);
        assert_eq!(machine.hide(), Effect::SlideUp);
        assert_eq!(machine.phase(), Phase::Hiding);
        assert_eq!(machine.slide_ended(), Effect::Unmap);
        assert_eq!(machine.toggle(1200), Effect::SlideDown, "no grace after a hide");

        let mut machine = Machine::new();
        machine.toggle(1000);
        assert_eq!(machine.focus_lost(1200), Effect::SlideUp);
        assert_eq!(machine.phase(), Phase::Hiding);
        assert_eq!(machine.toggle(1599), Effect::None, "the grace of a focus loss");
        assert_eq!(machine.slide_ended(), Effect::Unmap);
        assert_eq!(machine.phase(), Phase::Hidden);
    }

    #[test]
    fn repeated_presses_of_a_held_key_are_ignored() {
        let mut machine = Machine::new();
        assert_eq!(machine.toggle(1000), Effect::SlideDown);
        for now_ms in [1033, 1066, 1099, 1132] {
            assert_eq!(machine.toggle(now_ms), Effect::None, "at {now_ms}");
            assert_eq!(machine.phase(), Phase::Showing);
        }
        assert_eq!(machine.toggle(1232), Effect::SlideUp);
    }

    #[test]
    fn focus_loss_and_hide_do_nothing_when_hidden_or_hiding() {
        let mut machine = Machine::new();
        assert_eq!(machine.hide(), Effect::None);
        assert_eq!(machine.focus_lost(500), Effect::None);
        assert_eq!(machine.phase(), Phase::Hidden);
        // An ignored focus loss starts no grace time.
        assert_eq!(machine.toggle(600), Effect::SlideDown);

        assert_eq!(machine.hide(), Effect::SlideUp);
        assert_eq!(machine.hide(), Effect::None);
        assert_eq!(machine.focus_lost(700), Effect::None);
        assert_eq!(machine.phase(), Phase::Hiding);
        assert_eq!(machine.toggle(800), Effect::SlideDown);
    }
}
