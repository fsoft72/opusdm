//! Applies the saved screen layout (`screens.json`) when the hub starts and
//! whenever a monitor is plugged in or removed. The X server tells us through
//! RandR. Under opusdm-compositor nothing runs here: the compositor applies
//! `screens.json` itself. On any other Wayland session OpusDM cannot set the
//! monitors (logged once). The decision is
//! `opusdm_screen::reapply::reapply_if_changed`.

use std::time::Duration;

use opusdm_screen::backend::{ScreenBackend, XrandrBackend};
use opusdm_screen::reapply::reapply_if_changed;
use opusdm_screen::store;
use x11rb::connection::Connection;
use x11rb::protocol::randr::{ConnectionExt as _, NotifyMask};
use x11rb::protocol::Event;

/// Quiet time after the last RandR event before the monitors are read: a
/// plug sends several events and the outputs need a moment to settle.
const SETTLE_MS: u64 = 500;

/// Start the thread that keeps the saved screen layout applied. A failure is
/// logged and never stops the hub.
pub(crate) fn start() {
    if opusdm_hub::global_keys_wl::under_native() {
        opusdm_ipc::debug_log!("opusdm-hub", "the native compositor applies screens.json itself");
        return;
    }
    if opusdm_ipc::session::is_wayland() {
        opusdm_ipc::err_log!("opusdm-hub", "screen layouts on Wayland need the OpusDM native session: screens.json is not applied here");
        return;
    }
    if !opusdm_ipc::session::is_x11() { return; }
    let spawned = std::thread::Builder::new().name("screen-hotplug".to_string()).spawn(|| {
        if let Err(e) = run() {
            opusdm_ipc::err_log!("opusdm-hub", "screen hot plug stopped: {e}");
        }
    });
    if let Err(e) = spawned {
        opusdm_ipc::err_log!("opusdm-hub", "cannot start the screen hot plug thread: {e}");
    }
}

/// Apply the profile now, then once per burst of RandR events.
fn run() -> Result<(), String> {
    let opusdm_x11::Session { conn, root, .. } = opusdm_x11::connect().map_err(|e| format!("cannot connect to X: {e}"))?;
    conn.randr_select_input(root, NotifyMask::SCREEN_CHANGE)
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| format!("no RandR events: {e}"))?;
    let backend = XrandrBackend::new();
    let path = store::profiles_path();
    let mut last_key = None;
    reapply(&backend, &mut last_key, &path);
    loop {
        let event = conn.wait_for_event().map_err(|e| e.to_string())?;
        if !matches!(event, Event::RandrScreenChangeNotify(_)) { continue; }
        // Wait until no event has come for a while.
        loop {
            std::thread::sleep(Duration::from_millis(SETTLE_MS));
            let mut more = false;
            while conn.poll_for_event().map_err(|e| e.to_string())?.is_some() {
                more = true;
            }
            if !more { break; }
        }
        reapply(&backend, &mut last_key, &path);
    }
}

/// One look at the monitors; a problem is logged.
fn reapply(backend: &impl ScreenBackend, last_key: &mut Option<Vec<String>>, path: &std::path::Path) {
    match reapply_if_changed(backend, last_key, path) {
        Ok(true) => opusdm_ipc::debug_log!("opusdm-hub", "applied the saved screen layout"),
        Ok(false) => {}
        Err(e) => opusdm_ipc::err_log!("opusdm-hub", "screen layout: {e}"),
    }
}
