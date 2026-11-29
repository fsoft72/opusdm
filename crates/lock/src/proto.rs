//! Locker <-> hub messages. Each one is a JSON body in one
//! `opusdm_ipc::frame` frame (4-byte big-endian length, then the bytes), the
//! framing of the hub socket. The hub side (screen lock task 6) uses or
//! re-exports these types.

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
    _pid_file_in(std::env::var_os("XDG_RUNTIME_DIR"))
}

/// [`pid_file`] for a given `XDG_RUNTIME_DIR` value.
fn _pid_file_in(runtime_dir: Option<OsString>) -> Option<PathBuf> {
    let dir = runtime_dir?;
    if dir.is_empty() { return None; }
    Some(PathBuf::from(dir).join(PID_FILE_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;
    use opusdm_ipc::frame;
    use std::io::Cursor;

    #[test]
    fn proto_round_trip() {
        let mut buf = Vec::new();
        frame::send(&mut buf, &LockerMsg::Shown).unwrap();
        frame::send(&mut buf, &LockerMsg::Unlocked).unwrap();
        frame::send(&mut buf, &HubReply::Ack).unwrap();
        let mut r = Cursor::new(buf);
        assert_eq!(frame::recv::<_, LockerMsg>(&mut r).unwrap(), Some(LockerMsg::Shown));
        assert_eq!(frame::recv::<_, LockerMsg>(&mut r).unwrap(), Some(LockerMsg::Unlocked));
        assert_eq!(frame::recv::<_, HubReply>(&mut r).unwrap(), Some(HubReply::Ack));
        assert_eq!(frame::recv::<_, HubReply>(&mut r).unwrap(), None);
    }

    #[test]
    fn the_wire_form_is_the_variant_name() {
        assert_eq!(serde_json_string(&LockerMsg::Unlocked), "\"Unlocked\"");
        assert_eq!(serde_json_string(&HubReply::Ack), "\"Ack\"");
    }

    /// The JSON body of one frame of `msg`.
    fn serde_json_string<T: Serialize>(msg: &T) -> String {
        let mut buf = Vec::new();
        frame::send(&mut buf, msg).unwrap();
        String::from_utf8(buf[4..].to_vec()).unwrap()
    }

    #[test]
    fn the_pid_file_is_in_the_runtime_dir() {
        assert_eq!(
            _pid_file_in(Some("/run/user/42".into())),
            Some(PathBuf::from("/run/user/42/opusdm-lock.pid"))
        );
        assert_eq!(_pid_file_in(Some("".into())), None);
        assert_eq!(_pid_file_in(None), None);
    }
}
