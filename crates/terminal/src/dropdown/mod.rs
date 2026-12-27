//! The Guake-style drop-down window of `opusdm-terminal`: one resident window
//! at the top of the monitor, shown and hidden by every
//! `opusdm-terminal --drop-down`.

mod focus;
pub mod log;
mod place;
pub(crate) mod slide;
mod state;

// `Hold` is only named inside, but it is the type `hold` gives out.
#[allow(unused_imports)]
pub use focus::{hold, Hold};

use crate::shared::Shared;
use crate::window::{self, Content};
use focus::Focus;
use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use opusdm_ui::MonitorRect;
use slide::SlideBin;
use state::{Effect, Machine, Phase};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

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

/// The drop-down window and its state. The activate closure of the
/// application owns the only `Rc` for the whole run; every handler, slide and
/// timer holds a `Weak` and logs when it is gone.
pub struct DropDown {
    /// First, so its handler is disconnected before anything else goes.
    focus: Focus,
    shared: Rc<Shared>,
    content: Content,
    slide: SlideBin,
    machine: RefCell<Machine>,
    /// Where the window was last placed; `None` outside X11.
    geometry: Cell<Option<MonitorRect>>,
}

impl DropDown {
    /// Build the window, hidden and without tabs.
    pub fn new(shared: &Rc<Shared>) -> Rc<Self> {
        let drop_down = Rc::new_cyclic(|weak| {
            let on_empty = Self::_handler(weak, "last tab closed", |d| d._request(Machine::hide));
            let content = window::build_window(shared, move |_| on_empty());
            content.window.set_decorated(false);
            place::init_layer(&content.window);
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
                focus: Focus::default(),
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
        drop_down._track_focus();
        drop_down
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
            Effect::Unmap => {
                place::before_unmap(&self.content.window);
                self.content.window.set_visible(false);
            }
        }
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
        self._ask_focus();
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

/// Milliseconds of the monotonic clock.
fn _now_ms() -> u64 {
    u64::try_from(glib::monotonic_time() / 1000).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gtk_test::{pump, run_for, Animations};
    use state::FOCUS_LOSS_DELAY_MS;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;

    /// Run `body` on the GTK thread with a new drop-down and the animations
    /// off; say so on stderr when it is skipped. Every test has its own
    /// application id (see the tests of `window.rs`).
    pub(super) fn _gtk(name: &str, body: impl FnOnce(Rc<DropDown>) + Send + 'static) {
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
    pub(super) fn _press(drop_down: &Rc<DropDown>) {
        run_for(state::TOGGLE_REPEAT_MS + 10);
        drop_down.toggle();
    }

    /// The phase of the machine and whether the window is mapped.
    pub(super) fn _seen(drop_down: &DropDown) -> (Phase, bool) {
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

    /// Longer than the time after which a focus loss counts.
    pub(super) const PAST_FOCUS_LOSS_MS: u64 = FOCUS_LOSS_DELAY_MS + 100;

    /// Show `drop_down`, with the focus and the option to hide on focus loss
    /// set to `hide`. The test display has no window manager: GTK takes the
    /// focus by itself, and the pointer goes to a corner because a window
    /// under it counts as focused when no other one is.
    pub(super) fn _show_focused(drop_down: &Rc<DropDown>, hide: bool) {
        opusdm_ui::with_x11(|x11| Ok(x11.conn().warp_pointer(x11rb::NONE, x11.root(), 0, 0, 0, 0, i16::MAX, i16::MAX)?.check()?)).unwrap();
        let config = crate::config::TerminalConfig { drop_down_hide_on_focus_loss: hide, ..Default::default() };
        drop_down.shared.set_config(config);
        _press(drop_down);
        assert_eq!(_seen(drop_down), (Phase::Shown, true));
        pump("the window to get the focus", || drop_down.content.window.is_active());
    }

    /// Take the focus away from every window and wait until `drop_down` knows.
    pub(super) fn _take_focus(drop_down: &DropDown) {
        use x11rb::protocol::xproto::InputFocus;
        opusdm_ui::with_x11(|x11| Ok(x11.conn().set_input_focus(InputFocus::NONE, x11rb::NONE, x11rb::CURRENT_TIME)?.check()?)).unwrap();
        pump("the window to lose the focus", || !drop_down.content.window.is_active());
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
}
