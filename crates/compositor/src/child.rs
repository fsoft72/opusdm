//! Environment and lifetime of the startup command started by the compositor.

use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

/// Environment changes for the children: `Some` sets a variable, `None` removes it.
///
/// Children see only this compositor: `DISPLAY` is the display of its own
/// XWayland (`x11_display`, `:N`) when that one runs, else it is removed (an
/// X11 app must fail, not open on the host desktop), and the
/// labwc / Wayfire variables are removed so the hub does not take their paths.
/// The OpusDM overrides of a live session are removed too: with
/// `OPUSDM_PICOM_BASE` a hub started here would rewrite the user's picom.conf
/// and signal the live picom, the socket overrides would point it at the live
/// hub, dock and applets. That list must stay the same as
/// `LIVE_SESSION_VARS` in `run-native.sh`. `OPUSDM_COMPOSITOR_SOCKET` is the
/// private IPC socket of this compositor (`ipc_socket`).
pub fn child_env(socket_name: &str, ipc_socket: &str, x11_display: Option<u32>) -> Vec<(&'static str, Option<String>)> {
    vec![
        ("WAYLAND_DISPLAY", Some(socket_name.to_string())),
        ("OPUSDM_COMPOSITOR_SOCKET", Some(ipc_socket.to_string())),
        ("XDG_SESSION_TYPE", Some("wayland".to_string())),
        ("DISPLAY", x11_display.map(|n| format!(":{n}"))),
        ("GDK_BACKEND", None),
        ("LABWC_PID", None),
        ("WAYFIRE_SOCKET", None),
        // Keep in sync with LIVE_SESSION_VARS in run-native.sh.
        ("OPUSDM_PICOM_BASE", None),
        ("OPUSDM_HUB_SOCK", None),
        ("OPUSDM_DOCK_SOCK", None),
        ("OPUSDM_APPLETS_SOCK", None),
        ("OPUSDM_LABWC_RC", None),
    ]
}

/// Starts `sh -c command` with the `child_env` changes applied (`DISPLAY`
/// from `x11_display`). With
/// `own_group` the child leads a new process group (its pid is the group
/// id), which everything it starts inherits, so `terminate_group` reaches
/// them all; without it the child stays in the compositor's group.
pub fn spawn_startup(command: &str, socket_name: &str, ipc_socket: &str, x11_display: Option<u32>, own_group: bool) -> std::io::Result<Child> {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(command);
    _apply_child_env(&mut cmd, socket_name, ipc_socket, x11_display);
    if own_group {
        cmd.process_group(0);
    }
    cmd.spawn()
}

/// Sends SIGTERM to every process of the process group `pgid` (the startup
/// command started with `own_group` and what it started). A group that is
/// already gone is not an error (`Ok(false)`); `Ok(true)` when the signal
/// was sent.
pub fn terminate_group(pgid: u32) -> Result<bool, String> {
    let id = i32::try_from(pgid).map_err(|_| format!("process group {pgid} is out of range"))?;
    if id <= 1 { return Err(format!("process group {pgid} refused: never signal init or every process")); }
    // SAFETY: kill(2) with a negative pid signals one process group; no memory involved.
    let rc = unsafe { libc::kill(-id, libc::SIGTERM) };
    if rc == 0 { return Ok(true); }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ESRCH) { return Ok(false); }
    Err(format!("SIGTERM to process group {pgid}: {err}"))
}

/// Applies the `child_env` changes to `cmd`, after any variable `cmd`
/// already sets (so a test can give it a parent environment of its own).
fn _apply_child_env(cmd: &mut Command, socket_name: &str, ipc_socket: &str, x11_display: Option<u32>) {
    for (key, value) in child_env(socket_name, ipc_socket, x11_display) {
        match value {
            Some(v) => cmd.env(key, v),
            None => cmd.env_remove(key),
        };
    }
}

/// Sends SIGTERM to the startup process group (see `spawn_startup` with
/// `own_group`) when dropped: on the normal return of the backend and on
/// the unwinding of a panic alike. Owned by the backend's `run` from the
/// start of the startup command to its end.
#[derive(Debug)]
pub struct GroupTerminator {
    /// The process group to end (the startup pid); `None` when no startup
    /// command was started.
    pgid: Option<u32>,
}

impl GroupTerminator {
    /// A guard that ends the process group `pgid` (`None`: nothing to end) when dropped.
    pub fn new(pgid: Option<u32>) -> GroupTerminator {
        GroupTerminator { pgid }
    }
}

impl Drop for GroupTerminator {
    /// SIGTERM to the group, logged either way (`end_startup_group`).
    fn drop(&mut self) {
        end_startup_group(self.pgid);
    }
}

/// SIGTERM to the startup process group `pgid`, so the hub and what it
/// started end with the compositor; logged either way (`None`: no startup
/// command, a debug line).
pub fn end_startup_group(pgid: Option<u32>) {
    let Some(pgid) = pgid else {
        opusdm_ipc::debug_log!("opusdm-compositor", "exit: no startup command was started, no child to end");
        return;
    };
    match terminate_group(pgid) {
        Ok(true) => opusdm_ipc::debug_log!("opusdm-compositor", "exit: SIGTERM sent to the startup process group {pgid}"),
        Ok(false) => opusdm_ipc::debug_log!("opusdm-compositor", "exit: the startup process group {pgid} is already gone"),
        Err(e) => opusdm_ipc::err_log!("opusdm-compositor", "exit: {e}"),
    }
}

/// Non-blocking check of the startup child: when it has exited, logs the
/// status and clears the slot; a failed check is logged and clears it too.
pub fn reap(child: &mut Option<Child>) {
    let Some(c) = child.as_mut() else { return };
    match c.try_wait() {
        Ok(None) => {}
        Ok(Some(status)) => {
            opusdm_ipc::err_log!("opusdm-compositor", "startup command exited: {status}");
            *child = None;
        }
        Err(e) => {
            opusdm_ipc::err_log!("opusdm-compositor", "startup command wait failed: {e}");
            *child = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn children_see_only_this_compositor() {
        let env = child_env("wayland-3", "/run/user/1/opusdm-compositor-wayland-3.sock", None);
        assert!(env.contains(&("WAYLAND_DISPLAY", Some("wayland-3".into()))));
        assert!(env.contains(&("OPUSDM_COMPOSITOR_SOCKET", Some("/run/user/1/opusdm-compositor-wayland-3.sock".into()))));
        assert!(env.contains(&("XDG_SESSION_TYPE", Some("wayland".into()))));
        let live_session = ["OPUSDM_PICOM_BASE", "OPUSDM_HUB_SOCK", "OPUSDM_DOCK_SOCK", "OPUSDM_APPLETS_SOCK", "OPUSDM_LABWC_RC"];
        for gone in ["DISPLAY", "GDK_BACKEND", "LABWC_PID", "WAYFIRE_SOCKET"].into_iter().chain(live_session) {
            assert!(env.contains(&(gone, None)), "{gone} must be removed");
        }
    }

    #[test]
    fn children_get_the_display_of_this_compositors_xwayland() {
        let env = child_env("wayland-3", "/x.sock", Some(7));
        assert!(env.contains(&("DISPLAY", Some(":7".into()))));
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("test \"$DISPLAY\" = :7");
        cmd.env("DISPLAY", ":0");
        _apply_child_env(&mut cmd, "wayland-9", "/tmp/ipc-9.sock", Some(7));
        let status = cmd.status().unwrap();
        assert!(status.success(), "the child did not get the XWayland display: {status}");
    }

    #[test]
    fn the_live_session_list_matches_run_native_sh() {
        let script = include_str!("../../../run-native.sh");
        let line = script.lines().find_map(|l| l.strip_prefix("LIVE_SESSION_VARS=(")).unwrap();
        let script_vars: Vec<&str> = line.trim_end_matches(')').split_whitespace().collect();
        let env = child_env("wayland-3", "/x.sock", None);
        let removed: Vec<&str> = env.iter().filter(|(k, v)| v.is_none() && k.starts_with("OPUSDM_")).map(|(k, _)| *k).collect();
        assert_eq!(removed, script_vars);
    }

    /// Shell test run by the children below: exit 0 only when the child
    /// sees this compositor and nothing of the host session.
    const CHECK_ENV: &str = "test -z \"${DISPLAY+set}\" && test -z \"${OPUSDM_PICOM_BASE+set}\" \
        && test -z \"${OPUSDM_HUB_SOCK+set}\" && test \"$WAYLAND_DISPLAY\" = wayland-9 \
        && test \"$XDG_SESSION_TYPE\" = wayland && test \"$OPUSDM_COMPOSITOR_SOCKET\" = /tmp/ipc-9.sock";

    #[test]
    fn a_child_does_not_inherit_the_host_display_or_the_live_overrides() {
        // The parent environment is given to this child only: the tests run
        // in parallel and must not change the process environment.
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(CHECK_ENV);
        cmd.env("DISPLAY", ":99").env("OPUSDM_PICOM_BASE", "/opt/opusdm/config/picom.conf");
        cmd.env("OPUSDM_HUB_SOCK", "/tmp/live-hub.sock");
        _apply_child_env(&mut cmd, "wayland-9", "/tmp/ipc-9.sock", None);
        let status = cmd.status().unwrap();
        assert!(status.success(), "the child saw the host session: {status}");
    }

    #[test]
    fn spawn_startup_applies_the_child_environment() {
        let status = spawn_startup(CHECK_ENV, "wayland-9", "/tmp/ipc-9.sock", None, false).unwrap().wait().unwrap();
        assert!(status.success(), "the startup command saw the host session: {status}");
    }

    #[test]
    fn reap_clears_the_slot_once_the_child_has_exited() {
        let mut child = Some(spawn_startup("exit 3", "wayland-9", "/tmp/ipc-9.sock", None, false).unwrap());
        for _ in 0..200 {
            reap(&mut child);
            if child.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("child was never reaped");
    }

    #[test]
    fn terminate_group_reaches_the_grandchildren_of_a_startup_in_its_own_group() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("grandchild.pid");
        let script = format!("sleep 30 & echo $! > {}; wait", marker.display());
        let mut child = spawn_startup(&script, "wayland-9", "/tmp/ipc-9.sock", None, true).unwrap();
        let pgid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let grandchild: i32 = std::fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
        assert_eq!(terminate_group(pgid), Ok(true));
        child.wait().unwrap();
        let mut gone = false;
        for _ in 0..200 {
            // SAFETY: signal 0 only checks that the pid exists.
            if unsafe { libc::kill(grandchild, 0) } != 0 {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(gone, "the grandchild {grandchild} got SIGTERM with its group");
        assert_eq!(terminate_group(pgid), Ok(false), "a group that is gone is not an error");
    }

    /// Starts a startup command in its own group that starts a long
    /// `sleep`; returns the child, its group id and the sleep's pid.
    fn group_with_grandchild(dir: &std::path::Path) -> (Child, u32, i32) {
        let marker = dir.join("grandchild.pid");
        let script = format!("sleep 30 & echo $! > {}; wait", marker.display());
        let child = spawn_startup(&script, "wayland-9", "/tmp/ipc-9.sock", None, true).unwrap();
        let pgid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let grandchild: i32 = std::fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
        (child, pgid, grandchild)
    }

    /// True once `pid` no longer exists (waits at most 2 s).
    fn gone(pid: i32) -> bool {
        for _ in 0..200 {
            // SAFETY: signal 0 only checks that the pid exists.
            if unsafe { libc::kill(pid, 0) } != 0 { return true; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn the_group_terminator_ends_the_group_when_a_panic_unwinds() {
        let dir = tempfile::tempdir().unwrap();
        let (mut child, pgid, grandchild) = group_with_grandchild(dir.path());
        let unwound = std::panic::catch_unwind(|| {
            let _guard = GroupTerminator::new(Some(pgid));
            panic!("a panic in the event loop");
        });
        assert!(unwound.is_err());
        child.wait().unwrap();
        assert!(gone(grandchild), "the grandchild {grandchild} got SIGTERM while the panic unwound");
    }

    #[test]
    fn the_group_terminator_ends_the_group_on_a_normal_drop_and_copes_with_none() {
        let dir = tempfile::tempdir().unwrap();
        let (mut child, pgid, grandchild) = group_with_grandchild(dir.path());
        drop(GroupTerminator::new(Some(pgid)));
        child.wait().unwrap();
        assert!(gone(grandchild));
        drop(GroupTerminator::new(None));
    }

    #[test]
    fn terminate_group_refuses_init_and_every_process() {
        assert!(terminate_group(0).is_err());
        assert!(terminate_group(1).is_err());
    }
}
