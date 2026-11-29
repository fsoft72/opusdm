//! The locker windows: one undecorated full-screen window per monitor, the
//! darkened wallpaper, a large clock and the date on every one; the user's
//! name, the password entry and the status line on the window of the
//! monitor under the pointer.
//!
//! [`View`] owns the windows and the widgets; it only shows what the
//! controller (`main.rs`) tells it. It is rebuilt when monitors come and go.

use crate::LOG_TAG;
use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use opusdm_ipc::desktop::BackgroundEntry;
use opusdm_ipc::{debug_log, err_log};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A monitor rectangle in root coordinates: x, y, width, height.
pub type MonitorRect = (i32, i32, i32, i32);

/// CSS of the locker, on top of the OpusDM theme.
pub const LOCK_CSS: &str = "
window.opusdm-lock { background-color: #000000; }
.lock-shade { background-color: rgba(0, 0, 0, 0.7); }
.lock-column, .lock-column box { background: none; }
.lock-column spinner { color: #ffffff; }
.lock-time { font-size: 96px; font-weight: 300; color: #ffffff; text-shadow: 0 2px 8px rgba(0, 0, 0, 0.9); }
.lock-date { font-size: 24px; color: #e0e0e0; text-shadow: 0 1px 4px rgba(0, 0, 0, 0.9); }
.lock-name { font-size: 20px; font-weight: bold; color: #ffffff; margin-top: 32px; text-shadow: 0 1px 4px rgba(0, 0, 0, 0.9); }
.lock-status { font-size: 15px; color: #ffd27f; min-height: 22px; }
.lock-prompt entry, .lock-prompt { min-width: 320px; }
";

/// Text of the time label (24 h clock).
const TIME_FORMAT: &str = "%H:%M";
/// Text of the date label.
const DATE_FORMAT: &str = "%A %e %B %Y";

/// Index of the monitor that gets the password window: the one holding the
/// pointer, else the first.
pub fn password_monitor(rects: &[MonitorRect], pointer: Option<(i32, i32)>) -> usize {
    let Some((px, py)) = pointer else { return 0 };
    rects.iter().position(|&(x, y, w, h)| px >= x && px < x + w && py >= y && py < y + h).unwrap_or(0)
}

/// Whether the window of monitor `index` holds a password prompt. Native
/// (the OpusDM compositor gives the keyboard to the locker window on the
/// pointer's output): every window does, so the user can type wherever the
/// keyboard lands. X11: only the window of `main` (`password_monitor`).
pub fn has_prompt(native: bool, index: usize, main: usize) -> bool {
    native || index == main
}

/// The name shown above the password entry: the full-name part of the gecos
/// field (up to the first comma), else the login name.
pub fn display_name(gecos: Option<&str>, login: &str) -> String {
    let full = gecos.and_then(|g| g.split(',').next()).map(str::trim).unwrap_or("");
    if full.is_empty() { login.to_string() } else { full.to_string() }
}

/// The background of the locker: the first desktop background entry that can
/// be shown (a picture, a colour or a gradient; videos are skipped). `None`
/// means plain black.
pub fn pick_background(entries: &[BackgroundEntry]) -> Option<BackgroundEntry> {
    entries.iter().find(|e| !e.is_video() && e.is_usable()).cloned()
}

/// The CSS rule that paints a colour or gradient `entry` behind the shade;
/// empty for pictures (drawn by a `gtk::Picture`) and for nothing.
pub fn background_rule(entry: Option<&BackgroundEntry>) -> String {
    match entry {
        Some(BackgroundEntry::Solid { color }) => format!(".lock-backdrop {{ background-color: {color}; }}"),
        Some(BackgroundEntry::Gradient { start, end, angle }) => {
            format!(".lock-backdrop {{ background-image: linear-gradient({angle}deg, {start}, {end}); }}")
        }
        _ => String::new(),
    }
}

/// What the view shows besides the clocks. The controller sets it; a rebuild
/// (monitor hot plug) applies it again to the new widgets.
#[derive(Debug, Clone, Default)]
struct Shown {
    status: String,
    input_enabled: bool,
    busy: bool,
}

/// The password part of the password window.
struct Prompt {
    window: gtk::Window,
    entry: gtk::PasswordEntry,
    status: gtk::Label,
    spinner: gtk::Spinner,
}

/// One locker window and its clock labels.
struct LockWindow {
    window: gtk::Window,
    rect: MonitorRect,
    time: gtk::Label,
    date: gtk::Label,
}

/// Callbacks of the view. Shared (`Rc`) so every rebuilt window gets them.
pub struct ViewHooks {
    /// Enter in the password entry.
    pub on_submit: Rc<dyn Fn()>,
    /// A window was realized (X11: made override-redirect before its map).
    pub on_realize: Rc<dyn Fn(&gtk::Window)>,
    /// A locker window was mapped.
    pub on_map: Rc<dyn Fn()>,
    /// The first frame of every current window has been painted.
    pub on_all_painted: Rc<dyn Fn()>,
}

/// The locker windows. Owned by the controller for the whole run; never
/// dropped before the process exits.
pub struct View {
    display_name: String,
    native: bool,
    texture: Option<gtk::gdk::Texture>,
    hooks: ViewHooks,
    windows: RefCell<Vec<LockWindow>>,
    /// The password prompts: one (X11) or one per window (native).
    prompts: RefCell<Vec<Prompt>>,
    shown: RefCell<Shown>,
    /// Bumped on every rebuild; only written to the debug log with each
    /// first-frame trace (every rebuild counts its own windows).
    generation: Cell<u64>,
    /// The clock could not be read or formatted once (logged once).
    clock_error_logged: Cell<bool>,
}

impl View {
    /// A view with no window yet. `background` is the picked desktop
    /// background; a picture is loaded once here (a failure is logged and the
    /// locker is black). `native`: full screen through the compositor instead
    /// of X11 override-redirect placement.
    pub fn new(display_name: String, native: bool, background: Option<&BackgroundEntry>, hooks: ViewHooks) -> View {
        let texture = match background {
            Some(BackgroundEntry::Image { path, .. }) => match gtk::gdk::Texture::from_filename(path) {
                Ok(t) => Some(t),
                Err(e) => {
                    err_log!(LOG_TAG, "cannot load the wallpaper {}: {e}; black background", path.display());
                    None
                }
            },
            _ => None,
        };
        View {
            display_name,
            native,
            texture,
            hooks,
            windows: RefCell::new(Vec::new()),
            prompts: RefCell::new(Vec::new()),
            shown: RefCell::new(Shown { input_enabled: true, ..Shown::default() }),
            generation: Cell::new(0),
            clock_error_logged: Cell::new(false),
        }
    }

    /// Destroy the current windows and open one per monitor of `display`;
    /// the password prompt goes to the monitor of `pointer` (X11) or to
    /// every window (native, `has_prompt`).
    pub fn rebuild(&self, display: &gtk::gdk::Display, pointer: Option<(i32, i32)>) {
        for w in self.windows.borrow_mut().drain(..) {
            w.window.destroy();
        }
        self.prompts.borrow_mut().clear();
        self.generation.set(self.generation.get().wrapping_add(1));

        let monitors = _monitors(display);
        if monitors.is_empty() {
            err_log!(LOG_TAG, "GDK reports no monitor: no locker window can be shown");
            return;
        }
        let rects: Vec<MonitorRect> = monitors.iter().map(|(_, r)| *r).collect();
        let main = password_monitor(&rects, pointer);
        if self.native {
            debug_log!(LOG_TAG, "locker windows on {rects:?}, a password prompt on each");
        } else {
            debug_log!(LOG_TAG, "locker windows on {rects:?}, password on monitor {main} (pointer {pointer:?})");
        }

        let remaining = Rc::new(Cell::new(monitors.len()));
        for (i, (monitor, rect)) in monitors.into_iter().enumerate() {
            let lw = self._window(&monitor, rect, has_prompt(self.native, i, main), remaining.clone());
            self.windows.borrow_mut().push(lw);
        }
        self._apply();
        self.tick_clock();
    }

    /// Build one locker window and present it. `remaining` counts the windows
    /// of this rebuild whose first frame is not painted yet.
    fn _window(&self, monitor: &gtk::gdk::Monitor, rect: MonitorRect, with_prompt: bool, remaining: Rc<Cell<usize>>) -> LockWindow {
        let window = gtk::Window::builder().decorated(false).title("OpusDM lock").build();
        window.add_css_class("opusdm-lock");
        window.set_default_size(rect.2, rect.3);
        window.connect_close_request(|_| {
            debug_log!(LOG_TAG, "close request refused: the locker closes only after unlock");
            glib::Propagation::Stop
        });

        let overlay = gtk::Overlay::new();
        let backdrop = gtk::Box::new(gtk::Orientation::Vertical, 0);
        backdrop.add_css_class("lock-backdrop");
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(true);
        if let Some(texture) = &self.texture {
            let picture = gtk::Picture::for_paintable(texture);
            picture.set_content_fit(gtk::ContentFit::Cover);
            picture.set_hexpand(true);
            picture.set_vexpand(true);
            backdrop.append(&picture);
        }
        overlay.set_child(Some(&backdrop));
        let shade = gtk::Box::new(gtk::Orientation::Vertical, 0);
        shade.add_css_class("lock-shade");
        overlay.add_overlay(&shade);

        let column = gtk::Box::new(gtk::Orientation::Vertical, 8);
        column.add_css_class("lock-column");
        column.set_halign(gtk::Align::Center);
        column.set_valign(gtk::Align::Center);
        let time = gtk::Label::new(None);
        time.add_css_class("lock-time");
        let date = gtk::Label::new(None);
        date.add_css_class("lock-date");
        column.append(&time);
        column.append(&date);
        overlay.add_overlay(&column);

        if with_prompt {
            let prompt = self._prompt(&window);
            column.append(&_name_label(&self.display_name));
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.set_halign(gtk::Align::Center);
            row.append(&prompt.entry);
            row.append(&prompt.spinner);
            column.append(&row);
            column.append(&prompt.status);
            self.prompts.borrow_mut().push(prompt);
        }
        window.set_child(Some(&overlay));

        let on_realize = self.hooks.on_realize.clone();
        window.connect_realize(move |w| on_realize(w));
        let on_map = self.hooks.on_map.clone();
        window.connect_map(move |_| on_map());
        // Before `present`: the map happens inside it.
        self._watch_first_paint(&window, remaining);
        if self.native {
            window.fullscreen_on_monitor(monitor);
            // Asked again once mapped: a compositor may ignore the output of a
            // fullscreen request made before the first map (the OpusDM
            // compositor does), which would put every window on one output.
            let monitor = monitor.clone();
            window.connect_map(move |w| {
                let (w, monitor) = (w.clone(), monitor.clone());
                glib::idle_add_local_once(move || w.fullscreen_on_monitor(&monitor));
            });
        }
        window.present();
        LockWindow { window, rect, time, date }
    }

    /// The entry, the spinner and the status line of the password window.
    fn _prompt(&self, window: &gtk::Window) -> Prompt {
        let entry = gtk::PasswordEntry::new();
        entry.set_show_peek_icon(false);
        entry.add_css_class("lock-prompt");
        entry.set_placeholder_text(Some("Password"));
        let on_submit = self.hooks.on_submit.clone();
        entry.connect_activate(move |_| on_submit());
        // Escape clears what was typed. The context menu (Menu, Shift+F10)
        // and the emoji chooser (Ctrl+. / Ctrl+;) are refused before the
        // entry sees them: their popovers would make GTK release the X grabs.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let clear = entry.clone();
        keys.connect_key_pressed(move |_, key, _, mods| {
            if key == gtk::gdk::Key::Escape {
                clear.set_text("");
                return glib::Propagation::Stop;
            }
            if !_opens_a_popup(key, mods) { return glib::Propagation::Proceed; }
            debug_log!(LOG_TAG, "key {key:?} refused: it would open a popup");
            glib::Propagation::Stop
        });
        window.add_controller(keys);
        // A secondary click would open the entry's context menu: claimed
        // first, in the capture phase.
        let clicks = gtk::GestureClick::new();
        clicks.set_button(0);
        clicks.set_propagation_phase(gtk::PropagationPhase::Capture);
        clicks.connect_pressed(|g, _, _, _| {
            if g.current_button() == gtk::gdk::BUTTON_PRIMARY { return; }
            debug_log!(LOG_TAG, "button {} refused: it would open a popup", g.current_button());
            g.set_state(gtk::EventSequenceState::Claimed);
        });
        window.add_controller(clicks);
        let status = gtk::Label::new(None);
        status.add_css_class("lock-status");
        status.set_wrap(true);
        status.set_max_width_chars(60);
        let spinner = gtk::Spinner::new();
        Prompt { window: window.clone(), entry, status, spinner }
    }

    /// Call `on_all_painted` once the first frame of every window of this
    /// generation has been painted.
    fn _watch_first_paint(&self, window: &gtk::Window, remaining: Rc<Cell<usize>>) {
        let generation = self.generation.get();
        let on_all = self.hooks.on_all_painted.clone();
        let done = Rc::new(Cell::new(false));
        window.connect_map(move |w| {
            let Some(clock) = w.frame_clock() else {
                err_log!(LOG_TAG, "a mapped locker window has no frame clock; its first frame is not tracked");
                return;
            };
            let (remaining, on_all, done) = (remaining.clone(), on_all.clone(), done.clone());
            clock.connect_after_paint(move |_| {
                if done.replace(true) { return; }
                remaining.set(remaining.get().saturating_sub(1));
                debug_log!(LOG_TAG, "first frame of a locker window (generation {generation}), {} left", remaining.get());
                if remaining.get() == 0 { on_all(); }
            });
        });
    }

    /// Update every clock to now.
    pub fn tick_clock(&self) {
        let texts = glib::DateTime::now_local()
            .map_err(|e| e.to_string())
            .and_then(|now| Ok((now.format(TIME_FORMAT).map_err(|e| e.to_string())?, now.format(DATE_FORMAT).map_err(|e| e.to_string())?)));
        let (time, date) = match texts {
            Ok((t, d)) => (t.to_string(), d.split_whitespace().collect::<Vec<_>>().join(" ")),
            Err(e) => {
                if !self.clock_error_logged.replace(true) {
                    err_log!(LOG_TAG, "cannot read or format the local time ({e}); the clock is left as it is (logged once)");
                }
                return;
            }
        };
        for w in self.windows.borrow().iter() {
            w.time.set_text(&time);
            w.date.set_text(&date);
        }
    }

    /// Show `text` in the status line.
    pub fn set_status(&self, text: &str) {
        self.shown.borrow_mut().status = text.to_string();
        self._apply();
    }

    /// Accept typing in the entry or not.
    pub fn set_input_enabled(&self, enabled: bool) {
        self.shown.borrow_mut().input_enabled = enabled;
        self._apply();
    }

    /// Show the spinner (a password check is running) or not.
    pub fn set_busy(&self, busy: bool) {
        self.shown.borrow_mut().busy = busy;
        self._apply();
    }

    /// Push [`Shown`] into every prompt's widgets.
    fn _apply(&self) {
        let shown = self.shown.borrow().clone();
        for p in self.prompts.borrow().iter() {
            p.status.set_text(&shown.status);
            p.entry.set_sensitive(shown.input_enabled && !shown.busy);
            // Opacity, not visibility: the entry keeps its place.
            p.spinner.set_opacity(if shown.busy { 1.0 } else { 0.0 });
            p.spinner.set_spinning(shown.busy);
            if shown.input_enabled && !shown.busy { p.entry.grab_focus(); }
        }
    }

    /// Take the typed password out of the entry Enter was pressed in (the
    /// prompt of the active window, else the first one with text, else the
    /// first) and clear every entry. Reads the entry buffer directly, so the
    /// returned `String` is the only copy this process makes (the caller
    /// wipes it). `None` with no password window.
    pub fn take_password(&self) -> Option<String> {
        let prompts = self.prompts.borrow();
        let index = prompts
            .iter()
            .position(|p| p.window.is_active())
            .or_else(|| prompts.iter().position(|p| _entry_has_text(&p.entry)))
            .unwrap_or(0);
        let text = _take_entry_text(&prompts.get(index)?.entry);
        for p in prompts.iter() {
            p.entry.set_text("");
        }
        Some(text)
    }

    /// The X11 window ids of the current windows with their rects and
    /// whether each holds the password entry (X11 only; empty under Wayland).
    pub fn x11_windows(&self) -> Vec<(u32, MonitorRect, bool)> {
        let prompts = self.prompts.borrow();
        self.windows
            .borrow()
            .iter()
            .filter_map(|w| {
                let xid = opusdm_ui::x11_window_id(&w.window)?;
                Some((xid, w.rect, prompts.iter().any(|p| p.window == w.window)))
            })
            .collect()
    }
}

/// The raw text pointer of `entry` (owned by its buffer, valid until the
/// text changes; NULL possible).
fn _entry_raw_text(entry: &gtk::PasswordEntry) -> *const std::os::raw::c_char {
    use gtk::glib::translate::ToGlibPtr;
    let editable: &gtk::Editable = entry.upcast_ref();
    // SAFETY: a live GtkEditable; the string stays owned by the widget.
    unsafe { gtk::ffi::gtk_editable_get_text(editable.to_glib_none().0) }
}

/// True when `entry` has text, read without copying it.
fn _entry_has_text(entry: &gtk::PasswordEntry) -> bool {
    let raw = _entry_raw_text(entry);
    // SAFETY: not NULL: a NUL-terminated string from GTK; only its first byte is read.
    !raw.is_null() && unsafe { *raw } != 0
}

/// The text of the password entry `entry`. Reads the entry buffer
/// directly, so the returned `String` is the only copy (wiped by the
/// caller); the caller clears the entry (GTK's secure buffer wipes it).
fn _take_entry_text(entry: &gtk::PasswordEntry) -> String {
    let raw = _entry_raw_text(entry);
    if raw.is_null() { return String::new(); }
    // SAFETY: not NULL, a NUL-terminated UTF-8 string from GTK, copied
    // before the caller changes the text.
    unsafe { std::ffi::CStr::from_ptr(raw) }.to_string_lossy().into_owned()
}

/// Whether `key` with `mods` opens a popup of a GTK text entry: the context
/// menu (Menu, Shift+F10) or the emoji chooser (Ctrl+period, Ctrl+semicolon).
fn _opens_a_popup(key: gtk::gdk::Key, mods: gtk::gdk::ModifierType) -> bool {
    use gtk::gdk::{Key, ModifierType};
    let ctrl = mods.contains(ModifierType::CONTROL_MASK);
    let shift = mods.contains(ModifierType::SHIFT_MASK);
    key == Key::Menu
        || (shift && key == Key::F10)
        || (ctrl && matches!(key, Key::period | Key::semicolon | Key::KP_Decimal))
}

/// The label with the user's name.
fn _name_label(name: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(name));
    label.add_css_class("lock-name");
    label
}

/// Every GDK monitor of `display` with its rect, in device pixels.
fn _monitors(display: &gtk::gdk::Display) -> Vec<(gtk::gdk::Monitor, MonitorRect)> {
    let model = display.monitors();
    (0..model.n_items())
        .filter_map(|i| model.item(i))
        .filter_map(|o| o.downcast::<gtk::gdk::Monitor>().ok())
        .filter_map(|m| {
            let g = m.geometry();
            if g.width() <= 0 || g.height() <= 0 { return None; }
            let s = m.scale_factor().max(1);
            Some((m, (g.x() * s, g.y() * s, g.width() * s, g.height() * s)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn the_password_window_goes_to_the_pointer_monitor() {
        let rects = [(0, 0, 1920, 1080), (1920, 0, 1280, 1024), (0, 1080, 800, 600)];
        assert_eq!(password_monitor(&rects, Some((10, 10))), 0);
        assert_eq!(password_monitor(&rects, Some((1920, 0))), 1, "left edge belongs to the right monitor");
        assert_eq!(password_monitor(&rects, Some((3199, 1023))), 1);
        assert_eq!(password_monitor(&rects, Some((400, 1500))), 2);
        assert_eq!(password_monitor(&rects, Some((3000, 1500))), 0, "in no monitor: the first");
        assert_eq!(password_monitor(&rects, None), 0, "no pointer (Wayland): the first");
        assert_eq!(password_monitor(&[], Some((5, 5))), 0);
    }

    #[test]
    fn native_windows_all_have_a_prompt_x11_only_the_main_one() {
        assert!((0..3).all(|i| has_prompt(true, i, 1)), "native: every window");
        assert_eq!((0..3).filter(|i| has_prompt(false, *i, 1)).collect::<Vec<_>>(), vec![1], "X11: the pointer's monitor only");
    }

    #[test]
    fn popup_keys_are_recognised() {
        use gtk::gdk::{Key, ModifierType as M};
        assert!(_opens_a_popup(Key::Menu, M::empty()));
        assert!(_opens_a_popup(Key::F10, M::SHIFT_MASK));
        assert!(!_opens_a_popup(Key::F10, M::empty()));
        assert!(_opens_a_popup(Key::period, M::CONTROL_MASK));
        assert!(_opens_a_popup(Key::semicolon, M::CONTROL_MASK));
        assert!(!_opens_a_popup(Key::period, M::empty()), "a plain dot is typed");
        assert!(!_opens_a_popup(Key::a, M::CONTROL_MASK));
    }

    #[test]
    fn gecos_name_or_login() {
        assert_eq!(display_name(Some("Fabio Rossi,,,"), "fabio"), "Fabio Rossi");
        assert_eq!(display_name(Some("  Ada Lovelace , room 1"), "ada"), "Ada Lovelace");
        assert_eq!(display_name(Some(""), "fabio"), "fabio");
        assert_eq!(display_name(Some(",,,"), "fabio"), "fabio");
        assert_eq!(display_name(None, "fabio"), "fabio");
    }

    #[test]
    fn the_background_skips_videos_and_missing_files() {
        let video = BackgroundEntry::Video { path: PathBuf::from("/x.mp4"), fit: Default::default() };
        let missing = BackgroundEntry::Image { path: PathBuf::from("/no/such/picture.png"), fit: Default::default() };
        let solid = BackgroundEntry::Solid { color: "#123456".to_string() };
        assert_eq!(pick_background(&[video.clone(), missing, solid.clone()]), Some(solid.clone()));
        assert_eq!(pick_background(&[video]), None);
        assert_eq!(background_rule(Some(&solid)), ".lock-backdrop { background-color: #123456; }");
        let gradient = BackgroundEntry::Gradient { start: "#000000".into(), end: "#ffffff".into(), angle: 90 };
        assert!(background_rule(Some(&gradient)).contains("linear-gradient(90deg, #000000, #ffffff)"));
        assert_eq!(background_rule(None), "");
    }
}
