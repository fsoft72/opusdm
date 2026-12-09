//! The continuous view of a PDF or a comic: every page one under the other in
//! a scrolled column, so the wheel scrolls through the whole document. Only
//! the pages near the view have a picture (the window hands them in and takes
//! them back); the others are blank boxes of the right size. Ctrl+wheel zooms
//! around the pointer, a drag with the middle button (or Shift+drag) pans.
//!
//! Search marks and the picked text are drawn over the pages, multiplied, so
//! a page picture is never redrawn for them; a sharper window of a zoomed page
//! (the detail) is drawn over its page.

use crate::loader::{Mark, RawImage};
use crate::page_layout::{fit_zoom, turn_point, unturn_point, PageLayout, PAGE_GAP};
use crate::zoom::{anchored_scroll, Mode, Zoom};
use gtk4 as gtk;
use gtk::{gdk, glib, graphene, gsk};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

/// A box `(x0, y0, x1, y1)` in pixels.
pub type PixelBox = (f64, f64, f64, f64);

/// Colour of a page whose picture is not there yet.
const BLANK_PAGE: gdk::RGBA = gdk::RGBA::new(0.92, 0.92, 0.92, 1.0);

/// A sharper picture of part of a page and what it was made for.
struct PageDetail {
    texture: gdk::Texture,
    /// Where it goes on the unturned page at `zoom`, in pixels on screen.
    rect: (f64, f64, f64, f64),
    zoom: f64,
    rotation: u16,
}

/// What the canvas draws.
#[derive(Default)]
struct Scene {
    layout: PageLayout,
    /// Size of each page picture, unturned.
    base: Vec<(f64, f64)>,
    /// Screen pixels per picture pixel, and the rotation.
    zoom: f64,
    rotation: u16,
    /// Draw with the nearest neighbour filter instead of smoothing.
    sharp: bool,
    pages: HashMap<usize, gdk::Texture>,
    details: HashMap<usize, PageDetail>,
    /// Boxes to tint, in pixels of the unturned page picture.
    marks: HashMap<usize, Vec<Mark>>,
    /// The part of the column in the view, `y0..y1`: only its pages are drawn.
    view: (f64, f64),
}

impl Scene {
    /// Draw the pages in the view on a canvas `width` wide.
    fn draw(&self, snapshot: &gtk::Snapshot, width: f64) {
        let pages = self.layout.visible(self.view.0, self.view.1);
        for index in pages {
            let (x0, y0, _, _) = self.layout.page_box(index, width);
            snapshot.save();
            snapshot.translate(&graphene::Point::new(x0 as f32, y0 as f32));
            self._draw_page(snapshot, index);
            snapshot.restore();
        }
    }

    /// Draw page `index` with its top-left corner at the origin: the
    /// snapshot is turned so the unturned page can be drawn as it is.
    fn _draw_page(&self, snapshot: &gtk::Snapshot, index: usize) {
        let base = self.base.get(index).copied().unwrap_or((1.0, 1.0));
        let (w, h) = (base.0 * self.zoom, base.1 * self.zoom);
        let (shift, angle) = match self.rotation {
            90 => ((h, 0.0), 90.0),
            180 => ((w, h), 180.0),
            270 => ((0.0, w), 270.0),
            _ => ((0.0, 0.0), 0.0),
        };
        snapshot.translate(&graphene::Point::new(shift.0 as f32, shift.1 as f32));
        if angle != 0.0 { snapshot.rotate(angle); }
        let area = graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
        let marks = self.marks.get(&index).filter(|m| !m.is_empty());
        if marks.is_some() { snapshot.push_blend(gsk::BlendMode::Multiply); }
        match self.pages.get(&index) {
            Some(texture) => {
                let filter = if self.sharp { gsk::ScalingFilter::Nearest } else { gsk::ScalingFilter::Trilinear };
                snapshot.append_scaled_texture(texture, filter, &area);
            }
            None => snapshot.append_color(&BLANK_PAGE, &area),
        }
        if let Some(d) = self.details.get(&index).filter(|d| d.zoom == self.zoom && d.rotation == self.rotation) {
            let rect = graphene::Rect::new(d.rect.0 as f32, d.rect.1 as f32, (d.rect.2 - d.rect.0) as f32, (d.rect.3 - d.rect.1) as f32);
            snapshot.append_scaled_texture(&d.texture, gsk::ScalingFilter::Trilinear, &rect);
        }
        let Some(marks) = marks else { return };
        snapshot.pop();
        let z = self.zoom;
        for &((x0, y0, x1, y1), [r, g, b]) in marks {
            let color = gdk::RGBA::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0);
            snapshot.append_color(&color, &graphene::Rect::new((x0 * z) as f32, (y0 * z) as f32, ((x1 - x0) * z) as f32, ((y1 - y0) * z) as f32));
        }
        snapshot.pop();
    }
}

mod imp {
    use super::*;

    /// The widget that draws the column of pages; its size is the column's.
    #[derive(Default)]
    pub struct PageCanvas {
        pub(super) scene: RefCell<Scene>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PageCanvas {
        const NAME: &'static str = "OpusdmPageCanvas";
        type Type = super::PageCanvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for PageCanvas {}

    impl WidgetImpl for PageCanvas {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let scene = self.scene.borrow();
            let size = if orientation == gtk::Orientation::Horizontal { scene.layout.width } else { scene.layout.height };
            let size = size.ceil() as i32;
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.scene.borrow().draw(snapshot, self.obj().width() as f64);
        }
    }
}

glib::wrapper! {
    /// Draws the column of pages of the continuous view.
    pub struct PageCanvas(ObjectSubclass<imp::PageCanvas>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

/// Where the view goes after the pages are laid out again.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// The point at this place of the view (its middle when `None`) stays where it is.
    Point(Option<(f64, f64)>),
    /// The page shows from its top.
    PageTop(usize),
}

/// A function the view calls when what is on screen may have changed.
type Notify = RefCell<Option<Box<dyn Fn()>>>;

/// The continuous view: a scrolled column of pages.
pub struct ContinuousView {
    pub root: gtk::ScrolledWindow,
    canvas: PageCanvas,
    zoom: Cell<Zoom>,
    /// Pointer position over the view, the point a zoom step keeps in place.
    pointer: Cell<Option<(f64, f64)>>,
    /// A plain left drag selects text (a PDF), so only Shift+drag pans.
    select_drag: Rc<Cell<bool>>,
    /// The fit zoom is checked again once the view has its new size.
    refit_queued: Cell<bool>,
    /// Bumped by every scroll the view asks for: a scroll waiting for the
    /// next layout is dropped when a newer one was asked meanwhile.
    scroll_epoch: Rc<Cell<u64>>,
    /// Called after the scroll, the zoom, the rotation or the view size changed.
    on_view_changed: Notify,
    /// Called after the wheel changed the zoom.
    on_wheel_zoom: Notify,
}

impl ContinuousView {
    /// Build the empty view.
    pub fn new() -> Rc<Self> {
        let canvas: PageCanvas = glib::Object::new();
        let root = gtk::ScrolledWindow::new();
        root.set_child(Some(&canvas));
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.add_css_class("viewer-stage");
        let this = Rc::new(ContinuousView { root, canvas, zoom: Cell::new(Zoom::default()), pointer: Cell::new(None), select_drag: Rc::new(Cell::new(false)), refit_queued: Cell::new(false), scroll_epoch: Rc::new(Cell::new(0)), on_view_changed: RefCell::new(None), on_wheel_zoom: RefCell::new(None) });
        this._wire_pointer();
        this._wire_wheel();
        this._wire_drag();
        this._wire_view_changes();
        this
    }

    /// The widget the pages are drawn on, for the link and selection
    /// controllers: its coordinates are the ones of [`Self::hit`].
    pub fn canvas(&self) -> &gtk::Widget {
        self.canvas.upcast_ref()
    }

    /// Run `changed` after the scroll, the zoom, the rotation or the size of the view changed.
    pub fn connect_view_changed(&self, changed: impl Fn() + 'static) {
        *self.on_view_changed.borrow_mut() = Some(Box::new(changed));
    }

    /// Run `notify` after every wheel zoom.
    pub fn connect_wheel_zoom(&self, notify: impl Fn() + 'static) {
        *self.on_wheel_zoom.borrow_mut() = Some(Box::new(notify));
    }

    /// `true` while a plain drag selects text: the drag pans only with Shift.
    pub fn set_select_drag(&self, on: bool) {
        self.select_drag.set(on);
    }

    /// Show a new document whose page pictures have the `base` sizes: no
    /// picture yet, fit mode, no rotation, scrolled to the top.
    pub fn set_document(&self, base: Vec<(f64, f64)>) {
        {
            let mut scene = self.canvas.imp().scene.borrow_mut();
            let sharp = scene.sharp;
            *scene = Scene { base, sharp, ..Scene::default() };
        }
        self.zoom.set(Zoom::default());
        self._relayout(Place::Point(None));
        self.root.hadjustment().set_value(0.0);
        self.root.vadjustment().set_value(0.0);
    }

    /// Drop the document and every picture.
    pub fn clear(&self) {
        self.set_document(Vec::new());
    }

    /// Size of the picture of page `index`, unturned.
    pub fn base_size(&self, index: usize) -> Option<(f64, f64)> {
        self.canvas.imp().scene.borrow().base.get(index).copied()
    }

    /// Give page `index` its picture. A picture of another size than the one
    /// expected changes the layout, keeping the view where it is.
    pub fn set_page(&self, index: usize, raw: &RawImage) {
        let size = (raw.width as f64, raw.height as f64);
        let resized = {
            let mut scene = self.canvas.imp().scene.borrow_mut();
            let Some(base) = scene.base.get_mut(index) else { return };
            let resized = (base.0 - size.0).abs() > 0.5 || (base.1 - size.1).abs() > 0.5;
            *base = size;
            scene.pages.insert(index, raw.texture(0));
            resized
        };
        if resized { self._relayout(Place::Point(Some((0.0, 0.0)))); } else { self.canvas.queue_draw(); }
    }

    /// True when page `index` has its picture.
    pub fn has_page(&self, index: usize) -> bool {
        self.canvas.imp().scene.borrow().pages.contains_key(&index)
    }

    /// Drop the pictures (and details) of the pages not in `keep`.
    pub fn keep_pages(&self, keep: &Range<usize>) {
        let mut scene = self.canvas.imp().scene.borrow_mut();
        scene.pages.retain(|i, _| keep.contains(i));
        scene.details.retain(|i, _| keep.contains(i));
    }

    /// Set the boxes tinted on page `index` (pixels of its unturned picture).
    pub fn set_marks(&self, index: usize, marks: Vec<Mark>) {
        let mut scene = self.canvas.imp().scene.borrow_mut();
        if marks.is_empty() { scene.marks.remove(&index); } else { scene.marks.insert(index, marks); }
        drop(scene);
        self.canvas.queue_draw();
    }

    /// Remove every tinted box.
    pub fn clear_marks(&self) {
        self.canvas.imp().scene.borrow_mut().marks.clear();
        self.canvas.queue_draw();
    }

    /// Draw `raw` over page `index`: its top-left pixel is the pixel `origin`
    /// of the unturned page at `zoom`. It shows while the zoom and the
    /// rotation stay the ones it was made for.
    pub fn set_detail(&self, index: usize, raw: &RawImage, origin: (f64, f64), zoom: f64, rotation: u16) {
        let rect = (origin.0, origin.1, origin.0 + raw.width as f64, origin.1 + raw.height as f64);
        self.canvas.imp().scene.borrow_mut().details.insert(index, PageDetail { texture: raw.texture(0), rect, zoom, rotation });
        self.canvas.queue_draw();
    }

    /// Drop every detail.
    pub fn clear_details(&self) {
        self.canvas.imp().scene.borrow_mut().details.clear();
        self.canvas.queue_draw();
    }

    /// Smooth (`false`) or sharp pixels.
    pub fn set_sharp(&self, sharp: bool) {
        self.canvas.imp().scene.borrow_mut().sharp = sharp;
        self.canvas.queue_draw();
    }

    /// The part of the column in the view, `(x0, y0, x1, y1)`.
    fn _view_box(&self) -> (f64, f64, f64, f64) {
        let (h, v) = (self.root.hadjustment(), self.root.vadjustment());
        (h.value(), v.value(), h.value() + h.page_size(), v.value() + v.page_size())
    }

    /// The pages that show in the view, even in part.
    pub fn visible_pages(&self) -> Range<usize> {
        let (_, y0, _, y1) = self._view_box();
        self.canvas.imp().scene.borrow().layout.visible(y0, y1)
    }

    /// The page being read: the one at the top of the view.
    pub fn current_page(&self) -> usize {
        let (_, y0, _, y1) = self._view_box();
        self.canvas.imp().scene.borrow().layout.current(y0, y1)
    }

    /// Scroll so that page `index` shows from its top; returns the scroll
    /// value asked for (the adjustment may need a layout to reach it).
    pub fn scroll_to_page(&self, index: usize) -> f64 {
        let (top, height) = {
            let scene = self.canvas.imp().scene.borrow();
            (scene.layout.top(index) - PAGE_GAP, scene.layout.height)
        };
        let vadj = self.root.vadjustment();
        let value = top.clamp(0.0, (height - vadj.page_size()).max(0.0));
        self._scroll_both((self.root.hadjustment().value(), value), (0.0, height));
        value
    }

    /// The current scroll value.
    pub fn scroll_value(&self) -> f64 {
        self.root.vadjustment().value()
    }

    /// Scroll so that the box `(x0, y0, x1, y1)` (pixels of the unturned
    /// picture of page `index`) is in the middle of the view.
    pub fn reveal(&self, index: usize, rect: (f64, f64, f64, f64)) {
        let (centre, full) = {
            let scene = self.canvas.imp().scene.borrow();
            let Some(base) = scene.base.get(index).copied() else { return };
            let (a, b) = (turn_point((rect.0, rect.1), base, scene.rotation), turn_point((rect.2, rect.3), base, scene.rotation));
            let width = self.canvas.width() as f64;
            let (x0, y0, _, _) = scene.layout.page_box(index, width);
            let centre = (x0 + (a.0 + b.0) / 2.0 * scene.zoom, y0 + (a.1 + b.1) / 2.0 * scene.zoom);
            (centre, (scene.layout.width.max(width), scene.layout.height))
        };
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        self._scroll_both((centre.0 - hadj.page_size() / 2.0, centre.1 - vadj.page_size() / 2.0), full);
    }

    /// Scroll to `target` in a column `full` long: now, and again after the
    /// next layout (the adjustments learn a new size only then), unless
    /// another scroll was asked meanwhile.
    fn _scroll_both(&self, target: (f64, f64), full: (f64, f64)) {
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let epoch = self.scroll_epoch.get() + 1;
        self.scroll_epoch.set(epoch);
        _scroll_to(&hadj, target.0, full.0);
        _scroll_to(&vadj, target.1, full.1);
        let current = self.scroll_epoch.clone();
        glib::idle_add_local_once(move || {
            if current.get() != epoch { return; }
            hadj.set_value(target.0);
            vadj.set_value(target.1);
        });
    }

    /// The page under `(x, y)` of the canvas and the point of its unturned
    /// picture there (picture pixels); `None` in a gap or beside the pages.
    pub fn hit(&self, x: f64, y: f64) -> Option<(usize, (f64, f64))> {
        let scene = self.canvas.imp().scene.borrow();
        let (index, p) = scene.layout.hit(x, y, self.canvas.width() as f64)?;
        let base = scene.base.get(index)?;
        let z = scene.zoom.max(f64::MIN_POSITIVE);
        let p = unturn_point((p.0 / z, p.1 / z), *base, scene.rotation);
        Some((index, p))
    }

    /// The part of page `index` in the view, as a box of the turned page on
    /// screen (from its top-left corner), with the turned page size; `None`
    /// when it is not in the view.
    pub fn visible_part(&self, index: usize) -> Option<(PixelBox, (f64, f64))> {
        let view = self._view_box();
        let scene = self.canvas.imp().scene.borrow();
        let (x0, y0, x1, y1) = scene.layout.page_box(index, self.canvas.width() as f64);
        let part = (view.0.max(x0) - x0, view.1.max(y0) - y0, view.2.min(x1) - x0, view.3.min(y1) - y0);
        (part.2 > part.0 && part.3 > part.1).then_some((part, (x1 - x0, y1 - y0)))
    }

    /// Screen pixels per picture pixel now, and the rotation.
    pub fn zoom_state(&self) -> (f64, u16) {
        let scene = self.canvas.imp().scene.borrow();
        (scene.zoom, scene.rotation)
    }

    /// Zoom text for the info bar.
    pub fn zoom_label(&self) -> String {
        // The zoom the pages are drawn at: in fit mode it follows the view size.
        self.zoom.get().label(self.canvas.imp().scene.borrow().zoom)
    }

    /// One zoom step in, around the pointer (the middle of the view when it is outside).
    pub fn zoom_in(&self) {
        let mut z = self.zoom.get();
        z.zoom_in(self._fit());
        self._set_zoom(z, self.pointer.get());
    }

    /// One zoom step out, around the pointer (the middle of the view when it is outside).
    pub fn zoom_out(&self) {
        let mut z = self.zoom.get();
        z.zoom_out(self._fit());
        self._set_zoom(z, self.pointer.get());
    }

    /// The whole page being read in the view, shown from its top.
    pub fn fit(&self) {
        let current = self.current_page();
        let mut z = self.zoom.get();
        z.fit();
        self.zoom.set(z);
        self._relayout(Place::PageTop(current));
    }

    /// 100%.
    pub fn actual(&self) {
        let mut z = self.zoom.get();
        z.actual();
        self._set_zoom(z, None);
    }

    /// Turn the pages 90 degrees clockwise.
    pub fn rotate_cw(&self) {
        let mut z = self.zoom.get();
        z.rotate_cw();
        self._set_zoom(z, None);
    }

    /// Turn the pages 90 degrees counter-clockwise.
    pub fn rotate_ccw(&self) {
        let mut z = self.zoom.get();
        z.rotate_ccw();
        self._set_zoom(z, None);
    }

    /// The zoom the fit mode has now: the whole page being read in the view.
    fn _fit(&self) -> f64 {
        let (h, v) = (self.root.hadjustment(), self.root.vadjustment());
        let view = (h.page_size().max(self.root.width() as f64), v.page_size().max(self.root.height() as f64));
        let scene = self.canvas.imp().scene.borrow();
        let index = scene.layout.current(v.value(), v.value() + v.page_size());
        let Some(base) = scene.base.get(index).copied() else { return 1.0 };
        fit_zoom(base, view, self.zoom.get().rotation)
    }

    /// Store a new zoom and lay the pages out again, keeping the point at
    /// `anchor` of the view (its middle when `None`) where it is.
    fn _set_zoom(&self, zoom: Zoom, anchor: Option<(f64, f64)>) {
        self.zoom.set(zoom);
        self._relayout(Place::Point(anchor));
    }

    /// Lay the pages out for the zoom state and scroll to `place`.
    fn _relayout(&self, place: Place) {
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let page = (hadj.page_size(), vadj.page_size());
        let (anchor, top_page) = match place {
            Place::Point(anchor) => (anchor, None),
            Place::PageTop(index) => (Some((page.0 / 2.0, 0.0)), Some(index)),
        };
        let at = anchor.unwrap_or((page.0 / 2.0, page.1 / 2.0));
        let width = self.canvas.width() as f64;
        let zoom = self.zoom.get();
        let fit = self._fit();
        let (old_full, place, new_full) = {
            let mut scene = self.canvas.imp().scene.borrow_mut();
            let old_full = (scene.layout.width.max(width), scene.layout.height);
            let place = scene.layout.anchor(vadj.value() + at.1);
            scene.zoom = zoom.scale(fit);
            scene.rotation = zoom.rotation;
            scene.layout = PageLayout::new(&scene.base, scene.zoom, scene.rotation);
            let new_full = (scene.layout.width.max(page.0), scene.layout.height);
            (old_full, place, new_full)
        };
        self.canvas.queue_resize();
        let target_y = {
            let scene = self.canvas.imp().scene.borrow();
            match top_page {
                _ if scene.layout.is_empty() => 0.0,
                Some(index) => scene.layout.top(index) - PAGE_GAP,
                None => scene.layout.anchor_y(place) - at.1,
            }
        };
        let target = (anchored_scroll(hadj.value(), at.0, page.0, old_full.0, new_full.0), target_y.clamp(0.0, (new_full.1 - page.1).max(0.0)));
        self._scroll_both(target, new_full);
        self._view_moved();
    }

    /// The scroll or the zoom changed: draw the pages now in the view and tell the window.
    fn _view_moved(&self) {
        let (_, y0, _, y1) = self._view_box();
        self.canvas.imp().scene.borrow_mut().view = (y0, y1);
        self.canvas.queue_draw();
        if let Some(changed) = self.on_view_changed.borrow().as_ref() { changed(); }
    }

    /// Follow the scroll; in fit mode a new view size changes the zoom.
    fn _wire_view_changes(self: &Rc<Self>) {
        for adj in [self.root.hadjustment(), self.root.vadjustment()] {
            let this = self.clone();
            adj.connect_value_changed(move |_| this._view_moved());
            let this = self.clone();
            adj.connect_page_size_notify(move |_| this._queue_refit());
        }
    }

    /// Check the fit zoom once the layout of the new view size is done (not
    /// during it: the canvas would change size while being allocated).
    fn _queue_refit(self: &Rc<Self>) {
        self._view_moved();
        if self.zoom.get().mode != Mode::Fit || self.refit_queued.replace(true) { return; }
        let this = self.clone();
        glib::idle_add_local_once(move || {
            this.refit_queued.set(false);
            let now = this.canvas.imp().scene.borrow().zoom;
            if this.zoom.get().mode == Mode::Fit && (this._fit() - now).abs() > 1e-6 { this._relayout(Place::Point(Some((0.0, 0.0)))); }
        });
    }

    /// Remember where the pointer is over the view; zooming keeps that point in place.
    fn _wire_pointer(self: &Rc<Self>) {
        let motion = gtk::EventControllerMotion::new();
        let this = self.clone();
        motion.connect_enter(move |_, x, y| this.pointer.set(Some((x, y))));
        let this = self.clone();
        motion.connect_motion(move |_, x, y| this.pointer.set(Some((x, y))));
        let this = self.clone();
        motion.connect_leave(move |_| this.pointer.set(None));
        self.root.add_controller(motion);
    }

    /// Ctrl+wheel zooms around the pointer; the plain wheel is left to the
    /// scrolled window, which scrolls the column.
    fn _wire_wheel(self: &Rc<Self>) {
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        let this = self.clone();
        scroll.connect_scroll(move |controller, _, dy| {
            if !controller.current_event_state().contains(gdk::ModifierType::CONTROL_MASK) { return glib::Propagation::Proceed; }
            if dy < 0.0 { this.zoom_in(); } else if dy > 0.0 { this.zoom_out(); }
            if let Some(notify) = this.on_wheel_zoom.borrow().as_ref() { notify(); }
            glib::Propagation::Stop
        });
        self.root.add_controller(scroll);
    }

    /// Dragging moves the scroll bars the other way, like grabbing the page:
    /// with the left button (Shift only, while a drag selects text) and always
    /// with the middle button.
    fn _wire_drag(&self) {
        for (button, always) in [(gdk::BUTTON_PRIMARY, false), (gdk::BUTTON_MIDDLE, true)] {
            let drag = gtk::GestureDrag::builder().button(button).build();
            let start = Rc::new(Cell::new((0.0, 0.0)));
            let panning = Rc::new(Cell::new(true));
            let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
            let (s, h, v, p, select) = (start.clone(), hadj.clone(), vadj.clone(), panning.clone(), self.select_drag.clone());
            drag.connect_drag_begin(move |gesture, _, _| {
                s.set((h.value(), v.value()));
                p.set(always || !select.get() || gesture.current_event_state().contains(gdk::ModifierType::SHIFT_MASK));
            });
            drag.connect_drag_update(move |_, dx, dy| {
                if !panning.get() { return; }
                let (x, y) = start.get();
                hadj.set_value(x - dx);
                vadj.set_value(y - dy);
            });
            self.root.add_controller(drag);
        }
    }
}

/// Scroll `adj` to `value` in a content now `upper` long.
fn _scroll_to(adj: &gtk::Adjustment, value: f64, upper: f64) {
    if adj.upper() < upper { adj.set_upper(upper); }
    adj.set_value(value);
}
