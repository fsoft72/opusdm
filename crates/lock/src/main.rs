//! `opusdm-lock`: the OpusDM screen locker. Started only by the hub, with
//! `--hub-sock <path>`; it covers every monitor, checks the password with PAM
//! in a worker thread and, on a right password, tells the hub (`Unlocked`),
//! waits for the ack and exits 0. It never unlocks the session by itself and
//! never exits on a failure: without PAM, a hub or the grabs it stays up and
//! logs why. See `docs/superpowers/specs/2026-11-29-screen-lock-design.md`.

mod ui;
mod x11grab;

use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use opusdm_ipc::{debug_log, err_log, frame, ToHub, ToLister};
use opusdm_lock::proto::{pid_file, HubReply, LockerMsg};
use opusdm_lock::{AuthResult, Authenticator, Backoff, Pam, LOG_TAG};
use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

/// Wait between two tries to reach the hub.
const HUB_RETRY: Duration = Duration::from_secs(1);
/// A hub that does not answer within this long counts as gone for this try.
const HUB_TIMEOUT: Duration = Duration::from_secs(5);
/// A "hub still unreachable" line every this many failed tries.
const HUB_LOG_EVERY: u32 = 10;
/// How often the X11 windows are raised again and the password window gets
/// the focus back (a new override-redirect window could cover them).
const X11_RESTACK_EVERY: Duration = Duration::from_secs(1);
/// Failed focus attempts in a row before an error line.
const FOCUS_ERROR_AFTER: u32 = 3;
/// After that, an error line every this many failed attempts.
const FOCUS_ERROR_EVERY: u32 = 60;
/// After a map, the X11 placement is repeated at these delays (ms).
const X11_PLACE_DELAYS_MS: [u64; 4] = [0, 50, 250, 1000];
/// How long the sandbox-only fake authenticator takes to answer.
#[cfg(debug_assertions)]
const FAKE_CHECK_DELAY: Duration = Duration::from_secs(2);

/// Time after the last locker window map before the lock counts as shown.
const SHOWN_SETTLE: Duration = Duration::from_millis(250);

/// Command line usage.
const USAGE: &str = "usage: opusdm-lock --hub-sock <path>";

/// The sandbox-only fake authenticators (debug builds only).
#[cfg(debug_assertions)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FakeMode {
    /// Any non-empty password is right.
    Ok,
    /// Every password is wrong.
    Wrong,
}

/// The parsed command line.
#[derive(Debug, PartialEq, Eq)]
struct Args {
    hub_sock: PathBuf,
    #[cfg(debug_assertions)]
    fake: Option<FakeMode>,
}

/// Parse the arguments after the program name. `--authenticator` exists only
/// in debug builds; a release build rejects it like any unknown argument.
fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Args, String> {
    let mut hub_sock = None;
    #[cfg(debug_assertions)]
    let mut fake = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--hub-sock") => hub_sock = Some(PathBuf::from(it.next().ok_or("--hub-sock needs a path")?)),
            #[cfg(debug_assertions)]
            Some("--authenticator") => {
                fake = Some(match it.next().as_ref().and_then(|v| v.to_str()) {
                    Some("fake-ok") => FakeMode::Ok,
                    Some("fake-wrong") => FakeMode::Wrong,
                    other => return Err(format!("--authenticator takes fake-ok or fake-wrong, not {other:?}")),
                });
            }
            _ => return Err(format!("unknown argument {arg:?}")),
        }
    }
    let hub_sock = hub_sock.ok_or("--hub-sock is required")?;
    Ok(Args {
        hub_sock,
        #[cfg(debug_assertions)]
        fake,
    })
}

/// A password on its way to the worker. Its bytes are overwritten when it
/// is dropped, on every path.
struct Secret(String);

impl Secret {
    /// The password text.
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl Drop for Secret {
    /// Overwrite the password with zeros.
    fn drop(&mut self) {
        wipe_string(&mut self.0);
    }
}

/// Overwrite every byte of `s` with zeros, in a way the compiler keeps.
fn wipe_string(s: &mut String) {
    // SAFETY: zero bytes are valid UTF-8, so the String stays valid.
    let bytes = unsafe { s.as_mut_vec() };
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// The sandbox-only authenticator: waits like a real check, then answers by
/// its mode. Never compiled into a release build.
#[cfg(debug_assertions)]
struct FakeAuth {
    mode: FakeMode,
    delay: Duration,
}

#[cfg(debug_assertions)]
impl Authenticator for FakeAuth {
    /// Sleep `delay`, then Ok for a non-empty password in `Ok` mode, else Wrong.
    fn check(&mut self, _user: &str, password: &str) -> AuthResult {
        std::thread::sleep(self.delay);
        if self.mode == FakeMode::Ok && !password.is_empty() { AuthResult::Ok } else { AuthResult::Wrong }
    }
}

/// Start the password worker: a thread that owns `auth` and checks every
/// [`Secret`] it receives for `user`, answering on the returned receiver.
/// Sending never blocks the caller. The thread ends when the sender is
/// dropped or the receiver is gone (logged).
fn spawn_worker(
    mut auth: Box<dyn Authenticator>,
    user: String,
) -> std::io::Result<(mpsc::Sender<Secret>, async_channel::Receiver<AuthResult>)> {
    let (secret_tx, secret_rx) = mpsc::channel::<Secret>();
    let (result_tx, result_rx) = async_channel::unbounded::<AuthResult>();
    std::thread::Builder::new().name("opusdm-lock-auth".into()).spawn(move || {
        for secret in secret_rx {
            let result = auth.check(&user, secret.as_str());
            drop(secret);
            if result_tx.send_blocking(result).is_err() {
                err_log!(LOG_TAG, "password worker: the UI is gone, stopping");
                return;
            }
        }
        debug_log!(LOG_TAG, "password worker: no more passwords, stopping");
    })?;
    Ok((secret_tx, result_rx))
}

/// Deliver `msg` to the hub on `sock`: one connection, one frame, one ack.
fn deliver(sock: &Path, msg: LockerMsg) -> std::io::Result<()> {
    let mut stream = UnixStream::connect(sock)?;
    stream.set_read_timeout(Some(HUB_TIMEOUT))?;
    stream.set_write_timeout(Some(HUB_TIMEOUT))?;
    frame::send(&mut stream, &ToHub::Locker(msg))?;
    match frame::recv::<_, ToLister>(&mut stream)? {
        Some(ToLister::Locker(HubReply::Ack)) => Ok(()),
        Some(other) => Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("the hub answered {other:?} instead of an ack"))),
        None => Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the hub closed without an ack")),
    }
}

/// Start the hub sender: a thread that delivers every queued message to
/// `sock` in order, retrying each one every `HUB_RETRY` until a hub acks it
/// (a restarted hub on the same socket gets it), and reports each ack on
/// the returned receiver.
fn spawn_hub_sender(sock: PathBuf) -> std::io::Result<(mpsc::Sender<LockerMsg>, async_channel::Receiver<LockerMsg>)> {
    let (msg_tx, msg_rx) = mpsc::channel::<LockerMsg>();
    let (ack_tx, ack_rx) = async_channel::unbounded::<LockerMsg>();
    std::thread::Builder::new().name("opusdm-lock-hub".into()).spawn(move || {
        for msg in msg_rx {
            let mut tries = 0u32;
            while let Err(e) = deliver(&sock, msg) {
                tries = tries.saturating_add(1);
                if tries == 1 || tries.is_multiple_of(HUB_LOG_EVERY) {
                    err_log!(LOG_TAG, "hub at {} did not ack {msg:?} (try {tries}): {e}; retrying", sock.display());
                }
                std::thread::sleep(HUB_RETRY);
            }
            debug_log!(LOG_TAG, "hub acked {msg:?}");
            if ack_tx.send_blocking(msg).is_err() {
                err_log!(LOG_TAG, "hub sender: the UI is gone, stopping");
                return;
            }
        }
    })?;
    Ok((msg_tx, ack_rx))
}

/// The login name and the gecos field of the user running the locker.
fn current_account() -> Option<(String, Option<String>)> {
    let mut buf = vec![0u8; 16384];
    // SAFETY: an all-zero `passwd` is a valid out-parameter.
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = std::ptr::null_mut();
    // SAFETY: `buf` outlives the call; `passwd` / `result` are valid out-params.
    let rc = unsafe {
        libc::getpwuid_r(libc::getuid(), &mut passwd, buf.as_mut_ptr().cast(), buf.len(), &mut result)
    };
    if rc != 0 || result.is_null() || passwd.pw_name.is_null() { return None; }
    // SAFETY: a successful call fills NUL-terminated strings inside `buf`.
    let name = unsafe { std::ffi::CStr::from_ptr(passwd.pw_name) }.to_string_lossy().into_owned();
    let gecos = if passwd.pw_gecos.is_null() {
        None
    } else {
        // SAFETY: as above.
        Some(unsafe { std::ffi::CStr::from_ptr(passwd.pw_gecos) }.to_string_lossy().into_owned())
    };
    Some((name, gecos))
}

/// The authenticator of this run: PAM, or (debug builds, `--authenticator`)
/// a fake one. `Err` with the reason when PAM cannot be loaded.
fn authenticator(args: &Args) -> Result<Box<dyn Authenticator>, String> {
    #[cfg(debug_assertions)]
    if let Some(mode) = args.fake {
        err_log!(LOG_TAG, "FAKE authenticator {mode:?} (debug build, sandbox only)");
        return Ok(Box::new(FakeAuth { mode, delay: FAKE_CHECK_DELAY }));
    }
    let _ = args;
    let service = opusdm_lock::pam::default_service();
    Pam::open(&service).map(|p| Box::new(p) as Box<dyn Authenticator>)
}

/// Write this process id to the pid file (logged when it cannot).
fn write_pid_file() -> Option<PathBuf> {
    let Some(path) = pid_file() else {
        err_log!(LOG_TAG, "XDG_RUNTIME_DIR is not set: no pid file, a new hub cannot adopt this locker");
        return None;
    };
    // Written to a temp file and renamed: a reader never sees a half file.
    let tmp = path.with_file_name(format!(".{}.{}.tmp", opusdm_lock::proto::PID_FILE_NAME, std::process::id()));
    let written = std::fs::write(&tmp, format!("{}\n", std::process::id())).and_then(|_| std::fs::rename(&tmp, &path));
    if let Err(e) = written {
        err_log!(LOG_TAG, "cannot write the pid file {}: {e}", path.display());
        if let Err(e) = std::fs::remove_file(&tmp) {
            debug_log!(LOG_TAG, "no temp pid file {} to remove: {e}", tmp.display());
        }
        return None;
    }
    Some(path)
}

/// The X11 parts of the controller.
struct X11Parts {
    /// `Err` with the reason when the Xlib grab functions could not be
    /// loaded: the lock then never counts as shown (logged on every retry).
    grabber: RefCell<Result<x11grab::Grabber, String>>,
    /// `None` when the x11rb connection failed (logged): no placement, no
    /// backstop.
    placer: Option<RefCell<x11grab::Placer>>,
    policy: RefCell<x11grab::GrabPolicy>,
}

/// The locker controller: the view, the back-off, the worker and hub
/// channels and the lock progress. Owned by `main` (a local `Rc` alive until
/// the main loop returns); every handler holds a strong clone, so it lives
/// for the whole run and is dropped only when the process exits.
struct Controller {
    view: ui::View,
    main_loop: glib::MainLoop,
    backoff: RefCell<Backoff>,
    /// `None` when unlock is unavailable (PAM could not be loaded, the
    /// worker could not start or died); the reason is in `unavailable`.
    worker: RefCell<Option<mpsc::Sender<Secret>>>,
    unavailable: RefCell<Option<String>>,
    hub: mpsc::Sender<LockerMsg>,
    x11: Option<X11Parts>,
    painted: Cell<bool>,
    grabbed: Cell<bool>,
    /// Consecutive failed attempts to focus the X11 password window.
    focus_failures: Cell<u32>,
    /// Rate limit and war counter of the X11 event-driven restacks.
    restack_limiter: RefCell<x11grab::RestackLimiter>,
    shown_sent: Cell<bool>,
    /// The current window set is mapped, painted and settled (reset by a
    /// rebuild).
    coverage_confirmed: Cell<bool>,
    /// A delayed `maybe_shown` is queued.
    shown_check_pending: Cell<bool>,
    /// When a locker window was last mapped.
    last_map: Cell<std::time::Instant>,
    unlocking: Cell<bool>,
    pid_file: Option<PathBuf>,
}

impl Controller {
    /// Enter in the password entry: hand the password to the worker.
    fn submit(&self) {
        if self.unlocking.get() { return; }
        let Some(mut text) = self.view.take_password() else {
            err_log!(LOG_TAG, "submit without a password window, ignored");
            return;
        };
        let secret = Secret(std::mem::take(&mut text));
        if let Some(reason) = self.unavailable.borrow().as_ref() {
            err_log!(LOG_TAG, "unlock refused: unlock is unavailable ({reason})");
            self.view.set_status("Unlock is unavailable (see the log)");
            return;
        }
        if secret.as_str().is_empty() {
            self.view.set_status("Type your password");
            return;
        }
        let worker = self.worker.borrow();
        let Some(tx) = worker.as_ref() else {
            err_log!(LOG_TAG, "unlock refused: no password worker");
            self.view.set_status("Unlock is unavailable (see the log)");
            return;
        };
        if tx.send(secret).is_err() {
            drop(worker);
            self.worker_gone();
            return;
        }
        self.view.set_busy(true);
        self.view.set_status("Checking...");
    }

    /// The worker answered.
    fn on_result(self: &Rc<Self>, result: AuthResult) {
        self.view.set_busy(false);
        let status = match result {
            AuthResult::Ok => {
                self.backoff.borrow_mut().on_success();
                err_log!(LOG_TAG, "right password: telling the hub");
                self.unlocking.set(true);
                self.view.set_input_enabled(false);
                self.view.set_status("Unlocking...");
                if self.hub.send(LockerMsg::Unlocked).is_err() {
                    err_log!(LOG_TAG, "the hub sender is gone: cannot report the unlock, staying locked");
                    self.view.set_status("Cannot reach the hub (see the log)");
                }
                return;
            }
            AuthResult::Wrong => "Wrong password".to_string(),
            AuthResult::Error(text) => format!("Unlock failed: {text}"),
        };
        self.view.set_status(&status);
        let wait = self.backoff.borrow_mut().on_failure();
        if let Some(wait) = wait {
            self.start_wait(wait.as_secs());
        }
    }

    /// Refuse input for `secs` seconds, counting down in the status line.
    fn start_wait(self: &Rc<Self>, secs: u64) {
        err_log!(LOG_TAG, "too many failed attempts: waiting {secs} s");
        self.view.set_input_enabled(false);
        let left = Rc::new(Cell::new(secs));
        self.view.set_status(&format!("Too many attempts, wait {secs} s"));
        let ctrl = self.clone();
        glib::timeout_add_seconds_local(1, move || {
            left.set(left.get().saturating_sub(1));
            if left.get() > 0 {
                ctrl.view.set_status(&format!("Too many attempts, wait {} s", left.get()));
                return glib::ControlFlow::Continue;
            }
            ctrl.view.set_status("");
            ctrl.view.set_input_enabled(true);
            glib::ControlFlow::Break
        });
    }

    /// The worker channel closed: unlock is unavailable from now on.
    fn worker_gone(&self) {
        err_log!(LOG_TAG, "the password worker is gone: unlock is unavailable, staying locked");
        self.worker.borrow_mut().take();
        *self.unavailable.borrow_mut() = Some("the password worker stopped".to_string());
        self.view.set_busy(false);
        self.view.set_status("Unlock is unavailable (see the log)");
    }

    /// The hub acked `msg`.
    fn on_ack(&self, msg: LockerMsg) {
        if msg != LockerMsg::Unlocked { return; }
        err_log!(LOG_TAG, "the hub acked the unlock: exiting");
        if let Some(path) = &self.pid_file {
            if let Err(e) = std::fs::remove_file(path) {
                err_log!(LOG_TAG, "cannot remove the pid file {}: {e}", path.display());
            }
        }
        self.main_loop.quit();
    }

    /// Send `Shown` once the lock is complete: every window mapped and
    /// painted, on X11 both grabs held, and `SHOWN_SETTLE` passed since the
    /// last map (a compositor fade-in, picom's ~160 ms, has finished). After a
    /// rebuild the same check confirms the coverage again (logged, no new
    /// message).
    fn maybe_shown(self: &Rc<Self>) {
        if self.coverage_confirmed.get() || !self.painted.get() { return; }
        if self.x11.is_some() && !self.grabbed.get() { return; }
        let since = self.last_map.get().elapsed();
        if since < SHOWN_SETTLE {
            if self.shown_check_pending.replace(true) { return; }
            let c = self.clone();
            glib::timeout_add_local_once(SHOWN_SETTLE - since, move || {
                c.shown_check_pending.set(false);
                c.maybe_shown();
            });
            return;
        }
        self.coverage_confirmed.set(true);
        if self.shown_sent.get() {
            err_log!(LOG_TAG, "the locker windows cover every monitor again (after a rebuild)");
            return;
        }
        self.shown_sent.set(true);
        err_log!(LOG_TAG, "lock shown{}", if self.x11.is_some() { " (keyboard and pointer grabbed)" } else { "" });
        if self.hub.send(LockerMsg::Shown).is_err() {
            err_log!(LOG_TAG, "the hub sender is gone: Shown not sent");
        }
    }

    /// X11: try the grabs, and again every `GRAB_RETRY` until both are held.
    fn grab_step(self: &Rc<Self>) {
        let Some(x) = &self.x11 else { return };
        let outcome = match &mut *x.grabber.borrow_mut() {
            Ok(g) => g.try_grab(),
            Err(e) => Err(format!("no grab possible: {e}")),
        };
        let Err(reason) = outcome else {
            let waited = x.policy.borrow().waited();
            err_log!(LOG_TAG, "keyboard and pointer grabbed (after {} ms of retries)", waited.as_millis());
            self.grabbed.set(true);
            self.maybe_shown();
            return;
        };
        let (wait, log) = x.policy.borrow_mut().on_failure();
        let waited = x.policy.borrow().waited();
        match log {
            x11grab::GrabLog::Error => err_log!(
                LOG_TAG,
                "ERROR: grabs still not held after {} s ({reason}); the lock is NOT complete, still retrying",
                waited.as_secs()
            ),
            x11grab::GrabLog::Retry => {
                err_log!(LOG_TAG, "grab failed ({reason}), retrying every {} ms", wait.as_millis())
            }
            x11grab::GrabLog::Quiet => {}
        }
        let ctrl = self.clone();
        glib::timeout_add_local_once(wait, move || ctrl.grab_step());
    }

    /// X11: re-take the grabs once held (GTK on the same connection could
    /// have dropped them); a grab that is gone is logged and the retry loop
    /// starts again.
    fn check_grabs(self: &Rc<Self>) {
        if !self.grabbed.get() { return; }
        let Some(x) = &self.x11 else { return };
        let outcome = match &mut *x.grabber.borrow_mut() {
            Ok(g) => g.regrab(),
            Err(e) => Err(format!("no grab possible: {e}")),
        };
        let Err(reason) = outcome else { return };
        err_log!(LOG_TAG, "ERROR: grabs lost ({reason}); retrying until they are held again");
        self.grabbed.set(false);
        *x.policy.borrow_mut() = x11grab::GrabPolicy::new();
        self.grab_step();
    }

    /// X11: handle the queued root events: a new root size resizes the
    /// backstop; a foreign window mapped or restacked puts the locker back on
    /// top at once. Our own windows' events are ignored (no restack loop).
    fn pump_x_events(self: &Rc<Self>) {
        let Some(cell) = self.x11.as_ref().and_then(|x| x.placer.as_ref()) else { return };
        // A few rounds: a restack may queue events of a window raised meanwhile.
        for _ in 0..3 {
            let ours: Vec<u32> = self.view.x11_windows().iter().map(|w| w.0).chain(cell.borrow().backstop()).collect();
            let mut restack = false;
            let mut root_size = None;
            while let Some(event) = cell.borrow().poll_event() {
                match event {
                    x11grab::RootEvent::RootSize(w, h) => root_size = Some((w, h)),
                    x11grab::RootEvent::Stacking(win) if !ours.contains(&win) => {
                        debug_log!(LOG_TAG, "window {win:#x} was mapped or restacked");
                        restack = true;
                    }
                    x11grab::RootEvent::Stacking(_) => {}
                }
            }
            if let Some((w, h)) = root_size {
                err_log!(LOG_TAG, "the X screen is now {w}x{h}: resizing the backstop");
                if let Err(e) = cell.borrow_mut().set_root_size((w, h)) {
                    err_log!(LOG_TAG, "cannot resize the backstop: {e}");
                }
                // Always: the resize may have changed what is visible.
                self.restack();
                continue;
            }
            if !restack { return; }
            // Restacking only when something really is above the locker: a
            // window manager that reorders its own windows below us must not
            // start a raise loop.
            let windows: Vec<u32> = self.view.x11_windows().iter().map(|w| w.0).collect();
            match cell.borrow().ours_on_top(&windows) {
                Ok(true) => return,
                Ok(false) => {}
                Err(e) => err_log!(LOG_TAG, "cannot read the window stack ({e}): restacking anyway"),
            }
            if !self._restack_allowed_now() { return; }
            debug_log!(LOG_TAG, "a window is above the locker: restacking");
            self.restack();
        }
    }

    /// Rate limit of the event-driven restack: at once when the last one is
    /// `RESTACK_MIN_GAP` old, else one deferred restack. A window that keeps
    /// raising itself is logged (once per `RAISE_WAR_LOG_EVERY` restacks).
    fn _restack_allowed_now(self: &Rc<Self>) -> bool {
        let step = self.restack_limiter.borrow_mut().on_event(std::time::Instant::now());
        match step {
            x11grab::RestackStep::Now { log_war } => {
                if log_war { self._log_raise_war(); }
                true
            }
            x11grab::RestackStep::Queued => false,
            x11grab::RestackStep::Later(wait) => {
                let c = self.clone();
                glib::timeout_add_local_once(wait, move || {
                    let log_war = c.restack_limiter.borrow_mut().on_deferred(std::time::Instant::now());
                    if log_war { c._log_raise_war(); }
                    c.restack();
                });
                false
            }
        }
    }

    /// The raise-war line (rule 3: a window fighting the locker is visible).
    fn _log_raise_war(&self) {
        let n = self.restack_limiter.borrow().count();
        err_log!(LOG_TAG, "another window keeps going above the locker ({n} restacks so far)");
    }

    /// X11: put the backstop and then every locker window on top, focus the
    /// password window and re-take the grabs.
    fn restack(self: &Rc<Self>) {
        self._place_windows();
        self.check_grabs();
    }

    /// X11: raise the backstop, then place and raise every locker window
    /// above it, and focus the password window.
    fn _place_windows(&self) {
        let Some(cell) = self.x11.as_ref().and_then(|x| x.placer.as_ref()) else { return };
        let placer = cell.borrow();
        if let Some(backstop) = placer.backstop() {
            if let Err(e) = placer.raise(backstop) {
                err_log!(LOG_TAG, "cannot raise the backstop {backstop:#x}: {e}");
            }
        }
        for (xid, rect, with_prompt) in self.view.x11_windows() {
            if let Err(e) = placer.place(xid, rect) {
                err_log!(LOG_TAG, "cannot place locker window {xid:#x}: {e}");
            }
            if !with_prompt { continue; }
            match placer.focus(xid) {
                Ok(()) => self.focus_failures.set(0),
                Err(e) => {
                    // The first tries can come before the map; a lasting
                    // failure means typing does not reach the entry.
                    let n = self.focus_failures.get().saturating_add(1);
                    self.focus_failures.set(n);
                    if n == FOCUS_ERROR_AFTER || n.is_multiple_of(FOCUS_ERROR_EVERY) {
                        err_log!(LOG_TAG, "cannot focus the password window {xid:#x} ({n} tries in a row): {e}");
                    } else {
                        debug_log!(LOG_TAG, "cannot focus the password window {xid:#x} yet: {e}");
                    }
                }
            }
        }
    }

    /// Open the windows again for the current monitors.
    fn rebuild(&self, display: &gtk::gdk::Display) {
        let pointer = self.x11.as_ref().and_then(|x| x.placer.as_ref()).and_then(|p| p.borrow().pointer());
        // The new windows must be painted and settled before the coverage
        // counts again.
        self.painted.set(false);
        self.coverage_confirmed.set(false);
        self.view.rebuild(display, pointer);
    }
}

/// Load the theme and the locker CSS (with the wallpaper rule).
fn apply_theme(background_rule: &str) {
    opusdm_ui::install_app_css("opusdm-lock", &format!("{}\n{background_rule}", ui::LOCK_CSS));
}

/// Build the controller and wire every handler. Returns it (the caller keeps
/// it until the main loop ends).
fn start(args: &Args, display: &gtk::gdk::Display, main_loop: &glib::MainLoop) -> Result<Rc<Controller>, String> {
    let (login, gecos) = match current_account() {
        Some(a) => a,
        None => {
            let login = std::env::var("USER").unwrap_or_default();
            err_log!(LOG_TAG, "getpwuid failed: using USER={login:?}");
            (login, None)
        }
    };
    let name = ui::display_name(gecos.as_deref(), &login);
    let settings = opusdm_ipc::settings::load_settings(LOG_TAG);
    let background = ui::pick_background(&settings.theme.background.entries);
    apply_theme(&ui::background_rule(background.as_ref()));

    let x11 = match display.downcast_ref::<gdk4_x11::X11Display>() {
        Some(xd) => {
            let grabber = x11grab::Grabber::new(xd);
            if let Err(e) = &grabber {
                err_log!(LOG_TAG, "ERROR: cannot set up the X11 grabs: {e}; the lock will never be complete");
            }
            let mut placer = x11grab::Placer::connect()
                .map_err(|e| err_log!(LOG_TAG, "ERROR: {e}; the locker windows are left to the window manager"))
                .ok();
            // The backstop goes up first, before any locker window.
            if let Some(p) = placer.as_mut() {
                if let Err(e) = p.create_backstop() {
                    err_log!(LOG_TAG, "ERROR: cannot create the black backstop window: {e}");
                }
            }
            let placer = placer.map(RefCell::new);
            Some(X11Parts { grabber: RefCell::new(grabber), placer, policy: RefCell::new(x11grab::GrabPolicy::new()) })
        }
        None => None,
    };
    let native = x11.is_none();

    let (hub_tx, hub_acks) = spawn_hub_sender(args.hub_sock.clone()).map_err(|e| format!("cannot start the hub sender: {e}"))?;

    let mut unavailable = None;
    let mut worker = None;
    let mut results = None;
    if login.is_empty() {
        unavailable = Some("no user name".to_string());
    } else {
        match authenticator(args) {
            Ok(auth) => match spawn_worker(auth, login.clone()) {
                Ok((tx, rx)) => {
                    worker = Some(tx);
                    results = Some(rx);
                }
                Err(e) => unavailable = Some(format!("cannot start the password worker: {e}")),
            },
            Err(e) => unavailable = Some(format!("PAM: {e}")),
        }
    }
    if let Some(reason) = &unavailable {
        err_log!(LOG_TAG, "unlock is unavailable: {reason}; the locker stays up (fail closed)");
    }

    // The controller and the view are tied by callbacks that need the
    // controller; it is built first and the hooks reach it through a cell
    // filled right after (set once, never emptied).
    let slot: Rc<RefCell<Option<Rc<Controller>>>> = Rc::new(RefCell::new(None));
    let with_ctrl = {
        let slot = slot.clone();
        move |f: &dyn Fn(&Rc<Controller>)| {
            let ctrl = slot.borrow().clone();
            match ctrl {
                Some(c) => f(&c),
                None => err_log!(LOG_TAG, "a locker window event came before the controller existed, ignored"),
            }
        }
    };
    let with_ctrl = Rc::new(with_ctrl);
    let hooks = ui::ViewHooks {
        on_submit: {
            let w = with_ctrl.clone();
            Rc::new(move || w(&|c| c.submit()))
        },
        on_realize: {
            let w = with_ctrl.clone();
            Rc::new(move |win: &gtk::Window| {
                w(&|c| {
                    let Some(x) = &c.x11 else { return };
                    let Some(xid) = opusdm_ui::x11_window_id(win) else {
                        err_log!(LOG_TAG, "a realized locker window has no X11 id; the window manager may stack it");
                        return;
                    };
                    match &*x.grabber.borrow() {
                        Ok(g) => g.set_override_redirect(xid),
                        Err(e) => err_log!(LOG_TAG, "cannot make locker window {xid:#x} override-redirect: {e}"),
                    }
                    let Some(placer) = &x.placer else { return };
                    if let Err(e) = placer.borrow().set_opaque(xid) {
                        err_log!(LOG_TAG, "cannot mark locker window {xid:#x} opaque: {e}");
                    }
                })
            })
        },
        on_map: {
            let w = with_ctrl.clone();
            Rc::new(move || {
                w(&|c| {
                    c.last_map.set(std::time::Instant::now());
                    if c.x11.is_none() { return; }
                    for delay in X11_PLACE_DELAYS_MS {
                        let c = c.clone();
                        glib::timeout_add_local_once(Duration::from_millis(delay), move || c.restack());
                    }
                })
            })
        },
        on_all_painted: {
            let w = with_ctrl.clone();
            Rc::new(move || {
                w(&|c| {
                    c.painted.set(true);
                    c.maybe_shown();
                })
            })
        },
    };

    let ctrl = Rc::new(Controller {
        view: ui::View::new(name, native, background.as_ref(), hooks),
        main_loop: main_loop.clone(),
        backoff: RefCell::new(Backoff::new()),
        worker: RefCell::new(worker),
        unavailable: RefCell::new(unavailable.clone()),
        hub: hub_tx,
        x11,
        painted: Cell::new(false),
        grabbed: Cell::new(false),
        focus_failures: Cell::new(0),
        restack_limiter: RefCell::new(x11grab::RestackLimiter::default()),
        shown_sent: Cell::new(false),
        coverage_confirmed: Cell::new(false),
        shown_check_pending: Cell::new(false),
        last_map: Cell::new(std::time::Instant::now()),
        unlocking: Cell::new(false),
        pid_file: write_pid_file(),
    });
    *slot.borrow_mut() = Some(ctrl.clone());

    ctrl.rebuild(display);
    if unavailable.is_some() {
        ctrl.view.set_status("Unlock is unavailable (see the log)");
    }

    // Worker answers.
    if let Some(rx) = results {
        let c = ctrl.clone();
        glib::spawn_future_local(async move {
            while let Ok(result) = rx.recv().await {
                c.on_result(result);
            }
            c.worker_gone();
        });
    }
    // Hub acks.
    {
        let c = ctrl.clone();
        glib::spawn_future_local(async move {
            while let Ok(msg) = hub_acks.recv().await {
                c.on_ack(msg);
            }
            err_log!(LOG_TAG, "the hub sender stopped: no more acks, staying locked");
        });
    }
    // Clock.
    {
        let c = ctrl.clone();
        glib::timeout_add_seconds_local(1, move || {
            c.view.tick_clock();
            glib::ControlFlow::Continue
        });
    }
    // Monitor hot plug: rebuild once the list has settled (one idle).
    {
        let c = ctrl.clone();
        let pending = Rc::new(Cell::new(false));
        let d = display.clone();
        display.monitors().connect_items_changed(move |_, _, removed, added| {
            err_log!(LOG_TAG, "monitors changed ({removed} removed, {added} added): rebuilding the locker windows");
            if pending.replace(true) { return; }
            let (c, pending, d) = (c.clone(), pending.clone(), d.clone());
            glib::idle_add_local_once(move || {
                pending.set(false);
                c.rebuild(&d);
            });
        });
    }
    // X11: grabs, root events (restack at once when another window maps or
    // moves, backstop follows the root size) and a periodic restack that
    // also re-takes the grabs.
    if ctrl.x11.is_some() {
        ctrl.grab_step();
        let fd = ctrl.x11.as_ref().and_then(|x| x.placer.as_ref()).map(|p| p.borrow().fd());
        if let Some(fd) = fd {
            let c = ctrl.clone();
            glib::source::unix_fd_add_local(fd, glib::IOCondition::IN, move |_, cond| {
                if cond.intersects(glib::IOCondition::HUP | glib::IOCondition::ERR) {
                    err_log!(LOG_TAG, "the placement X connection closed: no more root events (the 1 s restack goes on)");
                    return glib::ControlFlow::Break;
                }
                c.pump_x_events();
                glib::ControlFlow::Continue
            });
        }
        let c = ctrl.clone();
        glib::timeout_add_local(X11_RESTACK_EVERY, move || {
            c.restack();
            c.pump_x_events();
            glib::ControlFlow::Continue
        });
    }
    Ok(ctrl)
}

/// Parse the arguments, start GTK and run the locker until the hub acks the
/// unlock (exit 0). Bad arguments: exit 2; no display or a failed start:
/// exit 1 (the hub restarts the locker and logs it).
fn main() -> std::process::ExitCode {
    let args = match parse_args(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            err_log!(LOG_TAG, "{e}\n{USAGE}");
            return std::process::ExitCode::from(2);
        }
    };
    if let Err(e) = gtk::init() {
        err_log!(LOG_TAG, "cannot start GTK: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let Some(display) = gtk::gdk::Display::default() else {
        err_log!(LOG_TAG, "no display");
        return std::process::ExitCode::FAILURE;
    };
    let main_loop = glib::MainLoop::new(None, false);
    let ctrl = match start(&args, &display, &main_loop) {
        Ok(c) => c,
        Err(e) => {
            err_log!(LOG_TAG, "cannot start the locker: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    main_loop.run();
    drop(ctrl);
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// `parse_args` on string arguments.
    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn the_hub_socket_is_required() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["--hub-sock"]).is_err());
        assert_eq!(parse(&["--hub-sock", "/run/x.sock"]).unwrap().hub_sock, PathBuf::from("/run/x.sock"));
        assert!(parse(&["--hub-sock", "/x", "--bogus"]).is_err());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn debug_builds_take_a_fake_authenticator() {
        assert_eq!(parse(&["--hub-sock", "/x", "--authenticator", "fake-ok"]).unwrap().fake, Some(FakeMode::Ok));
        assert_eq!(parse(&["--authenticator", "fake-wrong", "--hub-sock", "/x"]).unwrap().fake, Some(FakeMode::Wrong));
        assert!(parse(&["--hub-sock", "/x", "--authenticator", "pam"]).is_err());
        assert_eq!(parse(&["--hub-sock", "/x"]).unwrap().fake, None);
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn release_builds_reject_the_fake_authenticator() {
        assert!(parse(&["--hub-sock", "/x", "--authenticator", "fake-ok"]).is_err());
    }

    #[test]
    fn a_secret_is_wiped() {
        let mut s = String::from("fake-test-pw");
        wipe_string(&mut s);
        assert_eq!(s.as_bytes(), &[0u8; 12]);
    }

    /// A slow authenticator for the worker test.
    struct Slow;
    impl Authenticator for Slow {
        /// Wait 300 ms, then Ok only for "fake-ok".
        fn check(&mut self, user: &str, password: &str) -> AuthResult {
            std::thread::sleep(Duration::from_millis(300));
            if user == "tester" && password == "fake-ok" { AuthResult::Ok } else { AuthResult::Wrong }
        }
    }

    #[test]
    fn the_worker_checks_without_blocking_the_caller() {
        let (tx, rx) = spawn_worker(Box::new(Slow), "tester".into()).unwrap();
        let t0 = Instant::now();
        tx.send(Secret("nope".into())).unwrap();
        tx.send(Secret("fake-ok".into())).unwrap();
        assert!(t0.elapsed() < Duration::from_millis(100), "sending a password never waits for the check");
        assert!(rx.try_recv().is_err(), "no answer yet");
        assert_eq!(rx.recv_blocking().unwrap(), AuthResult::Wrong);
        assert_eq!(rx.recv_blocking().unwrap(), AuthResult::Ok);
        drop(tx);
        assert!(rx.recv_blocking().is_err(), "the worker stops when the sender is gone");
    }

    #[test]
    fn the_hub_sender_retries_until_a_hub_acks() {
        use std::os::unix::net::UnixListener;
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("hub.sock");
        let (tx, acks) = spawn_hub_sender(sock.clone()).unwrap();
        tx.send(LockerMsg::Unlocked).unwrap();
        // No hub yet: the sender keeps trying; then a hub comes up.
        std::thread::sleep(Duration::from_millis(1500));
        assert!(acks.try_recv().is_err());
        let listener = UnixListener::bind(&sock).unwrap();
        let (mut conn, _) = listener.accept().unwrap();
        assert_eq!(frame::recv::<_, ToHub>(&mut conn).unwrap(), Some(ToHub::Locker(LockerMsg::Unlocked)));
        frame::send(&mut conn, &ToLister::Locker(HubReply::Ack)).unwrap();
        assert_eq!(acks.recv_blocking().unwrap(), LockerMsg::Unlocked);
    }
}
