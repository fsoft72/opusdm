//! The continuous view of a PDF or a comic inside the window: the sizes of
//! all the pages are read first, then the pages near the view are rendered
//! one at a time by the page worker (the one of the single page view), and
//! the ones far from it are dropped. Search marks, the picked text, links and
//! the sharp detail of a zoomed page work as in the single page view.
//!
//! Ownership: `State` owns `ContUi` and its view for the whole life of the
//! window; the view's callbacks hold the state, like the single page view's.

use super::pdf_detail::{tile_rect, _covers, _unturn, DETAIL_DELAY, DETAIL_MIN_ZOOM};
use super::{State, _name};
use crate::continuous::ContinuousView;
use crate::pdf::{page_sizes, PageRequest, PageSize, RenderedPage};
use crate::pdf_detail::{DetailAnswer, DetailRequest, DetailTile};
use crate::pdf_links::{link_at, Link, LinkTarget};
use crate::pdf_text::PageText;
use hayro::kurbo::Point;
use gtk4 as gtk;
use gtk::{gdk, gio, glib};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

/// Pages kept rendered before and after the ones in the view.
const KEEP_AROUND: usize = 2;

/// Widgets and state of the continuous view.
pub(super) struct ContUi {
    pub(super) view: Rc<ContinuousView>,
    /// The continuous view is chosen for PDF files and comics (the toggle of the bar).
    pub(super) on: Cell<bool>,
    /// Size of every page of the document shown; empty until they are read.
    sizes: RefCell<Vec<PageSize>>,
    /// The page asked to the page worker and not answered yet: one at a
    /// time, since the worker serves only the newest request.
    pending_page: Cell<Option<usize>>,
    /// Pages the worker could not render: not asked again.
    failed: RefCell<HashSet<usize>>,
    /// Text and links of the pages with a picture.
    texts: RefCell<HashMap<usize, (PageText, Vec<Link>)>>,
    /// The page of the picked text, and the character a drag in progress started on.
    pub(super) sel_page: Cell<Option<usize>>,
    anchor: Cell<Option<(usize, usize)>>,
    /// The sharp windows drawn over the zoomed pages, one per page, and
    /// whether one is being rendered (one at a time, as the pages).
    details: RefCell<HashMap<usize, DetailTile>>,
    detail_pending: Cell<bool>,
    detail_timer: RefCell<Option<glib::SourceId>>,
    /// The page a jump showed and the scroll value it set: that page stays
    /// the current one until the view moves.
    pinned: Cell<Option<(usize, f64)>>,
    /// The page to show once the sizes arrive (the view was switched on it).
    pub(super) goto: Cell<Option<usize>>,
}

/// Build the continuous view, chosen by default.
pub(super) fn build() -> ContUi {
    ContUi { view: ContinuousView::new(), on: Cell::new(true), sizes: RefCell::new(Vec::new()), pending_page: Cell::new(None), failed: RefCell::new(HashSet::new()), texts: RefCell::new(HashMap::new()), sel_page: Cell::new(None), anchor: Cell::new(None), details: RefCell::new(HashMap::new()), detail_pending: Cell::new(false), detail_timer: RefCell::new(None), pinned: Cell::new(None), goto: Cell::new(None) }
}

impl State {
    /// Connect the view, its links and its text selection.
    pub(super) fn _wire_continuous(self: &Rc<Self>) {
        let s = self.clone();
        self.cont.view.connect_view_changed(move || s._cont_view_changed());
        let s = self.clone();
        self.cont.view.connect_wheel_zoom(move || s._update_info());
        self.cont.view.set_sharp(!self.image.is_smooth());
        self._cont_wire_links();
        self._cont_wire_selection();
    }

    /// True while a PDF or a comic is on screen in the continuous view.
    pub(super) fn _cont_shown(&self) -> bool {
        self.cont.on.get() && self._current().is_some_and(|(_, kind)| kind.is_paged())
    }

    /// A new file is on screen (or the view was switched): forget the old document.
    pub(super) fn _cont_file_changed(&self) {
        self.cont.sizes.borrow_mut().clear();
        self.cont.pending_page.set(None);
        self.cont.failed.borrow_mut().clear();
        self.cont.texts.borrow_mut().clear();
        self.cont.sel_page.set(None);
        self.cont.anchor.set(None);
        self.cont.details.borrow_mut().clear();
        self.cont.detail_pending.set(false);
        if let Some(id) = self.cont.detail_timer.borrow_mut().take() { id.remove(); }
        self.cont.pinned.set(None);
        self.cont.goto.set(None);
        self.cont.view.clear();
        self.cont.view.set_select_drag(self._is_pdf());
    }

    /// Read the page sizes of `path` on a worker, then show the document.
    pub(super) fn _cont_open(self: &Rc<Self>, path: &Path) {
        let generation = self.generation.get();
        let target = path.to_path_buf();
        let handle = gio::spawn_blocking(move || page_sizes(&target));
        let (weak, path) = (Rc::downgrade(self), path.to_path_buf());
        glib::spawn_future_local(async move {
            let result = handle.await.unwrap_or_else(|_| Err("the page size reader stopped".to_string()));
            let Some(this) = weak.upgrade() else {
                return opusdm_ipc::err_log!("viewer", "the window closed before the pages of {} were measured", path.display());
            };
            if this.generation.get() != generation { return; }
            this._cont_sizes_loaded(&path, result);
        });
    }

    /// The page sizes of the document on screen arrived: lay it out and start rendering.
    fn _cont_sizes_loaded(self: &Rc<Self>, path: &Path, result: Result<Vec<PageSize>, String>) {
        let sizes = match result {
            Ok(sizes) => sizes,
            Err(e) => return self._picture_loaded(Err(e)),
        };
        let count = sizes.len();
        self.pages.set(count);
        self.cont.view.set_document(sizes.iter().map(|s| (s.width, s.height)).collect());
        *self.cont.sizes.borrow_mut() = sizes;
        self.stack.set_visible_child_name("pages");
        self.pdf.panel.load(path, count);
        self._sync_pdf_panels();
        if !self.pdf.bar.entry.text().is_empty() { self._start_search(); }
        self.pdf.panel.set_current(self.page.get());
        self._sync_page_buttons();
        if let Some(page) = self.cont.goto.take() { self._pdf_go_to(page, false); }
        self._update_info();
        self._schedule_slideshow();
        self._cont_request_pages();
    }

    /// The view scrolled, zoomed or changed size: follow the current page,
    /// render the pages now near the view, and sharpen them when zoomed in.
    fn _cont_view_changed(self: &Rc<Self>) {
        if !self._cont_shown() || self.cont.sizes.borrow().is_empty() { return; }
        let mut current = self.cont.view.current_page();
        if let Some((page, value)) = self.cont.pinned.get() {
            if (self.cont.view.scroll_value() - value).abs() < 1.0 { current = page; } else { self.cont.pinned.set(None); }
        }
        if current != self.page.get() {
            self.page.set(current);
            self.pdf.panel.set_current(current);
            self._sync_page_buttons();
        }
        // The fit zoom follows the view size: the info shows it.
        self._update_info();
        self._cont_request_pages();
        self._cont_schedule_detail();
    }

    /// The pages kept rendered: the ones in the view and `KEEP_AROUND` on each side.
    fn _cont_keep(&self) -> Range<usize> {
        let visible = self.cont.view.visible_pages();
        visible.start.saturating_sub(KEEP_AROUND)..(visible.end + KEEP_AROUND).min(self.pages.get())
    }

    /// The pages to render, the most wanted first: the current one, the rest
    /// of the view, then the ones after it and the ones before it.
    fn _cont_wanted(&self) -> Vec<usize> {
        let visible = self.cont.view.visible_pages();
        let keep = self._cont_keep();
        let current = self.page.get();
        let mut order = vec![current];
        order.extend(visible.clone().filter(|i| *i != current));
        order.extend(visible.end..keep.end);
        order.extend((keep.start..visible.start).rev());
        let failed = self.cont.failed.borrow();
        order.into_iter().filter(|i| keep.contains(i) && !failed.contains(i) && !self.cont.view.has_page(*i)).collect()
    }

    /// Ask the page worker for the most wanted page, unless one is being rendered.
    fn _cont_request_pages(&self) {
        if self.cont.pending_page.get().is_some() { return; }
        let Some(index) = self._cont_wanted().first().copied() else { return };
        let Some((path, _)) = self._current() else { return };
        self.cont.pending_page.set(Some(index));
        if self.page_tx.send(PageRequest { generation: self.generation.get(), path, index }).is_err() { self._show_error("The PDF renderer stopped"); }
    }

    /// The page worker answered for the document on screen.
    pub(super) fn _cont_page_loaded(self: &Rc<Self>, result: Result<RenderedPage, String>) {
        let Some(index) = self.cont.pending_page.take() else {
            return opusdm_ipc::err_log!("viewer", "a page arrived for the continuous view, but none was asked");
        };
        match result {
            Ok(page) => {
                self.cont.view.set_page(index, &page.raw);
                self.cont.texts.borrow_mut().insert(index, (page.text, page.links));
            }
            Err(e) => {
                let name = self._current().map(|(p, _)| _name(&p)).unwrap_or_default();
                opusdm_ipc::err_log!("viewer", "page {} of {name}: {e}", index + 1);
                self.cont.failed.borrow_mut().insert(index);
            }
        }
        let keep = self._cont_keep();
        self.cont.view.keep_pages(&keep);
        self.cont.texts.borrow_mut().retain(|i, _| keep.contains(i));
        self.cont.details.borrow_mut().retain(|i, _| keep.contains(i));
        self._cont_request_pages();
        self._cont_schedule_detail();
    }

    /// Go to page `index`: shown from its top; `reveal` scrolls to the current match.
    pub(super) fn _cont_go_to(self: &Rc<Self>, index: usize, reveal: bool) {
        self.page.set(index);
        let value = self.cont.view.scroll_to_page(index);
        self.cont.pinned.set(Some((index, value)));
        self.pdf.panel.set_current(index);
        self._sync_page_buttons();
        self._update_info();
        if reveal { self._cont_refresh_marks(true); }
    }

    /// Tint again the matches and the picked text on every page; `reveal`
    /// scrolls to the current match.
    pub(super) fn _cont_refresh_marks(&self, reveal: bool) {
        self.cont.view.clear_marks();
        let mut pages = self.pdf.hits.borrow().pages();
        if let Some(page) = self.cont.sel_page.get() { pages.push(page); }
        let sizes = self.cont.sizes.borrow();
        for page in pages {
            let Some(size) = sizes.get(page) else { continue };
            self.cont.view.set_marks(page, self._marks_of(page, size.scale as f64, (0.0, 0.0)));
        }
        if !reveal { return; }
        let hits = self.pdf.hits.borrow();
        let Some(hit) = hits.current() else { return };
        let (Some(r), Some(size)) = (hit.rects.first(), sizes.get(hit.page)) else { return };
        let scale = size.scale as f64;
        self.cont.view.reveal(hit.page, (r.x0 * scale, r.y0 * scale, r.x1 * scale, r.y1 * scale));
    }

    /// `1224x1584  -  Fit (53%)` for the page being read, with the page number.
    pub(super) fn _cont_info(&self, kind: crate::kind::MediaKind) -> String {
        let Some((w, h)) = self.cont.view.base_size(self.page.get()) else { return "loading".to_string() };
        format!("{}{w}x{h}  -  {}{}", self._page_label(kind), self.cont.view.zoom_label(), if self.image.is_smooth() { "" } else { "  -  pixels" })
    }

    /// The point of the PDF page (points, y down) under `(x, y)` of the
    /// canvas and its page; `None` when no PDF page is there.
    fn _cont_point(&self, x: f64, y: f64) -> Option<(usize, Point)> {
        if !self._is_pdf() || !self._cont_shown() { return None; }
        let (page, p) = self.cont.view.hit(x, y)?;
        let scale = self.cont.sizes.borrow().get(page)?.scale as f64;
        Some((page, Point::new(p.0 / scale, p.1 / scale)))
    }

    /// Where the link under `(x, y)` of the canvas leads.
    fn _cont_link_target(&self, x: f64, y: f64) -> Option<LinkTarget> {
        let (page, p) = self._cont_point(x, y)?;
        let texts = self.cont.texts.borrow();
        link_at(&texts.get(&page)?.1, (p.x, p.y)).map(|l| l.target.clone())
    }

    /// Click on a link follows it; over a link the pointer becomes a hand and
    /// the tooltip tells where it goes; over text it becomes a text cursor.
    fn _cont_wire_links(self: &Rc<Self>) {
        let canvas = self.cont.view.canvas().clone();
        let click = gtk::GestureClick::new();
        let s = self.clone();
        click.connect_released(move |_, n, x, y| {
            if n != 1 { return; }
            let Some(target) = s._cont_link_target(x, y) else { return };
            s._follow(target);
        });
        canvas.add_controller(click);
        let motion = gtk::EventControllerMotion::new();
        let s = self.clone();
        motion.connect_motion(move |_, x, y| {
            let target = s._cont_link_target(x, y);
            let canvas = s.cont.view.canvas();
            let cursor = if target.is_some() { Some("pointer") } else if s._cont_point(x, y).is_some() { Some("text") } else { None };
            canvas.set_cursor_from_name(cursor);
            let tip = target.map(|t| match t {
                LinkTarget::Page(i) => format!("Go to page {}", i + 1),
                LinkTarget::Uri(uri) => uri,
            });
            if canvas.tooltip_text().map(|t| t.to_string()) != tip { canvas.set_tooltip_text(tip.as_deref()); }
        });
        let s = self.clone();
        motion.connect_leave(move |_| s.cont.view.canvas().set_cursor_from_name(None));
        canvas.add_controller(motion);
    }

    /// Drag on a PDF page picks the text between the character it started on
    /// and the one under the pointer, on the page it started on (Shift+drag
    /// pans instead); Ctrl+C copies it.
    fn _cont_wire_selection(self: &Rc<Self>) {
        let drag = gtk::GestureDrag::new();
        let s = self.clone();
        drag.connect_drag_begin(move |gesture, x, y| {
            let shift = gesture.current_event_state().contains(gdk::ModifierType::SHIFT_MASK);
            let anchor = if shift { None } else {
                s._cont_point(x, y).and_then(|(page, p)| s.cont.texts.borrow().get(&page).and_then(|t| t.0.nearest(p)).map(|c| (page, c)))
            };
            s.cont.anchor.set(anchor);
            if anchor.is_some() { s._cont_set_selection(None); }
        });
        let s = self.clone();
        drag.connect_drag_update(move |gesture, dx, dy| {
            let Some((page, anchor)) = s.cont.anchor.get() else { return };
            let Some((x, y)) = gesture.start_point() else { return };
            let Some((over, point)) = s._cont_point(x + dx, y + dy) else { return };
            if over != page { return; }
            let picked = s.cont.texts.borrow().get(&page).and_then(|t| t.0.nearest(point).and_then(|end| t.0.select(anchor, end)));
            if *s.pdf.selection.borrow() != picked { s._cont_set_selection(picked.map(|p| (page, p))); }
        });
        let s = self.clone();
        drag.connect_drag_end(move |_, _, _| s.cont.anchor.set(None));
        self.cont.view.canvas().add_controller(drag);
    }

    /// Replace the picked text (and its page) and tint it.
    fn _cont_set_selection(&self, picked: Option<(usize, crate::pdf_text::Selection)>) {
        let changed = self.pdf.selection.borrow().is_some() || picked.is_some();
        self.cont.sel_page.set(picked.as_ref().map(|(page, _)| *page));
        *self.pdf.selection.borrow_mut() = picked.map(|(_, s)| s);
        if changed { self._cont_refresh_marks(false); }
    }

    /// Ask for the sharp windows once the zoom and the scroll have been
    /// still for a moment; a newer call restarts the wait.
    fn _cont_schedule_detail(self: &Rc<Self>) {
        if !self._is_pdf() { return; }
        if let Some(id) = self.cont.detail_timer.borrow_mut().take() { id.remove(); }
        let s = self.clone();
        let id = glib::timeout_add_local_once(DETAIL_DELAY, move || {
            s.cont.detail_timer.borrow_mut().take();
            s._cont_request_detail();
        });
        *self.cont.detail_timer.borrow_mut() = Some(id);
    }

    /// Ask the detail worker for the window of the first page in the view
    /// that has none covering its visible part; every window is dropped when
    /// the pages are not zoomed in.
    fn _cont_request_detail(&self) {
        if !self._is_pdf() || !self._cont_shown() || self.cont.detail_pending.get() { return; }
        let (zoom, rotation) = self.cont.view.zoom_state();
        if zoom <= DETAIL_MIN_ZOOM {
            if !self.cont.details.borrow().is_empty() {
                self.cont.details.borrow_mut().clear();
                self.cont.view.clear_details();
            }
            return;
        }
        let Some((path, _)) = self._current() else { return };
        for page in self.cont.view.visible_pages() {
            let Some(request) = self._cont_detail_request(page, zoom, rotation) else { continue };
            let request = DetailRequest { generation: self.generation.get(), path, ..request };
            self.cont.detail_pending.set(true);
            if self.pdf.detail_tx.send(request).is_err() {
                self.cont.detail_pending.set(false);
                opusdm_ipc::err_log!("viewer", "the PDF detail renderer stopped");
            }
            return;
        }
    }

    /// The window to render for page `page`, or `None` when the page has no
    /// picture yet, is not in the view or already has a window that covers it.
    fn _cont_detail_request(&self, page: usize, zoom: f64, rotation: u16) -> Option<DetailRequest> {
        if !self.cont.view.has_page(page) { return None; }
        let (part, full) = self.cont.view.visible_part(page)?;
        let base = self.cont.view.base_size(page)?;
        let scale = self.cont.sizes.borrow().get(page)?.scale;
        let unturned = ((base.0 * zoom).round() as u32, (base.1 * zoom).round() as u32);
        let (x0, y0, x1, y1) = _unturn(tile_rect(part, full), unturned, rotation);
        let (x0, y0, x1, y1) = (x0.floor().max(0.0), y0.floor().max(0.0), x1.ceil().min(unturned.0 as f64), y1.ceil().min(unturned.1 as f64));
        if x1 <= x0 || y1 <= y0 { return None; }
        let seen = _unturn(part, unturned, rotation);
        let have = self.cont.details.borrow().get(&page).is_some_and(|t| {
            let tile = (t.origin.0 as f64, t.origin.1 as f64, t.origin.0 as f64 + t.raw.width as f64, t.origin.1 as f64 + t.raw.height as f64);
            t.zoom == zoom && t.rotation == rotation && _covers(tile, seen)
        });
        if have { return None; }
        Some(DetailRequest { generation: 0, path: Default::default(), page, zoom, rotation, origin: (x0 as i32, y0 as i32), size: ((x1 - x0) as u32, (y1 - y0) as u32), scale: (zoom * scale as f64) as f32 })
    }

    /// The detail worker answered: draw the window and ask for the next one.
    pub(super) fn _cont_detail_done(self: &Rc<Self>, answer: DetailAnswer) {
        self.cont.detail_pending.set(false);
        let (generation, result) = answer;
        let tile = match result {
            Ok(tile) => tile,
            // Not asked again at once: the same window would fail the same way.
            Err(e) => return opusdm_ipc::err_log!("viewer", "zoom detail: {e}"),
        };
        // An answer for another file is not an error: the view moved on.
        if generation != self.generation.get() { return; }
        if self._cont_keep().contains(&tile.page) {
            let origin = (tile.origin.0 as f64, tile.origin.1 as f64);
            self.cont.view.set_detail(tile.page, &tile.raw, origin, tile.zoom, tile.rotation);
            self.cont.details.borrow_mut().insert(tile.page, tile);
        }
        self._cont_request_detail();
    }

    /// Switch between the continuous and the single page view; the page
    /// being read stays on screen.
    pub(super) fn _set_continuous(self: &Rc<Self>, on: bool) {
        if self.cont.on.replace(on) == on { return; }
        if !self._is_paged() { return; }
        let Some((path, _)) = self._current() else { return };
        let page = self.page.get();
        self.show_current();
        if page == 0 { return; }
        if on { return self.cont.goto.set(Some(page)); }
        // The worker is rendering page 0: its answer, of the old generation, is dropped.
        self.generation.set(self.generation.get() + 1);
        self.page.set(page);
        self._request_page(&path);
    }
}
