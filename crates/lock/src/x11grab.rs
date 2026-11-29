//! X11 only: the locker's keyboard and pointer grabs and the placement of its
//! override-redirect windows.
//!
//! The grabs are made on GTK's own Xlib connection (`XGrabKeyboard` /
//! `XGrabPointer` on the root, `owner_events` on, resolved from `libX11.so.6`
//! with `dlopen`): an X grab sends every event to the grabbing *client*, so a
//! grab made on a second connection would take the keys away from the GTK
//! windows too. Placement, stacking, focus and the pointer query go through a
//! separate x11rb connection: those requests may come from any client and
//! their errors come back as values, never through Xlib's error handler.

use crate::LOG_TAG;
use crate::ui::MonitorRect;
use libloading::Library;
use opusdm_ipc::err_log;
use std::ffi::{c_int, c_uint, c_ulong, c_void};
use std::time::Duration;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt, InputFocus, StackMode,
};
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
/// The Xlib shared library (already loaded by GTK's X11 backend).
const LIBX11: &str = "libX11.so.6";

type GrabKeyboardFn = unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_int, c_int, c_ulong) -> c_int;
type GrabPointerFn =
    unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_uint, c_int, c_int, c_ulong, c_ulong, c_ulong) -> c_int;
type FlushFn = unsafe extern "C" fn(*mut c_void) -> c_int;

/// Holds (or tries to hold) the keyboard and pointer grabs on the root
/// window of GTK's X connection. The grabs end when the process exits (the
/// X server drops them with the connection); the locker never ungrabs.
pub struct Grabber {
    display: *mut c_void,
    root: c_ulong,
    grab_keyboard: GrabKeyboardFn,
    grab_pointer: GrabPointerFn,
    flush: FlushFn,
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
                keyboard: false,
                pointer: false,
                _lib: lib,
            })
        }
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
}

impl Placer {
    /// Connect to `$DISPLAY`.
    pub fn connect() -> Result<Placer, String> {
        let (conn, screen_num) = x11rb::connect(None).map_err(|e| format!("cannot connect to the X server: {e}"))?;
        let root = conn.setup().roots.get(screen_num).map(|s| s.root).ok_or("the X server has no such screen")?;
        Ok(Placer { conn, root })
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

    /// Make window `xid` override-redirect (the window manager leaves it
    /// alone). Must run before the window is mapped; waits until the server
    /// has handled it, so GTK's map request on its own connection comes after.
    pub fn set_override_redirect(&self, xid: u32) -> Result<(), String> {
        let aux = ChangeWindowAttributesAux::new().override_redirect(1);
        self.conn.change_window_attributes(xid, &aux).map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())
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
    fn grab_status_names() {
        assert_eq!(grab_status_name(1), "AlreadyGrabbed");
        assert_eq!(grab_status_name(3), "GrabNotViewable");
        assert_eq!(grab_status_name(42), "unknown status");
    }
}
