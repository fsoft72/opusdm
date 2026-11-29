//! The D-Bus side of the lock, for both sessions:
//!
//! - [`ScreenSaver`] serves `org.freedesktop.ScreenSaver` on the session
//!   bus (`/ScreenSaver` and `/org/freedesktop/ScreenSaver`, browsers use
//!   both): `Inhibit` gives a cookie, `UnInhibit` takes it back, a client
//!   that leaves the bus loses its inhibitors (`NameOwnerChanged`); every
//!   change of the count goes to the controller as
//!   [`LockEvent::Inhibitors`] (native: `idle/inhibit {"count"}`; X11: the
//!   idle poll). `GetActive` says whether the screen is locked
//!   (`ActiveChanged` follows the lock), `SimulateUserActivity` is
//!   [`LockEvent::UserActivity`]. When another service owns the name the
//!   hub logs it and does not serve it.
//! - [`Logind`] holds the logind `sleep` delay inhibitor while
//!   `lock_on_suspend` is on, turns `PrepareForSleep(true)` into
//!   [`LockEvent::Suspend`] and releases the inhibitor when the controller
//!   says the lock is safe, or by itself after [`SUSPEND_SAFE_WAIT`] (an
//!   error log, then [`LockEvent::SuspendTimeout`]); `PrepareForSleep(false)`
//!   takes it again. `Session.Lock` of THIS session is
//!   [`LockEvent::LogindLock`]; `Session.Unlock` is logged and ignored.
//!   The bus is injectable ([`Bus`]): the system bus in release builds, a
//!   private bus with a fake logind in the tests and the sandbox (debug
//!   builds never use the system logind, see `locker::logind_bus`).
//!
//! Ownership: `RealSystem` (inside the controller, owned by the hub owner
//! loop for the whole run) keeps the [`ScreenSaver`] and the [`Logind`]
//! handles. The ScreenSaver connection is also kept by its
//! `NameOwnerChanged` thread, so it serves for the whole run; when the bus
//! goes the thread logs it and ends (no more inhibitors). The logind worker
//! thread owns its connection and the inhibitor fd; its signal threads and
//! timers hold senders to it, so it lives for the whole run too; when a
//! signal stream ends it is logged (no more suspend or session lock events
//! from logind). A worker that is gone makes [`Logind::release`] log it:
//! logind then lets the suspend go on after its own `InhibitDelayMaxSec`.

use super::{EventSink, LockEvent, LOG_TAG};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::zvariant::{OwnedFd, OwnedObjectPath};

/// The well-known name and interface of the screen saver service.
pub const SCREENSAVER_NAME: &str = "org.freedesktop.ScreenSaver";
/// Both object paths clients call (Chromium `/org/freedesktop/ScreenSaver`,
/// Firefox and others `/ScreenSaver`).
pub const SCREENSAVER_PATHS: [&str; 2] = ["/ScreenSaver", "/org/freedesktop/ScreenSaver"];
/// logind on the bus.
const LOGIN_SERVICE: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const LOGIN_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
const LOGIN_SESSION_IFACE: &str = "org.freedesktop.login1.Session";
/// The longest wait for a safe lock before the suspend goes on anyway
/// (logind's default `InhibitDelayMaxSec` is 5 s).
pub const SUSPEND_SAFE_WAIT: Duration = Duration::from_millis(4500);

/// Which bus to connect to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bus {
    /// The session bus of this session.
    Session,
    /// The system bus (logind in release builds).
    System,
    /// A bus at this address (tests, the sandbox's fake logind).
    Address(String),
}

impl Bus {
    /// A connection to this bus, with `objects` served on it.
    fn connect_serving(&self, objects: Vec<(&'static str, ScreenSaverIface)>) -> Result<zbus::blocking::Connection, String> {
        let builder = match self {
            Bus::Session => zbus::blocking::connection::Builder::session(),
            Bus::System => zbus::blocking::connection::Builder::system(),
            Bus::Address(address) => zbus::blocking::connection::Builder::address(address.as_str()),
        };
        let mut builder = builder.map_err(|e| format!("{self:?} bus: {e}"))?;
        for (path, object) in objects {
            builder = builder.serve_at(path, object).map_err(|e| format!("cannot serve {path}: {e}"))?;
        }
        builder.build().map_err(|e| format!("cannot connect to the {self:?} bus: {e}"))
    }

    /// A plain connection to this bus.
    fn connect(&self) -> Result<zbus::blocking::Connection, String> {
        self.connect_serving(Vec::new())
    }
}

/// One inhibitor of a client.
#[derive(Debug)]
struct Inhibitor {
    /// The unique bus name of the client that asked.
    owner: String,
    application: String,
    reason: String,
}

/// The inhibitors by cookie, and the next cookie.
#[derive(Debug, Default)]
struct Inhibitors {
    next: u32,
    by_cookie: BTreeMap<u32, Inhibitor>,
}

/// What both ScreenSaver objects and the disconnect watch share.
struct Shared {
    inhibitors: Mutex<Inhibitors>,
    sink: EventSink,
    /// The screen is locked (`GetActive`).
    active: AtomicBool,
}

impl Shared {
    /// Run `change` on the inhibitors and send the new count when it
    /// changed (under the lock, so the counts reach the controller in
    /// order). `None` when the lock is poisoned (logged).
    fn change<R>(&self, change: impl FnOnce(&mut Inhibitors) -> R) -> Option<R> {
        let Ok(mut inhibitors) = self.inhibitors.lock() else {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the ScreenSaver inhibitor list is poisoned; the inhibitor count is not changed");
            return None;
        };
        let before = inhibitors.by_cookie.len();
        let result = change(&mut inhibitors);
        let after = inhibitors.by_cookie.len();
        if before != after {
            (self.sink)(LockEvent::Inhibitors(u32::try_from(after).unwrap_or(u32::MAX)));
        }
        Some(result)
    }

    /// A new inhibitor of `owner`: its cookie (never 0).
    fn add(&self, owner: &str, application: String, reason: String) -> u32 {
        let cookie = self.change(|list| {
            list.next = list.next.wrapping_add(1).max(1);
            while list.by_cookie.contains_key(&list.next) { list.next = list.next.wrapping_add(1).max(1); }
            let cookie = list.next;
            opusdm_ipc::err_log!(LOG_TAG, "lock: ScreenSaver inhibitor {cookie} from {owner} ({application}: {reason}); {} held", list.by_cookie.len() + 1);
            list.by_cookie.insert(cookie, Inhibitor { owner: owner.to_string(), application, reason });
            cookie
        });
        cookie.unwrap_or(0)
    }

    /// Drop the inhibitor `cookie` (`who` asked).
    fn remove(&self, cookie: u32, who: &str) {
        self.change(|list| match list.by_cookie.remove(&cookie) {
            Some(i) => opusdm_ipc::err_log!(LOG_TAG, "lock: ScreenSaver inhibitor {cookie} of {} ({}) released by {who}; {} held", i.owner, i.application, list.by_cookie.len()),
            None => opusdm_ipc::err_log!(LOG_TAG, "lock: UnInhibit of an unknown cookie {cookie} from {who} ignored"),
        });
    }

    /// Drop every inhibitor of `owner`, which left the bus.
    fn drop_owner(&self, owner: &str) {
        self.change(|list| {
            let gone: Vec<u32> = list.by_cookie.iter().filter(|(_, i)| i.owner == owner).map(|(c, _)| *c).collect();
            for cookie in &gone {
                if let Some(i) = list.by_cookie.remove(cookie) {
                    opusdm_ipc::err_log!(LOG_TAG, "lock: ScreenSaver inhibitor {cookie} of {owner} ({}: {}) dropped: the client left the bus", i.application, i.reason);
                }
            }
        });
    }

    /// The number of inhibitors held.
    fn count(&self) -> usize {
        self.inhibitors.lock().map(|l| l.by_cookie.len()).unwrap_or(0)
    }
}

/// One served `org.freedesktop.ScreenSaver` object (one per path).
struct ScreenSaverIface {
    shared: Arc<Shared>,
}

#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaverIface {
    /// Hold the idle dim and lock until `UnInhibit` or the caller leaves
    /// the bus; returns the cookie.
    async fn inhibit(
        &self,
        application_name: String,
        reason_for_inhibit: String,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<u32> {
        let Some(sender) = header.sender().map(|s| s.to_owned()) else {
            opusdm_ipc::err_log!(LOG_TAG, "lock: ScreenSaver.Inhibit with no sender refused");
            return Err(zbus::fdo::Error::Failed("no sender".into()));
        };
        let cookie = self.shared.add(sender.as_str(), application_name, reason_for_inhibit);
        // A client that left before this call was handled: its
        // NameOwnerChanged may have been seen already, so check now.
        let alive = match zbus::fdo::DBusProxy::new(conn).await {
            Ok(proxy) => proxy.name_has_owner(sender.as_ref().into()).await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        match alive {
            Ok(true) => {}
            Ok(false) => self.shared.drop_owner(sender.as_str()),
            Err(e) => opusdm_ipc::err_log!(LOG_TAG, "lock: cannot check that {sender} is still on the bus ({e}); its inhibitor {cookie} is kept"),
        }
        Ok(cookie)
    }

    /// Release the inhibitor `cookie`.
    #[zbus(name = "UnInhibit")]
    fn un_inhibit(&self, cookie: u32, #[zbus(header)] header: zbus::message::Header<'_>) {
        let who = header.sender().map(|s| s.to_string()).unwrap_or_else(|| "an unknown sender".into());
        self.shared.remove(cookie, &who);
    }

    /// Whether the screen is locked.
    fn get_active(&self) -> bool {
        self.shared.active.load(Ordering::Relaxed)
    }

    /// The user is active (a video player, a remote desktop): undim and a
    /// new idle period.
    fn simulate_user_activity(&self) {
        opusdm_ipc::debug_log!(LOG_TAG, "lock: ScreenSaver.SimulateUserActivity");
        (self.shared.sink)(LockEvent::UserActivity);
    }
}

/// The served screen saver (see the module doc).
pub struct ScreenSaver {
    conn: zbus::blocking::Connection,
    shared: Arc<Shared>,
}

impl ScreenSaver {
    /// Serve `org.freedesktop.ScreenSaver` on `bus`, counts to `sink`.
    /// `Ok(None)` (logged) when another service owns the name.
    pub fn start(bus: &Bus, sink: EventSink) -> Result<Option<ScreenSaver>, String> {
        let shared = Arc::new(Shared { inhibitors: Mutex::new(Inhibitors::default()), sink, active: AtomicBool::new(false) });
        let objects = SCREENSAVER_PATHS.iter().map(|p| (*p, ScreenSaverIface { shared: shared.clone() })).collect();
        let conn = bus.connect_serving(objects)?;
        // The disconnect watch first: a client must never be missed.
        let proxy = zbus::blocking::fdo::DBusProxy::new(&conn).map_err(|e| e.to_string())?;
        let signals = proxy.receive_name_owner_changed().map_err(|e| format!("cannot watch the clients leaving the bus: {e}"))?;
        match conn.request_name_with_flags(SCREENSAVER_NAME, RequestNameFlags::DoNotQueue.into()) {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {}
            // zbus reports the `Exists` answer as `NameTaken`.
            Ok(RequestNameReply::Exists | RequestNameReply::InQueue) | Err(zbus::Error::NameTaken) => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: another service owns {SCREENSAVER_NAME}: the hub does not serve it, its inhibitors do not hold the dim and the lock");
                return Ok(None);
            }
            Err(e) => return Err(format!("cannot own {SCREENSAVER_NAME}: {e}")),
        }
        let watched = shared.clone();
        std::thread::Builder::new()
            .name("opusdm-lock-screensaver".into())
            .spawn(move || {
                let _proxy = proxy;
                for signal in signals {
                    let Ok(args) = signal.args() else {
                        opusdm_ipc::err_log!(LOG_TAG, "lock: a NameOwnerChanged signal could not be read; skipped");
                        continue;
                    };
                    let name = args.name().to_string();
                    if !name.starts_with(':') || args.new_owner().is_some() { continue; }
                    watched.drop_owner(&name);
                }
                opusdm_ipc::err_log!(LOG_TAG, "lock: the bus watch of {SCREENSAVER_NAME} ended: clients leaving the bus keep their inhibitors from now on");
            })
            .map_err(|e| format!("cannot start the {SCREENSAVER_NAME} watch: {e}"))?;
        opusdm_ipc::err_log!(LOG_TAG, "lock: serving {SCREENSAVER_NAME} at {}", SCREENSAVER_PATHS.join(" and "));
        Ok(Some(ScreenSaver { conn, shared }))
    }

    /// The screen is locked (`true`) or not: `GetActive` and the
    /// `ActiveChanged` signal on both paths.
    pub fn set_active(&self, active: bool) {
        if self.shared.active.swap(active, Ordering::Relaxed) == active { return; }
        for path in SCREENSAVER_PATHS {
            if let Err(e) = self.conn.emit_signal(None::<&str>, path, SCREENSAVER_NAME, "ActiveChanged", &(active,)) {
                opusdm_ipc::err_log!(LOG_TAG, "lock: cannot send ScreenSaver.ActiveChanged({active}) at {path}: {e}");
            }
        }
    }

    /// The number of inhibitors held.
    pub fn count(&self) -> usize {
        self.shared.count()
    }
}

/// What the logind worker gets.
#[derive(Debug, Clone, Copy)]
enum LogindMsg {
    /// `PrepareForSleep(start)`.
    PrepareForSleep(bool),
    /// `Session.Lock` of this session.
    SessionLock,
    /// `Session.Unlock` of this session.
    SessionUnlock,
    /// The controller says the lock is safe.
    Release,
    /// Hold the delay inhibitor (`lock_on_suspend`) or not.
    Want(bool),
    /// The safe wait of suspend number `n` ran out.
    Timeout(u64),
}

/// The handle on the logind worker (see the module doc).
#[derive(Clone)]
pub struct Logind {
    tx: mpsc::Sender<LogindMsg>,
    /// The worker's error lines, for the tests.
    #[cfg(test)]
    errors: Arc<Mutex<Vec<String>>>,
}

/// How the logind client starts.
pub struct LogindOptions {
    /// The bus logind is on.
    pub bus: Bus,
    /// The logind session id of this session (`XDG_SESSION_ID`); `None`
    /// asks logind for the session of this process.
    pub session_id: Option<String>,
    /// Hold the delay inhibitor from the start (`lock_on_suspend`).
    pub want: bool,
    /// The longest wait for a safe lock ([`SUSPEND_SAFE_WAIT`]).
    pub safe_wait: Duration,
}

impl Logind {
    /// Connect to logind and start the worker; events go to `sink`.
    pub fn start(options: LogindOptions, sink: EventSink) -> Result<Logind, String> {
        let conn = options.bus.connect()?;
        let manager = zbus::blocking::Proxy::new(&conn, LOGIN_SERVICE, LOGIN_PATH, LOGIN_MANAGER_IFACE).map_err(|e| e.to_string())?;
        let (tx, rx) = mpsc::channel();
        let sleep = manager.receive_signal("PrepareForSleep").map_err(|e| format!("cannot watch PrepareForSleep: {e}"))?;
        let tx_sleep = tx.clone();
        spawn_named("opusdm-lock-logind-sleep", move || {
            for signal in sleep {
                let start = signal.body().deserialize::<bool>();
                let Ok(start) = start else {
                    opusdm_ipc::err_log!(LOG_TAG, "lock: a PrepareForSleep signal without its boolean skipped");
                    continue;
                };
                if tx_sleep.send(LogindMsg::PrepareForSleep(start)).is_err() { break; }
            }
            opusdm_ipc::err_log!(LOG_TAG, "lock: the PrepareForSleep watch ended: no lock before suspend from now on");
        })?;
        match session_path(&manager, options.session_id.as_deref()) {
            Ok(path) => watch_session(&conn, path, tx.clone())?,
            Err(e) => opusdm_ipc::err_log!(LOG_TAG, "lock: {e}; `loginctl lock-session` does not lock this session"),
        }
        let worker = LogindWorker {
            manager,
            tx: tx.clone(),
            sink,
            want: options.want,
            safe_wait: options.safe_wait,
            fd: None,
            sleeping: false,
            pending: None,
            suspend: 0,
            #[cfg(test)]
            errors: Arc::new(Mutex::new(Vec::new())),
        };
        #[cfg(test)]
        let errors = worker.errors.clone();
        spawn_named("opusdm-lock-logind", move || worker.run(rx))?;
        Ok(Logind {
            tx,
            #[cfg(test)]
            errors,
        })
    }

    /// Send `msg` to the worker (logged when it is gone).
    fn send(&self, msg: LogindMsg) {
        let what = format!("{msg:?}");
        if self.tx.send(msg).is_err() {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the logind worker is gone, {what} not done (logind lets a suspend go on after its own delay)");
        }
    }

    /// The lock is safe: release the delay inhibitor of a waiting suspend.
    pub fn release(&self) {
        self.send(LogindMsg::Release);
    }

    /// Hold (`true`) or drop the delay inhibitor (`lock_on_suspend`).
    pub fn want(&self, on: bool) {
        self.send(LogindMsg::Want(on));
    }
}

/// Start a thread called `name` running `f`.
fn spawn_named(name: &str, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new().name(name.into()).spawn(f).map(|_| ()).map_err(|e| format!("cannot start {name}: {e}"))
}

/// The object path of this session: `GetSession(id)`, or without an id
/// `GetSessionByPID` of this process.
fn session_path(manager: &zbus::blocking::Proxy<'_>, id: Option<&str>) -> Result<OwnedObjectPath, String> {
    match id {
        Some(id) => manager.call("GetSession", &(id,)).map_err(|e| format!("logind does not know session {id}: {e}")),
        None => manager.call("GetSessionByPID", &(std::process::id(),)).map_err(|e| format!("logind does not know the session of this process: {e}")),
    }
}

/// Watch `Lock` and `Unlock` of the session at `path`.
fn watch_session(conn: &zbus::blocking::Connection, path: OwnedObjectPath, tx: mpsc::Sender<LogindMsg>) -> Result<(), String> {
    let session = zbus::blocking::Proxy::new(conn, LOGIN_SERVICE, path.clone(), LOGIN_SESSION_IFACE).map_err(|e| e.to_string())?;
    for (member, msg) in [("Lock", LogindMsg::SessionLock), ("Unlock", LogindMsg::SessionUnlock)] {
        let signals = session.receive_signal(member).map_err(|e| format!("cannot watch Session.{member}: {e}"))?;
        let tx = tx.clone();
        spawn_named(&format!("opusdm-lock-logind-{}", member.to_lowercase()), move || {
            for _ in signals {
                if tx.send(msg).is_err() { break; }
            }
            opusdm_ipc::err_log!(LOG_TAG, "lock: the Session.{member} watch ended");
        })?;
    }
    opusdm_ipc::err_log!(LOG_TAG, "lock: watching logind for suspend and Session.Lock of {}", path.as_str());
    Ok(())
}

/// The logind worker thread's state.
struct LogindWorker {
    manager: zbus::blocking::Proxy<'static>,
    /// For the timers.
    tx: mpsc::Sender<LogindMsg>,
    sink: EventSink,
    /// `lock_on_suspend`: the delay inhibitor is wanted.
    want: bool,
    safe_wait: Duration,
    /// The delay inhibitor held (closing it releases it).
    fd: Option<OwnedFd>,
    /// Between `PrepareForSleep(true)` and `(false)`.
    sleeping: bool,
    /// The suspend waiting for a safe lock: its number and start.
    pending: Option<(u64, Instant)>,
    /// The number of the last suspend.
    suspend: u64,
    #[cfg(test)]
    errors: Arc<Mutex<Vec<String>>>,
}

impl LogindWorker {
    /// Messages until every sender is gone.
    fn run(mut self, rx: mpsc::Receiver<LogindMsg>) {
        if self.want { self.take(); }
        for msg in rx {
            match msg {
                LogindMsg::PrepareForSleep(true) => self.before_sleep(),
                LogindMsg::PrepareForSleep(false) => self.after_sleep(),
                LogindMsg::SessionLock => {
                    opusdm_ipc::err_log!(LOG_TAG, "lock: logind asks to lock this session (Session.Lock)");
                    (self.sink)(LockEvent::LogindLock);
                }
                LogindMsg::SessionUnlock => {
                    opusdm_ipc::err_log!(LOG_TAG, "lock: logind Session.Unlock ignored: only the password unlocks");
                    (self.sink)(LockEvent::LogindUnlock);
                }
                LogindMsg::Release => self.release(),
                LogindMsg::Want(on) => self.set_want(on),
                LogindMsg::Timeout(n) => self.timeout(n),
            }
        }
        opusdm_ipc::err_log!(LOG_TAG, "lock: the logind worker stopped");
    }

    /// An error line (also kept for the tests).
    fn error(&self, line: String) {
        opusdm_ipc::err_log!(LOG_TAG, "{line}");
        #[cfg(test)]
        if let Ok(mut errors) = self.errors.lock() { errors.push(line); }
    }

    /// Take the `sleep` delay inhibitor, unless held.
    fn take(&mut self) {
        if self.fd.is_some() { return; }
        let reply = self.manager.call_method("Inhibit", &("sleep", "OpusDM", "Lock the screen before the suspend", "delay"));
        let fd = reply.map_err(|e| e.to_string()).and_then(|m| m.body().deserialize::<OwnedFd>().map_err(|e| e.to_string()));
        match fd {
            Ok(fd) => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: took the logind sleep delay inhibitor (fd {fd})");
                self.fd = Some(fd);
            }
            Err(e) => self.error(format!("lock: cannot take the logind sleep delay inhibitor ({e}): a suspend does not wait for the lock")),
        }
    }

    /// Close the inhibitor fd (`why` for the log).
    fn drop_fd(&mut self, why: &str) {
        let Some(fd) = self.fd.take() else {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: no sleep delay inhibitor to release ({why})");
            return;
        };
        drop(fd);
        opusdm_ipc::err_log!(LOG_TAG, "lock: released the logind sleep delay inhibitor ({why})");
    }

    /// `PrepareForSleep(true)`: the controller locks; the inhibitor goes
    /// when it says the lock is safe, or after the safe wait.
    fn before_sleep(&mut self) {
        self.sleeping = true;
        self.suspend += 1;
        let n = self.suspend;
        opusdm_ipc::err_log!(LOG_TAG, "lock: logind is about to suspend (inhibitor held: {})", self.fd.is_some());
        if self.fd.is_some() {
            self.pending = Some((n, Instant::now()));
            let tx = self.tx.clone();
            let wait = self.safe_wait;
            let timer = spawn_named("opusdm-lock-suspend-timer", move || {
                std::thread::sleep(wait);
                let _ = tx.send(LogindMsg::Timeout(n));
            });
            if let Err(e) = timer {
                self.error(format!("lock: {e}: the sleep inhibitor is released now, before the lock is safe"));
                self.pending = None;
                self.drop_fd("no safe-wait timer");
            }
        }
        (self.sink)(LockEvent::Suspend);
    }

    /// `PrepareForSleep(false)`: the machine is back: the inhibitor again.
    fn after_sleep(&mut self) {
        self.sleeping = false;
        self.pending = None;
        opusdm_ipc::err_log!(LOG_TAG, "lock: logind says the machine resumed");
        if self.want { self.take(); }
    }

    /// The controller says the lock is safe.
    fn release(&mut self) {
        let Some((_, since)) = self.pending.take() else {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: the lock is safe, no suspend waits for it");
            return;
        };
        self.drop_fd(&format!("the lock is safe after {} ms", since.elapsed().as_millis()));
    }

    /// The safe wait of suspend `n` ran out.
    fn timeout(&mut self, n: u64) {
        let Some((pending, _)) = self.pending else { return };
        if pending != n { return; }
        self.pending = None;
        self.error(format!("lock: the lock was not safe within {} ms of the suspend: the sleep inhibitor is released anyway (X11: the locker may show only after the resume)", self.safe_wait.as_millis()));
        self.drop_fd("safe wait ran out");
        (self.sink)(LockEvent::SuspendTimeout);
    }

    /// `lock_on_suspend` changed.
    fn set_want(&mut self, on: bool) {
        if self.want == on { return; }
        self.want = on;
        opusdm_ipc::err_log!(LOG_TAG, "lock: lock before suspend turned {}", if on { "on" } else { "off" });
        if !on {
            self.pending = None;
            self.drop_fd("lock before suspend turned off");
            return;
        }
        if !self.sleeping { self.take(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::{Controller, LockAction, LockConfig, LockState, LockSystem, Session};
    use std::io::Read;
    use std::os::fd::AsRawFd;

    const WAIT: Duration = Duration::from_secs(5);

    /// A private `dbus-daemon` in a temp dir (no service files, so nothing
    /// is ever activated), killed when dropped. Never the live bus.
    struct PrivateBus {
        child: std::process::Child,
        address: String,
        _dir: tempfile::TempDir,
    }

    impl PrivateBus {
        /// Start one.
        fn start() -> PrivateBus {
            let dir = tempfile::tempdir().unwrap();
            let config = dir.path().join("bus.conf");
            let socket = dir.path().join("bus");
            std::fs::write(&config, format!(r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#, socket.display())).unwrap();
            let mut child = std::process::Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config.display()))
                .args(["--nofork", "--print-address=1"])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("dbus-daemon");
            let mut out = child.stdout.take().unwrap();
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            while out.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' { line.push(byte[0]); }
            PrivateBus { child, address: String::from_utf8(line).unwrap(), _dir: dir }
        }

        /// A plain connection to it.
        fn connect(&self) -> zbus::blocking::Connection {
            zbus::blocking::connection::Builder::address(self.address.as_str()).unwrap().build().unwrap()
        }

        /// The bus for the code under test.
        fn bus(&self) -> Bus {
            Bus::Address(self.address.clone())
        }
    }

    impl Drop for PrivateBus {
        /// Kill and reap the daemon.
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// A sink into a channel.
    fn sink() -> (EventSink, mpsc::Receiver<LockEvent>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        (Arc::new(move |e| { let _ = tx.lock().unwrap().send(e); }), rx)
    }

    /// The next event that is `want`, within `WAIT`.
    fn wait_event(rx: &mpsc::Receiver<LockEvent>, want: &LockEvent) -> bool {
        let deadline = Instant::now() + WAIT;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(e) if &e == want => return true,
                Ok(_) => continue,
                Err(_) => return false,
            }
        }
        false
    }

    /// The fake logind Manager: hands out delay inhibitors (the write end
    /// of a pipe; the test keeps the read end to see the release).
    struct FakeManager {
        taken: Arc<Mutex<Vec<(String, String, std::io::PipeReader)>>>,
    }

    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl FakeManager {
        /// `Inhibit(what, who, why, mode)`.
        fn inhibit(&self, what: String, _who: String, _why: String, mode: String) -> zbus::fdo::Result<OwnedFd> {
            let (reader, writer) = std::io::pipe().map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
            self.taken.lock().unwrap().push((what, mode, reader));
            Ok(std::os::fd::OwnedFd::from(writer).into())
        }

        /// `GetSession(id)`.
        fn get_session(&self, id: String) -> zbus::fdo::Result<OwnedObjectPath> {
            if id != "7" { return Err(zbus::fdo::Error::Failed(format!("no session {id}"))); }
            Ok(OwnedObjectPath::try_from(FAKE_SESSION).unwrap())
        }
    }

    const FAKE_SESSION: &str = "/org/freedesktop/login1/session/_37";

    /// A fake `org.freedesktop.login1` on `bus`.
    struct FakeLogind {
        conn: zbus::blocking::Connection,
        taken: Arc<Mutex<Vec<(String, String, std::io::PipeReader)>>>,
    }

    impl FakeLogind {
        /// Serve it.
        fn start(bus: &PrivateBus) -> FakeLogind {
            let taken = Arc::new(Mutex::new(Vec::new()));
            let conn = zbus::blocking::connection::Builder::address(bus.address.as_str())
                .unwrap()
                .serve_at(LOGIN_PATH, FakeManager { taken: taken.clone() })
                .unwrap()
                .name(LOGIN_SERVICE)
                .unwrap()
                .build()
                .unwrap();
            FakeLogind { conn, taken }
        }

        /// Emit `PrepareForSleep(start)`.
        fn prepare_for_sleep(&self, start: bool) {
            self.conn.emit_signal(None::<&str>, LOGIN_PATH, LOGIN_MANAGER_IFACE, "PrepareForSleep", &(start,)).unwrap();
        }

        /// Emit `Lock` / `Unlock` on the session.
        fn session_signal(&self, member: &str) {
            self.conn.emit_signal(None::<&str>, FAKE_SESSION, LOGIN_SESSION_IFACE, member, &()).unwrap();
        }

        /// The number of inhibitors taken so far.
        fn taken(&self) -> usize {
            self.taken.lock().unwrap().len()
        }

        /// Wait until `n` inhibitors were taken.
        fn wait_taken(&self, n: usize) -> bool {
            let deadline = Instant::now() + WAIT;
            while Instant::now() < deadline {
                if self.taken() >= n { return true; }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        }

        /// Whether inhibitor `i` was released (its fd closed by the
        /// client), waiting up to `timeout`.
        fn released_within(&self, i: usize, timeout: Duration) -> bool {
            let taken = self.taken.lock().unwrap();
            let (what, mode, reader) = &taken[i];
            assert_eq!((what.as_str(), mode.as_str()), ("sleep", "delay"));
            let mut poll = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let ms = i32::try_from(timeout.as_millis()).unwrap();
            // SAFETY: one valid pollfd for the call.
            let n = unsafe { libc::poll(&mut poll, 1, ms) };
            n == 1 && poll.revents & (libc::POLLHUP | libc::POLLIN) != 0
        }
    }

    /// Start a logind client on `bus` for session 7.
    fn logind(bus: &PrivateBus, want: bool, wait: Duration, sink: EventSink) -> Logind {
        Logind::start(LogindOptions { bus: bus.bus(), session_id: Some("7".into()), want, safe_wait: wait }, sink).unwrap()
    }

    /// A lock system that hands the suspend release to the logind client
    /// and records the rest.
    struct ToLogind {
        logind: Logind,
        log: Arc<Mutex<Vec<LockAction>>>,
    }

    impl LockSystem for ToLogind {
        /// Pid 500.
        fn spawn_locker(&mut self) -> Result<u32, String> {
            Ok(500)
        }

        /// Release goes to logind.
        fn perform(&mut self, action: &LockAction) {
            match action {
                LockAction::ReleaseSuspendInhibitor => self.logind.release(),
                LockAction::WantSuspendInhibitor(on) => self.logind.want(*on),
                _ => {}
            }
            self.log.lock().unwrap().push(action.clone());
        }
    }

    /// The test settings.
    fn config() -> LockConfig {
        LockConfig { dim_secs: 5, lock_secs: 10, screen_off_secs: 30, lock_on_suspend: true }
    }

    /// An X11 controller whose release goes to `logind`.
    fn controller(logind: &Logind) -> Controller {
        let system = ToLogind { logind: logind.clone(), log: Arc::new(Mutex::new(Vec::new())) };
        Controller::new(Session::X11, config(), Box::new(system))
    }

    /// Feed the events of `rx` to `c` until `until` comes (that one too).
    fn feed_until(c: &mut Controller, rx: &mpsc::Receiver<LockEvent>, until: &LockEvent) -> bool {
        let deadline = Instant::now() + WAIT;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Ok(e) = rx.recv_timeout(left) else { return false };
            let hit = &e == until;
            c.handle(e);
            if hit { return true; }
        }
        false
    }

    /// A client connection calling the ScreenSaver at `path`.
    fn call(conn: &zbus::blocking::Connection, path: &str, method: &str, body: &(impl serde::Serialize + zbus::zvariant::DynamicType)) -> zbus::Message {
        conn.call_method(Some(SCREENSAVER_NAME), path, Some(SCREENSAVER_NAME), method, body).unwrap()
    }

    #[test]
    fn screensaver_inhibit_and_uninhibit_count() {
        let bus = PrivateBus::start();
        let (sink, rx) = sink();
        let saver = ScreenSaver::start(&bus.bus(), sink).unwrap().expect("the name is free");
        let browser = bus.connect();
        let a: u32 = call(&browser, "/ScreenSaver", "Inhibit", &("firefox", "video")).body().deserialize().unwrap();
        assert!(wait_event(&rx, &LockEvent::Inhibitors(1)));
        let b: u32 = call(&browser, "/org/freedesktop/ScreenSaver", "Inhibit", &("chromium", "video")).body().deserialize().unwrap();
        assert!(wait_event(&rx, &LockEvent::Inhibitors(2)));
        assert_ne!(a, b, "a cookie per inhibitor");
        assert_ne!(a, 0);
        call(&browser, "/ScreenSaver", "UnInhibit", &(a,));
        assert!(wait_event(&rx, &LockEvent::Inhibitors(1)));
        call(&browser, "/ScreenSaver", "UnInhibit", &(a,));
        assert_eq!(saver.count(), 1, "an unknown cookie changes nothing");
        // A client that leaves the bus loses its inhibitors.
        let player = bus.connect();
        call(&player, "/ScreenSaver", "Inhibit", &("mpv", "playing"));
        assert!(wait_event(&rx, &LockEvent::Inhibitors(2)));
        drop(player);
        assert!(wait_event(&rx, &LockEvent::Inhibitors(1)), "the player left");
        call(&browser, "/org/freedesktop/ScreenSaver", "UnInhibit", &(b,));
        assert!(wait_event(&rx, &LockEvent::Inhibitors(0)));
        // GetActive follows the lock; SimulateUserActivity is activity.
        let active: bool = call(&browser, "/ScreenSaver", "GetActive", &()).body().deserialize().unwrap();
        assert!(!active);
        saver.set_active(true);
        let active: bool = call(&browser, "/org/freedesktop/ScreenSaver", "GetActive", &()).body().deserialize().unwrap();
        assert!(active);
        call(&browser, "/ScreenSaver", "SimulateUserActivity", &());
        assert!(wait_event(&rx, &LockEvent::UserActivity));
    }

    #[test]
    fn the_name_is_not_taken_when_owned() {
        let bus = PrivateBus::start();
        let other = bus.connect();
        other.request_name(SCREENSAVER_NAME).unwrap();
        let (sink, _rx) = sink();
        assert!(ScreenSaver::start(&bus.bus(), sink).unwrap().is_none(), "another service owns the name");
        let dbus = zbus::blocking::fdo::DBusProxy::new(&other).unwrap();
        let owner = dbus.get_name_owner(SCREENSAVER_NAME.try_into().unwrap()).unwrap();
        assert_eq!(owner.as_str(), other.unique_name().unwrap().as_str(), "the other service keeps it");
    }

    #[test]
    fn prepare_for_sleep_locks_then_releases_the_delay_inhibitor_after_shown() {
        let bus = PrivateBus::start();
        let fake = FakeLogind::start(&bus);
        let (sink, rx) = sink();
        let logind = logind(&bus, true, SUSPEND_SAFE_WAIT, sink);
        assert!(fake.wait_taken(1), "the delay inhibitor is taken at start");
        let mut c = controller(&logind);
        fake.prepare_for_sleep(true);
        assert!(feed_until(&mut c, &rx, &LockEvent::Suspend));
        assert_eq!(c.state(), LockState::Locked, "the suspend locks");
        assert!(!fake.released_within(0, Duration::from_millis(300)), "held until the lock is safe");
        // X11: safe when the locker says Shown.
        c.handle(LockEvent::LockerShown { pid: 500 });
        assert!(fake.released_within(0, WAIT), "released after Shown");
        assert_eq!(fake.taken(), 1, "not taken again before the resume");
    }

    #[test]
    fn the_inhibitor_is_released_after_4_5_s_on_x11_with_an_error_log() {
        assert_eq!(SUSPEND_SAFE_WAIT, Duration::from_millis(4500));
        let bus = PrivateBus::start();
        let fake = FakeLogind::start(&bus);
        let (sink, rx) = sink();
        let logind = logind(&bus, true, SUSPEND_SAFE_WAIT, sink);
        let errors = logind.errors.clone();
        assert!(fake.wait_taken(1));
        let mut c = controller(&logind);
        let start = Instant::now();
        fake.prepare_for_sleep(true);
        assert!(feed_until(&mut c, &rx, &LockEvent::Suspend));
        // The locker never says Shown.
        assert!(fake.released_within(0, Duration::from_secs(6)), "released anyway");
        let after = start.elapsed();
        assert!(after >= Duration::from_millis(4400) && after < Duration::from_millis(5500), "after {after:?}");
        assert!(feed_until(&mut c, &rx, &LockEvent::SuspendTimeout), "the controller is told");
        assert_eq!(c.state(), LockState::Locked);
        let errors = errors.lock().unwrap();
        assert!(errors.iter().any(|l| l.contains("not safe within 4500 ms")), "{errors:?}");
    }

    #[test]
    fn the_inhibitor_is_taken_again_after_resume() {
        let bus = PrivateBus::start();
        let fake = FakeLogind::start(&bus);
        let (sink, rx) = sink();
        let logind = logind(&bus, true, SUSPEND_SAFE_WAIT, sink);
        assert!(fake.wait_taken(1));
        let mut c = controller(&logind);
        fake.prepare_for_sleep(true);
        assert!(feed_until(&mut c, &rx, &LockEvent::Suspend));
        c.handle(LockEvent::LockerShown { pid: 500 });
        assert!(fake.released_within(0, WAIT));
        fake.prepare_for_sleep(false);
        assert!(fake.wait_taken(2), "taken again after the resume");
        assert!(!fake.released_within(1, Duration::from_millis(300)), "and held");
        // lock_on_suspend off drops it, on takes it again.
        c.handle(LockEvent::SettingsChanged(LockConfig { lock_on_suspend: false, ..config() }));
        assert!(fake.released_within(1, WAIT), "dropped when the setting turns off");
        c.handle(LockEvent::SettingsChanged(config()));
        assert!(fake.wait_taken(3), "taken when it turns on");
    }

    #[test]
    fn no_inhibitor_while_lock_on_suspend_is_off() {
        let bus = PrivateBus::start();
        let fake = FakeLogind::start(&bus);
        let (sink, rx) = sink();
        let _logind = logind(&bus, false, SUSPEND_SAFE_WAIT, sink);
        fake.prepare_for_sleep(true);
        assert!(wait_event(&rx, &LockEvent::Suspend), "the suspend is still told");
        fake.prepare_for_sleep(false);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(fake.taken(), 0, "never taken");
    }

    #[test]
    fn session_lock_signal_locks() {
        let bus = PrivateBus::start();
        let fake = FakeLogind::start(&bus);
        let (sink, rx) = sink();
        let logind = logind(&bus, false, SUSPEND_SAFE_WAIT, sink);
        let mut c = controller(&logind);
        fake.session_signal("Lock");
        assert!(feed_until(&mut c, &rx, &LockEvent::LogindLock));
        assert_eq!(c.state(), LockState::Locked);
        fake.session_signal("Unlock");
        assert!(feed_until(&mut c, &rx, &LockEvent::LogindUnlock));
        assert_eq!(c.state(), LockState::Locked, "Unlock is ignored");
        // Another session's Lock is not ours.
        fake.conn.emit_signal(None::<&str>, "/org/freedesktop/login1/session/_38", LOGIN_SESSION_IFACE, "Lock", &()).unwrap();
        assert!(!matches!(rx.recv_timeout(Duration::from_millis(500)), Ok(LockEvent::LogindLock)), "another session's Lock");
    }
}
