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
//! Nothing here blocks the caller: `ScreenSaver::start` and
//! `Logind::start` return at once; every bus connect, name request and
//! logind call runs on their own threads (a slow or hung bus at boot never
//! stalls the hub owner loop; a connect still waiting after
//! [`CONNECT_WARN`] is logged, a failed one too).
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
use std::sync::{mpsc, Arc, Mutex, OnceLock};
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
/// A bus connect still not done after this long is logged (it goes on).
pub const CONNECT_WARN: Duration = Duration::from_secs(10);
/// Wait before taking the logind delay inhibitor again after a failure.
pub const INHIBIT_RETRY: Duration = Duration::from_secs(30);
/// Failed inhibitor takes logged one by one, then one line every this many.
const INHIBIT_FAILURE_LOG_EVERY: u32 = 10;

/// The error lines of a D-Bus part: logged, and kept for the tests.
#[derive(Clone, Default)]
struct Errors {
    #[cfg(test)]
    lines: Arc<Mutex<Vec<String>>>,
}

impl Errors {
    /// Log `line` as an error.
    fn error(&self, line: String) {
        opusdm_ipc::err_log!(LOG_TAG, "{line}");
        #[cfg(test)]
        if let Ok(mut lines) = self.lines.lock() { lines.push(line); }
    }

    /// The lines so far (tests).
    #[cfg(test)]
    fn lines(&self) -> Vec<String> {
        self.lines.lock().map(|l| l.clone()).unwrap_or_default()
    }
}

/// Start a timer thread that logs `what` as still waiting when `done` is
/// not set after `after`.
fn watch_connect(what: &'static str, done: Arc<AtomicBool>, after: Duration, errors: Errors) {
    let spawned = spawn_named("opusdm-lock-connect-watch", move || {
        std::thread::sleep(after);
        if done.load(Ordering::Relaxed) { return; }
        errors.error(format!("lock: {what}: no answer from the bus after {} ms, still waiting (the hub goes on without it)", after.as_millis()));
    });
    if let Err(e) = spawned {
        opusdm_ipc::err_log!(LOG_TAG, "lock: {e}: a hung {what} would not be logged");
    }
}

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

    /// A new inhibitor of `owner`: its cookie (never 0); `None` when the
    /// list is poisoned (logged).
    fn add(&self, owner: &str, application: String, reason: String) -> Option<u32> {
        self.change(|list| {
            list.next = list.next.wrapping_add(1).max(1);
            while list.by_cookie.contains_key(&list.next) { list.next = list.next.wrapping_add(1).max(1); }
            let cookie = list.next;
            opusdm_ipc::debug_log!(LOG_TAG, "lock: ScreenSaver inhibitor {cookie} from {owner} ({application}: {reason}); {} held", list.by_cookie.len() + 1);
            list.by_cookie.insert(cookie, Inhibitor { owner: owner.to_string(), application, reason });
            cookie
        })
    }

    /// Drop the inhibitor `cookie` (`who` asked).
    fn remove(&self, cookie: u32, who: &str) {
        self.change(|list| match list.by_cookie.remove(&cookie) {
            Some(i) => opusdm_ipc::debug_log!(LOG_TAG, "lock: ScreenSaver inhibitor {cookie} of {} ({}) released by {who}; {} held", i.owner, i.application, list.by_cookie.len()),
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
        let Some(cookie) = self.shared.add(sender.as_str(), application_name, reason_for_inhibit) else {
            return Err(zbus::fdo::Error::Failed("the inhibitor list is not usable".into()));
        };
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

/// Where the ScreenSaver service is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaverStatus {
    /// Connecting / asking for the name.
    Starting,
    /// Serving the name.
    Serving,
    /// Another service owns the name (logged).
    NotServing,
    /// The bus failed (logged).
    Failed,
}

/// The served screen saver (see the module doc).
pub struct ScreenSaver {
    shared: Arc<Shared>,
    /// The `ActiveChanged` values for the signal thread, in order (`None`
    /// when that thread could not start, logged).
    active_tx: Option<mpsc::Sender<bool>>,
    status: Arc<Mutex<SaverStatus>>,
    #[cfg(test)]
    errors: Errors,
}

impl ScreenSaver {
    /// Serve `org.freedesktop.ScreenSaver` on `bus`, counts to `sink`.
    /// Returns at once: the connect, the name request and the client
    /// watch run on the service thread (a bus failure or another owner of
    /// the name is logged there).
    pub fn start(bus: Bus, sink: EventSink) -> ScreenSaver {
        Self::start_with(bus, sink, CONNECT_WARN)
    }

    /// [`ScreenSaver::start`] with the connect warning after `warn`.
    fn start_with(bus: Bus, sink: EventSink, warn: Duration) -> ScreenSaver {
        let shared = Arc::new(Shared { inhibitors: Mutex::new(Inhibitors::default()), sink, active: AtomicBool::new(false) });
        let conn = Arc::new(OnceLock::new());
        let status = Arc::new(Mutex::new(SaverStatus::Starting));
        let errors = Errors::default();
        let done = Arc::new(AtomicBool::new(false));
        watch_connect("the org.freedesktop.ScreenSaver connect", done.clone(), warn, errors.clone());
        let (t_shared, t_conn, t_status, t_errors) = (shared.clone(), conn.clone(), status.clone(), errors.clone());
        let spawned = spawn_named("opusdm-lock-screensaver", move || {
            let result = serve_screensaver(&bus, &t_shared, &t_conn);
            done.store(true, Ordering::Relaxed);
            let signals = match result {
                Ok(Some(signals)) => signals,
                Ok(None) => return set_status(&t_status, SaverStatus::NotServing),
                Err(e) => {
                    t_errors.error(format!("lock: {e}; D-Bus ScreenSaver inhibitors do not hold the dim and the lock"));
                    return set_status(&t_status, SaverStatus::Failed);
                }
            };
            set_status(&t_status, SaverStatus::Serving);
            opusdm_ipc::err_log!(LOG_TAG, "lock: serving {SCREENSAVER_NAME} at {}", SCREENSAVER_PATHS.join(" and "));
            for signal in signals {
                let Ok(args) = signal.args() else {
                    opusdm_ipc::err_log!(LOG_TAG, "lock: a NameOwnerChanged signal could not be read; skipped");
                    continue;
                };
                let name = args.name().to_string();
                if !name.starts_with(':') || args.new_owner().is_some() { continue; }
                t_shared.drop_owner(&name);
            }
            opusdm_ipc::err_log!(LOG_TAG, "lock: the bus watch of {SCREENSAVER_NAME} ended: clients leaving the bus keep their inhibitors from now on");
        });
        if let Err(e) = spawned {
            errors.error(format!("lock: {e}; D-Bus ScreenSaver inhibitors do not hold the dim and the lock"));
            set_status(&status, SaverStatus::Failed);
        }
        let active_tx = start_active_signals(conn);
        ScreenSaver {
            shared,
            active_tx,
            status,
            #[cfg(test)]
            errors,
        }
    }

    /// The screen is locked (`true`) or not: `GetActive` at once, and the
    /// `ActiveChanged` signal on both paths (once serving) from the signal
    /// thread, so the caller (the hub owner loop) never waits on the bus.
    pub fn set_active(&self, active: bool) {
        if self.shared.active.swap(active, Ordering::Relaxed) == active { return; }
        let Some(tx) = &self.active_tx else {
            opusdm_ipc::err_log!(LOG_TAG, "lock: no ScreenSaver signal thread, ActiveChanged({active}) not sent");
            return;
        };
        if tx.send(active).is_err() {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the ScreenSaver signal thread is gone, ActiveChanged({active}) not sent");
        }
    }

    /// The number of inhibitors held.
    pub fn count(&self) -> usize {
        self.shared.count()
    }

    /// The status now.
    pub fn status(&self) -> SaverStatus {
        self.status.lock().map(|s| *s).unwrap_or(SaverStatus::Failed)
    }
}

/// Start the thread that sends `ActiveChanged` on both paths for every
/// value it gets, in order, on the served connection in `conn` (not sent,
/// debug line, while not serving). It owns its receiver and a handle on the
/// connection cell; it ends when the [`ScreenSaver`] (its sender) is
/// dropped. `None` (logged) when it cannot start.
fn start_active_signals(conn: Arc<OnceLock<zbus::blocking::Connection>>) -> Option<mpsc::Sender<bool>> {
    let (tx, rx) = mpsc::channel::<bool>();
    let spawned = spawn_named("opusdm-lock-screensaver-signal", move || {
        for active in rx {
            let Some(conn) = conn.get() else {
                opusdm_ipc::debug_log!(LOG_TAG, "lock: ScreenSaver not serving, ActiveChanged({active}) not sent");
                continue;
            };
            for path in SCREENSAVER_PATHS {
                if let Err(e) = conn.emit_signal(None::<&str>, path, SCREENSAVER_NAME, "ActiveChanged", &(active,)) {
                    opusdm_ipc::err_log!(LOG_TAG, "lock: cannot send ScreenSaver.ActiveChanged({active}) at {path}: {e}");
                }
            }
        }
        opusdm_ipc::debug_log!(LOG_TAG, "lock: the ScreenSaver signal thread stopped (the service handle was dropped)");
    });
    match spawned {
        Ok(()) => Some(tx),
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "lock: {e}; ScreenSaver.ActiveChanged is never sent (GetActive still answers)");
            None
        }
    }
}

/// Set `status` to `to`.
fn set_status(status: &Mutex<SaverStatus>, to: SaverStatus) {
    match status.lock() {
        Ok(mut s) => *s = to,
        Err(_) => opusdm_ipc::err_log!(LOG_TAG, "lock: the ScreenSaver status is poisoned ({to:?} not recorded)"),
    }
}

/// Connect to `bus` serving both ScreenSaver objects, watch the clients
/// leaving and ask for the name. `Ok(None)` (logged) when another service
/// owns it; the connection goes into `cell` when served.
fn serve_screensaver(bus: &Bus, shared: &Arc<Shared>, cell: &OnceLock<zbus::blocking::Connection>) -> Result<Option<zbus::blocking::fdo::NameOwnerChangedIterator>, String> {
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
    // The signal iterator keeps the connection (and the served objects).
    if cell.set(conn).is_err() {
        opusdm_ipc::err_log!(LOG_TAG, "lock: the ScreenSaver connection was set twice (bug)");
    }
    Ok(Some(signals))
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
    /// Time to take the delay inhibitor again after a failure.
    Retry,
}

/// The handle on the logind worker (see the module doc).
#[derive(Clone)]
pub struct Logind {
    tx: mpsc::Sender<LogindMsg>,
    /// Set once the worker is connected and watching (tests wait on it).
    #[cfg(test)]
    connected: Arc<AtomicBool>,
    /// The worker's error lines (kept for the tests).
    #[cfg(test)]
    errors: Errors,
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
    /// Wait before a failed inhibitor take is tried again ([`INHIBIT_RETRY`]).
    pub inhibit_retry: Duration,
    /// A connect still waiting after this long is logged ([`CONNECT_WARN`]).
    pub connect_warn: Duration,
}

impl Logind {
    /// Start the logind worker; events go to `sink`. Returns at once: the
    /// connect, the signal watches, the session lookup and the first
    /// inhibitor run on the worker thread (failures are logged there;
    /// messages sent meanwhile wait in the channel).
    pub fn start(options: LogindOptions, sink: EventSink) -> Logind {
        let (tx, rx) = mpsc::channel();
        let errors = Errors::default();
        let done = Arc::new(AtomicBool::new(false));
        watch_connect("the logind connect", done.clone(), options.connect_warn, errors.clone());
        let (t_tx, t_errors) = (tx.clone(), errors.clone());
        #[cfg(test)]
        let connected = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let t_connected = connected.clone();
        let spawned = spawn_named("opusdm-lock-logind", move || {
            let manager = connect_logind(&options, &t_tx);
            done.store(true, Ordering::Relaxed);
            let manager = match manager {
                Ok(m) => {
                    #[cfg(test)]
                    t_connected.store(true, Ordering::Relaxed);
                    m
                }
                Err(e) => return t_errors.error(format!("lock: logind: {e}; no lock before suspend and no `loginctl lock-session`")),
            };
            let worker = LogindWorker {
                manager,
                tx: t_tx,
                sink,
                want: options.want,
                safe_wait: options.safe_wait,
                inhibit_retry: options.inhibit_retry,
                fd: None,
                sleeping: false,
                pending: None,
                suspend: 0,
                failures: 0,
                retry_pending: false,
                errors: t_errors,
            };
            worker.run(rx);
        });
        if let Err(e) = spawned {
            errors.error(format!("lock: logind: {e}; no lock before suspend and no `loginctl lock-session`"));
        }
        Logind {
            tx,
            #[cfg(test)]
            connected,
            #[cfg(test)]
            errors,
        }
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

/// Connect to logind (on the worker thread): the manager proxy, the
/// `PrepareForSleep` watch, and the `Session.Lock` / `Unlock` watches of
/// this session (a session that cannot be found is logged, not fatal).
fn connect_logind(options: &LogindOptions, tx: &mpsc::Sender<LogindMsg>) -> Result<zbus::blocking::Proxy<'static>, String> {
    let conn = options.bus.connect()?;
    let manager = zbus::blocking::Proxy::new(&conn, LOGIN_SERVICE, LOGIN_PATH, LOGIN_MANAGER_IFACE).map_err(|e| e.to_string())?;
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
    Ok(manager)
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
    inhibit_retry: Duration,
    /// Failed inhibitor takes in a row (for the rate-limited line).
    failures: u32,
    /// A retry timer is out.
    retry_pending: bool,
    errors: Errors,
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
                LogindMsg::Retry => {
                    self.retry_pending = false;
                    if self.want && !self.sleeping { self.take(); }
                }
            }
        }
        opusdm_ipc::err_log!(LOG_TAG, "lock: the logind worker stopped");
    }

    /// An error line (also kept for the tests).
    fn error(&self, line: String) {
        self.errors.error(line);
    }

    /// Take the `sleep` delay inhibitor, unless held.
    fn take(&mut self) {
        if self.fd.is_some() { return; }
        let reply = self.manager.call_method("Inhibit", &("sleep", "OpusDM", "Lock the screen before the suspend", "delay"));
        let fd = reply.map_err(|e| e.to_string()).and_then(|m| m.body().deserialize::<OwnedFd>().map_err(|e| e.to_string()));
        let e = match fd {
            Ok(fd) => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: took the logind sleep delay inhibitor (fd {fd})");
                self.fd = Some(fd);
                self.failures = 0;
                return;
            }
            Err(e) => e,
        };
        self.failures = self.failures.saturating_add(1);
        let n = self.failures;
        if n <= 3 || n.is_multiple_of(INHIBIT_FAILURE_LOG_EVERY) {
            self.error(format!("lock: cannot take the logind sleep delay inhibitor ({e}; failure {n}): a suspend may not wait for the lock; trying again in {} s and at the next suspend", self.inhibit_retry.as_secs_f32()));
        }
        self.schedule_retry();
    }

    /// Send `Retry` after the retry wait (one timer at a time).
    fn schedule_retry(&mut self) {
        if self.retry_pending { return; }
        let tx = self.tx.clone();
        let wait = self.inhibit_retry;
        let timer = spawn_named("opusdm-lock-inhibit-retry", move || {
            std::thread::sleep(wait);
            let _ = tx.send(LogindMsg::Retry);
        });
        match timer {
            Ok(()) => self.retry_pending = true,
            Err(e) => self.error(format!("lock: {e}: the sleep inhibitor is tried again only at the next suspend")),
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
    /// In the degraded case (no inhibitor held) the controller is told
    /// first, so a slow logind answer to the late `Inhibit` never delays
    /// the lock.
    fn before_sleep(&mut self) {
        self.sleeping = true;
        self.suspend += 1;
        let n = self.suspend;
        let degraded = self.want && self.fd.is_none();
        if degraded {
            opusdm_ipc::err_log!(LOG_TAG, "lock: logind is about to suspend and no sleep inhibitor is held: locking first, then taking one");
            (self.sink)(LockEvent::Suspend);
            self.take();
        }
        if self.want && self.fd.is_none() {
            self.error("lock: suspend without a sleep inhibitor: it may happen before the lock is safe".into());
        }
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
        if !degraded { (self.sink)(LockEvent::Suspend); }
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
        /// Refuse `Inhibit` while set.
        refuse: Arc<AtomicBool>,
        /// `Inhibit` answers after this many ms (a slow logind).
        delay_ms: Arc<std::sync::atomic::AtomicU64>,
    }

    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl FakeManager {
        /// `Inhibit(what, who, why, mode)`.
        fn inhibit(&self, what: String, _who: String, _why: String, mode: String) -> zbus::fdo::Result<OwnedFd> {
            if self.refuse.load(Ordering::Relaxed) { return Err(zbus::fdo::Error::AccessDenied("refused by the test".into())); }
            std::thread::sleep(Duration::from_millis(self.delay_ms.load(Ordering::Relaxed)));
            let (reader, writer) = std::io::pipe().map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
            self.taken.lock().unwrap().push((what, mode, reader));
            Ok(std::os::fd::OwnedFd::from(writer).into())
        }

        /// `GetSession(id)`.
        fn get_session(&self, id: String) -> zbus::fdo::Result<OwnedObjectPath> {
            if id != "7" { return Err(zbus::fdo::Error::Failed(format!("no session {id}"))); }
            Ok(OwnedObjectPath::try_from(FAKE_SESSION).unwrap())
        }

        /// `GetSessionByPID(pid)`: only this test process.
        #[zbus(name = "GetSessionByPID")]
        fn get_session_by_pid(&self, pid: u32) -> zbus::fdo::Result<OwnedObjectPath> {
            if pid != std::process::id() { return Err(zbus::fdo::Error::Failed(format!("no session for {pid}"))); }
            Ok(OwnedObjectPath::try_from(FAKE_SESSION).unwrap())
        }
    }

    const FAKE_SESSION: &str = "/org/freedesktop/login1/session/_37";

    /// A fake `org.freedesktop.login1` on `bus`.
    struct FakeLogind {
        conn: zbus::blocking::Connection,
        taken: Arc<Mutex<Vec<(String, String, std::io::PipeReader)>>>,
        refuse: Arc<AtomicBool>,
        delay_ms: Arc<std::sync::atomic::AtomicU64>,
    }

    impl FakeLogind {
        /// Serve it.
        fn start(bus: &PrivateBus) -> FakeLogind {
            let taken = Arc::new(Mutex::new(Vec::new()));
            let refuse = Arc::new(AtomicBool::new(false));
            let delay_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let conn = zbus::blocking::connection::Builder::address(bus.address.as_str())
                .unwrap()
                .serve_at(LOGIN_PATH, FakeManager { taken: taken.clone(), refuse: refuse.clone(), delay_ms: delay_ms.clone() })
                .unwrap()
                .name(LOGIN_SERVICE)
                .unwrap()
                .build()
                .unwrap();
            FakeLogind { conn, taken, refuse, delay_ms }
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
        connected(Logind::start(options(bus.bus(), Some("7"), want, wait), sink))
    }

    /// `logind` once its worker is connected and watching.
    fn connected(logind: Logind) -> Logind {
        let deadline = Instant::now() + WAIT;
        while !logind.connected.load(Ordering::Relaxed) && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(10)); }
        assert!(logind.connected.load(Ordering::Relaxed), "the logind worker did not connect");
        logind
    }

    /// Logind options for the tests (retry after 300 ms).
    fn options(bus: Bus, session: Option<&str>, want: bool, wait: Duration) -> LogindOptions {
        LogindOptions { bus, session_id: session.map(str::to_string), want, safe_wait: wait, inhibit_retry: Duration::from_millis(300), connect_warn: CONNECT_WARN }
    }

    /// A ScreenSaver on `bus`, waited until it left `Starting`.
    fn screensaver(bus: &PrivateBus, sink: EventSink) -> ScreenSaver {
        let saver = ScreenSaver::start(bus.bus(), sink);
        let deadline = Instant::now() + WAIT;
        while saver.status() == SaverStatus::Starting && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(10)); }
        saver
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
        let saver = screensaver(&bus, sink);
        assert_eq!(saver.status(), SaverStatus::Serving, "the name is free");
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
        let (signal_tx, signal_rx) = mpsc::channel();
        for path in SCREENSAVER_PATHS {
            let proxy = zbus::blocking::Proxy::new(&browser, SCREENSAVER_NAME, path, SCREENSAVER_NAME).unwrap();
            let signals = proxy.receive_signal("ActiveChanged").unwrap();
            let tx = signal_tx.clone();
            std::thread::spawn(move || {
                for signal in signals {
                    let _ = tx.send((path, signal.body().deserialize::<bool>().unwrap()));
                }
            });
        }
        saver.set_active(true);
        let active: bool = call(&browser, "/org/freedesktop/ScreenSaver", "GetActive", &()).body().deserialize().unwrap();
        assert!(active, "GetActive at once");
        let mut got: Vec<_> = (0..2).map(|_| signal_rx.recv_timeout(WAIT).expect("ActiveChanged from the signal thread")).collect();
        got.sort();
        assert_eq!(got, vec![("/ScreenSaver", true), ("/org/freedesktop/ScreenSaver", true)], "ActiveChanged(true) on both paths");
        call(&browser, "/ScreenSaver", "SimulateUserActivity", &());
        assert!(wait_event(&rx, &LockEvent::UserActivity));
    }

    #[test]
    fn the_name_is_not_taken_when_owned() {
        let bus = PrivateBus::start();
        let other = bus.connect();
        other.request_name(SCREENSAVER_NAME).unwrap();
        let (sink, _rx) = sink();
        assert_eq!(screensaver(&bus, sink).status(), SaverStatus::NotServing, "another service owns the name");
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
        let errors = errors.lines();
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

    /// A unix socket that accepts and never answers (a hung bus).
    fn silent_bus(dir: &std::path::Path) -> (Bus, std::os::unix::net::UnixListener) {
        let path = dir.join("silent");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        (Bus::Address(format!("unix:path={}", path.display())), listener)
    }

    #[test]
    fn a_hung_or_missing_bus_never_delays_the_start_and_is_logged() {
        let dir = tempfile::tempdir().unwrap();
        let (silent, _listener) = silent_bus(dir.path());
        let missing = Bus::Address(format!("unix:path={}", dir.path().join("none").display()));
        for bus in [silent.clone(), missing.clone()] {
            let (sink, _rx) = sink();
            let start = Instant::now();
            let saver = ScreenSaver::start_with(bus.clone(), sink.clone(), Duration::from_millis(300));
            let logind = Logind::start(LogindOptions { connect_warn: Duration::from_millis(300), ..options(bus.clone(), Some("7"), true, SUSPEND_SAFE_WAIT) }, sink);
            assert!(start.elapsed() < Duration::from_millis(100), "{bus:?}: start took {:?}", start.elapsed());
            // Messages to a worker still connecting do not block either.
            logind.release();
            logind.want(false);
            assert!(start.elapsed() < Duration::from_millis(100));
            std::thread::sleep(Duration::from_millis(600));
            let logged = |lines: Vec<String>, what: &str| assert!(lines.iter().any(|l| l.contains(what)), "{bus:?}: {lines:?}");
            if bus == silent {
                logged(saver.errors.lines(), "no answer from the bus");
                logged(logind.errors.lines(), "no answer from the bus");
                assert_eq!(saver.status(), SaverStatus::Starting);
            } else {
                logged(saver.errors.lines(), "ScreenSaver inhibitors do not hold");
                logged(logind.errors.lines(), "no lock before suspend");
                assert_eq!(saver.status(), SaverStatus::Failed);
            }
            saver.set_active(true);
        }
    }

    #[test]
    fn the_session_is_found_by_pid_without_xdg_session_id() {
        let bus = PrivateBus::start();
        let fake = FakeLogind::start(&bus);
        let (sink, rx) = sink();
        let _logind = connected(Logind::start(options(bus.bus(), None, false, SUSPEND_SAFE_WAIT), sink));
        fake.session_signal("Lock");
        assert!(wait_event(&rx, &LockEvent::LogindLock), "Session.Lock of the session found by GetSessionByPID");
    }

    #[test]
    fn a_suspend_without_an_inhibitor_still_locks_and_the_take_is_retried() {
        let bus = PrivateBus::start();
        let fake = FakeLogind::start(&bus);
        fake.refuse.store(true, Ordering::Relaxed);
        let (sink, rx) = sink();
        let logind = logind(&bus, true, SUSPEND_SAFE_WAIT, sink);
        let mut c = controller(&logind);
        fake.prepare_for_sleep(true);
        assert!(feed_until(&mut c, &rx, &LockEvent::Suspend), "the suspend is told with no inhibitor");
        assert_eq!(c.state(), LockState::Locked, "and locks");
        // The suspend is told before the late take, so its error follows.
        let deadline = Instant::now() + WAIT;
        while !logind.errors.lines().iter().any(|l| l.contains("suspend without a sleep inhibitor")) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let errors = logind.errors.lines();
        assert!(errors.iter().any(|l| l.contains("cannot take the logind sleep delay inhibitor")), "{errors:?}");
        assert!(errors.iter().any(|l| l.contains("suspend without a sleep inhibitor")), "{errors:?}");
        assert_eq!(fake.taken(), 0);
        // Resumed, logind answers again: the retry timer takes it.
        fake.prepare_for_sleep(false);
        fake.refuse.store(false, Ordering::Relaxed);
        assert!(fake.wait_taken(1), "taken by the retry");
        // Refused at start, then the next suspend takes it at once.
        let bus = PrivateBus::start();
        let fake = FakeLogind::start(&bus);
        fake.refuse.store(true, Ordering::Relaxed);
        let (sink2, rx2) = self::sink();
        let _logind = connected(Logind::start(LogindOptions { inhibit_retry: Duration::from_secs(60), ..options(bus.bus(), Some("7"), true, SUSPEND_SAFE_WAIT) }, sink2));
        fake.refuse.store(false, Ordering::Relaxed);
        // A slow logind: the lock is told first, the take follows.
        fake.delay_ms.store(1500, Ordering::Relaxed);
        let start = Instant::now();
        fake.prepare_for_sleep(true);
        assert!(wait_event(&rx2, &LockEvent::Suspend));
        assert!(start.elapsed() < Duration::from_millis(1000), "the slow Inhibit never delays the lock: {:?}", start.elapsed());
        assert!(fake.wait_taken(1), "taken at the suspend, after the lock is told");
        assert!(!fake.released_within(0, Duration::from_millis(200)), "and held for the lock");
    }

    #[test]
    fn a_poisoned_inhibitor_list_answers_an_error_not_a_cookie() {
        let (sink, _rx) = sink();
        let shared = Arc::new(Shared { inhibitors: Mutex::new(Inhibitors::default()), sink, active: AtomicBool::new(false) });
        let poison = shared.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poison.inhibitors.lock().unwrap();
            panic!("poison the list");
        })
        .join();
        assert_eq!(shared.add(":1.5", "app".into(), "why".into()), None);
    }
}
