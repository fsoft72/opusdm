//! `SlideBin`: a container that slides its only child in from the top edge.
//! The child always gets the full size of the container and is only moved, so
//! a terminal inside it is never resized (`gtk::Revealer` would allocate it
//! again on every frame and its shells would redraw).

use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

/// Time in milliseconds of a slide over the whole height.
pub const SLIDE_MS: f64 = 150.0;

/// Tag of the log lines.
const TAG: &str = "opusdm-terminal";

/// Ease-out cubic of `t`, clamped to 0..1: fast at the start, slow at the end.
fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// Duration of a slide from `from` to `to`, scaled by the distance.
fn slide_duration_ms(from: f64, to: f64) -> f64 {
    SLIDE_MS * (to - from).abs()
}

/// Position `elapsed_ms` after the start of a slide lasting `duration_ms`;
/// exactly `to` once the time is over.
fn slide_position(from: f64, to: f64, elapsed_ms: f64, duration_ms: f64) -> f64 {
    if elapsed_ms >= duration_ms { return to; }
    from + (to - from) * ease_out_cubic(elapsed_ms / duration_ms)
}

mod imp {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// A running slide.
    pub struct Slide {
        pub from: f64,
        pub to: f64,
        /// Frame time of the first tick, in microseconds.
        pub start_us: Option<i64>,
        pub on_end: Box<dyn Fn()>,
        /// The tick callback moving the child; `None` only while it is added.
        pub tick: Option<gtk::TickCallbackId>,
    }

    /// Where the child is and the slide moving it, if any.
    pub struct SlideBin {
        pub position: Cell<f64>,
        pub slide: RefCell<Option<Slide>>,
    }

    impl Default for SlideBin {
        /// The child in place, not moving.
        fn default() -> Self {
            Self { position: Cell::new(1.0), slide: RefCell::new(None) }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SlideBin {
        const NAME: &'static str = "OpusdmSlideBin";
        type Type = super::SlideBin;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for SlideBin {
        /// The part of the child above the top edge is not drawn.
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_overflow(gtk::Overflow::Hidden);
        }

        /// Stop a running slide and let the child go.
        fn dispose(&self) {
            self.obj()._cancel();
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for SlideBin {
        /// Expands when the child does, unless set on the container itself.
        /// Needed because the binding replaces the GTK default that looks at
        /// the children.
        fn compute_expand(&self, hexpand: &mut bool, vexpand: &mut bool) {
            let obj = self.obj();
            let Some(child) = obj.first_child() else { return };
            if !obj.is_hexpand_set() { *hexpand = child.compute_expand(gtk::Orientation::Horizontal); }
            if !obj.is_vexpand_set() { *vexpand = child.compute_expand(gtk::Orientation::Vertical); }
        }

        /// The container never has the focus itself: the child takes it.
        fn grab_focus(&self) -> bool {
            self.obj().first_child().is_some_and(|c| c.grab_focus())
        }

        /// The request mode of the child.
        fn request_mode(&self) -> gtk::SizeRequestMode {
            self.obj().first_child().map_or(gtk::SizeRequestMode::ConstantSize, |c| c.request_mode())
        }

        /// The size of the child, wherever it is.
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            self.obj().first_child().map_or((0, 0, -1, -1), |c| c.measure(orientation, for_size))
        }

        /// The child gets the full size, moved up by the part still hidden.
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let Some(child) = self.obj().first_child() else { return };
            let y = ((self.position.get() - 1.0) * f64::from(height)) as f32;
            let transform = gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(0.0, y));
            child.allocate(width, height, baseline, Some(transform));
        }

        /// An unmapped widget gets no more frames: drop a running slide, its
        /// `on_end` included.
        fn unmap(&self) {
            if self.obj()._cancel() {
                opusdm_ipc::err_log!(TAG, "drop-down: slide dropped, unmapped before its end");
            }
            self.parent_unmap();
        }
    }
}

glib::wrapper! {
    /// A single-child container sliding its child from the top edge; see the
    /// module doc.
    pub struct SlideBin(ObjectSubclass<imp::SlideBin>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl SlideBin {
    /// A container showing `child` in place (position 1.0).
    pub fn new(child: &impl IsA<gtk::Widget>) -> Self {
        let bin: Self = glib::Object::new();
        child.set_parent(&bin);
        bin
    }

    /// The child, until the container is disposed.
    pub fn child(&self) -> Option<gtk::Widget> {
        self.first_child()
    }

    /// Where the child is: 0.0 above the top edge, 1.0 in place.
    pub fn position(&self) -> f64 {
        self.imp().position.get()
    }

    /// Put the child at `position` (clamped to 0..1) at once. A running slide
    /// is cancelled: its `on_end` is never called.
    pub fn set_position(&self, position: f64) {
        self._cancel();
        self._place(position.clamp(0.0, 1.0));
    }

    /// Slide the child from where it is to `target` (clamped to 0..1). A
    /// running slide is replaced: its `on_end` is never called. `on_end` is
    /// called once, when `target` is reached; it may slide again. With the
    /// animations off, already at `target` or with no frames to animate on
    /// (not mapped), the move and the call happen before this returns. The
    /// container owns `on_end` while the slide runs: capture the container, its
    /// window and whatever owns them weakly, or they keep each other alive.
    pub fn slide_to(&self, target: f64, on_end: impl Fn() + 'static) {
        self._cancel();
        let (from, to) = (self.position(), target.clamp(0.0, 1.0));
        let animate = from != to
            && self.is_mapped()
            && self.frame_clock().is_some()
            && self.settings().is_gtk_enable_animations();
        if !animate {
            self._place(to);
            on_end();
            return;
        }
        let slide = imp::Slide { from, to, start_us: None, on_end: Box::new(on_end), tick: None };
        self.imp().slide.replace(Some(slide));
        let tick = self.add_tick_callback(|bin, clock| bin._tick(clock.frame_time()));
        if let Some(slide) = self.imp().slide.borrow_mut().as_mut() {
            slide.tick = Some(tick);
        }
    }

    /// Move the child and ask for a new allocation of the container.
    fn _place(&self, position: f64) {
        self.imp().position.set(position);
        self.queue_allocate();
    }

    /// Remove the running slide without calling its `on_end`; true when there
    /// was one.
    fn _cancel(&self) -> bool {
        // Taken in its own statement: dropping `on_end` must not happen with
        // the state borrowed.
        let slide = self.imp().slide.take();
        let Some(slide) = slide else { return false };
        if let Some(tick) = slide.tick { tick.remove(); }
        true
    }

    /// One frame of the running slide, at `now_us` of the frame clock. On the
    /// last one the tick callback is removed, then `on_end` runs.
    fn _tick(&self, now_us: i64) -> glib::ControlFlow {
        let (position, done) = {
            let mut running = self.imp().slide.borrow_mut();
            let Some(slide) = running.as_mut() else {
                opusdm_ipc::err_log!(TAG, "drop-down: tick without a slide, removed");
                return glib::ControlFlow::Break;
            };
            let start_us = *slide.start_us.get_or_insert(now_us);
            let elapsed_ms = (now_us - start_us) as f64 / 1000.0;
            let position = slide_position(slide.from, slide.to, elapsed_ms, slide_duration_ms(slide.from, slide.to));
            (position, position == slide.to)
        };
        self._place(position);
        if !done { return glib::ControlFlow::Continue; }
        let slide = self.imp().slide.take();
        if let Some(imp::Slide { on_end, tick, .. }) = slide {
            if let Some(tick) = tick { tick.remove(); }
            on_end();
        }
        glib::ControlFlow::Break
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::glib;
    use std::cell::{Cell, RefCell};
    use std::io::Write;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    /// Run `body` on the GTK thread; say so on stderr when it is skipped.
    fn _gtk(name: &str, body: impl FnOnce() + Send + 'static) {
        if !crate::gtk_test::run(body) {
            let _ = writeln!(std::io::stderr(), "SKIPPED: no display, {name} did not run");
        }
    }

    /// Iterate the main context until `done` answers true; fail after 5 s.
    fn _pump(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Iterate the main context for `ms` milliseconds.
    fn _run_for(ms: u64) {
        let start = Instant::now();
        _pump("the time to pass", || start.elapsed() >= Duration::from_millis(ms));
    }

    /// An undecorated 400x200 window showing a `SlideBin` around `child`,
    /// returned once both are allocated.
    fn _window(child: &impl IsA<gtk::Widget>) -> (gtk::Window, SlideBin) {
        let bin = SlideBin::new(child);
        let window = gtk::Window::builder().default_width(400).default_height(200).decorated(false).build();
        window.set_child(Some(&bin));
        window.present();
        // The width of a child with CSS padding (an entry) is less than 400.
        let child = child.clone().upcast::<gtk::Widget>();
        _pump("the first allocation", || bin.width() == 400 && bin.height() == 200 && child.width() > 0);
        (window, bin)
    }

    /// Sets `gtk-enable-animations` and puts the old value back when dropped:
    /// all GTK tests share one `Settings` object.
    struct Animations(bool);

    impl Animations {
        /// Turn the animations on or off until the returned value is dropped.
        fn set(on: bool) -> Self {
            let settings = gtk::Settings::default().expect("GTK settings");
            let before = settings.is_gtk_enable_animations();
            settings.set_gtk_enable_animations(on);
            Self(before)
        }
    }

    impl Drop for Animations {
        /// Restore the value found by [`Animations::set`].
        fn drop(&mut self) {
            if let Some(settings) = gtk::Settings::default() {
                settings.set_gtk_enable_animations(self.0);
            }
        }
    }

    /// A counter and an `on_end` callback that increments it.
    fn _counter() -> (Rc<Cell<u32>>, impl Fn() + 'static) {
        let count = Rc::new(Cell::new(0));
        let seen = count.clone();
        (count, move || seen.set(seen.get() + 1))
    }

    /// Move the running slide of `bin` to a third of its duration with made-up
    /// frame times. The main context does not run, so no real frame can end
    /// the slide first, however slow the machine is.
    fn _advance(bin: &SlideBin) {
        let start_us = 1_000_000;
        assert_eq!(bin._tick(start_us), glib::ControlFlow::Continue);
        assert_eq!(bin._tick(start_us + (SLIDE_MS * 1000.0 / 3.0) as i64), glib::ControlFlow::Continue);
    }

    #[test]
    fn the_easing_starts_fast_and_ends_on_the_target() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(0.5), 0.875);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        assert_eq!(ease_out_cubic(-1.0), 0.0);
    }

    #[test]
    fn the_duration_follows_the_distance_left() {
        assert_eq!(slide_duration_ms(0.0, 1.0), SLIDE_MS);
        assert_eq!(slide_duration_ms(1.0, 0.0), SLIDE_MS);
        assert_eq!(slide_duration_ms(0.75, 1.0), SLIDE_MS / 4.0);
    }

    #[test]
    fn the_position_goes_from_start_to_target() {
        assert_eq!(slide_position(0.2, 1.0, 0.0, 100.0), 0.2);
        assert_eq!(slide_position(0.0, 1.0, 50.0, 100.0), 0.875);
        assert_eq!(slide_position(1.0, 0.0, 50.0, 100.0), 0.125);
        assert_eq!(slide_position(0.2, 1.0, 100.0, 100.0), 1.0);
        assert_eq!(slide_position(1.0, 0.0, 500.0, 100.0), 0.0);
    }

    #[test]
    fn the_child_keeps_its_size_at_every_position() {
        _gtk("the_child_keeps_its_size_at_every_position", || {
            let area = gtk::DrawingArea::new();
            let resizes = Rc::new(Cell::new(0));
            let seen = resizes.clone();
            area.connect_resize(move |_, _, _| seen.set(seen.get() + 1));
            let (window, bin) = _window(&area);
            assert_eq!(bin.child(), Some(area.clone().upcast()));
            assert_eq!(bin.position(), 1.0);
            assert_eq!(bin.overflow(), gtk::Overflow::Hidden);
            for (position, y) in [(0.0, -200.0), (0.3, -140.0), (1.0, 0.0)] {
                bin.set_position(position);
                assert_eq!(bin.position(), position);
                _pump("the child to move", || area.compute_bounds(&bin).is_some_and(|b| (b.y() - y).abs() < 0.5));
                assert_eq!((area.width(), area.height()), (400, 200));
            }
            assert_eq!(resizes.get(), 1);
            window.destroy();
        });
    }

    #[test]
    fn an_animated_slide_never_resizes_the_child() {
        _gtk("an_animated_slide_never_resizes_the_child", || {
            let _on = Animations::set(true);
            let area = gtk::DrawingArea::new();
            let resizes = Rc::new(Cell::new(0));
            let seen = resizes.clone();
            area.connect_resize(move |_, _, _| seen.set(seen.get() + 1));
            let (window, bin) = _window(&area);
            for target in [0.0, 1.0] {
                let (ends, on_end) = _counter();
                bin.slide_to(target, on_end);
                assert_eq!(ends.get(), 0, "the slide to {target} is animated");
                _pump("the slide to end", || ends.get() == 1);
                assert_eq!((area.width(), area.height()), (400, 200));
            }
            _run_for(50);
            assert_eq!(resizes.get(), 1, "only the first allocation");
            window.destroy();
        });
    }

    #[test]
    fn a_dropped_slide_releases_its_closure_and_the_bin() {
        _gtk("a_dropped_slide_releases_its_closure_and_the_bin", || {
            let _on = Animations::set(true);
            for how in ["cancel", "unmap", "destroy"] {
                let (window, bin) = _window(&gtk::DrawingArea::new());
                let token = Rc::new(());
                let held = Rc::downgrade(&token);
                bin.slide_to(0.0, move || drop(token.clone()));
                _advance(&bin);
                assert!(held.upgrade().is_some(), "{how}: the running slide owns the closure");
                match how {
                    "cancel" => bin.set_position(1.0),
                    "unmap" => window.set_visible(false),
                    _ => window.destroy(),
                }
                assert!(held.upgrade().is_none(), "{how}: the closure is released");
                if how != "destroy" { window.destroy(); }
                let weak = bin.downgrade();
                drop((window, bin));
                _pump("the bin to be finalized", || weak.upgrade().is_none());
            }
        });
    }

    #[test]
    fn a_new_slide_replaces_the_running_one() {
        _gtk("a_new_slide_replaces_the_running_one", || {
            let (window, bin) = _window(&gtk::DrawingArea::new());
            {
                let _off = Animations::set(false);
                let (ends, on_end) = _counter();
                bin.slide_to(0.0, on_end);
                assert_eq!((bin.position(), ends.get()), (0.0, 1));
                _run_for(50);
                assert_eq!(ends.get(), 1);
            }
            let _on = Animations::set(true);
            bin.set_position(1.0);
            let (first, on_first) = _counter();
            bin.slide_to(0.0, on_first);
            assert_eq!(bin.position(), 1.0, "an animated slide does not jump");
            _advance(&bin);
            let from = bin.position();
            assert!(from > 0.0 && from < 1.0, "the slide is still running, at {from}");
            let (second, on_second) = _counter();
            bin.slide_to(1.0, on_second);
            assert_eq!(bin.position(), from, "the second slide starts where the first was");
            _advance(&bin);
            assert!(bin.position() > from, "the second slide goes the other way");
            let lowest = Cell::new(from);
            _pump("the second slide to end", || {
                lowest.set(lowest.get().min(bin.position()));
                second.get() > 0
            });
            _run_for(SLIDE_MS as u64 * 2);
            assert_eq!((first.get(), second.get(), bin.position(), lowest.get()), (0, 1, 1.0, from));
            window.destroy();
        });
    }

    #[test]
    fn a_slide_to_the_current_position_ends_at_once() {
        _gtk("a_slide_to_the_current_position_ends_at_once", || {
            let _on = Animations::set(true);
            let (window, bin) = _window(&gtk::DrawingArea::new());
            let (ends, on_end) = _counter();
            bin.slide_to(1.0, on_end);
            assert_eq!(ends.get(), 1);
            window.destroy();
        });
    }

    #[test]
    fn set_position_and_unmap_drop_the_pending_on_end() {
        _gtk("set_position_and_unmap_drop_the_pending_on_end", || {
            let _on = Animations::set(true);
            let (window, bin) = _window(&gtk::DrawingArea::new());

            let (ends, on_end) = _counter();
            bin.slide_to(0.0, on_end);
            _advance(&bin);
            bin.set_position(1.0);
            _run_for(SLIDE_MS as u64 * 2);
            assert_eq!((ends.get(), bin.position()), (0, 1.0));

            let (ends, on_end) = _counter();
            bin.slide_to(0.0, on_end);
            _advance(&bin);
            window.set_visible(false);
            let stopped = bin.position();
            window.set_visible(true);
            _run_for(SLIDE_MS as u64 * 2);
            assert_eq!((ends.get(), bin.position()), (0, stopped));
            window.destroy();

            let (window, bin) = _window(&gtk::DrawingArea::new());
            let (ends, on_end) = _counter();
            bin.slide_to(0.0, on_end);
            _advance(&bin);
            window.destroy();
            _run_for(SLIDE_MS as u64 * 2);
            assert_eq!(ends.get(), 0);
        });
    }

    #[test]
    fn a_slide_of_an_unmapped_bin_ends_at_once() {
        _gtk("a_slide_of_an_unmapped_bin_ends_at_once", || {
            let _on = Animations::set(true);
            let bin = SlideBin::new(&gtk::DrawingArea::new());
            let (ends, on_end) = _counter();
            bin.slide_to(0.0, on_end);
            assert_eq!((ends.get(), bin.position()), (1, 0.0));
        });
    }

    #[test]
    fn on_end_may_slide_and_set_the_position() {
        _gtk("on_end_may_slide_and_set_the_position", || {
            let _on = Animations::set(true);
            let (window, bin) = _window(&gtk::DrawingArea::new());
            let log = Rc::new(RefCell::new(Vec::new()));
            let (seen, weak) = (log.clone(), bin.downgrade());
            bin.slide_to(0.0, move || {
                let bin = weak.upgrade().expect("the bin is alive");
                seen.borrow_mut().push(bin.position());
                let (seen, weak) = (seen.clone(), weak.clone());
                bin.slide_to(1.0, move || {
                    let bin = weak.upgrade().expect("the bin is alive");
                    seen.borrow_mut().push(bin.position());
                    bin.set_position(0.5);
                });
            });
            _pump("both slides to end", || log.borrow().len() == 2);
            _run_for(SLIDE_MS as u64 * 2);
            assert_eq!((log.borrow().clone(), bin.position()), (vec![0.0, 1.0], 0.5));
            window.destroy();
        });
    }

    #[test]
    fn focus_and_expand_go_through_to_the_child() {
        _gtk("focus_and_expand_go_through_to_the_child", || {
            let entry = gtk::Entry::new();
            entry.set_hexpand(true);
            let (window, bin) = _window(&entry);
            assert!(bin.compute_expand(gtk::Orientation::Horizontal));
            assert!(!bin.compute_expand(gtk::Orientation::Vertical));
            for orientation in [gtk::Orientation::Horizontal, gtk::Orientation::Vertical] {
                assert_eq!(bin.measure(orientation, -1), entry.measure(orientation, -1));
            }
            gtk::prelude::GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
            assert!(bin.grab_focus());
            let focus = gtk::prelude::GtkWindowExt::focus(&window).expect("something has the focus");
            assert!(focus.is_ancestor(&entry) || focus == entry);
            gtk::prelude::GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
            assert!(bin.child_focus(gtk::DirectionType::TabForward));
            let focus = gtk::prelude::GtkWindowExt::focus(&window).expect("something has the focus");
            assert!(focus.is_ancestor(&entry) || focus == entry);
            window.destroy();
        });
    }
}
