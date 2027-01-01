//! The viewer window: stage, thumbnail strip and info bar; keys, full screen,
//! slideshow and delete. The PDF bar, page panel, search and links are in `pdf`,
//! the continuous view of a PDF or a comic in `continuous`, the Sidecar mode (files sent by a Lister) in `sidecar`,
//! the HTML export (Ctrl+S) in `export_html`.

mod continuous;
mod export_html;
mod pdf;
mod pdf_detail;
mod sidecar;
mod thumb_menu;

use crate::animation::{self, Animation};
use crate::epub;
use crate::delete::{remove_permanently, try_trash, SystemRemover, TrashStep};
use crate::font_scale::FontScale;
use crate::gallery::Gallery;
use crate::image_view::ImageView;
use crate::keys::{map, Action};
use crate::kind::{kind_for, MediaKind};
use crate::loader::{load_raw, RawImage};
use crate::markdown_view::MarkdownView;
use crate::source_view::SourceView;
use crate::pdf::{start_worker, PageAnswer, PageRequest};
use pdf::PdfUi;
use crate::slideshow::{Slideshow, SLIDESHOW_SECS};
use crate::strip::{Strip, ThumbMenuAt};
use crate::video_view::{VideoNotice, VideoView};
use gtk4 as gtk;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

/// Seconds a Left / Right key moves a video.
const SKIP_SECS: i64 = 5;
const DEFAULT_WIDTH: i32 = 1000;
const DEFAULT_HEIGHT: i32 = 720;

/// Answer of a decoding thread: the generation it was started for and the picture.
type Loaded = (u64, Result<RawImage, String>);

/// Everything the window needs, shared by the event handlers.
struct State {
    window: gtk::ApplicationWindow,
    gallery: RefCell<Gallery>,
    stack: gtk::Stack,
    image: Rc<ImageView>,
    /// The animated picture on screen; dropping it stops its player and worker.
    animation: RefCell<Option<Animation>>,
    video: Rc<VideoView>,
    markdown: Rc<MarkdownView>,
    source: Rc<SourceView>,
    /// Font size of the Markdown and source texts.
    font: FontScale,
    error: gtk::Label,
    info: gtk::Label,
    strip: Rc<Strip>,
    slideshow: RefCell<Slideshow>,
    slide_timer: RefCell<Option<glib::SourceId>>,
    /// Bumped for every shown file; an answer for an older one is dropped.
    generation: Cell<u64>,
    load_tx: async_channel::Sender<Loaded>,
    /// Requests to the PDF page worker.
    page_tx: mpsc::Sender<PageRequest>,
    /// Page on screen (0-based) and page count of a PDF; the count is 0 until
    /// the first page arrives.
    page: Cell<usize>,
    pages: Cell<usize>,
    /// The next picture is another page of the same PDF: keep zoom and rotation.
    keep_zoom: Cell<bool>,
    pdf: PdfUi,
    /// The continuous view of a PDF or a comic.
    cont: continuous::ContUi,
    /// Started by a Lister as its Sidecar: emptied, not closed, when the last file goes.
    sidecar: bool,
}

/// Open the window on `gallery` and show its current file. A `sidecar` window
/// also follows the paths written on stdin and may start empty.
pub fn open(app: &gtk::Application, gallery: Gallery, sidecar: bool) {
    let window = gtk::ApplicationWindow::builder().application(app).default_width(DEFAULT_WIDTH).default_height(DEFAULT_HEIGHT).build();
    let (load_tx, load_rx) = async_channel::unbounded();
    let (video_tx, video_rx) = async_channel::unbounded();
    let (pick_tx, pick_rx) = async_channel::unbounded();
    let (menu_tx, menu_rx) = async_channel::unbounded();
    let (answer_tx, answer_rx) = async_channel::unbounded();
    let page_tx = start_worker(answer_tx);
    let (pdf_ui, pdf_channels) = pdf::build();
    let cont = continuous::build();

    let image = ImageView::new();
    let video = VideoView::new(video_tx);
    let markdown = MarkdownView::new();
    let source = SourceView::new();
    let error = gtk::Label::new(None);
    error.set_wrap(true);
    error.set_vexpand(true);
    error.add_css_class("viewer-stage");
    error.add_css_class("viewer-error");
    let video_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    video_page.append(&video.frames);
    video_page.append(&video.bar);
    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.add_named(&image.root, Some("image"));
    stack.add_named(&cont.view.root, Some("pages"));
    stack.add_named(&video_page, Some("video"));
    stack.add_named(&markdown.root, Some("markdown"));
    stack.add_named(&source.root, Some("source"));
    stack.add_named(&error, Some("error"));
    let strip = Strip::new(gallery.items(), pick_tx, menu_tx, sidecar);
    let info = gtk::Label::new(None);
    info.set_xalign(0.0);
    info.add_css_class("viewer-info");

    let middle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    middle.append(&pdf_ui.panel.root);
    middle.append(&stack);
    stack.set_hexpand(true);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    vbox.append(&pdf_ui.bar.root);
    vbox.append(&middle);
    vbox.append(&strip.root);
    vbox.append(&info);
    window.set_child(Some(&vbox));

    let state = Rc::new(State {
        window: window.clone(),
        gallery: RefCell::new(gallery),
        stack,
        image,
        animation: RefCell::new(None),
        video,
        markdown,
        source,
        font: FontScale::new(),
        error,
        info,
        strip,
        slideshow: RefCell::new(Slideshow::default()),
        slide_timer: RefCell::new(None),
        generation: Cell::new(0),
        load_tx,
        page_tx,
        page: Cell::new(0),
        pages: Cell::new(0),
        keep_zoom: Cell::new(false),
        pdf: pdf_ui,
        cont,
        sidecar,
    });
    let s = state.clone();
    state.image.connect_wheel_zoom(move || s._update_info());
    state._start_dark();
    state._wire_keys();
    state._wire_pdf(pdf_channels);
    state._wire_continuous();
    state._sync_strip();
    state._wire_fullscreen();
    state._wire_close();
    _spawn_loops(&state, load_rx, answer_rx, video_rx, pick_rx, menu_rx);
    if sidecar { sidecar::follow_stdin(&state); }
    window.present();
    let empty = state.gallery.borrow().is_empty();
    if empty { state._show_nothing(sidecar::SIDECAR_WAITING); } else { state.show_current(); }
}

/// Handle what the worker threads and the other widgets send, on the main thread.
fn _spawn_loops(state: &Rc<State>, load_rx: async_channel::Receiver<Loaded>, answer_rx: async_channel::Receiver<PageAnswer>, video_rx: async_channel::Receiver<VideoNotice>, pick_rx: async_channel::Receiver<PathBuf>, menu_rx: async_channel::Receiver<ThumbMenuAt>) {
    _listen(state, load_rx, |s, (generation, result)| {
        if generation != s.generation.get() { return; }
        s.pdf.picture_ready.set(result.is_ok());
        s._picture_loaded(result);
    });
    _listen(state, answer_rx, |s, (generation, result)| {
        if generation != s.generation.get() { return; }
        if s._cont_shown() { s._cont_page_loaded(result); } else { s._pdf_page_loaded(result); }
    });
    _listen(state, video_rx, |s, notice| s._video_notice(notice));
    _listen(state, pick_rx, |s, path| {
        let jumped = {
            let mut g = s.gallery.borrow_mut();
            g.position(&path).is_some_and(|i| g.jump_to(i))
        };
        if jumped { s.show_current(); }
    });
    _listen(state, menu_rx, |s, at| s._show_thumb_menu(at));
}

/// Hand every message of `rx` to `handle` on the main thread. The loop holds
/// the state weakly, so it never keeps a closed window alive: it ends when
/// the state is gone or the channel is closed.
fn _listen<T: 'static>(state: &Rc<State>, rx: async_channel::Receiver<T>, handle: impl Fn(&Rc<State>, T) + 'static) {
    let weak = Rc::downgrade(state);
    glib::spawn_future_local(async move {
        while let Ok(message) = rx.recv().await {
            let Some(state) = weak.upgrade() else { return };
            handle(&state, message);
        }
    });
}

/// Name of a file for titles and messages.
fn _name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string())
}

impl State {
    /// Path, kind and position text of the file on screen.
    fn _current(&self) -> Option<(PathBuf, MediaKind)> {
        let g = self.gallery.borrow();
        let path = g.current()?.to_path_buf();
        // Only the Sidecar shows audio files.
        let kind = kind_for(&path, self.sidecar);
        Some((path, kind))
    }

    /// Show the gallery's current file: start the decoding of a picture, the
    /// rendering of the first page of a PDF or the playback of a video.
    fn show_current(self: &Rc<Self>) {
        let Some((path, kind)) = self._current() else { return };
        self.generation.set(self.generation.get() + 1);
        self._cancel_timer();
        self._stop_animation();
        self.window.set_title(Some(&_name(&path)));
        self.strip.set_current(&path);
        self.page.set(0);
        self.pages.set(0);
        self.keep_zoom.set(false);
        self._pdf_file_changed();
        match kind {
            MediaKind::Image => {
                self.video.stop();
                let (tx, generation) = (self.load_tx.clone(), self.generation.get());
                std::thread::spawn(move || {
                    let _ = tx.send_blocking((generation, load_raw(&path)));
                });
            }
            MediaKind::Pdf | MediaKind::Comic => {
                self.video.stop();
                if self.cont.on.get() { self._cont_open(&path); } else { self._request_page(&path); }
            }
            MediaKind::Markdown | MediaKind::Source => {
                self.video.stop();
                self._show_text(&path, kind);
            }
            MediaKind::Ebook => {
                self.video.stop();
                self._load_book(&path);
            }
            MediaKind::Video => match self.video.open(&path) {
                Ok(()) => self.stack.set_visible_child_name("video"),
                Err(e) => self._show_error(&format!("Cannot play {}: {e}", _name(&path))),
            },
            MediaKind::Audio => match self.video.open_audio(&path) {
                Ok(()) => self.stack.set_visible_child_name("video"),
                Err(e) => {
                    opusdm_ipc::err_log!("viewer", "cannot play {}: {e}", path.display());
                    self._show_error(&format!("Cannot play {}: {e}", _name(&path)));
                }
            },
        }
        self._update_info();
        self._report_shown();
    }

    /// Show a Markdown or source text; the search of the bar goes on in it.
    fn _show_text(self: &Rc<Self>, path: &Path, kind: MediaKind) {
        let (result, page) = match kind {
            MediaKind::Markdown => (self.markdown.show(path), "markdown"),
            _ => (self.source.show(path), "source"),
        };
        self._text_shown(path, result, page);
    }

    /// Read an EPUB book on a worker and show it in the Markdown view when it
    /// arrives, if it is still the file on screen.
    fn _load_book(self: &Rc<Self>, path: &Path) {
        let generation = self.generation.get();
        let target = path.to_path_buf();
        let handle = gio::spawn_blocking(move || epub::open(&target));
        let (weak, path) = (Rc::downgrade(self), path.to_path_buf());
        glib::spawn_future_local(async move {
            let result = handle.await.unwrap_or_else(|_| Err("the book reader stopped".to_string()));
            let Some(this) = weak.upgrade() else {
                return opusdm_ipc::err_log!("viewer", "the window closed before {} was read", path.display());
            };
            if this.generation.get() != generation { return; }
            let shown = result.map(|book| this.markdown.show_book(&path, book));
            this._text_shown(&path, shown, "markdown");
        });
    }

    /// A text was put in its view (`page` of the stack), or failed to.
    fn _text_shown(self: &Rc<Self>, path: &Path, result: Result<(), String>, page: &str) {
        match result {
            Ok(()) => {
                self.stack.set_visible_child_name(page);
                self._sync_pdf_panels();
                if !self.pdf.bar.entry.text().is_empty() { self._text_search(); }
                self._schedule_slideshow();
            }
            Err(e) => {
                opusdm_ipc::err_log!("viewer", "cannot show {}: {e}", path.display());
                self._show_error(&format!("Cannot show {}: {e}", _name(path)));
            }
        }
    }

    /// Ask the page worker for the current page of the PDF on screen.
    fn _request_page(&self, path: &Path) {
        let request = PageRequest { generation: self.generation.get(), path: path.to_path_buf(), index: self.page.get() };
        if self.page_tx.send(request).is_err() { self._show_error("The PDF renderer stopped"); }
    }

    /// A decoding thread (or the page worker) finished for the file on screen.
    fn _picture_loaded(self: &Rc<Self>, result: Result<RawImage, String>) {
        match result {
            Ok(raw) => {
                if self.keep_zoom.get() { self.image.replace_image(raw, self._pdf_landing()); } else { self.image.set_image(raw); }
                self.stack.set_visible_child_name("image");
                self._start_animation();
            }
            Err(e) => {
                let name = self._current().map(|(p, _)| _name(&p)).unwrap_or_default();
                opusdm_ipc::err_log!("viewer", "cannot load {name}: {e}");
                self._show_error(&format!("Cannot load {name}: {e}"));
            }
        }
        self._update_info();
        self._schedule_slideshow();
    }

    /// Play the picture on screen when it is animated; the other ones stay as they are.
    fn _start_animation(&self) {
        let Some((path, MediaKind::Image)) = self._current() else { return };
        let image = self.image.clone();
        *self.animation.borrow_mut() = Some(animation::play(&path, move |raw| image.set_frame(raw)));
    }

    /// Stop the animation on screen, if there is one; its last frame stays.
    fn _stop_animation(&self) {
        self.animation.borrow_mut().take();
    }

    /// The engine said something about the video on screen.
    fn _video_notice(self: &Rc<Self>, notice: VideoNotice) {
        match notice {
            VideoNotice::Ended => {
                if self.slideshow.borrow().advance_on_end() { self._step(true); }
            }
            VideoNotice::Failed(message) => {
                let name = self._current().map(|(p, _)| _name(&p)).unwrap_or_default();
                self._show_error(&format!("Cannot play {name}: {message}"));
            }
        }
    }

    /// Replace the stage with a message; the keys keep working.
    fn _show_error(&self, message: &str) {
        self.error.set_text(message);
        self.stack.set_visible_child_name("error");
        self._update_info();
    }

    /// Move to the next (or previous) file.
    fn _step(self: &Rc<Self>, forward: bool) {
        {
            let mut g = self.gallery.borrow_mut();
            if forward { g.next(); } else { g.prev(); }
        }
        self.show_current();
    }

    /// `name - 3/12 - 1920x1080 - 125%` (with `page 2/10` for a PDF or a comic), plus a slideshow mark.
    fn _update_info(&self) {
        let Some((path, kind)) = self._current() else { return };
        let (index, len) = { let g = self.gallery.borrow(); (g.index() + 1, g.len()) };
        let position = if len > 1 { format!("{index}/{len}  -  ") } else { String::new() };
        let detail = match (kind, self.stack.visible_child_name().as_deref()) {
            (_, Some("error")) => "error".to_string(),
            (MediaKind::Video, _) => "video".to_string(),
            (MediaKind::Audio, _) => "audio".to_string(),
            (MediaKind::Markdown, _) => format!("markdown{}", self.font.label()),
            (MediaKind::Ebook, _) => format!("epub{}", self.font.label()),
            (MediaKind::Source, _) => format!("{}{}", self.source.detail(), self.font.label()),
            (MediaKind::Pdf | MediaKind::Comic, _) if self.pages.get() == 0 => "loading".to_string(),
            (MediaKind::Pdf | MediaKind::Comic, Some("pages")) => self._cont_info(kind),
            (MediaKind::Image | MediaKind::Pdf | MediaKind::Comic, _) => match self.image.size() {
                Some((w, h)) => format!("{}{w}x{h}  -  {}{}", self._page_label(kind), self.image.zoom_label(), if self.image.is_smooth() { "" } else { "  -  pixels" }),
                None => "loading".to_string(),
            },
        };
        let mark = if self.slideshow.borrow().is_on() { "  -  slideshow" } else { "" };
        self.info.set_text(&format!("{}  -  {position}{detail}{mark}", _name(&path)));
    }

    /// `page 2/10  -  ` for a PDF or a comic, nothing for a picture.
    fn _page_label(&self, kind: MediaKind) -> String {
        if !kind.is_paged() { return String::new(); }
        format!("page {}/{}  -  ", self.page.get() + 1, self.pages.get())
    }

    /// The thumbnail strip shows when there is more than one file, out of full screen.
    fn _sync_strip(&self) {
        let several = self.gallery.borrow().len() > 1;
        self.strip.root.set_visible(several && !self.window.is_fullscreen());
    }

    /// Stop the slideshow timer, if one is running.
    fn _cancel_timer(&self) {
        if let Some(id) = self.slide_timer.borrow_mut().take() { id.remove(); }
    }

    /// Start the one shot timer that advances to the next file, when the
    /// slideshow wants one for the file on screen.
    fn _schedule_slideshow(self: &Rc<Self>) {
        self._cancel_timer();
        let Some((_, kind)) = self._current() else { return };
        if !self.slideshow.borrow().wants_timer(kind) { return; }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_secs(SLIDESHOW_SECS), move || {
            let Some(this) = weak.upgrade() else { return };
            this.slide_timer.borrow_mut().take();
            this._step(true);
        });
        *self.slide_timer.borrow_mut() = Some(id);
    }

    /// The document starts dark when the window is dark; the switch shows it.
    fn _start_dark(&self) {
        let dark = gtk::Settings::default().is_some_and(|s| s.is_gtk_application_prefer_dark_theme());
        self.pdf.bar.dark.set_active(dark);
        self.markdown.set_dark(dark);
        self.source.set_dark(dark);
    }

    /// Key controller on the window, capture phase: no focused widget takes the keys.
    fn _wire_keys(self: &Rc<Self>) {
        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        let this = self.clone();
        key.connect_key_pressed(move |_, k, _, mods| {
            if let Some(propagation) = this._pdf_key(k, mods) { return propagation; }
            if mods.contains(gdk::ModifierType::CONTROL_MASK) && matches!(k, gdk::Key::s | gdk::Key::S) && this._can_export() {
                this._ask_export();
                return glib::Propagation::Stop;
            }
            if mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) { return glib::Propagation::Proceed; }
            // An empty Sidecar still takes the keys, so Escape can close it.
            let kind = this._current().map_or(MediaKind::Image, |(_, kind)| kind);
            let Some(action) = map(k, kind) else { return glib::Propagation::Proceed };
            this._run(action);
            glib::Propagation::Stop
        });
        self.window.add_controller(key);
    }

    /// Do what a key asked for.
    fn _run(self: &Rc<Self>, action: Action) {
        if self._cont_shown() && self._run_continuous(action) { return self._update_info(); }
        match action {
            Action::ZoomIn => self.image.zoom_in(),
            Action::ZoomOut => self.image.zoom_out(),
            Action::Fit => self.image.fit(),
            Action::Actual => self.image.actual(),
            Action::RotateCw => self.image.rotate_cw(),
            Action::RotateCcw => self.image.rotate_ccw(),
            Action::Interpolation => self.image.toggle_smooth(),
            Action::NextPage | Action::PrevPage | Action::FirstPage | Action::LastPage => return self._turn_page(action),
            Action::TogglePages => self._toggle_pages(),
            Action::ToggleContinuous => self._toggle_continuous(),
            Action::LineNumbers => self.source.toggle_numbers(),
            Action::Next => return self._step(true),
            Action::Prev => return self._step(false),
            Action::SeekBack => self.video.skip(-SKIP_SECS),
            Action::SeekForward => self.video.skip(SKIP_SECS),
            Action::TogglePlay => self.video.toggle_play(),
            Action::VolumeUp => self.video.change_volume(true),
            Action::VolumeDown => self.video.change_volume(false),
            Action::Mute => self.video.toggle_mute(),
            Action::Slideshow => {
                self.slideshow.borrow_mut().toggle();
                self._schedule_slideshow();
            }
            Action::Fullscreen => self.window.set_fullscreened(!self.window.is_fullscreen()),
            Action::Delete => return self._ask_delete(),
            Action::Escape if self.window.is_fullscreen() => self.window.set_fullscreened(false),
            Action::Escape | Action::Quit => self.window.close(),
        }
        self._update_info();
    }

    /// The zoom, rotation and pixel keys in the continuous view; `false` when
    /// `action` is not one of them.
    fn _run_continuous(&self, action: Action) -> bool {
        let view = &self.cont.view;
        match action {
            Action::ZoomIn => view.zoom_in(),
            Action::ZoomOut => view.zoom_out(),
            Action::Fit => view.fit(),
            Action::Actual => view.actual(),
            Action::RotateCw => view.rotate_cw(),
            Action::RotateCcw => view.rotate_ccw(),
            Action::Interpolation => {
                self.image.toggle_smooth();
                view.set_sharp(!self.image.is_smooth());
            }
            _ => return false,
        }
        true
    }

    /// Double click toggles full screen; in full screen the bars are hidden.
    fn _wire_fullscreen(self: &Rc<Self>) {
        let click = gtk::GestureClick::new();
        let w = self.window.clone();
        click.connect_pressed(move |_, n, _, _| {
            if n == 2 { w.set_fullscreened(!w.is_fullscreen()); }
        });
        self.stack.add_controller(click);
        let weak = Rc::downgrade(self);
        self.window.connect_fullscreened_notify(move |w| {
            let Some(this) = weak.upgrade() else { return };
            let visible = !w.is_fullscreen();
            this._sync_strip();
            this.info.set_visible(visible);
            this.video.bar.set_visible(visible);
            this._sync_pdf_panels();
        });
    }

    /// Closing the window stops what still runs: the slideshow timer, the
    /// video and the picture loads.
    fn _wire_close(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.window.connect_close_request(move |_| {
            if let Some(this) = weak.upgrade() { this._shutdown(); }
            glib::Propagation::Proceed
        });
    }

    /// Stop the slideshow, the animation, the video and the picture loads; the loops that
    /// wait for their answers end.
    fn _shutdown(&self) {
        self._cancel_timer();
        self._stop_animation();
        self.video.stop();
        self.load_tx.close();
    }

    /// Ask before moving the file on screen to the trash.
    fn _ask_delete(self: &Rc<Self>) {
        let Some((path, _)) = self._current() else { return };
        self._ask_trash(&path);
    }

    /// Ask before moving `path` to the trash.
    fn _ask_trash(self: &Rc<Self>, path: &Path) {
        let (this, target) = (self.clone(), path.to_path_buf());
        opusdm_ui::requester(&self.window, "Delete", &format!("Move \"{}\" to the trash?", _name(path)), None, &[("Trash", true), ("Cancel", false)], move |yes| {
            if yes { this._trash(&target); }
        });
    }

    /// True when `path` is the file on screen.
    fn _is_shown(&self, path: &Path) -> bool {
        self.gallery.borrow().current() == Some(path)
    }

    /// Stop the video or the animation when `path` is the file on screen: it is about to go.
    fn _stop_if_shown(&self, path: &Path) {
        if !self._is_shown(path) { return; }
        self._stop_animation();
        self.video.stop();
    }

    /// `path` stays after all: start it again when it is the file on screen.
    /// Another file was never touched, so what is on screen keeps its state.
    fn _reshow_if_shown(self: &Rc<Self>, path: &Path) {
        if self._is_shown(path) { self.show_current(); }
    }

    /// Delete `path` for good, after the user agreed.
    fn _remove_for_good(self: &Rc<Self>, path: &Path) {
        self._stop_if_shown(path);
        match remove_permanently(&SystemRemover, path) {
            Ok(()) => self._removed(path),
            Err(e) => self._delete_failed(path, &e),
        }
    }

    /// Trash the file; when there is no trash ask for a permanent delete.
    fn _trash(self: &Rc<Self>, path: &Path) {
        self._stop_if_shown(path);
        let reason = match try_trash(&SystemRemover, path) {
            TrashStep::Trashed => return self._removed(path),
            TrashStep::AskPermanent(reason) => reason,
        };
        let (this, target) = (self.clone(), path.to_path_buf());
        opusdm_ui::requester(&self.window, "Delete", "The file cannot be moved to the trash. Delete it permanently?", Some(&reason), &[("Delete", true), ("Cancel", false)], move |yes| {
            if !yes { return this._reshow_if_shown(&target); }
            this._remove_for_good(&target);
        });
    }

    /// Tell the user the file is still there.
    fn _delete_failed(self: &Rc<Self>, path: &Path, reason: &str) {
        opusdm_ipc::err_log!("viewer", "cannot delete {}: {reason}", path.display());
        let (this, target) = (self.clone(), path.to_path_buf());
        opusdm_ui::requester(&self.window, "Delete", &format!("Cannot delete {}", _name(path)), Some(reason), &[("Close", ())], move |_| this._reshow_if_shown(&target));
    }

    /// The file is gone: leave the gallery. When it was on screen show the next
    /// one, else what is on screen stays as it is.
    fn _removed(self: &Rc<Self>, path: &Path) {
        let was_shown = self._is_shown(path);
        self.strip.remove(path);
        let empty = {
            let mut g = self.gallery.borrow_mut();
            g.remove(path);
            g.is_empty()
        };
        if empty && self.sidecar { return self._show_nothing("Nothing left to show"); }
        if empty { return self.window.close(); }
        self._sync_strip();
        if was_shown { self.show_current(); } else { self._update_info(); }
    }
}
