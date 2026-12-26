//! The Guake-style drop-down window of `opusdm-terminal`: one resident window
//! at the top of the monitor, shown and hidden by every
//! `opusdm-terminal --drop-down`.

pub mod log;
mod place;
pub(crate) mod slide;
mod state;

use crate::shared::Shared;
use crate::window::{self, Content};
use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use opusdm_ui::MonitorRect;
use slide::SlideBin;
use state::{Effect, Machine, Phase, FOCUS_LOSS_DELAY_MS};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

/// Application id of the resident process: a second launch finds the first
/// one through it.
pub const APP_ID: &str = "org.opusdm.Terminal.DropDown";

/// Style of the window: see-through, with the background on its content, so
/// the area the content has not reached yet shows what is behind.
pub const CSS: &str = "
window.opusdm-drop-down { background: transparent; }
.opusdm-drop-down-content { background: @theme_bg_color; }
";

/// Tag of the log lines.
const TAG: &str = "opusdm-terminal";

/// Key of the object data of the window holding the `Weak<DropDown>` that
/// [`hold`] looks up.
const WINDOW_KEY: &str = "opusdm-drop-down";

/// The drop-down window and its state. The activate closure of the
/// application owns the only `Rc` for the whole run; every handler, slide and
/// timer holds a `Weak` and logs when it is gone.
pub struct DropDown {
    shared: Rc<Shared>,
    content: Content,
    slide: SlideBin,
    machine: RefCell<Machine>,
    /// Where the window was last placed; `None` outside X11.
    geometry: Cell<Option<MonitorRect>>,
    /// Runs [`DropDown::_focus_loss_due`], or starts the timer that does;
    /// `None` when no loss is pending.
    focus_timer: Cell<Option<glib::SourceId>>,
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
        drop_down.holds.set(drop_down.holds.get() - 1);
        drop_down._own_changed(true);
    }
}

/// A new [`Hold`] on the drop-down of `window`; `None` for a normal window.
pub fn hold(window: &gtk::Window) -> Option<Hold> {
    // SAFETY: WINDOW_KEY only ever holds a `Weak<DropDown>` (set in
    // `DropDown::new`), and the pointer is used at once on the GTK thread,
    // while `window` keeps the data alive.
    let weak = unsafe { window.data::<Weak<DropDown>>(WINDOW_KEY).map(|p| p.as_ref().clone()) }?;
    let Some(drop_down) = weak.upgrade() else {
        opusdm_ipc::err_log!(TAG, "drop-down: no hold taken, the drop-down is gone");
        return None;
    };
    drop_down.holds.set(drop_down.holds.get() + 1);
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
    /// Build the window, hidden and without tabs.
    pub fn new(shared: &Rc<Shared>) -> Rc<Self> {
        let drop_down = Rc::new_cyclic(|weak| {
            let on_empty = Self::_handler(weak, "last tab closed", |d| d._request(Machine::hide));
            let content = window::build_window(shared, move |_| on_empty());
            content.window.set_decorated(false);
            content.window.add_css_class("opusdm-drop-down");
            content.root.add_css_class("opusdm-drop-down-content");
            let slide = SlideBin::new(&content.root);
            content.window.set_child(Some(&slide));
            Self {
                shared: shared.clone(),
                content,
                slide,
                machine: RefCell::new(Machine::new()),
                geometry: Cell::new(None),
                focus_timer: Cell::new(None),
                holds: Cell::new(0),
                own_open: Cell::new(false),
                dialog_left_ms: Cell::new(None),
                toplevels_handler: Cell::new(None),
            }
        });
        let weak = Rc::downgrade(&drop_down);
        // Connected first and stopping the signal: the agent session shuts
        // down on a close request that reaches it.
        let on_close = Self::_handler(&weak, "close request", |d| d._request(Machine::hide));
        drop_down.content.window.connect_close_request(move |_| {
            on_close();
            glib::Propagation::Stop
        });
        let on_unmap = Self::_handler(&weak, "unmap", |d| d._unmapped());
        drop_down.content.window.connect_unmap(move |_| on_unmap());
        let on_active = Self::_handler(&weak, "focus change", |d| d._focus_changed());
        drop_down.content.window.connect_is_active_notify(move |_| on_active());
        // SAFETY: WINDOW_KEY is private to this module and only holds this type.
        unsafe { drop_down.content.window.set_data(WINDOW_KEY, weak.clone()) };
        drop_down._watch_toplevels();
        drop_down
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
        self.toplevels_handler.set(Some(handler));
    }

    /// Show the window when it is hidden, going up or on another virtual
    /// desktop, hide it otherwise.
    pub fn toggle(self: &Rc<Self>) {
        let window = &self.content.window;
        let elsewhere = window.is_visible() && place::on_another_desktop(window);
        self._request(|machine| if elsewhere { machine.toggle_elsewhere(_now_ms()) } else { machine.toggle(_now_ms()) });
    }

    /// A callback running `run` on the drop-down behind `weak`; when it is
    /// gone, `what` is logged as ignored.
    fn _handler(weak: &Weak<Self>, what: &'static str, run: impl Fn(&Rc<Self>) + 'static) -> impl Fn() + 'static {
        let weak = weak.clone();
        move || match weak.upgrade() {
            Some(drop_down) => run(&drop_down),
            None => opusdm_ipc::err_log!(TAG, "drop-down: {what} ignored, the drop-down is gone"),
        }
    }

    /// Ask the machine with `decide` and carry out the answer. The borrow ends
    /// first, because GTK calls back into the machine. A show or a hide makes
    /// a focus loss still pending void; an ignored press does not.
    fn _request(self: &Rc<Self>, decide: impl FnOnce(&mut Machine) -> Effect) {
        let effect = decide(&mut self.machine.borrow_mut());
        if matches!(effect, Effect::SlideDown | Effect::BringHere | Effect::SlideUp) { self._cancel_focus_timer(); }
        match effect {
            Effect::None => {}
            Effect::SlideDown => self._slide_down(),
            Effect::BringHere => self._bring_here(),
            Effect::SlideUp => self._slide_to(0.0),
            Effect::Unmap => self.content.window.set_visible(false),
        }
    }

    /// The window got or lost the focus: a loss counts only when it lasts.
    fn _focus_changed(self: &Rc<Self>) {
        if self.content.window.is_active() { self._cancel_focus_timer() } else { self._start_focus_timer() }
    }

    /// Check in [`FOCUS_LOSS_DELAY_MS`] whether the window must hide.
    fn _start_focus_timer(self: &Rc<Self>) {
        self._cancel_focus_timer();
        let due = Self::_handler(&Rc::downgrade(self), "focus loss", |d| d._focus_loss_due());
        self.focus_timer.set(Some(glib::timeout_add_local_once(Duration::from_millis(FOCUS_LOSS_DELAY_MS), due)));
    }

    /// Forget a pending focus loss.
    fn _cancel_focus_timer(&self) {
        if let Some(timer) = self.focus_timer.take() { timer.remove(); }
    }

    /// The focus has been away long enough: hide, unless something forbids it
    /// now.
    fn _focus_loss_due(self: &Rc<Self>) {
        // It is running: GLib removes it by itself.
        self.focus_timer.take();
        let option_on = self.shared.config().drop_down_hide_on_focus_loss;
        if !may_hide(option_on, self.content.window.is_active(), self.holds.get(), self._has_own_dialogs()) { return; }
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
        self.dialog_left_ms.set(Some(_now_ms()));
    }

    /// Something of ours (an own dialog or a [`Hold`]) may have opened or
    /// closed, with `hold_ended` a [`Hold`]; the only place that sees it
    /// happen. After the last one the window takes the focus back if the user
    /// was there: a window manager may not give it to a window that is not in
    /// the task list. Without the focus the window hides, as after a loss:
    /// nothing else would tell that it is in another application.
    fn _own_changed(self: &Rc<Self>, hold_ended: bool) {
        let open = self.holds.get() > 0 || self._has_own_dialogs();
        if self.own_open.replace(open) == open { return; }
        if open { return self.dialog_left_ms.set(None); }
        // Presenting a hidden window would show it.
        if self.content.window.is_active() || !matches!(self.machine.borrow().phase(), Phase::Showing | Phase::Shown) { return; }
        let due_back = _is_focus_due_back(self.dialog_left_ms.get(), _now_ms(), hold_ended);
        // From another virtual desktop it would pull the user, or itself, over.
        if due_back && !place::on_another_desktop(&self.content.window) { self.content.window.present(); }
        self._start_focus_timer_later();
    }

    /// Start the focus timer when the main loop runs again. The caller may
    /// still block it for longer than the delay (an export writes its file):
    /// the timer would then be due before the answer to `present` is read.
    fn _start_focus_timer_later(self: &Rc<Self>) {
        self._cancel_focus_timer();
        let start = Self::_handler(&Rc::downgrade(self), "start of the focus timer", |d| {
            // It is running: GLib removes it by itself.
            d.focus_timer.take();
            d._start_focus_timer();
        });
        // Not an idle source: a terminal with much output could starve it.
        self.focus_timer.set(Some(glib::timeout_add_local_once(Duration::ZERO, start)));
    }

    /// Bring the mapped window to the current virtual desktop and the monitor
    /// under the pointer, down and with the focus.
    fn _bring_here(self: &Rc<Self>) {
        self.geometry.set(place::current_geometry(&self.content.window));
        place::to_current_desktop(&self.content.window);
        self._slide_down();
        self._keep_placed();
    }

    /// Map the window if needed, slide it down from where it is and focus the
    /// terminal used last. There is always a tab to show.
    fn _slide_down(self: &Rc<Self>) {
        let Content { window, notebook, .. } = &self.content;
        if notebook.n_pages() == 0 {
            // Not the directory of the hub, or of the Lister behind it.
            window::new_tab(&self.shared, notebook, Some(&glib::home_dir()), None);
        }
        let map = !window.is_visible();
        if map {
            self.slide.set_position(0.0);
            self.geometry.set(place::current_geometry(window));
            if let Some(geometry) = self.geometry.get() { place::before_map(window, geometry); }
        }
        // Also when mapped: it asks for the focus with the startup id of the
        // launch that toggled.
        window.present();
        if map { self._keep_placed(); }
        self._slide_to(1.0);
        window::focus_current_tab(&self.shared, notebook);
    }

    /// Assert the placement now and again while the window manager settles.
    fn _keep_placed(self: &Rc<Self>) {
        self._place_again();
        let again = Self::_handler(&Rc::downgrade(self), "placement", |d| d._place_again());
        opusdm_ui::retry_after_map(&opusdm_ui::PLACEMENT_RETRY_MS, again);
    }

    /// Place the mapped window again, unless it is hidden or going up.
    fn _place_again(&self) {
        if !matches!(self.machine.borrow().phase(), Phase::Showing | Phase::Shown) { return; }
        if let Some(geometry) = self.geometry.get() { place::after_map(&self.content.window, geometry); }
    }

    /// Slide the content to `target` and tell the machine at the end; at once
    /// when the window cannot be see-through, or is on another virtual desktop:
    /// it gets no frames there and the slide would only end once seen again.
    fn _slide_to(self: &Rc<Self>, target: f64) {
        let ended = Self::_handler(&Rc::downgrade(self), "end of a slide", |d| d._request(Machine::slide_ended));
        let window = &self.content.window;
        if place::see_through(window) && !place::on_another_desktop(window) { return self.slide.slide_to(target, ended); }
        self.slide.set_position(target);
        ended();
    }

    /// The window was unmapped. When the machine did not ask for it, a slide
    /// may have been dropped without its end: start again from hidden, or the
    /// next toggle would act on a window that is not there.
    fn _unmapped(&self) {
        if self.machine.borrow().phase() == Phase::Hidden { return; }
        opusdm_ipc::err_log!(TAG, "drop-down: the window was unmapped from outside, now hidden");
        let mut machine = self.machine.borrow_mut();
        // The effects are not needed: the window is already unmapped.
        machine.hide();
        machine.slide_ended();
        drop(machine);
        self.slide.set_position(0.0);
    }
}

impl Drop for DropDown {
    /// Leave the list of the toplevels, which outlives every window.
    fn drop(&mut self) {
        if let Some(handler) = self.toplevels_handler.take() { gtk::Window::toplevels().disconnect(handler); }
    }
}

/// Milliseconds of the monotonic clock.
fn _now_ms() -> u64 {
    u64::try_from(glib::monotonic_time() / 1000).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gtk_test::{pump, run_for, Animations};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;

    /// Run `body` on the GTK thread with a new drop-down and the animations
    /// off; say so on stderr when it is skipped. Every test has its own
    /// application id (see the tests of `window.rs`).
    fn _gtk(name: &str, body: impl FnOnce(Rc<DropDown>) + Send + 'static) {
        use std::io::Write;
        let id = format!("org.opusdm.Terminal.test.{name}");
        let ran = crate::gtk_test::run(move || {
            let app = gtk::Application::builder().application_id(id).flags(gtk::gio::ApplicationFlags::NON_UNIQUE).build();
            app.register(None::<&gtk::gio::Cancellable>).expect("the test application registers");
            let _off = Animations::set(false);
            let drop_down = DropDown::new(&Shared::new(&app));
            let window = drop_down.content.window.clone();
            body(drop_down);
            window.destroy();
        });
        if !ran { let _ = writeln!(std::io::stderr(), "SKIPPED: no display, {name} did not run"); }
    }

    /// Toggle after the time in which a press counts as the repeat of a key.
    fn _press(drop_down: &Rc<DropDown>) {
        run_for(state::TOGGLE_REPEAT_MS + 10);
        drop_down.toggle();
    }

    /// The phase of the machine and whether the window is mapped.
    fn _seen(drop_down: &DropDown) -> (Phase, bool) {
        (drop_down.machine.borrow().phase(), drop_down.content.window.is_mapped())
    }

    /// The only terminal of `drop_down`.
    fn _terminal(drop_down: &DropDown) -> vte4::Terminal {
        let terminals = crate::layout::terminals_in(drop_down.content.notebook.upcast_ref());
        assert_eq!(terminals.len(), 1);
        terminals[0].clone()
    }

    /// Owns the selection of the compositing manager while it lives, so the
    /// window slides as with a real one (a test display has none).
    fn _compositor() -> x11rb::rust_connection::RustConnection {
        let (conn, screen) = x11rb::connect(None).expect("the test display");
        let atom = conn.intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes()).unwrap().reply().unwrap().atom;
        let window = conn.generate_id().unwrap();
        let root = conn.setup().roots[screen].root;
        let aux = x11rb::protocol::xproto::CreateWindowAux::new();
        conn.create_window(0, window, root, 0, 0, 1, 1, 0, x11rb::protocol::xproto::WindowClass::INPUT_ONLY, 0, &aux).unwrap();
        conn.set_selection_owner(window, atom, x11rb::CURRENT_TIME).unwrap();
        opusdm_ui::x11_sync(&conn).unwrap();
        conn
    }

    #[test]
    fn the_window_survives_hide_and_close() {
        _gtk("the_window_survives_hide_and_close", |drop_down| {
            drop_down.toggle();
            assert_eq!(_seen(&drop_down), (Phase::Shown, true));
            let (window, page) = (drop_down.content.window.clone(), drop_down.content.notebook.nth_page(Some(0)));
            let term = _terminal(&drop_down);
            pump("the shell to start", || crate::agent::exec::shell_pid(&term).is_some());
            let pid = crate::agent::exec::shell_pid(&term);

            for close in [false, true] {
                if close { window.close() } else { _press(&drop_down) }
                assert_eq!(_seen(&drop_down), (Phase::Hidden, false), "close: {close}");
                _press(&drop_down);
                assert_eq!(_seen(&drop_down), (Phase::Shown, true), "close: {close}");
                assert_eq!(drop_down.shared.app.windows(), vec![window.clone().upcast::<gtk::Window>()]);
                assert_eq!(drop_down.content.notebook.nth_page(Some(0)), page);
                assert_eq!(crate::agent::exec::shell_pid(&_terminal(&drop_down)), pid);
            }
        });
    }

    #[test]
    fn a_show_without_tabs_opens_one() {
        _gtk("a_show_without_tabs_opens_one", |drop_down| {
            let notebook = drop_down.content.notebook.clone();
            drop_down.toggle();
            notebook.remove_page(Some(0));
            assert_eq!((_seen(&drop_down), notebook.n_pages()), ((Phase::Hidden, false), 0));
            _press(&drop_down);
            assert_eq!((_seen(&drop_down), notebook.n_pages()), ((Phase::Shown, true), 1));

            // The same with the toggle while the window is still sliding up.
            let _compositor = _compositor();
            let _on = Animations::set(true);
            notebook.remove_page(Some(0));
            assert_eq!((_seen(&drop_down), notebook.n_pages()), ((Phase::Hiding, true), 0));
            drop_down._request(|machine| machine.toggle(u64::MAX));
            assert_eq!((_seen(&drop_down).1, notebook.n_pages()), (true, 1));
            pump("the window to be down", || _seen(&drop_down).0 == Phase::Shown);
            assert_eq!((drop_down.slide.position(), notebook.n_pages()), (1.0, 1));
        });
    }

    #[test]
    fn a_close_does_not_reach_later_close_handlers() {
        _gtk("a_close_does_not_reach_later_close_handlers", |drop_down| {
            let calls = Rc::new(Cell::new(0));
            let seen = calls.clone();
            drop_down.content.window.connect_close_request(move |_| {
                seen.set(seen.get() + 1);
                glib::Propagation::Proceed
            });
            drop_down.toggle();
            drop_down.content.window.close();
            assert_eq!((_seen(&drop_down), calls.get()), ((Phase::Hidden, false), 0));
        });
    }

    #[test]
    fn an_unmap_during_a_slide_does_not_block_the_next_toggle() {
        _gtk("an_unmap_during_a_slide_does_not_block_the_next_toggle", |drop_down| {
            let _compositor = _compositor();
            let _on = Animations::set(true);
            for phase in [Phase::Showing, Phase::Hiding] {
                _press(&drop_down);
                if phase == Phase::Hiding {
                    pump("the window to be down", || _seen(&drop_down).0 == Phase::Shown);
                    _press(&drop_down);
                }
                assert_eq!(_seen(&drop_down), (phase, true));
                drop_down.content.window.set_visible(false);
                assert_eq!((_seen(&drop_down), drop_down.slide.position()), ((Phase::Hidden, false), 0.0), "{phase:?}");
            }
            _press(&drop_down);
            pump("the window to be down", || _seen(&drop_down).0 == Phase::Shown);
            assert_eq!((_seen(&drop_down), drop_down.slide.position()), ((Phase::Shown, true), 1.0));
        });
    }

    #[test]
    fn the_handlers_do_not_own_the_drop_down() {
        _gtk("the_handlers_do_not_own_the_drop_down", |drop_down| {
            drop_down.toggle();
            assert_eq!(Rc::strong_count(&drop_down), 1, "only the activate closure owns it");
            // The pages go with the window: `on_empty` must tolerate it.
            drop_down.content.window.destroy();
            assert_eq!(drop_down.machine.borrow().phase(), Phase::Hidden);
            assert_eq!(Rc::strong_count(&drop_down), 1);
        });
    }

    /// A small dialog for `parent`, visible and with the focus.
    fn _dialog(parent: &gtk::Window) -> gtk::Window {
        let dialog = gtk::Window::builder().transient_for(parent).build();
        dialog.present();
        pump("the dialog to get the focus", || dialog.is_active());
        dialog
    }

    /// Longer than the time after which a focus loss counts.
    const PAST_FOCUS_LOSS_MS: u64 = FOCUS_LOSS_DELAY_MS + 100;

    /// Show `drop_down`, with the focus and the option to hide on focus loss
    /// set to `hide`. The test display has no window manager: GTK takes the
    /// focus by itself, and the pointer goes to a corner because a window
    /// under it counts as focused when no other one is.
    fn _show_focused(drop_down: &Rc<DropDown>, hide: bool) {
        opusdm_ui::with_x11(|x11| Ok(x11.conn().warp_pointer(x11rb::NONE, x11.root(), 0, 0, 0, 0, i16::MAX, i16::MAX)?.check()?)).unwrap();
        let config = crate::config::TerminalConfig { drop_down_hide_on_focus_loss: hide, ..Default::default() };
        drop_down.shared.set_config(config);
        _press(drop_down);
        assert_eq!(_seen(drop_down), (Phase::Shown, true));
        pump("the window to get the focus", || drop_down.content.window.is_active());
    }

    /// Take the focus away from every window and wait until `drop_down` knows.
    fn _take_focus(drop_down: &DropDown) {
        use x11rb::protocol::xproto::InputFocus;
        opusdm_ui::with_x11(|x11| Ok(x11.conn().set_input_focus(InputFocus::NONE, x11rb::NONE, x11rb::CURRENT_TIME)?.check()?)).unwrap();
        pump("the window to lose the focus", || !drop_down.content.window.is_active());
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
    fn a_press_on_another_desktop_brings_the_window_here() {
        _gtk("a_press_on_another_desktop_brings_the_window_here", |drop_down| {
            let xid = |drop_down: &DropDown| opusdm_ui::x11_window_id(&drop_down.content.window).expect("an X11 window");
            // The test plays the window manager, which writes both.
            let set = |window: Option<u32>, name: &'static str, value: Option<u32>| {
                opusdm_ui::with_x11(|x11| x11.set_cardinal(window.unwrap_or(x11.root()), name, value)).unwrap();
            };
            drop_down.toggle();
            set(None, "_NET_CURRENT_DESKTOP", Some(1));
            set(Some(xid(&drop_down)), "_NET_WM_DESKTOP", Some(0));
            _press(&drop_down);
            let after_first = _seen(&drop_down);
            set(Some(xid(&drop_down)), "_NET_WM_DESKTOP", Some(1));
            _press(&drop_down);
            let after_second = _seen(&drop_down);
            set(None, "_NET_CURRENT_DESKTOP", None);
            assert_eq!((after_first, after_second), ((Phase::Shown, true), (Phase::Hidden, false)));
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
