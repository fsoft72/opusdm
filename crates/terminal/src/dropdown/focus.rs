//! The focus of the drop-down window: when a loss hides it, which dialogs count
//! as its own and when it takes the focus back.

use super::state::{Phase, FOCUS_LOSS_DELAY_MS};
use super::{_now_ms, place, DropDown, TAG};
use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use opusdm_ui::layer::KeyboardMode;
use std::cell::Cell;
use std::rc::{Rc, Weak};
use std::time::Duration;

/// Key of the object data of the window holding the `Weak<DropDown>` that
/// [`hold`] looks up.
const WINDOW_KEY: &str = "opusdm-drop-down";

/// What the drop-down knows about the focus and the things of ours that are open.
#[derive(Default)]
pub(super) struct Focus {
    /// Runs [`DropDown::_focus_loss_due`], or starts the timer that does;
    /// `None` when no loss is pending.
    timer: Cell<Option<glib::SourceId>>,
    /// How many [`Hold`]s exist.
    holds: Cell<u32>,
    /// Whether something of ours was open at the last [`DropDown::_own_changed`].
    own_open: Cell<bool>,
    /// When an own dialog last lost the focus; `None` when none has since the
    /// first thing of ours opened.
    dialog_left_ms: Cell<Option<u64>>,
    /// Handler on the list of the toplevels, disconnected on drop.
    toplevels_handler: Cell<Option<glib::SignalHandlerId>>,
}

impl Drop for Focus {
    /// Leave the list of the toplevels, which outlives every window.
    fn drop(&mut self) {
        if let Some(handler) = self.toplevels_handler.take() { gtk::Window::toplevels().disconnect(handler); }
    }
}

/// Keeps the drop-down from hiding on a focus loss while it lives: for a
/// dialog that is not a window of this process (a file dialog of the portal).
/// It does not own the drop-down.
pub struct Hold(Weak<DropDown>);

impl Drop for Hold {
    /// Give the drop-down its focus rule back.
    fn drop(&mut self) {
        let Some(drop_down) = self.0.upgrade() else {
            opusdm_ipc::err_log!(TAG, "drop-down: a hold ended after the drop-down was gone");
            return;
        };
        drop_down.focus.holds.set(drop_down.focus.holds.get() - 1);
        drop_down._own_changed(true);
    }
}

/// A new [`Hold`] on the drop-down of `window`; `None` for a normal window.
pub fn hold(window: &gtk::Window) -> Option<Hold> {
    // SAFETY: WINDOW_KEY only ever holds a `Weak<DropDown>` (set in
    // `DropDown::_track_focus`), and the pointer is used at once on the GTK thread,
    // while `window` keeps the data alive.
    let weak = unsafe { window.data::<Weak<DropDown>>(WINDOW_KEY).map(|p| p.as_ref().clone()) }?;
    let Some(drop_down) = weak.upgrade() else {
        opusdm_ipc::err_log!(TAG, "drop-down: no hold taken, the drop-down is gone");
        return None;
    };
    drop_down.focus.holds.set(drop_down.focus.holds.get() + 1);
    drop_down._own_changed(false);
    Some(Hold(weak))
}

/// Whether a focus loss hides the window: the option is on, the focus did not
/// come back, and nothing of ours is open.
fn may_hide(option_on: bool, active: bool, holds: u32, own_dialogs: bool) -> bool {
    option_on && !active && holds == 0 && !own_dialogs
}

/// Whether the focus goes back to the drop-down when the last thing of ours
/// closed at `now_ms`: the user was in it. `dialog_left_ms` is when an own
/// dialog last lost the focus. That is the moment it closes, or just before:
/// the key grab of Alt+F4 takes the focus first. Longer ago the user had gone
/// elsewhere. When no own dialog had it, a [`Hold`] that ended (`hold_ended`)
/// means a file dialog of another process was just answered.
fn _is_focus_due_back(dialog_left_ms: Option<u64>, now_ms: u64, hold_ended: bool) -> bool {
    dialog_left_ms.map_or(hold_ended, |left| now_ms.saturating_sub(left) < FOCUS_LOSS_DELAY_MS)
}

/// True when `dialog` is transient for `window`, directly or through other
/// dialogs.
fn _is_dialog_of(dialog: &gtk::Window, window: &gtk::Window) -> bool {
    std::iter::successors(dialog.transient_for(), |parent| parent.transient_for()).any(|parent| &parent == window)
}

impl DropDown {
    /// Follow the focus of the window and what of ours opens and closes.
    pub(super) fn _track_focus(self: &Rc<Self>) {
        // SAFETY: WINDOW_KEY is private to this module and only holds this type.
        unsafe { self.content.window.set_data(WINDOW_KEY, Rc::downgrade(self)) };
        self._watch_toplevels();
    }

    /// Call [`DropDown::_own_changed`] whenever a window of the process is
    /// added, shown, hidden or destroyed, and follow the focus of each.
    fn _watch_toplevels(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let on_list = Self::_handler(&weak, "change of the windows", |d| d._own_changed(false));
        let handler = gtk::Window::toplevels().connect_items_changed(move |windows, position, _, added| {
            for window in (position..position + added).filter_map(|i| windows.item(i).and_downcast::<gtk::Window>()) {
                let on_visible = Self::_handler(&weak, "window shown or hidden", |d| d._own_changed(false));
                window.connect_visible_notify(move |_| on_visible());
                let dialog = window.downgrade();
                let on_active = Self::_handler(&weak, "focus change of a window", move |d| d._window_focus_changed(&dialog));
                window.connect_is_active_notify(move |_| on_active());
            }
            on_list();
        });
        self.focus.toplevels_handler.set(Some(handler));
    }

    /// The window got or lost the focus: a loss counts only when it lasts, but
    /// the layer follows at once. The keyboard mode is on demand after both: a
    /// window that loses the focus had it, and that ended the exclusive mode.
    pub(super) fn _focus_changed(self: &Rc<Self>) {
        let window = &self.content.window;
        // A hidden window gets its mode and layer when it is shown.
        if window.is_visible() { self._set_keyboard(KeyboardMode::OnDemand); }
        if !window.is_active() { return self._start_focus_timer(); }
        self._cancel_focus_timer();
    }

    /// Show the window if needed and ask for the focus. A layer surface gets
    /// it only by being exclusive, until [`DropDown::_focus_changed`] sees it;
    /// with the focus already there nothing would end that.
    pub(super) fn _ask_focus(&self) {
        let window = &self.content.window;
        if !window.is_visible() || !window.is_active() { self._set_keyboard(KeyboardMode::Exclusive); }
        window.present();
    }

    /// Set the keyboard mode of a layer surface, and its layer (see
    /// [`place::layer_for`]). Nothing on X11.
    fn _set_keyboard(&self, keyboard: KeyboardMode) {
        let window = &self.content.window;
        let focus = keyboard == KeyboardMode::Exclusive || window.is_active();
        place::update_layer(window, keyboard, place::layer_for(self.focus.own_open.get(), focus));
    }

    /// Check in [`FOCUS_LOSS_DELAY_MS`] whether the window must hide.
    fn _start_focus_timer(self: &Rc<Self>) {
        self._cancel_focus_timer();
        let due = Self::_handler(&Rc::downgrade(self), "focus loss", |d| d._focus_loss_due());
        self.focus.timer.set(Some(glib::timeout_add_local_once(Duration::from_millis(FOCUS_LOSS_DELAY_MS), due)));
    }

    /// Forget a pending focus loss.
    pub(super) fn _cancel_focus_timer(&self) {
        if let Some(timer) = self.focus.timer.take() { timer.remove(); }
    }

    /// The focus has been away long enough: hide, unless something forbids it
    /// now.
    fn _focus_loss_due(self: &Rc<Self>) {
        // It is running: GLib removes it by itself.
        self.focus.timer.take();
        let option_on = self.shared.config().drop_down_hide_on_focus_loss;
        if !may_hide(option_on, self.content.window.is_active(), self.focus.holds.get(), self._has_own_dialogs()) { return; }
        self._request(|machine| machine.focus_lost(_now_ms()));
    }

    /// True while a dialog of the window, or of one of its dialogs, is visible.
    fn _has_own_dialogs(&self) -> bool {
        let window = self.content.window.upcast_ref();
        gtk::Window::list_toplevels().into_iter().filter_map(|w| w.downcast().ok()).any(|other: gtk::Window| other.is_visible() && _is_dialog_of(&other, window))
    }

    /// Remember when an own dialog loses the focus.
    fn _window_focus_changed(&self, window: &glib::WeakRef<gtk::Window>) {
        let Some(window) = window.upgrade() else {
            opusdm_ipc::err_log!(TAG, "drop-down: focus change of a window that is gone");
            return;
        };
        if window.is_active() || !_is_dialog_of(&window, self.content.window.upcast_ref()) { return; }
        self.focus.dialog_left_ms.set(Some(_now_ms()));
    }

    /// Something of ours (an own dialog or a [`Hold`]) may have opened or
    /// closed, with `hold_ended` a [`Hold`]; the only place that sees it
    /// happen. After the last one the window takes the focus back if the user
    /// was there: a window manager may not give it to a window that is not in
    /// the task list. Without the focus the window hides, as after a loss:
    /// nothing else would tell that it is in another application.
    fn _own_changed(self: &Rc<Self>, hold_ended: bool) {
        let open = self.focus.holds.get() > 0 || self._has_own_dialogs();
        if self.focus.own_open.replace(open) == open { return; }
        self._set_keyboard(KeyboardMode::OnDemand);
        if open { return self.focus.dialog_left_ms.set(None); }
        // Presenting a hidden window would show it.
        if self.content.window.is_active() || !matches!(self.machine.borrow().phase(), Phase::Showing | Phase::Shown) { return; }
        let due_back = _is_focus_due_back(self.focus.dialog_left_ms.get(), _now_ms(), hold_ended);
        // From another virtual desktop it would pull the user, or itself, over.
        if due_back && !place::on_another_desktop(&self.content.window) { self._ask_focus(); }
        self._start_focus_timer_later();
    }

    /// Start the focus timer when the main loop runs again. The caller may
    /// still block it for longer than the delay (an export writes its file):
    /// the timer would then be due before the answer to `present` is read.
    fn _start_focus_timer_later(self: &Rc<Self>) {
        self._cancel_focus_timer();
        let start = Self::_handler(&Rc::downgrade(self), "start of the focus timer", |d| {
            // It is running: GLib removes it by itself.
            d.focus.timer.take();
            d._start_focus_timer();
        });
        // Not an idle source: a terminal with much output could starve it.
        self.focus.timer.set(Some(glib::timeout_add_local_once(Duration::ZERO, start)));
    }
}

#[cfg(test)]
mod tests {
    use super::super::state;
    use super::super::tests::{_gtk, _press, _seen, _show_focused, _take_focus, PAST_FOCUS_LOSS_MS};
    use super::*;
    use crate::gtk_test::{pump, run_for};
    use crate::window;

    /// A small dialog for `parent`, visible and with the focus.
    fn _dialog(parent: &gtk::Window) -> gtk::Window {
        let dialog = gtk::Window::builder().transient_for(parent).build();
        dialog.present();
        pump("the dialog to get the focus", || dialog.is_active());
        dialog
    }

    #[test]
    fn may_hide_needs_every_condition() {
        assert!(may_hide(true, false, 0, false));
        assert!(!may_hide(false, false, 0, false), "the option is off");
        assert!(!may_hide(true, true, 0, false), "the focus came back");
        assert!(!may_hide(true, false, 1, false), "a file dialog is open");
        assert!(!may_hide(true, false, 0, true), "a dialog is open");
    }

    #[test]
    fn a_dialog_over_the_drop_down_counts_as_its_own() {
        _gtk("a_dialog_over_the_drop_down_counts_as_its_own", |drop_down| {
            drop_down.toggle();
            assert!(!drop_down._has_own_dialogs());
            window::open_window(&drop_down.shared, None, Some(&["sleep".to_string(), "30".to_string()]));
            let other = drop_down.shared.app.windows().into_iter().find(|w| w != &drop_down.content.window).expect("a normal window");
            let of_other = _dialog(&other);
            assert!(!drop_down._has_own_dialogs(), "another terminal and its dialog");

            // Not `_dialog`: it is looked at before it is shown.
            let hidden = gtk::Window::builder().transient_for(&drop_down.content.window).build();
            assert!(!drop_down._has_own_dialogs(), "not visible yet");
            hidden.present();
            assert!(drop_down._has_own_dialogs());
            let nested = _dialog(&hidden);
            hidden.set_visible(false);
            assert!(drop_down._has_own_dialogs(), "the dialog of the dialog");
            nested.destroy();
            assert!(!drop_down._has_own_dialogs());
            for window in [hidden, of_other, other] { window.destroy(); }
        });
    }

    #[test]
    fn a_focus_loss_hides_after_the_delay_unless_the_option_is_off() {
        _gtk("a_focus_loss_hides_after_the_delay_unless_the_option_is_off", |drop_down| {
            for hide in [false, true] {
                _show_focused(&drop_down, hide);
                _take_focus(&drop_down);
                assert_eq!(_seen(&drop_down), (Phase::Shown, true), "not at once");
                run_for(PAST_FOCUS_LOSS_MS);
                assert_eq!(_seen(&drop_down).1, !hide, "option: {hide}");
                if !hide { _press(&drop_down); }
            }
        });
    }

    #[test]
    fn a_toggle_cancels_the_pending_focus_loss() {
        _gtk("a_toggle_cancels_the_pending_focus_loss", |drop_down| {
            _show_focused(&drop_down, true);
            run_for(state::TOGGLE_REPEAT_MS + 10);
            _take_focus(&drop_down);
            drop_down.toggle();
            assert_eq!(_seen(&drop_down), (Phase::Hidden, false));
            _press(&drop_down);
            run_for(PAST_FOCUS_LOSS_MS);
            assert_eq!(_seen(&drop_down), (Phase::Shown, true), "the old loss does not hide the new show");
        });
    }

    #[test]
    fn the_focus_is_due_back_only_from_a_dialog_in_use() {
        let limit = 1000 + FOCUS_LOSS_DELAY_MS;
        assert!(_is_focus_due_back(Some(1000), 1000, false), "it closed with the focus");
        assert!(_is_focus_due_back(Some(1000), limit - 1, false), "the key grab of Alt+F4 took the focus first");
        assert!(!_is_focus_due_back(Some(1000), limit, false), "the user went away before");
        assert!(!_is_focus_due_back(Some(1000), limit, true), "the same for a file dialog of this process");
        assert!(!_is_focus_due_back(None, limit, false), "it never had the focus");
        assert!(_is_focus_due_back(None, limit, true), "a file dialog of another process was answered");
    }

    #[test]
    fn a_hold_keeps_the_window_and_gives_the_focus_back() {
        _gtk("a_hold_keeps_the_window_and_gives_the_focus_back", |drop_down| {
            _show_focused(&drop_down, true);
            let window: gtk::Window = drop_down.content.window.clone().upcast();
            let (first, second) = (hold(&window).expect("a drop-down"), hold(&window).expect("a drop-down"));
            _take_focus(&drop_down);
            drop(first);
            run_for(PAST_FOCUS_LOSS_MS);
            assert_eq!((_seen(&drop_down), window.is_active()), ((Phase::Shown, true), false), "one is left");
            drop(second);
            pump("the focus to come back", || window.is_active());
            run_for(PAST_FOCUS_LOSS_MS);
            assert_eq!(_seen(&drop_down), (Phase::Shown, true));

            // The hotkey hid it meanwhile: it must not come back by itself.
            let held = hold(&window).expect("a drop-down");
            _press(&drop_down);
            drop(held);
            run_for(PAST_FOCUS_LOSS_MS);
            assert_eq!(_seen(&drop_down), (Phase::Hidden, false));
        });
    }

    #[test]
    fn a_long_write_after_a_hold_does_not_hide_the_window() {
        _gtk("a_long_write_after_a_hold_does_not_hide_the_window", |drop_down| {
            _show_focused(&drop_down, true);
            let window: gtk::Window = drop_down.content.window.clone().upcast();
            let held = hold(&window).expect("a drop-down");
            _take_focus(&drop_down);
            drop(held);
            // The export writes its file now, in the same callback.
            std::thread::sleep(Duration::from_millis(PAST_FOCUS_LOSS_MS));
            run_for(PAST_FOCUS_LOSS_MS);
            assert_eq!((_seen(&drop_down), window.is_active()), ((Phase::Shown, true), true));
        });
    }

    #[test]
    fn closing_a_dialog_in_use_gives_the_focus_back() {
        _gtk("closing_a_dialog_in_use_gives_the_focus_back", |drop_down| {
            _show_focused(&drop_down, true);
            let window: gtk::Window = drop_down.content.window.clone().upcast();
            for destroy in [true, false] {
                let dialog = _dialog(&window);
                let nested = _dialog(&dialog);
                nested.destroy();
                run_for(PAST_FOCUS_LOSS_MS);
                assert!(!window.is_active(), "the focus is left to the dialog still open");
                dialog.present();
                pump("the dialog to get the focus", || dialog.is_active());
                if destroy { dialog.destroy() } else { dialog.set_visible(false) }
                pump("the focus to come back", || window.is_active());
                run_for(PAST_FOCUS_LOSS_MS);
                assert_eq!(_seen(&drop_down), (Phase::Shown, true), "destroy: {destroy}");
                dialog.destroy();
            }
        });
    }

    #[test]
    fn closing_a_dialog_the_user_left_hides_the_window() {
        _gtk("closing_a_dialog_the_user_left_hides_the_window", |drop_down| {
            for destroy in [true, false] {
                // Past the grace time of the focus loss before.
                run_for(state::FOCUS_TOGGLE_GRACE_MS);
                _show_focused(&drop_down, true);
                let dialog = _dialog(drop_down.content.window.upcast_ref());
                let nested = _dialog(&dialog);
                _take_focus(&drop_down);
                nested.destroy();
                run_for(PAST_FOCUS_LOSS_MS);
                assert_eq!(_seen(&drop_down), (Phase::Shown, true), "a dialog is left");
                if destroy { dialog.destroy() } else { dialog.set_visible(false) }
                pump("the window to hide", || _seen(&drop_down) == (Phase::Hidden, false));
                dialog.destroy();
            }
        });
    }

    #[test]
    fn a_hold_is_only_for_the_drop_down_and_may_outlive_it() {
        _gtk("a_hold_is_only_for_the_drop_down_and_may_outlive_it", |drop_down| {
            let normal = gtk::Window::new();
            assert!(hold(&normal).is_none());
            normal.destroy();
            let window: gtk::Window = drop_down.content.window.clone().upcast();
            let held = hold(&window).expect("a drop-down");
            assert_eq!(Rc::strong_count(&drop_down), 1, "a hold does not own the drop-down");
            drop_down._start_focus_timer();
            drop(drop_down);
            drop(held);
            assert!(hold(&window).is_none(), "the drop-down is gone");
            // The timer finds nothing to hide.
            run_for(PAST_FOCUS_LOSS_MS);
        });
    }

    #[test]
    fn a_dialog_closed_on_another_desktop_does_not_present_the_window() {
        _gtk("a_dialog_closed_on_another_desktop_does_not_present_the_window", |drop_down| {
            // The option off: with it on the window hides, and nothing is left to see.
            _show_focused(&drop_down, false);
            let window: gtk::Window = drop_down.content.window.clone().upcast();
            let xid = opusdm_ui::x11_window_id(&window).expect("an X11 window");
            let set_current = |value| opusdm_ui::with_x11(|x11| x11.set_cardinal(x11.root(), "_NET_CURRENT_DESKTOP", value)).unwrap();
            opusdm_ui::with_x11(|x11| x11.set_cardinal(xid, "_NET_WM_DESKTOP", Some(0))).unwrap();
            for (current, active) in [(1, false), (0, true)] {
                set_current(Some(current));
                let held = hold(&window).expect("a drop-down");
                _take_focus(&drop_down);
                drop(held);
                run_for(PAST_FOCUS_LOSS_MS);
                let seen = (_seen(&drop_down), window.is_active());
                if seen != ((Phase::Shown, true), active) { set_current(None); }
                assert_eq!(seen, ((Phase::Shown, true), active), "current desktop: {current}");
            }
            set_current(None);
        });
    }
}
