//! Window management: stable window ids, virtual desktops and minimize.
//!
//! `State::windows` owns the `Window` of every toplevel for its whole life;
//! the space holds only the shown ones (a buffer, not minimized, on the
//! current desktop), in the order of `State::stack`. Every operation changes
//! the table first and then calls `sync_space`, which puts the space and the
//! keyboard focus in line with it.

pub mod actions;
pub mod desktops;
pub mod settings;

use std::time::Duration;

use std::collections::HashMap;

use smithay::{
    desktop::{find_popup_root_surface, PopupManager, Window},
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{protocol::wl_surface::WlSurface, Resource},
    },
    utils::{IsAlive, SERIAL_COUNTER},
};

use crate::decor::geometry::{client_rect, insets};
use crate::geometry::Rect;
use crate::grabs::ResizeTrack;
use crate::ipc::protocol::WindowView;
use crate::opacity::{window_opacity, OPACITY_OVERRIDE_RANGE};
use crate::state::{has_buffer, State, WindowInfo, LOG_TAG};
use crate::xwayland::{configure_x11, is_override_redirect, set_x11_hidden, window_activated, window_names, window_wl};
use desktops::Desktops;

/// Pace of the frame callbacks of the hidden windows that have a buffer
/// (minimized or on another desktop): slow, but their clients never stall.
pub const HIDDEN_FRAME_INTERVAL: Duration = Duration::from_secs(1);

/// Stable id of a toplevel: ids start at 1 and are never reused in a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowId(pub u32);

impl State {
    /// A new window id (the first is 1).
    pub fn new_window_id(&mut self) -> WindowId {
        let id = WindowId(self.next_window_id);
        self.next_window_id = self.next_window_id.saturating_add(1);
        id
    }

    /// The `wl_surface` and the info of the window `id`, if it exists.
    pub fn window_by_id(&self, id: WindowId) -> Option<(&WlSurface, &WindowInfo)> {
        self.windows.iter().find(|(_, info)| info.id == id)
    }

    /// True when the window has a buffer, is not minimized and is on the
    /// current desktop: it belongs in the space.
    pub fn is_shown(info: &WindowInfo, desktops: &Desktops) -> bool {
        !info.minimized && info.desktop == desktops.current() && has_buffer(&info.window)
    }

    /// True when the window `info` belongs in the space: it is shown
    /// (`is_shown`), or it is a locker window with a buffer while locked.
    fn _belongs_in_space(&self, info: &WindowInfo) -> bool {
        Self::is_shown(info, &self.desktops) || (self.is_locker_info(info) && has_buffer(&info.window))
    }

    /// Re-maps exactly the shown windows, in `stack` order, and unmaps the
    /// rest (a hidden window keeps its position and loses its popups and the
    /// `Activated` state). When the window with the keyboard (or the root of
    /// the popup with it) is no longer shown, or nothing has the keyboard,
    /// the topmost shown window gets it; an exclusive keyboard layer keeps it.
    /// Override-redirect X11 windows (menus, not in the table) stay where
    /// they are, on top.
    /// While locked the locker windows are shown on every desktop, even
    /// minimized (`_belongs_in_space`).
    pub fn sync_space(&mut self) {
        let in_space: Vec<Window> = self.space.elements().filter(|w| !is_override_redirect(w)).cloned().collect();
        for window in in_space {
            let shown = self._info_of(&window).is_some_and(|i| self._belongs_in_space(i));
            if !shown {
                self._hide(&window);
            }
        }
        for id in self.stack.clone() {
            let Some((wl, info)) = self.window_by_id(id) else {
                opusdm_ipc::err_log!(LOG_TAG, "sync space: window {} is in the stack but not in the table", id.0);
                continue;
            };
            if !self._belongs_in_space(info) || self.unmapped.contains(&info.window) { continue; }
            let wl = wl.clone();
            let window = info.window.clone();
            let loc = match self.space.element_location(&window) {
                Some(p) => (p.x, p.y),
                None => {
                    // Commits of a hidden window do not refresh its cached bounding box (`commit` only
                    // does it for the windows of the space): refresh it before it is shown again.
                    window.on_commit();
                    set_x11_hidden(&window, false);
                    self._show_position(&wl)
                }
            };
            // In stack order: each `map_element` puts the window on top.
            self.space.map_element(window, loc, false);
        }
        self.raise_override_redirect();
        self._refocus_if_hidden();
    }

    /// Activates the window `id`: shows its desktop, clears its minimized
    /// state, raises it to the top of the stack and gives it the keyboard.
    /// It leaves show-desktop mode without restoring the other windows.
    /// A window without a buffer yet is only raised (it maps on top).
    /// While locked only a locker window is activated (it gets the
    /// keyboard, nothing else changes); any other is refused (every caller
    /// logs the error: xdg-activation, foreign-toplevel,
    /// `_NET_ACTIVE_WINDOW`, IPC `window/activate`).
    pub fn activate_window(&mut self, id: WindowId) -> Result<(), String> {
        if self.locked() {
            let locker = self.window_by_id(id).filter(|(_, info)| self.is_locker_info(info)).map(|(_, info)| info.window.clone());
            let Some(window) = locker else { return Err(format!("activate: window {} refused, the session is locked", id.0)) };
            self.lock_focus_window(Some(window));
            return Ok(());
        }
        let info = self._info_by_id_mut(id).ok_or_else(|| format!("activate: unknown window {}", id.0))?;
        info.minimized = false;
        let desktop = info.desktop;
        let window = info.window.clone();
        let switched = desktop != self.desktops.current();
        if !self.desktops.switch_to(desktop) {
            return Err(format!("activate: window {} is on desktop {desktop}, out of range", id.0));
        }
        self.leave_show_desktop("a window was activated");
        self._raise_id(id);
        self.sync_space();
        if self.space.element_location(&window).is_some() {
            self.focus_window(Some(window.clone()));
            // Under an exclusive layer `focus_window` only raises the window: make it the active one.
            if self.exclusive_layer.is_some() {
                self._set_active_under_layer(&window, "activate");
            }
        } else if switched {
            self._focus_desktop_top();
        }
        opusdm_ipc::debug_log!(LOG_TAG, "window {} activated on desktop {desktop}", id.0);
        self.notify_watchers();
        Ok(())
    }

    /// Minimizes (or unminimizes, without focusing it) the window `id`; an
    /// unminimize leaves show-desktop mode without restoring the others.
    pub fn set_minimized(&mut self, id: WindowId, minimized: bool) -> Result<(), String> {
        let info = self._info_by_id_mut(id).ok_or_else(|| format!("minimize: unknown window {}", id.0))?;
        info.minimized = minimized;
        opusdm_ipc::debug_log!(LOG_TAG, "window {} minimized: {minimized}", id.0);
        if !minimized {
            self.leave_show_desktop("a window was restored");
        }
        self.sync_space();
        self.notify_watchers();
        Ok(())
    }

    /// Moves the window `id` to the desktop `desktop` (0-based).
    pub fn move_to_desktop(&mut self, id: WindowId, desktop: u32) -> Result<(), String> {
        let count = self.desktops.count();
        if desktop >= count {
            return Err(format!("move to desktop: desktop {desktop} is out of range (count {count})"));
        }
        let info = self._info_by_id_mut(id).ok_or_else(|| format!("move to desktop: unknown window {}", id.0))?;
        info.desktop = desktop;
        opusdm_ipc::debug_log!(LOG_TAG, "window {} moved to desktop {desktop}", id.0);
        self.sync_space();
        self.notify_watchers();
        Ok(())
    }

    /// Shows the desktop `index` (0-based).
    /// The topmost shown window of the new desktop gets the keyboard and
    /// becomes the active window (`_focus_desktop_top`) and show-desktop
    /// mode ends without restoring; a switch to the current desktop changes
    /// nothing.
    pub fn switch_desktop(&mut self, index: u32) -> Result<(), String> {
        let switched = index != self.desktops.current();
        if !self.desktops.switch_to(index) {
            return Err(format!("switch desktop: desktop {index} is out of range (count {})", self.desktops.count()));
        }
        opusdm_ipc::debug_log!(LOG_TAG, "switched to desktop {index}");
        if switched {
            self.leave_show_desktop("the desktop changed");
        }
        self.sync_space();
        if switched {
            self._focus_desktop_top();
        }
        self.notify_watchers();
        Ok(())
    }

    /// After a desktop switch, as Openbox does on X11: the topmost shown
    /// window gets the keyboard and becomes the active window. While an
    /// exclusive keyboard layer is mapped it only becomes the active window
    /// (the layer keeps the keyboard). Nothing when no window is shown.
    fn _focus_desktop_top(&mut self) {
        let Some(top) = self.space.elements().rev().find(|w| !is_override_redirect(w)).cloned() else {
            opusdm_ipc::debug_log!(LOG_TAG, "desktop switch: no window shown, focus unchanged");
            return;
        };
        if self.exclusive_layer.is_none() {
            self.focus_window(Some(top));
            return;
        }
        self._set_active_under_layer(&top, "desktop switch");
    }

    /// While an exclusive keyboard layer holds the keyboard: makes `window`
    /// the active window (`Activated` state, `windows/list`, foreign
    /// toplevel) without giving it the keyboard. `why` names the caller in
    /// the log lines. A window missing from the table is logged and leaves
    /// the active window unchanged.
    fn _set_active_under_layer(&mut self, window: &Window, why: &str) {
        let Some(id) = self._info_of(window).map(|i| i.id) else {
            opusdm_ipc::err_log!(LOG_TAG, "{why}: the window is not in the table, active window unchanged");
            return;
        };
        self.active_window = Some(id);
        self.remember_active(id);
        self.apply_active_window();
        for toplevel in self.space.elements().filter_map(|w| w.toplevel()) {
            toplevel.send_pending_configure();
        }
        opusdm_ipc::debug_log!(LOG_TAG, "{why}: window {} is active, the exclusive layer keeps the keyboard", id.0);
    }

    /// Sets the number of desktops (clamped) and returns it; the windows of
    /// removed desktops move to the new last desktop.
    pub fn set_desktop_count(&mut self, count: u32) -> u32 {
        let count = self.desktops.set_count(count);
        let desktops = self.desktops;
        for info in self.windows.values_mut() {
            info.desktop = desktops.clamp_index(info.desktop);
        }
        opusdm_ipc::debug_log!(LOG_TAG, "{count} desktops, current {}", desktops.current());
        self.sync_space();
        self.notify_watchers();
        count
    }

    /// Sets (`Some`) or clears (`None`) the opacity override of the window
    /// `id`, in percent within `OPACITY_OVERRIDE_RANGE`; it is drawn with it
    /// from the next frame. Unknown window or out of range: an error.
    pub fn set_window_opacity(&mut self, id: WindowId, percent: Option<u8>) -> Result<(), String> {
        let (lo, hi) = OPACITY_OVERRIDE_RANGE;
        if let Some(p) = percent.filter(|p| !(lo..=hi).contains(p)) {
            return Err(format!("set opacity: {p} is out of range {lo}..={hi}"));
        }
        let info = self._info_by_id_mut(id).ok_or_else(|| format!("set opacity: unknown window {}", id.0))?;
        info.opacity_override = percent;
        opusdm_ipc::debug_log!(LOG_TAG, "window {} opacity override {percent:?}", id.0);
        self.notify_watchers();
        Ok(())
    }

    /// Opacity in percent the toplevel of `info` is drawn with
    /// (`window_opacity`): from `State::wm` as it is now (a `reload` applies
    /// at the next frame), active when it has the `Activated` state (X11:
    /// `_NET_WM_STATE_FOCUSED`; the same flag `windows/list` reports).
    pub fn effective_opacity(&self, info: &WindowInfo) -> u8 {
        let active = window_activated(&info.window);
        window_opacity(&self.wm, active, info.opacity_override)
    }

    /// Gives the window `id` the geometry `rect` (IPC `window/set-geometry`),
    /// the rectangle of its frame (`windows/list` geometry): it leaves
    /// maximized, fullscreen and snapped (the stored geometry to restore is
    /// dropped), is configured to the client size inside `rect` (`rect`
    /// minus the insets of a decorated window; a client with a bigger
    /// minimum size takes its own, as usual) and moved there; a hidden or
    /// unmapped window shows there when it maps again. Unknown window, an
    /// empty size or a size with no room for the client inside the frame:
    /// an error.
    pub fn set_window_geometry(&mut self, id: WindowId, rect: Rect) -> Result<(), String> {
        if rect.w <= 0 || rect.h <= 0 {
            return Err(format!("set geometry: the size {}x{} is empty", rect.w, rect.h));
        }
        let decorated = self.window_by_id(id).map(|(_, i)| i.decorated).ok_or_else(|| format!("set geometry: unknown window {}", id.0))?;
        // The window leaves fullscreen: the insets of the normal state.
        let client = client_rect(rect, insets(decorated, false, &self.decor_theme));
        if client.w <= 0 || client.h <= 0 {
            return Err(format!("set geometry: the size {}x{} leaves no room for the client inside the frame", rect.w, rect.h));
        }
        let info = self._info_by_id_mut(id).ok_or_else(|| format!("set geometry: unknown window {}", id.0))?;
        info.maximized = false;
        info.fullscreen = false;
        info.snapped = None;
        info.restore = None;
        // The commits of an ended resize would place the window by the old drag: stop that.
        if !matches!(info.resize, ResizeTrack::Resizing { .. }) {
            info.resize = ResizeTrack::Idle;
        }
        let window = info.window.clone();
        if let Some(x11) = window.x11_surface().cloned() {
            return self._set_x11_geometry(id, &window, &x11, client);
        }
        let toplevel = window.toplevel().cloned().ok_or_else(|| format!("set geometry: window {} has no toplevel", id.0))?;
        toplevel.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Maximized);
            state.states.unset(xdg_toplevel::State::Fullscreen);
            state.size = Some((client.w, client.h).into());
        });
        if self.space.element_location(&window).is_some() {
            self.move_window(&window, (client.x, client.y));
        } else if let Some(info) = self._info_by_id_mut(id) {
            info.last_position = Some((client.x, client.y));
        }
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
        opusdm_ipc::debug_log!(LOG_TAG, "window {} set to {rect:?}, client {client:?}", id.0);
        self.notify_watchers();
        Ok(())
    }

    /// The X11 part of `set_window_geometry` (the state flags are already
    /// cleared): the X11 window `x11` of `window` is configured to `client`
    /// and moved there (a hidden one shows there), `_NET_WM_STATE` loses
    /// maximized and fullscreen.
    fn _set_x11_geometry(&mut self, id: WindowId, window: &Window, x11: &smithay::xwayland::X11Surface, client: Rect) -> Result<(), String> {
        if let Err(e) = x11.set_maximized(false).and_then(|()| x11.set_fullscreen(false)) {
            opusdm_ipc::err_log!(LOG_TAG, "set geometry: _NET_WM_STATE of X11 window {}: {e}", id.0);
        }
        configure_x11(x11, client);
        if self.space.element_location(window).is_some() {
            self.move_window(window, (client.x, client.y));
        } else if let Some(info) = self._info_by_id_mut(id) {
            info.last_position = Some((client.x, client.y));
        }
        opusdm_ipc::debug_log!(LOG_TAG, "X11 window {} set to client {client:?}", id.0);
        self.notify_watchers();
        Ok(())
    }

    /// Asks the window `id` to close (`xdg_toplevel.close`; an X11 window:
    /// `WM_DELETE_WINDOW`, or its client is killed, `x11_close`).
    pub fn close_window(&mut self, id: WindowId) -> Result<(), String> {
        let (_, info) = self.window_by_id(id).ok_or_else(|| format!("close: unknown window {}", id.0))?;
        if info.window.is_x11() {
            let window = info.window.clone();
            return self.x11_close(&window);
        }
        let toplevel = info.window.toplevel().ok_or_else(|| format!("close: window {} has no toplevel", id.0))?;
        toplevel.send_close();
        Ok(())
    }

    /// The windows the IPC shows, in `stack` order: every live toplevel
    /// that has been mapped (shown or hidden); a toplevel waiting for its
    /// first buffer, or unmapped by a null buffer, is left out.
    pub fn window_views(&self) -> Vec<WindowView> {
        let by_id: HashMap<WindowId, (&WlSurface, &WindowInfo)> = self.windows.iter().map(|(wl, info)| (info.id, (wl, info))).collect();
        self.stack
            .iter()
            .filter_map(|id| {
                // `sync_space` logs a stack id missing from the table; a dead surface waits for `refresh`.
                let (wl, info) = by_id.get(id)?;
                if !wl.alive() || self.unmapped.contains(&info.window) { return None; }
                Some(self._window_view(wl, info))
            })
            .collect()
    }

    /// Tells the workspace clients what changed in the desktops, and the
    /// foreign-toplevel clients and the IPC `watch` connections what changed
    /// since they were last told (windows added, changed or removed,
    /// desktops changed), from the same `window_views`, so the two never
    /// disagree. Not free when nobody listens: `workspaces_update` and
    /// `foreign_list_sync` run first on every call, and only the window views
    /// and the diffs are skipped. Called after every state change.
    pub fn notify_watchers(&mut self) {
        self.workspaces_update();
        self.foreign_list_sync();
        let foreign = self.foreign_toplevels.is_active();
        let ipc = self.ipc.has_watchers();
        if !foreign && !ipc { return; }
        let views = self.window_views();
        if foreign {
            self.foreign_toplevels_apply(&views);
        }
        if !ipc { return; }
        let desktops = (self.desktops.count(), self.desktops.current());
        for event in self.ipc.take_events(views, desktops) {
            self.ipc.broadcast(&event);
        }
    }

    /// The IPC view of the live toplevel `wl` with the info `info`; its
    /// geometry is the frame (the client rectangle when it has none), the
    /// one the foreign-toplevel and workspace clients see too.
    fn _window_view(&self, wl: &WlSurface, info: &WindowInfo) -> WindowView {
        let (app_id, title) = window_names(&info.window, wl);
        let (x, y) = self.space.element_location(&info.window).map(|p| (p.x, p.y)).or(info.last_position).unwrap_or_default();
        let size = info.window.geometry().size;
        let activated = window_activated(&info.window);
        WindowView {
            id: info.id.0,
            app_id,
            title,
            pid: info.pid,
            geometry: self.frame_rect_of(wl, Rect { x, y, w: size.w, h: size.h }),
            desktop: info.desktop,
            minimized: info.minimized,
            maximized: info.maximized,
            fullscreen: info.fullscreen,
            activated,
            opacity: window_opacity(&self.wm, activated, info.opacity_override),
            urgent: info.urgent,
            foreign_id: self.foreign_id_of(info.id).unwrap_or_default(),
        }
    }

    /// Moves the window of `window` to the top of `stack`; logs a window
    /// that is not in the table.
    pub fn raise_in_stack(&mut self, window: &Window) {
        let Some(id) = self._info_of(window).map(|i| i.id) else {
            opusdm_ipc::err_log!(LOG_TAG, "raise: the window is not in the table, stack unchanged");
            return;
        };
        self._raise_id(id);
    }

    /// Dismisses every popup of `root` (a toplevel or a layer surface) and
    /// ends the keyboard and pointer grabs that started on `root` (a popup
    /// grab keeps `root` as its start focus). Without this a popup keyboard
    /// grab ignores every later `set_focus` and, when the client destroys
    /// the popup, gives the keyboard back to `root`. A keyboard left on one
    /// of the dismissed popups goes to `root`, as at the end of a Smithay
    /// popup grab (the caller moves it on when `root` is hidden).
    pub fn dismiss_popups_and_grabs(&mut self, root: &WlSurface) {
        let popups: Vec<WlSurface> = PopupManager::popups_for_surface(root).map(|(p, _)| p.wl_surface().clone()).collect();
        for (popup, _) in PopupManager::popups_for_surface(root) {
            if let Err(err) = PopupManager::dismiss_popup(root, &popup) {
                opusdm_ipc::err_log!(LOG_TAG, "popup of {} not dismissed: {err:?}", root.id());
            }
        }
        match self.seat.get_keyboard() {
            Some(keyboard) => {
                let on_root = keyboard.grab_start_data().is_some_and(|d| d.focus.as_ref() == Some(root));
                if on_root {
                    keyboard.unset_grab(self);
                    opusdm_ipc::debug_log!(LOG_TAG, "keyboard grab on {} ended", root.id());
                }
                if keyboard.current_focus().is_some_and(|f| popups.contains(&f)) {
                    keyboard.set_focus(self, Some(root.clone()), SERIAL_COUNTER.next_serial());
                    opusdm_ipc::debug_log!(LOG_TAG, "keyboard back on {} from its dismissed popup", root.id());
                }
            }
            None => opusdm_ipc::err_log!(LOG_TAG, "grabs of {}: the seat has no keyboard", root.id()),
        }
        match self.seat.get_pointer() {
            Some(pointer) => {
                let on_root = pointer.grab_start_data().is_some_and(|d| d.focus.as_ref().is_some_and(|(f, _)| f == root));
                if on_root {
                    let time = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
                    pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
                    opusdm_ipc::debug_log!(LOG_TAG, "pointer grab on {} ended", root.id());
                }
            }
            None => opusdm_ipc::err_log!(LOG_TAG, "grabs of {}: the seat has no pointer", root.id()),
        }
    }

    /// Moves `id` to the top of `stack`.
    fn _raise_id(&mut self, id: WindowId) {
        self.stack.retain(|i| *i != id);
        self.stack.push(id);
    }

    /// The info of the toplevel `window`, if it is in the table.
    fn _info_of(&self, window: &Window) -> Option<&WindowInfo> {
        self.windows.get(&window_wl(window)?)
    }

    /// The mutable info of the window `id`, if it exists.
    fn _info_by_id_mut(&mut self, id: WindowId) -> Option<&mut WindowInfo> {
        self.windows.values_mut().find(|info| info.id == id)
    }

    /// Takes `window` out of the space: stores its position, dismisses its
    /// popups (ending their keyboard and pointer grabs) and takes its
    /// `Activated` state away (it is no longer the active window); an X11
    /// window gets `_NET_WM_STATE_HIDDEN` until it shows again.
    fn _hide(&mut self, window: &Window) {
        let position = self.space.element_location(window).map(|p| (p.x, p.y));
        self.space.unmap_elem(window);
        window.set_activated(false);
        set_x11_hidden(window, true);
        let Some(wl) = window_wl(window) else {
            opusdm_ipc::err_log!(LOG_TAG, "hide: a window of the space has no surface, unmapped");
            return;
        };
        let wl = &wl;
        match self.windows.get_mut(wl) {
            Some(info) => {
                info.last_position = position;
                let id = info.id;
                self.forget_active_window(id);
            }
            None => opusdm_ipc::err_log!(LOG_TAG, "hide: toplevel {} has no window entry", wl.id()),
        }
        self.dismiss_popups_and_grabs(wl);
        if let Some(toplevel) = window.toplevel().filter(|t| t.is_initial_configure_sent()) {
            toplevel.send_pending_configure();
        }
        opusdm_ipc::debug_log!(LOG_TAG, "toplevel {} hidden at {position:?}", wl.id());
    }

    /// Where the hidden toplevel `wl` is shown again: the client origin of
    /// its fill area when it is fullscreen or maximized (inside the frame
    /// of a decorated window), else the position it had (the client origin
    /// of the usable area when it has none); the areas are those of its
    /// output (the one that contains its centre where it shows again).
    fn _show_position(&mut self, wl: &WlSurface) -> (i32, i32) {
        let target = self.output_of_window(wl);
        let usable = self.usable_area_of(&target);
        let output = self.output_rect(&target);
        let Some(info) = self.windows.get_mut(wl) else {
            opusdm_ipc::err_log!(LOG_TAG, "show: toplevel {} has no window entry, placed at the usable origin", wl.id());
            return (usable.x, usable.y);
        };
        if info.fullscreen { return (output.x, output.y); }
        let last = if info.maximized { None } else { info.last_position.take() };
        let inner = self.client_rect_in(wl, usable);
        last.unwrap_or((inner.x, inner.y))
    }

    /// Gives the keyboard to the topmost shown window when the keyboard is
    /// on nothing, on a hidden window or on a popup of a hidden window. An
    /// exclusive keyboard layer keeps it.
    fn _refocus_if_hidden(&mut self) {
        if self.exclusive_layer.is_some() { return; }
        let Some(keyboard) = self.seat.get_keyboard() else {
            opusdm_ipc::err_log!(LOG_TAG, "sync space: the seat has no keyboard, focus is not checked");
            return;
        };
        let lost = match keyboard.current_focus() {
            None => true,
            Some(focus) => self._owner_is_hidden(&focus),
        };
        if lost {
            self.focus_topmost();
        }
    }

    /// True when `surface` is a toplevel (or a popup of a toplevel) that is
    /// not in the space.
    fn _owner_is_hidden(&self, surface: &WlSurface) -> bool {
        let root = match self.popups.find_popup(surface) {
            Some(kind) => match find_popup_root_surface(&kind) {
                Ok(root) => root,
                Err(_) => {
                    opusdm_ipc::debug_log!(LOG_TAG, "focus: the root of popup {} is gone, left to refresh", surface.id());
                    return false;
                }
            },
            None => surface.clone(),
        };
        self.windows.get(&root).is_some_and(|info| self.space.element_location(&info.window).is_none())
    }
}

#[cfg(test)]
mod tests {
    use smithay::{
        input::keyboard::XkbConfig,
        output::{Mode, Output, PhysicalProperties, Subpixel},
        reexports::wayland_server::Display,
    };

    use super::*;

    /// A state with `desktops` desktops, an output and a keyboard, no client.
    fn state(desktops: u32) -> (Display<State>, State) {
        let display: Display<State> = Display::new().expect("display");
        let props = PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "t".into(), model: "t".into() };
        let output = Output::new("TEST-1".into(), props);
        let mode = Mode { size: (1920, 1080).into(), refresh: 60_000 };
        output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
        let mut state = State::new(&display.handle(), output, desktops);
        state.seat.add_keyboard(XkbConfig::default(), 600, 25).expect("keyboard");
        (display, state)
    }

    #[test]
    fn unknown_window_ids_are_errors() {
        let (_display, mut s) = state(4);
        let id = WindowId(42);
        assert!(s.window_by_id(id).is_none());
        assert!(s.activate_window(id).is_err());
        assert!(s.set_minimized(id, true).is_err());
        assert!(s.move_to_desktop(id, 1).is_err());
        assert!(s.close_window(id).is_err());
    }

    #[test]
    fn switching_desktops_stays_inside_the_count() {
        let (_display, mut s) = state(4);
        assert!(s.switch_desktop(3).is_ok());
        assert_eq!(s.desktops.current(), 3);
        assert!(s.switch_desktop(4).is_err());
        assert_eq!(s.desktops.current(), 3);
    }

    #[test]
    fn the_desktop_count_is_clamped_and_shrinking_moves_the_current_desktop() {
        let (_display, mut s) = state(40);
        assert_eq!(s.desktops.count(), 16);
        assert!(s.switch_desktop(10).is_ok());
        assert_eq!(s.set_desktop_count(3), 3);
        assert_eq!(s.desktops.current(), 2);
        assert_eq!(s.set_desktop_count(0), 1);
    }

    #[test]
    fn window_ids_start_at_one_and_are_not_reused() {
        let (_display, mut s) = state(4);
        assert_eq!(s.new_window_id(), WindowId(1));
        assert_eq!(s.new_window_id(), WindowId(2));
    }
}
