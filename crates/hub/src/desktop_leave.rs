//! Tell the server about a virtual desktop switch, so the Listers lose SOURCE,
//! DEST and lock, except the ones shown on all desktops.

use std::collections::BTreeSet;
use std::sync::mpsc::Sender;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, Window};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use crate::server::HubCmd;

/// The processes, out of the `(pid, desktop)` pairs of `windows`, whose Lister
/// loses its role on a switch: all those with no window on all desktops.
/// Sorted, without repeats.
pub fn pids_to_clear(windows: &[(u32, u32)]) -> Vec<u32> {
    let sticky: BTreeSet<u32> = windows.iter().filter(|(_, d)| *d == opusdm_x11::ALL_DESKTOPS).map(|(pid, _)| *pid).collect();
    let cleared: BTreeSet<u32> = windows.iter().map(|(pid, _)| *pid).filter(|pid| !sticky.contains(pid)).collect();
    cleared.into_iter().collect()
}

/// Start watching the virtual desktop, on the native compositor or on X11.
/// Other Wayland compositors do not tell where a window is: nothing is started.
/// The thread lives as long as the hub; a failure is logged and never stops it.
pub fn start(cmd_tx: Sender<HubCmd>) {
    if opusdm_wayland::native::under_native() { return start_native(cmd_tx); }
    if !opusdm_ipc::session::is_x11() { return; }
    let spawned = std::thread::Builder::new().name("desktop-leave".to_string()).spawn(move || {
        if let Err(e) = run_x11(&cmd_tx) {
            opusdm_ipc::err_log!("opusdm-hub", "desktop leave watch stopped: {e}");
        }
    });
    if let Err(e) = spawned {
        opusdm_ipc::err_log!("opusdm-hub", "cannot start the desktop leave thread: {e}");
    }
}

/// Report the switch to the desktop `current`, also with no process to clear:
/// the server must know that the focus moving now is not the user's choice.
fn report(cmd_tx: &Sender<HubCmd>, current: u32, windows: &[(u32, u32)]) {
    let cleared = pids_to_clear(windows);
    opusdm_ipc::debug_log!("opusdm-hub", "desktop {current} shown, processes cleared: {cleared:?}");
    crate::channels::send_or_log(cmd_tx, HubCmd::DesktopSwitched(cleared), "hub command");
}

/// [`start`] on opusdm-compositor.
fn start_native(cmd_tx: Sender<HubCmd>) {
    let mut last = None;
    let watched = opusdm_wayland::native::watch(move |state| {
        // The first state only tells where we start from.
        let switched = last.replace(state.current).is_some_and(|c| c != state.current);
        if !switched { return; }
        let windows: Vec<(u32, u32)> = state.windows.iter().filter_map(|w| Some((w.pid?, w.desktop))).collect();
        report(&cmd_tx, state.current, &windows);
    });
    if let Err(e) = watched {
        opusdm_ipc::err_log!("opusdm-hub", "cannot watch the desktops of the compositor: {e}");
    }
}

/// The atoms the X11 thread needs, interned once.
struct Atoms {
    client_list: u32,
    current_desktop: u32,
    wm_desktop: u32,
    wm_pid: u32,
}

/// Follow `_NET_CURRENT_DESKTOP` on the root window.
fn run_x11(cmd_tx: &Sender<HubCmd>) -> Result<(), opusdm_x11::X11Error> {
    let opusdm_x11::Session { conn, root, .. } = opusdm_x11::connect()?;
    let atoms = Atoms {
        client_list: conn.intern_atom(false, b"_NET_CLIENT_LIST")?.reply()?.atom,
        current_desktop: conn.intern_atom(false, b"_NET_CURRENT_DESKTOP")?.reply()?.atom,
        wm_desktop: conn.intern_atom(false, b"_NET_WM_DESKTOP")?.reply()?.atom,
        wm_pid: conn.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom,
    };
    let aux = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    conn.change_window_attributes(root, &aux)?.check()?;
    let mut last = cardinal(&conn, root, atoms.current_desktop)?;
    loop {
        let Event::PropertyNotify(e) = conn.wait_for_event()? else { continue };
        if e.atom != atoms.current_desktop { continue; }
        let Some(current) = cardinal(&conn, root, atoms.current_desktop)? else { continue };
        // The window manager may rewrite the same value: not a switch.
        if last.replace(current) == Some(current) { continue; }
        report(cmd_tx, current, &windows(&conn, root, &atoms)?);
    }
}

/// `(pid, desktop)` of every managed window that tells both.
fn windows(conn: &RustConnection, root: Window, atoms: &Atoms) -> Result<Vec<(u32, u32)>, opusdm_x11::X11Error> {
    let reply = conn.get_property(false, root, atoms.client_list, AtomEnum::WINDOW, 0, u32::MAX)?.reply()?;
    let clients: Vec<Window> = reply.value32().map(|v| v.collect()).unwrap_or_default();
    let mut found = Vec::new();
    for window in clients {
        let pid = cardinal(conn, window, atoms.wm_pid)?;
        let desktop = cardinal(conn, window, atoms.wm_desktop)?;
        if let (Some(pid), Some(desktop)) = (pid, desktop) {
            found.push((pid, desktop));
        }
    }
    Ok(found)
}

/// The first value of the CARDINAL property `atom` of `window`; `None` when
/// the property or the window is gone.
fn cardinal(conn: &RustConnection, window: Window, atom: u32) -> Result<Option<u32>, opusdm_x11::X11Error> {
    let Some(reply) = opusdm_x11::gone(conn.get_property(false, window, atom, AtomEnum::CARDINAL, 0, 1)?.reply())? else { return Ok(None) };
    Ok(reply.value32().and_then(|mut v| v.next()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_process_is_cleared_except_those_on_all_desktops() {
        let windows = [(10, 0), (11, 1), (12, opusdm_x11::ALL_DESKTOPS), (13, 2)];
        assert_eq!(pids_to_clear(&windows), vec![10, 11, 13]);
    }

    #[test]
    fn one_window_on_all_desktops_keeps_the_whole_process() {
        assert!(pids_to_clear(&[(10, 0), (10, opusdm_x11::ALL_DESKTOPS), (10, 0)]).is_empty());
    }
}
