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
//! as the hub. Every event goes back through the [`EventSink`] into the
//! owner loop; a sink whose loop is gone drops the event (the hub is
//! exiting then).

use super::native::NativeLink;
use super::x11::{X11Cmd, X11Link};
use super::{EventSink, LockAction, LockEvent, LockSystem, Session, LOG_TAG};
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
            opusdm_ipc::err_log!(LOG_TAG, "lock: debug build, extra locker arguments from OPUSDM_LOCK_TEST_ARGS: {extra:?}");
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
    notify: Option<mpsc::Sender<bool>>,
    last_spawn: Option<Instant>,
}

impl RealSystem {
    /// A system for `session`, sending its events to `sink`; the locker
    /// talks to the hub on `hub_sock`.
    pub fn new(session: SessionLink, sink: EventSink, hub_sock: PathBuf) -> RealSystem {
        RealSystem { session, sink, hub_sock, notify: start_notify_hold(), last_spawn: None }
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

    /// End the stale locker `pid` of an older hub.
    fn stop(&self, pid: u32) {
        if !is_locker_process(pid) {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: the stale locker {pid} is already gone");
            return;
        }
        opusdm_ipc::err_log!(LOG_TAG, "lock: ending the stale locker of the previous hub (pid {pid}); a new one replaces it");
        let Ok(raw) = libc::pid_t::try_from(pid) else { return };
        // SAFETY: kill has no memory preconditions; `raw` was checked to be
        // a live opusdm-lock of this user just above.
        if unsafe { libc::kill(raw, libc::SIGTERM) } != 0 {
            opusdm_ipc::err_log!(LOG_TAG, "lock: cannot end the stale locker {pid}: {}", std::io::Error::last_os_error());
        }
    }

    /// Hold (`true`) or release the notification popups.
    fn notifications(&self, hold: bool) {
        let Some(tx) = &self.notify else {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the notification hold thread is not running; popups are {} anyway", if hold { "not held" } else { "not released" });
            return;
        };
        if tx.send(hold).is_err() {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the notification hold thread is gone");
        }
    }

    /// Run `action` on the native compositor link.
    fn native(link: &NativeLink, action: &LockAction) {
        match action {
            LockAction::EnterNative(pid) => link.enter(*pid),
            LockAction::ExitNative => link.exit(),
            LockAction::ResetInhibitors => link.reset_inhibitors(),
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
            // No compositor in X11: nothing to enter, exit or reset.
            LockAction::EnterNative(_) | LockAction::ExitNative | LockAction::ResetInhibitors => return,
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
                return Err(format!("the last locker started {} ms ago; waiting before the next", last.elapsed().as_millis()));
            }
        }
        self.last_spawn = Some(Instant::now());
        let child = Command::new(LOCKER_BIN).args(locker_args(&self.hub_sock)).spawn().map_err(|e| format!("cannot start {LOCKER_BIN}: {e}"))?;
        let pid = child.id();
        // The child is reaped by the hub's SIGCHLD handler (ChildExited).
        drop(child);
        opusdm_ipc::err_log!(LOG_TAG, "lock: started the locker (pid {pid})");
        Ok(pid)
    }

    /// Run `action`.
    fn perform(&mut self, action: &LockAction) {
        match action {
            LockAction::SpawnLocker => opusdm_ipc::err_log!(LOG_TAG, "lock: SpawnLocker reached perform (controller bug)"),
            LockAction::RetryLockerLater => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: the locker did not start, trying again in {} ms", RETRY_DELAY.as_millis());
                self.later(RETRY_DELAY, LockEvent::RetryLocker);
            }
            LockAction::WatchLocker(pid) => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: adopted the running locker (pid {pid})");
                self.watch(*pid);
            }
            LockAction::StopLocker(pid) => self.stop(*pid),
            LockAction::HoldNotifications => self.notifications(true),
            LockAction::ReleaseNotifications => self.notifications(false),
            LockAction::ReleaseSuspendInhibitor => opusdm_ipc::debug_log!(LOG_TAG, "lock: the lock is safe for a suspend (no logind inhibitor is held yet)"),
            _ => match &self.session {
                SessionLink::Native(link) => Self::native(link, action),
                SessionLink::X11(link) => Self::x11(link.as_ref(), action),
            },
        }
    }
}

/// Start the thread that tells `opusdm-notify` to hold or release its
/// popups (`SetLocked` on `org.opusdm.Notifications1`), in order, on the
/// session bus. `None` (logged) when the thread cannot start.
fn start_notify_hold() -> Option<mpsc::Sender<bool>> {
    let (tx, rx) = mpsc::channel::<bool>();
    let spawned = std::thread::Builder::new().name("opusdm-lock-notify".into()).spawn(move || {
        let mut conn: Option<zbus::blocking::Connection> = None;
        for hold in rx {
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
}
