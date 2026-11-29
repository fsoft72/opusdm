//! The native session side of the lock: the compositor's events for the
//! controller and the hub-only requests (`lock/enter`, `lock/exit`,
//! `idle/set`, `idle/inhibit`, `outputs/power`), all on the hub connection
//! of `opusdm_wayland::native::watch_hub` (the one that carries the global
//! hotkeys: the compositor takes these requests only from its hub).

use super::LockEvent;
use opusdm_wayland::native::HotkeyWatch;
use serde_json::{json, Value};

/// The controller event for a compositor event, `None` for the events that
/// are not about the lock (the window and desktop events of `watch`).
/// `lock locker-gone` is logged and gives nothing: the hub restarts its
/// locker when the process ends (SIGCHLD), and the compositor keeps the
/// outputs black meanwhile. `lock locked` reads the pid file for a stale
/// locker of an older hub.
pub fn event_from(message: &Value) -> Option<LockEvent> {
    let state = message.get("state").and_then(Value::as_str);
    match (message.get("event").and_then(Value::as_str)?, state) {
        ("idle", Some("dim")) => Some(LockEvent::IdleDim),
        ("idle", Some("lock")) => Some(LockEvent::IdleLock),
        ("idle", Some("active")) => Some(LockEvent::Active),
        ("lock", Some("shown")) => Some(LockEvent::CompositorShown),
        ("lock", Some("locked")) => Some(LockEvent::HubAdoptLocked { live_locker: super::locker::live_locker() }),
        ("lock", Some("locker-gone")) => {
            opusdm_ipc::err_log!(super::LOG_TAG, "lock: the compositor lost its locker; the outputs stay black until the hub has a new one");
            None
        }
        ("idle" | "lock", _) => {
            opusdm_ipc::err_log!(super::LOG_TAG, "lock: unknown compositor event {message}");
            None
        }
        _ => None,
    }
}

/// The hub connection to the compositor, for the lock requests. Without
/// it (the global hotkeys could not start) every request is logged as
/// lost.
pub struct NativeLink {
    watch: Option<HotkeyWatch>,
}

impl NativeLink {
    /// A link through `watch`; `None` is logged once here.
    pub fn new(watch: Option<HotkeyWatch>) -> NativeLink {
        if watch.is_none() {
            opusdm_ipc::err_log!(super::LOG_TAG, "lock: no hub connection to opusdm-compositor; lock/enter, idle and screen-off requests cannot be sent");
        }
        NativeLink { watch }
    }

    /// Send `method` with `data` on the hub connection (never blocks).
    fn request(&self, method: &str, data: Value) {
        let Some(watch) = &self.watch else {
            opusdm_ipc::err_log!(super::LOG_TAG, "lock: {method} not sent: no hub connection to opusdm-compositor");
            return;
        };
        if let Err(e) = watch.request(method, data) {
            opusdm_ipc::err_log!(super::LOG_TAG, "lock: {e}");
        }
    }

    /// `lock/enter`: black outputs, the input only to `pid`.
    pub fn enter(&self, pid: u32) {
        self.request("lock/enter", json!({ "pid": pid }));
    }

    /// `lock/exit`.
    pub fn exit(&self) {
        self.request("lock/exit", json!({}));
    }

    /// `idle/set`.
    pub fn set_idle(&self, dim_secs: u32, lock_secs: u32) {
        self.request("idle/set", json!({ "dim_secs": dim_secs, "lock_secs": lock_secs }));
    }

    /// `idle/inhibit {"count": 0}`: the hub has no D-Bus inhibitor yet.
    pub fn reset_inhibitors(&self) {
        self.request("idle/inhibit", json!({ "count": 0 }));
    }

    /// `outputs/power`.
    pub fn power(&self, on: bool) {
        self.request("outputs/power", json!({ "on": on }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compositor_events_become_lock_events() {
        assert_eq!(event_from(&json!({"event": "idle", "state": "dim"})), Some(LockEvent::IdleDim));
        assert_eq!(event_from(&json!({"event": "idle", "state": "lock"})), Some(LockEvent::IdleLock));
        assert_eq!(event_from(&json!({"event": "idle", "state": "active"})), Some(LockEvent::Active));
        assert_eq!(event_from(&json!({"event": "lock", "state": "shown"})), Some(LockEvent::CompositorShown));
        assert!(matches!(event_from(&json!({"event": "lock", "state": "locked"})), Some(LockEvent::HubAdoptLocked { .. })));
        assert_eq!(event_from(&json!({"event": "lock", "state": "locker-gone"})), None);
        assert_eq!(event_from(&json!({"event": "window-added", "window": {}})), None);
        assert_eq!(event_from(&json!({"event": "idle", "state": "sleepy"})), None);
    }
}
