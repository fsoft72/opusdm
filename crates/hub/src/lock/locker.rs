//! The real [`LockSystem`]: starts `opusdm-lock`, watches an adopted
//! locker, finds a live locker in the pid file, holds the notifications,
//! and hands the session parts to [`super::native`] or [`super::x11`].
//!
//! Ownership: one `RealSystem`, inside the controller, owned by the hub
//! owner loop for the whole run. The locker child is not kept: the hub's
//! SIGCHLD reaper collects it and reports its pid (`HubCmd::ChildExited`),
//! which the controller turns into `LockerGone`; an adopted locker (not
//! our child) gets a watcher thread that polls `/proc` and ends with it.
//! Retry timers are one-shot threads that send one event. The
//! notification thread owns its session bus connection and lives as long
//! as the hub. The D-Bus parts ([`super::dbus`]: the ScreenSaver service
//! and the logind client) are kept here for the whole run too. Every event
//! goes back through the [`EventSink`] into the owner loop; a sink whose
//! loop is gone drops the event (the hub is exiting then).

use super::dbus::{Bus, Logind, LogindOptions, ScreenSaver, CONNECT_WARN, INHIBIT_RETRY, SUSPEND_SAFE_WAIT};
use super::native::NativeLink;
use super::x11::{X11Cmd, X11Link};
use super::{EventSink, LockAction, LockEvent, LockState, LockSystem, Session, StopWhy, LOG_TAG};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The locker program, found in `PATH` (the hub puts its own directory
/// first).
pub const LOCKER_BIN: &str = "opusdm-lock";
/// Wait before starting the locker again after a failed start.
pub const RETRY_DELAY: Duration = Duration::from_secs(1);
/// A locker that dies within this long of its start is restarted only
/// after [`RETRY_DELAY`] (a locker crashing at start would loop).
pub const MIN_RESPAWN_GAP: Duration = Duration::from_secs(1);
/// How often an adopted locker is checked.
pub const WATCH_EVERY: Duration = Duration::from_millis(250);

/// Whether process `pid` is a live `opusdm-lock` (its `comm`, not a
/// zombie): a reused pid of another program is never taken for a locker.
pub fn is_locker_process(pid: u32) -> bool {
    is_locker_in(Path::new("/proc"), pid)
}

/// [`is_locker_process`] under `proc_root`.
fn is_locker_in(proc_root: &Path, pid: u32) -> bool {
    if pid == 0 { return false; }
    let dir = proc_root.join(pid.to_string());
    let Ok(comm) = std::fs::read_to_string(dir.join("comm")) else { return false };
    if comm.trim_end() != LOCKER_BIN { return false; }
    let Ok(stat) = std::fs::read_to_string(dir.join("stat")) else { return false };
    // The state follows the parenthesised name: "pid (comm) S ...".
    let state = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next());
    !matches!(state, Some("Z" | "X") | None)
}

/// The live locker named by the pid file, if any (a stale file is logged
/// at debug level and ignored).
pub fn live_locker() -> Option<u32> {
    let path = opusdm_ipc::lock::pid_file()?;
    live_locker_in(&path, Path::new("/proc"))
}

/// [`live_locker`] for the pid file at `path`, under `proc_root`.
fn live_locker_in(path: &Path, proc_root: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(path).ok()?;
    let Ok(pid) = text.trim().parse::<u32>() else {
        opusdm_ipc::err_log!(LOG_TAG, "lock: the pid file {} holds {text:?}, not a pid", path.display());
        return None;
    };
    if is_locker_in(proc_root, pid) { return Some(pid); }
    opusdm_ipc::debug_log!(LOG_TAG, "lock: the pid file names {pid}, which is not a live locker");
    None
}

/// The locker arguments: the hub socket, and in debug builds only the
/// extra words of `OPUSDM_LOCK_TEST_ARGS` (the sandbox's fake
/// authenticator). Release builds never read that variable, and the hub
/// itself never passes `--authenticator`.
pub fn locker_args(hub_sock: &Path) -> Vec<std::ffi::OsString> {
    let args: Vec<std::ffi::OsString> = vec!["--hub-sock".into(), hub_sock.as_os_str().to_owned()];
    #[cfg(debug_assertions)]
    let args = {
        let mut args = args;
        if let Some(extra) = std::env::var_os("OPUSDM_LOCK_TEST_ARGS") {
            static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                opusdm_ipc::err_log!(LOG_TAG, "lock: debug build, extra locker arguments from OPUSDM_LOCK_TEST_ARGS: {extra:?}");
            }
            args.extend(extra.to_string_lossy().split_whitespace().map(std::ffi::OsString::from));
        }
        args
    };
    args
}

/// The session parts of the real system.
pub enum SessionLink {
    /// The compositor's hub connection.
    Native(NativeLink),
    /// The X11 worker; `None` when it could not start (logged).
    X11(Option<X11Link>),
}

/// The real system (see the module doc).
pub struct RealSystem {
    session: SessionLink,
    sink: EventSink,
    hub_sock: PathBuf,
    notify: Option<mpsc::Sender<NotifyMsg>>,
    last_spawn: Option<Instant>,
    /// Failed or short-lived locker starts in a row (the rate-limited
    /// error line).
    failures: SpawnFailures,
    /// The `org.freedesktop.ScreenSaver` service (it may end up not
    /// serving: another owner of the name or a bus failure, logged).
    screensaver: Option<ScreenSaver>,
    /// The logind client; `None` in a debug build without a test bus.
    logind: Option<Logind>,
}

/// What the notification hold thread gets.
enum NotifyMsg {
    /// Hold (`true`) or release the popups.
    Hold(bool),
    /// `opusdm-notify` got a new owner on the bus (restarted).
    OwnerChanged,
}

/// Failed locker starts logged one by one, then one line every this many.
const SPAWN_FAILURE_LOG_EVERY: u32 = 10;
/// Failed locker starts logged one by one before the rate limit.
const SPAWN_FAILURE_LOG_FIRST: u32 = 3;

/// The locker starts that went wrong in a row: a start that failed, or a
/// locker that died within [`MIN_RESPAWN_GAP`] of its start (the next start
/// is refused, then retried). The count goes back to 0 only when a locker
/// proved it works: it sent `Shown`, the session was unlocked, or it lived
/// past [`MIN_RESPAWN_GAP`] (its replacement started at once, not from a
/// retry). Plain data, owned by [`RealSystem`].
#[derive(Debug, Default)]
struct SpawnFailures {
    /// Failures in a row.
    count: u32,
    /// A retry is out: the next start is that retry (the count stays).
    retrying: bool,
    /// The last refused start came right after a locker start, with no
    /// unlock in between: that locker died at start.
    died_at_start: bool,
    /// The session was unlocked since the last locker start.
    unlocked_since_start: bool,
}

impl SpawnFailures {
    /// A locker started: a start that is not a retry means the previous
    /// locker (if any) lived past the gap, so the count goes back to 0.
    fn started(&mut self) {
        if !std::mem::take(&mut self.retrying) { self.count = 0; }
        self.unlocked_since_start = false;
    }

    /// A start was refused within [`MIN_RESPAWN_GAP`] of the last one.
    fn refused_early(&mut self) {
        self.died_at_start = !self.unlocked_since_start;
    }

    /// A start failed for another reason (the program could not run).
    fn start_error(&mut self) {
        self.died_at_start = false;
    }

    /// A retry is scheduled: the failure number, and whether it is logged
    /// (failures 1 to [`SPAWN_FAILURE_LOG_FIRST`], then every
    /// [`SPAWN_FAILURE_LOG_EVERY`]th).
    fn retry(&mut self) -> (u32, bool) {
        self.count = self.count.saturating_add(1);
        self.retrying = true;
        let n = self.count;
        (n, n <= SPAWN_FAILURE_LOG_FIRST || n.is_multiple_of(SPAWN_FAILURE_LOG_EVERY))
    }

    /// The locker works (it sent `Shown`, or the session was unlocked).
    fn worked(&mut self) {
        self.count = 0;
    }

    /// The session was unlocked.
    fn unlocked(&mut self) {
        self.count = 0;
        self.unlocked_since_start = true;
    }

    /// Whether the start line of the current failure run is logged (the
    /// same rate limit as the failure line).
    fn log_start(&self) -> bool {
        let n = self.count;
        !self.retrying || n <= SPAWN_FAILURE_LOG_FIRST || n.is_multiple_of(SPAWN_FAILURE_LOG_EVERY)
    }
}

impl RealSystem {
    /// A system for `session`, sending its events to `sink`; the locker
    /// talks to the hub on `hub_sock`; the logind delay inhibitor is held
    /// when `lock_on_suspend`.
    pub fn new(session: SessionLink, sink: EventSink, hub_sock: PathBuf, lock_on_suspend: bool) -> RealSystem {
        let notify = start_notify_hold();
        if let Some(tx) = &notify { watch_notify_owner(tx.clone()); }
        // Both return at once: their bus work runs on their own threads.
        let screensaver = Some(ScreenSaver::start(Bus::Session, sink.clone()));
        let logind = logind_bus().map(|bus| {
            let session_id = std::env::var("XDG_SESSION_ID").ok().filter(|id| !id.is_empty());
            let options = LogindOptions { bus, session_id, want: lock_on_suspend, safe_wait: SUSPEND_SAFE_WAIT, inhibit_retry: INHIBIT_RETRY, connect_warn: CONNECT_WARN };
            Logind::start(options, sink.clone())
        });
        RealSystem { session, sink, hub_sock, notify, last_spawn: None, failures: SpawnFailures::default(), screensaver, logind }
    }

    /// Run `f` on the logind client (logged when there is none).
    fn with_logind(&self, what: &str, f: impl FnOnce(&Logind)) {
        match &self.logind {
            Some(logind) => f(logind),
            None => opusdm_ipc::debug_log!(LOG_TAG, "lock: no logind client, {what} not done"),
        }
    }

    /// The session kind of this system.
    pub fn session(&self) -> Session {
        match self.session {
            SessionLink::Native(_) => Session::Native,
            SessionLink::X11(_) => Session::X11,
        }
    }

    /// Send `event` after `delay`, from a one-shot thread.
    fn later(&self, delay: Duration, event: LockEvent) {
        let sink = self.sink.clone();
        let spawned = std::thread::Builder::new().name("opusdm-lock-retry".into()).spawn(move || {
            std::thread::sleep(delay);
            sink(event);
        });
        if let Err(e) = spawned {
            opusdm_ipc::err_log!(LOG_TAG, "lock: cannot start a retry timer ({e}); the locker is started again at the next lock event");
        }
    }

    /// Watch adopted locker `pid` until it ends, then send `LockerGone`.
    fn watch(&self, pid: u32) {
        let sink = self.sink.clone();
        let spawned = std::thread::Builder::new().name("opusdm-lock-watch".into()).spawn(move || {
            while is_locker_process(pid) { std::thread::sleep(WATCH_EVERY); }
            opusdm_ipc::err_log!(LOG_TAG, "lock: the adopted locker (pid {pid}) is gone");
            sink(LockEvent::LockerGone(pid));
        });
        if let Err(e) = spawned {
            opusdm_ipc::err_log!(LOG_TAG, "lock: cannot watch the adopted locker (pid {pid}): {e}; its death will not be seen");
        }
    }

    /// End the locker `pid` (`why`: the stale locker of an older hub, or
    /// the current locker the compositor lost).
    fn stop(&self, pid: u32, why: StopWhy) {
        let what = match why {
            StopWhy::Stale => "the stale locker of the previous hub",
            StopWhy::LockerGone => "the current locker, which lost the compositor",
        };
        if !is_locker_process(pid) {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: {what} (pid {pid}) is already gone");
            return;
        }
        opusdm_ipc::err_log!(LOG_TAG, "lock: ending {what} (pid {pid}); a new one replaces it");
        let Ok(raw) = libc::pid_t::try_from(pid) else {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the locker pid {pid} does not fit a pid_t, not ended");
            return;
        };
        // SAFETY: kill has no memory preconditions; `raw` was checked to be
        // a live opusdm-lock of this user just above.
        if unsafe { libc::kill(raw, libc::SIGTERM) } != 0 {
            opusdm_ipc::err_log!(LOG_TAG, "lock: cannot end {what} (pid {pid}): {}", std::io::Error::last_os_error());
        }
    }

    /// Hold (`true`) or release the notification popups.
    fn notifications(&self, hold: bool) {
        let Some(tx) = &self.notify else {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the notification hold thread is not running; popups are {} anyway", if hold { "not held" } else { "not released" });
            return;
        };
        if tx.send(NotifyMsg::Hold(hold)).is_err() {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the notification hold thread is gone");
        }
    }

    /// Run `action` on the native compositor link.
    fn native(link: &NativeLink, action: &LockAction) {
        match action {
            LockAction::EnterNative(pid) => link.enter(*pid),
            LockAction::ExitNative => link.exit(),
            LockAction::SetInhibitors(count) => link.inhibit(*count),
            LockAction::SetIdle { dim_secs, lock_secs } => link.set_idle(*dim_secs, *lock_secs),
            LockAction::ScreenOff => link.power(false),
            LockAction::ScreenOn => link.power(true),
            // The compositor draws and clears the dim overlay itself.
            LockAction::DimOn | LockAction::DimOff => opusdm_ipc::debug_log!(LOG_TAG, "lock: {action:?} is the compositor's"),
            _ => opusdm_ipc::err_log!(LOG_TAG, "lock: {action:?} is not a compositor action"),
        }
    }

    /// Run `action` on the X11 worker.
    fn x11(link: Option<&X11Link>, action: &LockAction) {
        let cmd = match action {
            LockAction::SetIdle { dim_secs, lock_secs } => X11Cmd::SetIdle { dim_secs: *dim_secs, lock_secs: *lock_secs },
            LockAction::DimOn => X11Cmd::DimOn,
            LockAction::DimOff => X11Cmd::DimOff,
            LockAction::ScreenOff => X11Cmd::ScreenOff,
            LockAction::ScreenOn => X11Cmd::ScreenOn,
            LockAction::SetInhibitors(count) => X11Cmd::Inhibit(*count),
            // No compositor in X11: nothing to enter or exit.
            LockAction::EnterNative(_) | LockAction::ExitNative => return,
            _ => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: {action:?} is not an X11 action");
                return;
            }
        };
        match link {
            Some(link) => link.send(cmd),
            None => opusdm_ipc::debug_log!(LOG_TAG, "lock: no X11 idle worker, {cmd:?} not done"),
        }
    }
}

impl LockSystem for RealSystem {
    /// Start `opusdm-lock --hub-sock <hub socket>`. Refused (and retried by
    /// the controller after [`RETRY_DELAY`]) within [`MIN_RESPAWN_GAP`] of
    /// the previous start.
    fn spawn_locker(&mut self) -> Result<u32, String> {
        if let Some(last) = self.last_spawn {
            if last.elapsed() < MIN_RESPAWN_GAP {
                self.failures.refused_early();
                return Err(format!("the last locker started {} ms ago; waiting before the next", last.elapsed().as_millis()));
            }
        }
        self.last_spawn = Some(Instant::now());
        let child = match Command::new(LOCKER_BIN).args(locker_args(&self.hub_sock)).spawn() {
            Ok(child) => child,
            Err(e) => {
                self.failures.start_error();
                return Err(format!("cannot start {LOCKER_BIN}: {e}"));
            }
        };
        let pid = child.id();
        let logged = self.failures.log_start();
        self.failures.started();
        // The child is reaped by the hub's SIGCHLD handler (ChildExited).
        drop(child);
        if logged {
            opusdm_ipc::err_log!(LOG_TAG, "lock: started the locker (pid {pid})");
        } else {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: started the locker (pid {pid}), again");
        }
        Ok(pid)
    }

    /// Run `action`.
    fn perform(&mut self, action: &LockAction) {
        match action {
            LockAction::SpawnLocker => opusdm_ipc::err_log!(LOG_TAG, "lock: SpawnLocker reached perform (controller bug)"),
            LockAction::RetryLockerLater(reason) => {
                let (n, logged) = self.failures.retry();
                if logged {
                    let screen = match self.session {
                        SessionLink::Native(_) => "the screen is locked black WITHOUT a password prompt",
                        SessionLink::X11(_) => "the desktop is NOT covered (X11 has no lock without the locker)",
                    };
                    let what = if self.failures.died_at_start { "died at start" } else { "did not start" };
                    let more = if n < SPAWN_FAILURE_LOG_FIRST { String::new() } else { format!("; from now on one line every {SPAWN_FAILURE_LOG_EVERY} failures") };
                    opusdm_ipc::err_log!(LOG_TAG, "lock: the locker {what} ({reason}; failure {n}): {screen}; trying again every {} ms{more}", RETRY_DELAY.as_millis());
                }
                self.later(RETRY_DELAY, LockEvent::RetryLocker);
            }
            LockAction::WatchLocker(pid) => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: adopted the running locker (pid {pid})");
                self.watch(*pid);
            }
            LockAction::StopLocker { pid, why } => self.stop(*pid, *why),
            LockAction::HoldNotifications => self.notifications(true),
            LockAction::ReleaseNotifications => self.notifications(false),
            LockAction::ReleaseSuspendInhibitor => self.with_logind("the suspend release", Logind::release),
            LockAction::WantSuspendInhibitor(on) => self.with_logind("the sleep inhibitor change", |l| l.want(*on)),
            _ => match &self.session {
                SessionLink::Native(link) => Self::native(link, action),
                SessionLink::X11(link) => Self::x11(link.as_ref(), action),
            },
        }
    }

    /// `GetActive` / `ActiveChanged` of the ScreenSaver service; an
    /// unlock ends a run of failed locker starts.
    fn state_changed(&mut self, state: LockState) {
        if state == LockState::Unlocked { self.failures.unlocked(); }
        if let Some(saver) = &self.screensaver { saver.set_active(state == LockState::Locked); }
    }

    /// The current locker is on screen: it works, the failure count goes
    /// back to 0.
    fn locker_shown(&mut self) {
        if self.failures.count > 0 {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the locker is on screen after {} failed start(s)", self.failures.count);
        }
        self.failures.worked();
    }
}

/// The bus of logind: the system bus in release builds. Debug builds use
/// only `OPUSDM_LOCK_TEST_LOGIND_BUS` (a private bus with a fake logind,
/// for the sandbox) and never the system logind: no inhibitor is taken on
/// it and none of its signals is followed.
fn logind_bus() -> Option<Bus> {
    #[cfg(debug_assertions)]
    {
        match std::env::var("OPUSDM_LOCK_TEST_LOGIND_BUS") {
            Ok(address) if !address.is_empty() => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: debug build, logind from OPUSDM_LOCK_TEST_LOGIND_BUS ({address})");
                Some(Bus::Address(address))
            }
            _ => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: debug build without OPUSDM_LOCK_TEST_LOGIND_BUS: the system logind is never used, no lock before suspend");
                None
            }
        }
    }
    #[cfg(not(debug_assertions))]
    Some(Bus::System)
}

/// Start the thread that tells `opusdm-notify` to hold or release its
/// popups (`SetLocked` on `org.opusdm.Notifications1`), in order, on the
/// session bus. `None` (logged) when the thread cannot start.
fn start_notify_hold() -> Option<mpsc::Sender<NotifyMsg>> {
    let (tx, rx) = mpsc::channel::<NotifyMsg>();
    let spawned = std::thread::Builder::new().name("opusdm-lock-notify".into()).spawn(move || {
        let mut conn: Option<zbus::blocking::Connection> = None;
        let mut held = false;
        for msg in rx {
            let hold = match msg {
                NotifyMsg::Hold(hold) => hold,
                // A restarted opusdm-notify starts unheld: hold again.
                NotifyMsg::OwnerChanged if held => {
                    opusdm_ipc::err_log!(LOG_TAG, "lock: opusdm-notify has a new owner on the bus while locked: holding its popups again");
                    true
                }
                NotifyMsg::OwnerChanged => continue,
            };
            held = hold;
            if conn.is_none() {
                conn = match zbus::blocking::Connection::session() {
                    Ok(c) => Some(c),
                    Err(e) => {
                        opusdm_ipc::err_log!(LOG_TAG, "lock: no session bus, notification popups not {}: {e}", if hold { "held" } else { "released" });
                        continue;
                    }
                };
            }
            let Some(c) = &conn else { continue };
            let n = opusdm_ipc::notify::CONTROL_NAME;
            match c.call_method(Some(n), opusdm_ipc::notify::CONTROL_PATH, Some(opusdm_ipc::notify::CONTROL_IFACE), "SetLocked", &(hold,)) {
                Ok(_) => opusdm_ipc::err_log!(LOG_TAG, "lock: notification popups {}", if hold { "held (history only)" } else { "released" }),
                Err(e) => opusdm_ipc::err_log!(LOG_TAG, "lock: cannot {} the notification popups through {n}: {e}", if hold { "hold" } else { "release" }),
            }
        }
    });
    match spawned {
        Ok(_) => Some(tx),
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "lock: cannot start the notification hold thread: {e}");
            None
        }
    }
}

/// Watch the owner of `org.opusdm.Notifications1` on the session bus and
/// tell the hold thread when it changes to a new process (its own thread
/// and connection, for the whole run; ends with a log line when the bus
/// or the hold thread goes).
fn watch_notify_owner(tx: mpsc::Sender<NotifyMsg>) {
    let spawned = std::thread::Builder::new().name("opusdm-lock-notify-owner".into()).spawn(move || {
        let name = opusdm_ipc::notify::CONTROL_NAME;
        let stream = zbus::blocking::Connection::session()
            .map_err(|e| e.to_string())
            .and_then(|c| zbus::blocking::fdo::DBusProxy::new(&c).map_err(|e| e.to_string()).map(|p| (c, p)))
            .and_then(|(c, p)| p.receive_name_owner_changed_with_args(&[(0, name)]).map_err(|e| e.to_string()).map(|s| (c, s)));
        let (_conn, signals) = match stream {
            Ok(s) => s,
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: cannot watch {name} on the session bus ({e}); a restarted opusdm-notify is not held again while locked");
                return;
            }
        };
        for signal in signals {
            let new_owner = match signal.args() {
                Ok(args) => args.new_owner().is_some(),
                Err(e) => {
                    opusdm_ipc::err_log!(LOG_TAG, "lock: a NameOwnerChanged signal of {name} could not be read ({e}); skipped");
                    continue;
                }
            };
            if !new_owner { continue; }
            if tx.send(NotifyMsg::OwnerChanged).is_err() {
                opusdm_ipc::err_log!(LOG_TAG, "lock: the notification hold thread is gone; the watch of {name} ends");
                return;
            }
        }
        opusdm_ipc::err_log!(LOG_TAG, "lock: the watch of {name} ended");
    });
    if let Err(e) = spawned {
        opusdm_ipc::err_log!(LOG_TAG, "lock: cannot start the {} owner watch: {e}", opusdm_ipc::notify::CONTROL_NAME);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake `/proc/<pid>` with `comm` and the state `state`.
    fn fake_proc(root: &Path, pid: u32, comm: &str, state: &str) {
        let dir = root.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
        std::fs::write(dir.join("stat"), format!("{pid} ({comm}) {state} 1 2 3")).unwrap();
    }

    #[test]
    fn only_a_live_opusdm_lock_counts_as_a_locker() {
        let td = tempfile::tempdir().unwrap();
        fake_proc(td.path(), 10, "opusdm-lock", "S");
        fake_proc(td.path(), 11, "bash", "S");
        fake_proc(td.path(), 12, "opusdm-lock", "Z");
        assert!(is_locker_in(td.path(), 10));
        assert!(!is_locker_in(td.path(), 11), "a reused pid");
        assert!(!is_locker_in(td.path(), 12), "a zombie");
        assert!(!is_locker_in(td.path(), 13), "no such process");
        assert!(!is_locker_in(td.path(), 0));
    }

    #[test]
    fn the_pid_file_names_the_live_locker() {
        let td = tempfile::tempdir().unwrap();
        let proc_root = td.path().join("proc");
        fake_proc(&proc_root, 10, "opusdm-lock", "S");
        let file = td.path().join("opusdm-lock.pid");
        assert_eq!(live_locker_in(&file, &proc_root), None, "no file");
        std::fs::write(&file, "10\n").unwrap();
        assert_eq!(live_locker_in(&file, &proc_root), Some(10));
        std::fs::write(&file, "99").unwrap();
        assert_eq!(live_locker_in(&file, &proc_root), None, "stale");
        std::fs::write(&file, "garbage").unwrap();
        assert_eq!(live_locker_in(&file, &proc_root), None);
    }

    #[test]
    fn the_hub_never_asks_for_a_fake_authenticator() {
        let args = locker_args(Path::new("/run/x/hub.sock"));
        assert_eq!(&args[..2], &["--hub-sock".into(), std::ffi::OsString::from("/run/x/hub.sock")]);
        if std::env::var_os("OPUSDM_LOCK_TEST_ARGS").is_none() {
            assert_eq!(args.len(), 2);
        }
        assert!(cfg!(debug_assertions) || args.len() == 2, "release builds take no extra arguments");
    }

    #[test]
    fn a_locker_dying_at_start_counts_up_and_is_rate_limited() {
        let mut f = SpawnFailures::default();
        // The lock: the first locker starts.
        f.started();
        let (mut logged, mut starts) = (Vec::new(), Vec::new());
        for _ in 0..25 {
            // It dies at once: the next start is refused, then retried.
            f.refused_early();
            assert!(f.died_at_start, "died at start");
            let (n, log) = f.retry();
            if log { logged.push(n); }
            // The retry starts a locker: the count stays.
            if f.log_start() { starts.push(n); }
            f.started();
        }
        assert_eq!(f.count, 25, "never reset by a start that dies");
        assert_eq!(logged, vec![1, 2, 3, 10, 20]);
        assert_eq!(starts, logged, "the start line is rate-limited the same way");
        // It is shown at last: back to 0.
        f.worked();
        assert_eq!(f.count, 0);
    }

    #[test]
    fn a_locker_that_lived_past_the_gap_resets_the_count() {
        let mut f = SpawnFailures::default();
        f.started();
        f.refused_early();
        assert_eq!(f.retry(), (1, true));
        f.started();
        // This one lived: when it ends, its replacement starts at once (no
        // retry), so the count goes back to 0.
        f.started();
        assert_eq!(f.count, 0);
        assert!(f.log_start());
    }

    #[test]
    fn a_start_error_and_a_quick_relock_are_not_called_a_death_at_start() {
        let mut f = SpawnFailures::default();
        f.start_error();
        f.retry();
        assert!(!f.died_at_start, "the program could not run");
        let mut f = SpawnFailures::default();
        f.started();
        f.unlocked();
        f.refused_early();
        assert!(!f.died_at_start, "a lock right after an unlock");
        assert_eq!(f.count, 0);
    }
}
