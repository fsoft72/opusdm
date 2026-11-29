//! X11 only: the locker's keyboard and pointer grabs and the placement of its
//! override-redirect windows.
//!
//! The grabs and the override-redirect flag are set on GTK's own Xlib
//! connection (`XGrabKeyboard` / `XGrabPointer` on the root, `owner_events`
//! on, `XChangeWindowAttributes`; resolved from `libX11.so.6` with `dlopen`):
//! an X grab sends every event to the grabbing *client*, so a grab made on a
//! second connection would take the keys away from the GTK windows too, and
//! the override-redirect flag must reach the server before GTK's own map
//! request on that connection. Placement, stacking, focus, the pointer query,
//! the black backstop window and the root events go through a separate x11rb
//! connection: those requests may come from any client and their errors come
//! back as values, never through Xlib's error handler.

use crate::LOG_TAG;
use crate::ui::MonitorRect;
use libloading::Library;
use opusdm_ipc::err_log;
use std::ffi::{c_int, c_uint, c_ulong, c_void};
use std::time::Duration;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask, InputFocus, PropMode,
    StackMode, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

/// Time between two grab attempts.
pub const GRAB_RETRY: Duration = Duration::from_millis(100);
/// How long the grabs may fail before an error line is logged (and again
/// every time this much more has passed). The locker keeps trying.
pub const GRAB_ERROR_AFTER: Duration = Duration::from_secs(5);
/// A plain retry line every this many failed attempts (one per second).
const RETRY_LOG_EVERY: u32 = 10;

/// What to log after one failed grab attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrabLog {
    /// Nothing this time.
    Quiet,
    /// A "still trying" line.
    Retry,
    /// An error line: the grabs have failed for `GRAB_ERROR_AFTER` (or a
    /// multiple of it).
    Error,
}

/// The grab retry policy: try again every `GRAB_RETRY`, log the first
/// failure and one line per second, an error at `GRAB_ERROR_AFTER` and at
/// every multiple of it, and never give up.
#[derive(Debug, Default)]
pub struct GrabPolicy {
    failures: u32,
}

impl GrabPolicy {
    /// A policy with no failure counted.
    pub fn new() -> GrabPolicy {
        GrabPolicy::default()
    }

    /// Count one failed attempt: the wait before the next one and what to log.
    pub fn on_failure(&mut self) -> (Duration, GrabLog) {
        self.failures = self.failures.saturating_add(1);
        let error_every = (GRAB_ERROR_AFTER.as_millis() / GRAB_RETRY.as_millis()) as u32;
        let log = if self.failures.is_multiple_of(error_every) {
            GrabLog::Error
        } else if self.failures == 1 || self.failures.is_multiple_of(RETRY_LOG_EVERY) {
            GrabLog::Retry
        } else {
            GrabLog::Quiet
        };
        (GRAB_RETRY, log)
    }

    /// How long the grabs have been failing.
    pub fn waited(&self) -> Duration {
        GRAB_RETRY * self.failures
    }
}

// Xlib values (X11/X.h).
const GRAB_SUCCESS: c_int = 0;
const GRAB_MODE_ASYNC: c_int = 1;
const BUTTON_PRESS_MASK: c_uint = 1 << 2;
const BUTTON_RELEASE_MASK: c_uint = 1 << 3;
const POINTER_MOTION_MASK: c_uint = 1 << 6;
const X_TRUE: c_int = 1;
const X_NONE: c_ulong = 0;
const CURRENT_TIME: c_ulong = 0;
const CW_OVERRIDE_REDIRECT: c_ulong = 1 << 9;
/// The Xlib shared library (already loaded by GTK's X11 backend).
const LIBX11: &str = "libX11.so.6";

type GrabKeyboardFn = unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_int, c_int, c_ulong) -> c_int;
type GrabPointerFn =
    unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_uint, c_int, c_int, c_ulong, c_ulong, c_ulong) -> c_int;
type FlushFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type ChangeAttributesFn = unsafe extern "C" fn(*mut c_void, c_ulong, c_ulong, *mut XSetWindowAttributes) -> c_int;

/// Xlib `XSetWindowAttributes` (X11/Xlib.h); only `override_redirect` is used.
#[repr(C)]
#[derive(Default)]
struct XSetWindowAttributes {
    background_pixmap: c_ulong,
    background_pixel: c_ulong,
    border_pixmap: c_ulong,
    border_pixel: c_ulong,
    bit_gravity: c_int,
    win_gravity: c_int,
    backing_store: c_int,
    backing_planes: c_ulong,
    backing_pixel: c_ulong,
    save_under: c_int,
    event_mask: std::ffi::c_long,
    do_not_propagate_mask: std::ffi::c_long,
    override_redirect: c_int,
    colormap: c_ulong,
    cursor: c_ulong,
}

/// Holds (or tries to hold) the keyboard and pointer grabs on the root
/// window of GTK's X connection. The grabs end when the process exits (the
/// X server drops them with the connection); the locker never ungrabs.
pub struct Grabber {
    display: *mut c_void,
    root: c_ulong,
    grab_keyboard: GrabKeyboardFn,
    grab_pointer: GrabPointerFn,
    flush: FlushFn,
    change_attributes: ChangeAttributesFn,
    keyboard: bool,
    pointer: bool,
    /// Declared last: the function pointers above point into it.
    _lib: Library,
}

impl Grabber {
    /// A grabber for GTK's X11 display `display`.
    pub fn new(display: &gdk4_x11::X11Display) -> Result<Grabber, String> {
        use gtk4::glib::translate::ToGlibPtr;
        // SAFETY: a valid GdkX11Display; the Display* stays valid while GTK
        // runs, i.e. for the whole life of the locker.
        let xdisplay = unsafe { gdk4_x11::ffi::gdk_x11_display_get_xdisplay(display.to_glib_none().0) };
        if xdisplay.is_null() { return Err("GTK has no Xlib display".to_string()); }
        // SAFETY: libX11 is already loaded by GTK; loading it again only takes
        // a reference.
        let lib = unsafe { Library::new(LIBX11) }.map_err(|e| format!("cannot load {LIBX11}: {e}"))?;
        // SAFETY: the types match the Xlib prototypes (X11/Xlib.h); the
        // pointers are used only while `lib`, stored alongside, is loaded.
        unsafe {
            Ok(Grabber {
                display: xdisplay,
                root: display.xrootwindow() as c_ulong,
                grab_keyboard: _symbol(&lib, b"XGrabKeyboard\0")?,
                grab_pointer: _symbol(&lib, b"XGrabPointer\0")?,
                flush: _symbol(&lib, b"XFlush\0")?,
                change_attributes: _symbol(&lib, b"XChangeWindowAttributes\0")?,
                keyboard: false,
                pointer: false,
                _lib: lib,
            })
        }
    }

    /// Make window `xid` override-redirect (the window manager leaves it
    /// alone), on GTK's connection: GTK's later map request on the same
    /// connection reaches the server after it.
    pub fn set_override_redirect(&self, xid: u32) {
        let mut attrs = XSetWindowAttributes { override_redirect: X_TRUE, ..Default::default() };
        // SAFETY: GTK's live Display*, on its thread; `attrs` lives across the
        // call and only the override_redirect field is read (the mask).
        unsafe {
            (self.change_attributes)(self.display, c_ulong::from(xid), CW_OVERRIDE_REDIRECT, &mut attrs);
            (self.flush)(self.display);
        }
    }

    /// Grab both again (a grab request from the client that holds it is a
    /// cheap no-op that answers GrabSuccess). `Err` when a grab is no longer
    /// ours: GTK released it, or another client took it.
    pub fn regrab(&mut self) -> Result<(), String> {
        self.keyboard = false;
        self.pointer = false;
        self.try_grab()
    }

    /// Grab what is not held yet. `Ok` when both grabs are held, else the
    /// reason (the X status of each failed grab).
    pub fn try_grab(&mut self) -> Result<(), String> {
        if !self.keyboard {
            // SAFETY: GTK's live Display*, on the GTK thread that owns it.
            let rc = unsafe {
                (self.grab_keyboard)(self.display, self.root, X_TRUE, GRAB_MODE_ASYNC, GRAB_MODE_ASYNC, CURRENT_TIME)
            };
            self.keyboard = rc == GRAB_SUCCESS;
            if !self.keyboard { _trace_grab_failure(rc, "keyboard"); }
        }
        if !self.pointer {
            let mask = BUTTON_PRESS_MASK | BUTTON_RELEASE_MASK | POINTER_MOTION_MASK;
            // SAFETY: as above.
            let rc = unsafe {
                (self.grab_pointer)(
                    self.display,
                    self.root,
                    X_TRUE,
                    mask,
                    GRAB_MODE_ASYNC,
                    GRAB_MODE_ASYNC,
                    X_NONE,
                    X_NONE,
                    CURRENT_TIME,
                )
            };
            self.pointer = rc == GRAB_SUCCESS;
            if !self.pointer { _trace_grab_failure(rc, "pointer"); }
        }
        // SAFETY: as above.
        unsafe { (self.flush)(self.display) };
        if self.keyboard && self.pointer { return Ok(()); }
        Err(format!(
            "keyboard {}, pointer {}",
            if self.keyboard { "grabbed" } else { "not grabbed" },
            if self.pointer { "grabbed" } else { "not grabbed" }
        ))
    }
}

/// Debug trace of one failed grab with the X status name (the caller logs
/// the summary through [`GrabPolicy`]).
fn _trace_grab_failure(rc: c_int, what: &str) {
    opusdm_ipc::debug_log!(LOG_TAG, "{what} grab failed: {}", grab_status_name(rc));
}

/// Name of an X grab status.
pub fn grab_status_name(rc: c_int) -> &'static str {
    match rc {
        0 => "GrabSuccess",
        1 => "AlreadyGrabbed",
        2 => "GrabInvalidTime",
        3 => "GrabNotViewable",
        4 => "GrabFrozen",
        _ => "unknown status",
    }
}

/// Resolve `name` in `lib` as a `T` and copy it out.
///
/// # Safety
/// `T` must be the right function pointer type for `name`, and the result
/// must not be called after `lib` is unloaded.
unsafe fn _symbol<T: Copy>(lib: &Library, name: &[u8]) -> Result<T, String> {
    let sym = lib
        .get::<T>(name)
        .map_err(|e| format!("{LIBX11}: missing {}: {e}", String::from_utf8_lossy(name).trim_end_matches('\0')))?;
    Ok(*sym)
}

/// The x11rb side: override-redirect, placement, stacking, focus and the
/// pointer position. Owned by the locker controller for the whole run.
pub struct Placer {
    conn: RustConnection,
    root: u32,
    black: u32,
    size: (i32, i32),
    backstop: Option<u32>,
}

/// An event of the root window the locker reacts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootEvent {
    /// The root (the X screen) has a new size.
    RootSize(i32, i32),
    /// Window `.0` was mapped, moved, resized or restacked.
    Stacking(u32),
}

/// Whether `children` (the root's children, bottom to top, as `QueryTree`
/// gives them) ends with the backstop (when there is one) and then only
/// locker `windows`: nothing foreign above the locker, and the backstop
/// below every locker window.
pub fn stack_is_ours(children: &[u32], backstop: Option<u32>, windows: &[u32]) -> bool {
    let n = windows.len() + usize::from(backstop.is_some());
    if children.len() < n { return false; }
    let top = &children[children.len() - n..];
    let (lowest, rest) = match backstop {
        Some(b) => match top.split_first() {
            Some((first, rest)) if *first == b => (true, rest),
            _ => (false, top),
        },
        None => (true, top),
    };
    lowest && rest.iter().all(|w| windows.contains(w))
}

/// Shortest gap between two restacks caused by root events.
pub const RESTACK_MIN_GAP: Duration = Duration::from_millis(50);
/// A "keeps going above" line every this many event-driven restacks.
pub const RAISE_WAR_LOG_EVERY: u32 = 100;

/// What to do with a root event that found a window above the locker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestackStep {
    /// Restack now; `log_war` when this restack is a multiple of
    /// `RAISE_WAR_LOG_EVERY`.
    Now { log_war: bool },
    /// Restack after this delay (one deferred restack is queued).
    Later(Duration),
    /// A deferred restack is already queued: nothing to do.
    Queued,
}

/// Rate limit and war counter of the event-driven restacks: at most one per
/// `RESTACK_MIN_GAP`, immediate or deferred, and every restack (both kinds)
/// is counted.
#[derive(Debug, Default)]
pub struct RestackLimiter {
    last: Option<std::time::Instant>,
    count: u32,
    pending: bool,
}

impl RestackLimiter {
    /// A root event at `now` found a foreign window above the locker.
    pub fn on_event(&mut self, now: std::time::Instant) -> RestackStep {
        if self.pending { return RestackStep::Queued; }
        let since = self.last.map(|l| now.saturating_duration_since(l));
        match since {
            Some(s) if s < RESTACK_MIN_GAP => {
                self.pending = true;
                RestackStep::Later(RESTACK_MIN_GAP - s)
            }
            _ => RestackStep::Now { log_war: self._record(now) },
        }
    }

    /// The deferred restack runs at `now`. Returns `log_war`.
    pub fn on_deferred(&mut self, now: std::time::Instant) -> bool {
        self.pending = false;
        self._record(now)
    }

    /// Restacks counted so far.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// Count one restack at `now`; true on every `RAISE_WAR_LOG_EVERY`th.
    fn _record(&mut self, now: std::time::Instant) -> bool {
        self.last = Some(now);
        self.count = self.count.saturating_add(1);
        self.count.is_multiple_of(RAISE_WAR_LOG_EVERY)
    }
}

/// A window side for an X request (at least 1).
fn _dim(v: i32) -> u16 {
    u16::try_from(v.max(1)).unwrap_or(u16::MAX)
}

impl Placer {
    /// Connect to `$DISPLAY`.
    /// Connect to `$DISPLAY` and select the root's structure and
    /// substructure events (root size changes, windows mapped or restacked).
    pub fn connect() -> Result<Placer, String> {
        let (conn, screen_num) = x11rb::connect(None).map_err(|e| format!("cannot connect to the X server: {e}"))?;
        let screen = conn.setup().roots.get(screen_num).ok_or("the X server has no such screen")?;
        let (root, black) = (screen.root, screen.black_pixel);
        let size = (i32::from(screen.width_in_pixels), i32::from(screen.height_in_pixels));
        let mask = EventMask::STRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_NOTIFY;
        let aux = ChangeWindowAttributesAux::new().event_mask(mask);
        conn.change_window_attributes(root, &aux).map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())?;
        Ok(Placer { conn, root, black, size, backstop: None })
    }

    /// The fd of the connection, for a main loop watch.
    pub fn fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.conn.stream().as_raw_fd()
    }

    /// The next queued X event, without blocking. A broken connection is
    /// logged and reads as no event.
    pub fn poll_event(&self) -> Option<RootEvent> {
        loop {
            let event = match self.conn.poll_for_event() {
                Ok(e) => e?,
                Err(e) => {
                    err_log!(LOG_TAG, "X connection of the locker placement failed: {e}");
                    return None;
                }
            };
            match event {
                Event::ConfigureNotify(e) if e.window == self.root => {
                    return Some(RootEvent::RootSize(i32::from(e.width), i32::from(e.height)));
                }
                Event::ConfigureNotify(e) => return Some(RootEvent::Stacking(e.window)),
                Event::MapNotify(e) => return Some(RootEvent::Stacking(e.window)),
                _ => continue,
            }
        }
    }

    /// Create and map the backstop: a black override-redirect window over the
    /// whole root, so no part of the screen shows the desktop even when GDK
    /// misses a monitor or between a monitor change and the rebuild. Owned by
    /// this connection: it goes with the process.
    pub fn create_backstop(&mut self) -> Result<u32, String> {
        let wid = self.conn.generate_id().map_err(|e| e.to_string())?;
        let (w, h) = self.size;
        let aux = CreateWindowAux::new().override_redirect(1).background_pixel(self.black);
        self.conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                wid,
                self.root,
                0,
                0,
                _dim(w),
                _dim(h),
                0,
                WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &aux,
            )
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| e.to_string())?;
        if let Err(e) = self.set_opaque(wid) {
            err_log!(LOG_TAG, "cannot mark the backstop opaque: {e}; a compositor may show the desktop through it");
        }
        self.conn.map_window(wid).map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())?;
        self.backstop = Some(wid);
        Ok(wid)
    }

    /// The backstop window, when it exists.
    pub fn backstop(&self) -> Option<u32> {
        self.backstop
    }

    /// The root changed size: the backstop follows.
    pub fn set_root_size(&mut self, size: (i32, i32)) -> Result<(), String> {
        self.size = size;
        let Some(wid) = self.backstop else { return Ok(()) };
        // No stack mode: the caller restacks (backstop below the windows).
        let aux = ConfigureWindowAux::new().x(0).y(0).width(u32::from(_dim(size.0))).height(u32::from(_dim(size.1)));
        self.conn.configure_window(wid, &aux).map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())
    }

    /// The pointer position in root coordinates, `None` when the query fails
    /// (logged).
    pub fn pointer(&self) -> Option<(i32, i32)> {
        let reply = self.conn.query_pointer(self.root).map_err(|e| e.to_string()).and_then(|c| c.reply().map_err(|e| e.to_string()));
        match reply {
            Ok(r) => Some((i32::from(r.root_x), i32::from(r.root_y))),
            Err(e) => {
                err_log!(LOG_TAG, "cannot read the pointer position: {e}");
                None
            }
        }
    }

    /// Put window `xid` on `rect` and above every other window.
    pub fn place(&self, xid: u32, rect: MonitorRect) -> Result<(), String> {
        let (x, y, w, h) = rect;
        let aux = ConfigureWindowAux::new()
            .x(x)
            .y(y)
            .width(u32::try_from(w).unwrap_or(1).max(1))
            .height(u32::try_from(h).unwrap_or(1).max(1))
            .stack_mode(StackMode::ABOVE);
        self.conn.configure_window(xid, &aux).map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())
    }

    /// Whether the locker is on top in the right order: see
    /// [`stack_is_ours`].
    pub fn ours_on_top(&self, windows: &[u32]) -> Result<bool, String> {
        let tree = self.conn.query_tree(self.root).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
        Ok(stack_is_ours(&tree.children, self.backstop, windows))
    }

    /// Mark window `xid` fully opaque (`_NET_WM_WINDOW_OPACITY` = max): a
    /// compositor such as picom would otherwise draw an unfocused locker
    /// window, or the backstop, with its inactive opacity (the desktop shows
    /// through).
    pub fn set_opaque(&self, xid: u32) -> Result<(), String> {
        use x11rb::wrapper::ConnectionExt as _;
        let atom = self
            .conn
            .intern_atom(false, b"_NET_WM_WINDOW_OPACITY")
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?
            .atom;
        self.conn
            .change_property32(PropMode::REPLACE, xid, atom, AtomEnum::CARDINAL, &[u32::MAX])
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| e.to_string())
    }

    /// Raise window `xid` above every other window.
    pub fn raise(&self, xid: u32) -> Result<(), String> {
        let aux = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
        self.conn.configure_window(xid, &aux).map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())
    }

    /// Give the X input focus to window `xid` (it must be viewable).
    pub fn focus(&self, xid: u32) -> Result<(), String> {
        self.conn
            .set_input_focus(InputFocus::PARENT, xid, x11rb::CURRENT_TIME)
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grab_retry_policy() {
        let mut p = GrabPolicy::new();
        let mut errors_at = Vec::new();
        let mut retries = 0;
        for i in 1..=200u32 {
            let (wait, log) = p.on_failure();
            assert_eq!(wait, Duration::from_millis(100), "always 100 ms steps");
            match log {
                GrabLog::Error => errors_at.push(p.waited()),
                GrabLog::Retry => retries += 1,
                GrabLog::Quiet => {}
            }
            if i == 1 { assert_eq!(log, GrabLog::Retry, "the first failure is logged"); }
            if i < 50 { assert_ne!(log, GrabLog::Error, "no error before 5 s"); }
        }
        let secs: Vec<u64> = errors_at.iter().map(|d| d.as_secs()).collect();
        assert_eq!(secs, vec![5, 10, 15, 20], "error at 5 s, then every 5 s: it never gives up");
        assert!(retries >= 10, "about one retry line per second");
        assert_eq!(p.waited(), Duration::from_secs(20));
    }

    #[test]
    fn the_stack_check_wants_the_backstop_lowest_and_nothing_above() {
        let (b, w1, w2, other) = (10, 20, 21, 99);
        assert!(stack_is_ours(&[1, other, b, w1, w2], Some(b), &[w1, w2]));
        assert!(stack_is_ours(&[1, other, b, w2, w1], Some(b), &[w1, w2]), "monitor windows in any order");
        assert!(!stack_is_ours(&[1, b, w1, w2, other], Some(b), &[w1, w2]), "a foreign window on top");
        assert!(!stack_is_ours(&[1, w1, w2, b], Some(b), &[w1, w2]), "backstop above the windows");
        assert!(!stack_is_ours(&[1, w1, b, w2], Some(b), &[w1, w2]));
        assert!(stack_is_ours(&[other, w1], None, &[w1]));
        assert!(!stack_is_ours(&[w1], Some(b), &[w1]), "fewer children than ours");
    }

    #[test]
    fn a_raise_war_is_counted_and_logged_on_the_deferred_path_too() {
        use std::time::Instant;
        let mut l = RestackLimiter::default();
        let t0 = Instant::now();
        assert_eq!(l.on_event(t0), RestackStep::Now { log_war: false });
        // A window that raises itself 20 ms after every restack: always deferred.
        let mut t = t0;
        let mut logs = 0;
        for _ in 0..250 {
            let event = t + Duration::from_millis(20);
            let RestackStep::Later(wait) = l.on_event(event) else { panic!("expected a deferred restack") };
            assert_eq!(wait, Duration::from_millis(30));
            assert_eq!(l.on_event(event + Duration::from_millis(1)), RestackStep::Queued);
            t = event + wait;
            if l.on_deferred(t) { logs += 1; }
        }
        assert_eq!(l.count(), 251);
        assert_eq!(logs, 2, "logged at 100 and 200");
        // A quiet gap: the next event restacks at once.
        assert!(matches!(l.on_event(t + Duration::from_secs(1)), RestackStep::Now { .. }));
    }

    #[test]
    fn grab_status_names() {
        assert_eq!(grab_status_name(1), "AlreadyGrabbed");
        assert_eq!(grab_status_name(3), "GrabNotViewable");
        assert_eq!(grab_status_name(42), "unknown status");
    }
}
