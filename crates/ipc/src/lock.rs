//! Locker <-> hub messages of the screen lock, the single source for both
//! sides (`opusdm-lock` re-exports them from `opusdm_lock::proto`). They
//! travel on the hub socket inside the normal frames: the locker sends
//! `ToHub::Locker(LockerMsg)` on a connection of its own and the hub answers
//! `ToLister::Locker(HubReply::Ack)` once it has handled the message.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::PathBuf;

/// File name of the locker pid file in `$XDG_RUNTIME_DIR`.
pub const PID_FILE_NAME: &str = "opusdm-lock.pid";

/// Locker -> hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LockerMsg {
    /// Every locker window is on screen (X11: keyboard and pointer grabbed).
    Shown,
    /// A right password was typed; the locker exits after the ack.
    Unlocked,
}

/// Hub -> locker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HubReply {
    /// The hub has handled the last `LockerMsg`.
    Ack,
}

/// The locker pid file, `$XDG_RUNTIME_DIR/opusdm-lock.pid`; `None` when
/// `XDG_RUNTIME_DIR` is unset or empty.
pub fn pid_file() -> Option<PathBuf> {
    pid_file_in(std::env::var_os("XDG_RUNTIME_DIR"))
}

/// [`pid_file`] for a given `XDG_RUNTIME_DIR` value.
pub fn pid_file_in(runtime_dir: Option<OsString>) -> Option<PathBuf> {
    let dir = runtime_dir?;
    if dir.is_empty() { return None; }
    Some(PathBuf::from(dir).join(PID_FILE_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame;
    use crate::proto::{ToHub, ToLister};
    use std::io::Cursor;

    #[test]
    fn proto_round_trip() {
        let mut buf = Vec::new();
        frame::send(&mut buf, &ToHub::Locker(LockerMsg::Shown)).unwrap();
        frame::send(&mut buf, &ToHub::Locker(LockerMsg::Unlocked)).unwrap();
        frame::send(&mut buf, &ToLister::Locker(HubReply::Ack)).unwrap();
        let mut r = Cursor::new(buf);
        assert_eq!(frame::recv::<_, ToHub>(&mut r).unwrap(), Some(ToHub::Locker(LockerMsg::Shown)));
        assert_eq!(frame::recv::<_, ToHub>(&mut r).unwrap(), Some(ToHub::Locker(LockerMsg::Unlocked)));
        assert_eq!(frame::recv::<_, ToLister>(&mut r).unwrap(), Some(ToLister::Locker(HubReply::Ack)));
        assert_eq!(frame::recv::<_, ToLister>(&mut r).unwrap(), None);
    }

    #[test]
    fn the_wire_form_names_the_variants() {
        assert_eq!(serde_json_string(&ToHub::Locker(LockerMsg::Unlocked)), "{\"Locker\":\"Unlocked\"}");
        assert_eq!(serde_json_string(&ToLister::Locker(HubReply::Ack)), "{\"Locker\":\"Ack\"}");
    }

    /// The JSON body of one frame of `msg`.
    fn serde_json_string<T: Serialize>(msg: &T) -> String {
        let mut buf = Vec::new();
        frame::send(&mut buf, msg).unwrap();
        String::from_utf8(buf[4..].to_vec()).unwrap()
    }

    #[test]
    fn the_pid_file_is_in_the_runtime_dir() {
        assert_eq!(pid_file_in(Some("/run/user/42".into())), Some(PathBuf::from("/run/user/42/opusdm-lock.pid")));
        assert_eq!(pid_file_in(Some("".into())), None);
        assert_eq!(pid_file_in(None), None);
    }
}
