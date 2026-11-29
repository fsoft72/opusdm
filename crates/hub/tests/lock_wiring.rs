//! Wiring of the screen lock through the real hub server (rule 5): the
//! `builtin-lock` function reaches the controller, the locker's messages on
//! the hub socket reach it (from the locker's pid only) and are acked, a
//! dead locker is restarted, and it all still works after several rounds.
//! The lock system is a fake that records the actions: no locker process,
//! no compositor, no X server.

use opusdm_hub::lock::{LockAction, LockSystem, Session};
use opusdm_hub::server::{spawn_server_with, HubCmd, LockSetup, ServerOptions};
use opusdm_ipc::frame::{recv, send};
use opusdm_ipc::lock::{HubReply, LockerMsg};
use opusdm_ipc::{ToHub, ToLister};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Records every action; every locker it "starts" has the pid of this test
/// process, so the test's own connections are the locker's.
struct Recorder {
    log: Arc<Mutex<Vec<LockAction>>>,
    /// The pid every started "locker" gets.
    pid: u32,
}

impl LockSystem for Recorder {
    /// Record the start; the pid is `self.pid`.
    fn spawn_locker(&mut self) -> Result<u32, String> {
        self.log.lock().unwrap().push(LockAction::SpawnLocker);
        Ok(self.pid)
    }

    /// Record `action`.
    fn perform(&mut self, action: &LockAction) {
        self.log.lock().unwrap().push(action.clone());
    }
}

/// Wait until `log` holds `n` entries of `action`.
fn wait_for(log: &Arc<Mutex<Vec<LockAction>>>, action: &LockAction, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let count = log.lock().unwrap().iter().filter(|a| *a == action).count();
        if count >= n { return; }
        assert!(Instant::now() < deadline, "{action:?} x{n} never came: {:?}", log.lock().unwrap());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Send one locker message on a new connection, as `opusdm-lock` does, and
/// read the ack.
fn locker_says(sock: &Path, msg: LockerMsg) {
    let mut s = UnixStream::connect(sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    send(&mut s, &ToHub::Locker(msg)).unwrap();
    assert_eq!(recv::<_, ToLister>(&mut s).unwrap(), Some(ToLister::Locker(HubReply::Ack)));
}

/// Ask the hub to run the lock function, as a global hotkey does.
fn press_lock(sock: &Path) {
    let mut s = UnixStream::connect(sock).unwrap();
    send(&mut s, &ToHub::RunFunctionHeadless { id: opusdm_ipc::bindings::LOCK_ID.into() }).unwrap();
}

#[test]
fn the_lock_is_wired_through_the_hub_and_keeps_working() {
    let td = tempfile::tempdir().unwrap();
    let sock = td.path().join("hub.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let opts = ServerOptions {
        initial_functions: Some(opusdm_ipc::bindings::default_desktop_functions()),
        lock: LockSetup::With(Session::Native, Box::new(Recorder { log: log.clone(), pid: std::process::id() })),
        ..ServerOptions::default()
    };
    let handle = spawn_server_with(listener, Box::new(|_p| {}), opts);
    let me = std::process::id();

    for round in 1..=3 {
        press_lock(&sock);
        wait_for(&log, &LockAction::EnterNative(Some(me)), round * 2 - 1);
        locker_says(&sock, LockerMsg::Shown);
        // The locker died: a new one, still locked.
        handle.cmd_tx.send(HubCmd::ChildExited(me)).unwrap();
        wait_for(&log, &LockAction::EnterNative(Some(me)), round * 2);
        locker_says(&sock, LockerMsg::Unlocked);
        wait_for(&log, &LockAction::ExitNative, round);
        wait_for(&log, &LockAction::ReleaseNotifications, round);
    }
    let log = log.lock().unwrap();
    assert_eq!(log.iter().filter(|a| **a == LockAction::SpawnLocker).count(), 6);
    assert_eq!(log.iter().filter(|a| **a == LockAction::HoldNotifications).count(), 3);
    assert_eq!(log.iter().filter(|a| **a == LockAction::EnterNative(None)).count(), 3, "black before each locker");
}

#[test]
fn an_unlocked_from_another_process_is_ignored() {
    let td = tempfile::tempdir().unwrap();
    let sock = td.path().join("hub.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    // The "locker" is some other pid: this test process is not it.
    let locker = std::process::id().wrapping_add(100_000);
    let opts = ServerOptions {
        initial_functions: Some(opusdm_ipc::bindings::default_desktop_functions()),
        lock: LockSetup::With(Session::Native, Box::new(Recorder { log: log.clone(), pid: locker })),
        ..ServerOptions::default()
    };
    let handle = spawn_server_with(listener, Box::new(|_p| {}), opts);
    press_lock(&sock);
    wait_for(&log, &LockAction::EnterNative(Some(locker)), 1);
    // Acked (so a stale sender stops), but it does not unlock.
    locker_says(&sock, LockerMsg::Unlocked);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!log.lock().unwrap().contains(&LockAction::ExitNative), "unlocked by a process that is not the locker: {:?}", log.lock().unwrap());
    // Still locked: the locker's death starts a new one.
    handle.cmd_tx.send(HubCmd::ChildExited(locker)).unwrap();
    wait_for(&log, &LockAction::SpawnLocker, 2);
}

#[test]
fn a_locker_message_with_the_lock_off_is_still_acked() {
    let td = tempfile::tempdir().unwrap();
    let sock = td.path().join("hub.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let _handle = spawn_server_with(listener, Box::new(|_p| {}), ServerOptions::default());
    // No controller: the message is logged and acked, never left hanging.
    locker_says(&sock, LockerMsg::Unlocked);
}
