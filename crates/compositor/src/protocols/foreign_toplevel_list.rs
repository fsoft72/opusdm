//! ext-foreign-toplevel-list-v1 (`ext_foreign_toplevel_list_v1`, version
//! 1): the read-only window list xdg-desktop-portal-wlr offers to the share
//! chooser (`Window: <title> (<identifier>)`), served with the Smithay
//! helper (`smithay::wayland::foreign_toplevel_list`).
//!
//! Every window the IPC lists (mapped, xdg or X11, on any desktop, shown,
//! minimized or hidden) has one open handle, with its title, app id and a
//! random identifier the IPC shows as `foreign_id` (`windows/list` and the
//! window events). `foreign_list_sync` brings the handles in line with the
//! windows: a listed window without an open handle gets one, a changed title
//! or app id is sent with `done`, a window that is no longer listed (unmapped
//! by a null buffer, unmapped in X, destroyed) has its handle closed. An xdg
//! window mapped again and an X11 window mapped again (a new `WindowId`) get
//! a new handle, so a new identifier: a closed handle is never reused. It
//! runs at the window lifecycle sites (map, title / app id, unmap, destroy)
//! and from `notify_watchers` (after every client dispatch, IPC request,
//! window-manager operation and frame).
//!
//! Ownership: the strong `ForeignToplevelHandle` of a window lives in its
//! `WindowInfo::foreign` (the `windows` table of `State`, owned by
//! `LoopData`, owned by the backend `run` for the whole run). Each client
//! handle object also keeps a strong clone in its user data (Smithay), so
//! dropping the `WindowInfo` alone does not close it: the handle is closed
//! with `remove_toplevel` when the window stops being listed, and
//! `ForeignToplevelList::open` keeps a weak copy of every handle given out,
//! so a window that left the table (destroyed, unmapped in X, gone with
//! Xwayland or dropped by `refresh`) has its handle closed by the sync that
//! follows its removal, without a close call at every removal site. Both
//! closing paths stop the image capture sessions of the window
//! (`stop_image_captures_of_window`): a capture names a window through its
//! handle, so a closed handle ends it. A client that destroys its handle object first
//! only drops its own resource (Smithay `destroyed`); the window keeps its
//! handle for the other clients. A client that dies has its objects
//! destroyed by wayland-server the same way.

use std::collections::HashMap;

use smithay::{
    reexports::wayland_server::{protocol::wl_surface::WlSurface, DisplayHandle, Resource},
    utils::IsAlive,
    wayland::foreign_toplevel_list::{ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState, ForeignToplevelWeakHandle},
};

use crate::state::{State, WindowInfo, LOG_TAG};
use crate::wm::WindowId;
use crate::xwayland::window_names;

/// The `ext_foreign_toplevel_list_v1` global (Smithay state) and the
/// handles given out and not closed yet.
#[derive(Debug)]
pub struct ForeignToplevelList {
    /// The Smithay state: the global, the bound lists, the handles to announce.
    state: ForeignToplevelListState,
    /// Weak copy of every handle given out and not closed, with its window:
    /// the safety net that closes the handle of a window gone from the table.
    open: Vec<(WindowId, ForeignToplevelWeakHandle)>,
}

impl ForeignToplevelList {
    /// Creates the `ext_foreign_toplevel_list_v1` global on `display`.
    pub fn new(display: &DisplayHandle) -> ForeignToplevelList {
        ForeignToplevelList { state: ForeignToplevelListState::new::<State>(display), open: Vec::new() }
    }
}

impl ForeignToplevelListHandler for State {
    /// The Smithay state of the global.
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevel_list.state
    }
}

smithay::delegate_foreign_toplevel_list!(State);

/// The identifier of the open handle of `info`; `None` when it has none or
/// its handle is closed.
fn _open_identifier(info: &WindowInfo) -> Option<String> {
    info.foreign.as_ref().filter(|h| !h.is_closed()).map(ForeignToplevelHandle::identifier)
}

impl State {
    /// The `foreign_id` of the window `id` (the identifier of its open
    /// ext-foreign-toplevel handle); `None` when the window is gone or not
    /// listed.
    pub fn foreign_id_of(&self, id: WindowId) -> Option<String> {
        self.window_by_id(id).and_then(|(_, info)| _open_identifier(info))
    }

    /// The window whose open ext-foreign-toplevel handle has `identifier`;
    /// `None` when no listed window has it (closed, or never given out).
    /// The image capture of a toplevel finds its window here.
    pub fn window_of_foreign_id(&self, identifier: &str) -> Option<WindowId> {
        self.windows.values().find(|info| _open_identifier(info).as_deref() == Some(identifier)).map(|info| info.id)
    }

    /// True when the window `wl` with the info `info` is listed by the IPC
    /// (`window_views`): in the stack, alive and mapped.
    fn _is_listed(&self, wl: &WlSurface, info: &WindowInfo) -> bool {
        self.stack.contains(&info.id) && wl.alive() && !self.unmapped.contains(&info.window)
    }

    /// Brings the ext-foreign-toplevel handles in line with the windows (see
    /// the module documentation): closes the handles of the windows not
    /// listed, gives one to every listed window without an open handle,
    /// sends a changed title / app id + `done`, and closes the handles of
    /// windows gone from the table.
    pub fn foreign_list_sync(&mut self) {
        let windows: Vec<(WlSurface, bool, String, String)> = self
            .windows
            .iter()
            .map(|(wl, info)| {
                let (app_id, title) = window_names(&info.window, wl);
                (wl.clone(), self._is_listed(wl, info), title, app_id)
            })
            .collect();
        for (wl, listed, title, app_id) in windows {
            self._foreign_list_window(&wl, listed, &title, &app_id);
        }
        self._foreign_list_close_gone();
        self.foreign_toplevel_list.state.cleanup_closed_handles();
    }

    /// The handle of the window `wl` (`listed` or not) with `title` and
    /// `app_id`: closed when it is not listed, created when it has no open
    /// one, else updated (`title` / `app_id` + `done` when one changed).
    fn _foreign_list_window(&mut self, wl: &WlSurface, listed: bool, title: &str, app_id: &str) {
        let Some(info) = self.windows.get_mut(wl) else {
            opusdm_ipc::err_log!(LOG_TAG, "foreign toplevel list: toplevel {} left the table during the sync", wl.id());
            return;
        };
        let id = info.id;
        if !listed {
            let Some(handle) = info.foreign.take() else { return };
            self.foreign_toplevel_list.state.remove_toplevel(&handle);
            opusdm_ipc::debug_log!(LOG_TAG, "foreign toplevel list: window {} not listed, handle {} closed", id.0, handle.identifier());
            // The window a capture of this handle named is gone for its client.
            self.stop_image_captures_of_window(id, &format!("window {} is no longer listed (handle {} closed)", id.0, handle.identifier()));
            return;
        }
        match info.foreign.as_ref().filter(|h| !h.is_closed()) {
            Some(handle) => _send_changes(handle, title, app_id),
            None => {
                let handle = self.foreign_toplevel_list.state.new_toplevel::<State>(title, app_id);
                opusdm_ipc::debug_log!(LOG_TAG, "foreign toplevel list: window {} listed as {}", id.0, handle.identifier());
                self.foreign_toplevel_list.open.push((id, handle.downgrade()));
                info.foreign = Some(handle);
            }
        }
    }

    /// Closes the handles given out whose window no longer holds them (the
    /// window left the table: destroyed or unmapped in X), and forgets the
    /// closed ones.
    fn _foreign_list_close_gone(&mut self) {
        let held: HashMap<WindowId, String> = self.windows.values().filter_map(|info| Some((info.id, _open_identifier(info)?))).collect();
        let open = std::mem::take(&mut self.foreign_toplevel_list.open);
        let mut kept = Vec::with_capacity(open.len());
        for (id, weak) in open {
            // Not a failure: no client object and no window holds the handle any
            // more (its window left the table while no list was bound), so its
            // Drop (Smithay) closed it. Traced, never silent.
            let Some(handle) = weak.upgrade() else {
                opusdm_ipc::debug_log!(LOG_TAG, "foreign toplevel list: handle of window {} dropped with its window, forgotten", id.0);
                self._stop_captures_of_gone_window(id, "handle dropped");
                continue;
            };
            // Closed by `_foreign_list_window` (the window is no longer listed): already traced there.
            if handle.is_closed() { continue; }
            if held.get(&id).is_some_and(|identifier| *identifier == handle.identifier()) {
                kept.push((id, weak));
                continue;
            }
            opusdm_ipc::debug_log!(LOG_TAG, "foreign toplevel list: window {} left the table, handle {} closed", id.0, handle.identifier());
            self.foreign_toplevel_list.state.remove_toplevel(&handle);
            self._stop_captures_of_gone_window(id, &format!("handle {} closed", handle.identifier()));
        }
        self.foreign_toplevel_list.open = kept;
    }

    /// Stops the image capture sessions of the window `id` when it is no
    /// longer in the table (`what` happened to its handle). A window still
    /// in the table keeps them: its sessions were made from the handle it
    /// holds now (an xdg window mapped again keeps its id; the sessions of
    /// its old handle stopped when that handle closed).
    fn _stop_captures_of_gone_window(&mut self, id: WindowId, what: &str) {
        if self.windows.values().any(|info| info.id == id) { return; }
        self.stop_image_captures_of_window(id, &format!("window {} is gone ({what})", id.0));
    }
}

/// Sends to `handle` the `title` and the `app_id` that differ from what it
/// holds, and `done` when one did.
fn _send_changes(handle: &ForeignToplevelHandle, title: &str, app_id: &str) {
    let mut changed = false;
    if handle.title() != title {
        handle.send_title(title);
        changed = true;
    }
    if handle.app_id() != app_id {
        handle.send_app_id(app_id);
        changed = true;
    }
    if changed {
        handle.send_done();
    }
}
