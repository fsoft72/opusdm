//! Lock mode: while the hub has locked the session (`lock/enter` on its
//! IPC connection) every output shows solid black plus the windows of the
//! locker process (the clients whose pid is the given pid); keyboard and
//! pointer go only to the locker, hub hotkeys and the window manager
//! built-ins do not run (the VT switch and the quit binding do), new
//! windows map hidden, activation requests are refused and the screen
//! captures are held (`CaptureHold::Lock`). `lock/exit` (hub only) ends it.
//!
//! The scene (`backend/scene.rs`), the hit test and the key filter
//! (`input.rs`), the focus choke points (`State::focus_window`,
//! `State::focus_layer`), the popup grab (`shell/xdg.rs`) and the
//! activation paths (`activation.rs`, `protocols/foreign_toplevel.rs`,
//! `State::activate_window`) each ask `State::locked()`. `lock_tick`
//! (every `refresh`) is the safety net: a keyboard focus found on a
//! non-locker surface is logged and moved to the locker.
//!
//! Ownership: `LockState` is plain data (flags, a pid, instants) owned by
//! `State` (owned by `LoopData`, owned by the backend `run`) for the whole
//! run; it holds no client, surface or connection. Only `lock/exit` from
//! the hub connection turns it off: when the hub goes the lock stays (a new
//! hub connection is told `{"event":"lock","state":"locked"}`); when the
//! locker goes (every Wayland client of its pid seen so far disconnected,
//! or its pid is dead or a zombie) the lock stays with
//! black outputs and no input target, the pid is forgotten (a reused pid
//! never becomes the locker) and the hub gets `locker-gone` (with that
//! pid); `lock/enter {"pid": null}` is the same lock with no locker yet
//! (the hub sends it before it starts one; `black` tells the hub when every
//! output drew the lock, counted by the backends through
//! `lock_frame_drawn`, plain output names); an output
//! added while locked is black (the scene of every output asks the same
//! state), an output removed takes nothing of the lock with it.
//!
//! The locker is recognised by the socket credentials of a Wayland client
//! only (`is_locker_surface`): never an X11 window (its `_NET_WM_PID` is set
//! by the client itself), never `WindowInfo::pid` alone. The ids of the
//! locker's Wayland clients are kept (plain `ClientId`s, no client object)
//! to notice their disconnect: they are recorded at `lock/enter`, when a
//! toplevel is created or maps while locked (`lock_note_toplevel`, every
//! locker map goes through `focus_locker`) and at every `focus_locker`,
//! never per frame; `lock_tick` only asks whether the recorded ids are
//! still connected.

use std::time::{Duration, Instant};

use serde_json::json;
use smithay::{
    desktop::Window,
    input::pointer::{CursorImageStatus, MotionEvent},
    reexports::wayland_server::{backend::ClientId, protocol::wl_surface::WlSurface, Resource},
    utils::SERIAL_COUNTER,
};

use crate::state::{CaptureHold, State, WindowInfo, LOG_TAG};
use crate::xwayland::{is_override_redirect, window_wl};

/// How often the locker pid is checked for life while locked.
const PID_CHECK_PERIOD: Duration = Duration::from_millis(250);

/// Why the window menu, the switcher and the drag end at `lock/enter`.
const LOCKED: &str = "the session was locked";

/// The lock mode as the compositor keeps it (see the module comment for
/// who owns it).
#[derive(Debug, Default)]
pub struct LockState {
    /// True from `lock/enter` to `lock/exit`.
    on: bool,
    /// Pid of the locker process; `None` before `lock/enter`, after
    /// `lock/exit` and once the locker died (`locker-gone`).
    pid: Option<u32>,
    /// True once `{"event":"lock","state":"shown"}` was sent for this
    /// locker (reset by every `lock/enter`).
    shown_sent: bool,
    /// True once the missing hub was logged for the pending `shown`.
    no_hub_logged: bool,
    /// When the locker pid was last checked for life.
    last_pid_check: Option<Instant>,
    /// The Wayland clients of the locker pid seen while locked (ids only):
    /// when every one of them has disconnected the locker is gone.
    clients: Vec<ClientId>,
    /// True once the user pressed a key or a button while locked (since the
    /// last `lock/enter`): the keyboard then stays on the locker window it
    /// is on, instead of following the pointer's output.
    user_input: bool,
    /// Names of the outputs whose screen drew a frame since the lock went
    /// on (every such frame is the black backdrop plus the locker).
    black_drawn: Vec<String>,
    /// True once `{"event":"lock","state":"black"}` was sent for this lock.
    black_sent: bool,
    /// True once the missing hub was logged for the pending `black`.
    black_no_hub_logged: bool,
}

impl LockState {
    /// The locker pid while locked and the locker is alive.
    pub fn locker_pid(&self) -> Option<u32> {
        if self.on { self.pid } else { None }
    }
}

/// The state letter of `/proc/<pid>/stat` (the field after the command,
/// which is in brackets and may hold spaces); `None` when `stat` does not
/// have one.
fn _stat_state(stat: &str) -> Option<char> {
    let rest = stat.get(stat.rfind(')')? + 1..)?;
    rest.split_whitespace().next()?.chars().next()
}

/// True when the process `pid` is alive: `/proc/<pid>/stat` exists and its
/// state is neither zombie (`Z`) nor dead (`X`). A `stat` that cannot be
/// read for another reason, or parsed, counts as alive (logged): the lock
/// stays on in every case, only the `locker-gone` event depends on it.
fn _pid_alive(pid: u32) -> bool {
    let path = format!("/proc/{pid}/stat");
    let stat = match std::fs::read_to_string(&path) {
        Ok(stat) => stat,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "lock: {path} not read ({e}), the locker counts as alive");
            return true;
        }
    };
    match _stat_state(&stat) {
        Some(state) => !matches!(state, 'Z' | 'X' | 'x'),
        None => {
            opusdm_ipc::err_log!(LOG_TAG, "lock: {path} has no state field, the locker counts as alive");
            true
        }
    }
}

/// A pid `lock/enter` may name: above 1 and not the compositor itself.
pub fn check_locker_pid(pid: u32, own_pid: u32) -> Result<u32, String> {
    if pid <= 1 { return Err(format!("lock/enter: pid {pid} refused")); }
    if pid == own_pid { return Err(format!("lock/enter: pid {pid} is the compositor itself")); }
    Ok(pid)
}

impl State {
    /// True while the lock mode is on (from `lock/enter` to `lock/exit`).
    pub fn locked(&self) -> bool {
        self.lock.on
    }

    /// `lock/enter {"pid"}` from the hub: turns the lock mode on with the
    /// locker `pid` (a second call while locked replaces the locker: the
    /// hub restarted it or adopted the lock). `pid` `None` (`"pid": null`)
    /// is the lock with no locker: black on every output and no input
    /// target (the VT keys and the quit binding still work); the hub sends
    /// it before it starts the locker, and the locker comes later with its
    /// own `lock/enter`. `{"event":"lock","state":"black"}` tells the hub
    /// once every output drew a frame of the lock. The first call closes the
    /// window menu and the switcher, ends a drag and every grab, sets the
    /// default cursor and holds the captures; every call shows the locker
    /// windows (whatever their desktop), gives the locker the keyboard and
    /// the pointer (none when it has no window yet: the desktop has
    /// neither) and waits for its windows to send `shown` again.
    pub fn lock_enter(&mut self, pid: Option<u32>) -> Result<(), String> {
        let pid = match pid {
            Some(pid) => Some(check_locker_pid(pid, std::process::id())?),
            None => None,
        };
        let first = !self.lock.on;
        self.lock.on = true;
        self.lock.pid = pid;
        self.lock.shown_sent = false;
        self.lock.no_hub_logged = false;
        self.lock.last_pid_check = None;
        self.lock.clients.clear();
        self.lock.user_input = false;
        if first {
            self.close_window_menu(LOCKED);
            self.close_switcher(LOCKED);
            self.end_drag(LOCKED);
            let time = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
            self.end_grabs(time, LOCKED);
            self.frame_pointer.pressed = None;
            self.frame_pointer.hovered = None;
            self.snap_preview = None;
            self.cursor_status = CursorImageStatus::default_named();
            self.set_capture_hold(CaptureHold::Lock, true);
            self.lock.black_drawn.clear();
            self.lock.black_sent = false;
            self.lock.black_no_hub_logged = false;
            opusdm_ipc::debug_log!(LOG_TAG, "lock: on, locker pid {pid:?}");
        } else {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: already on, the locker is now pid {pid:?}");
        }
        self.sync_space();
        self.focus_locker();
        self.refresh_pointer_focus();
        self.notify_watchers();
        Ok(())
    }

    /// `lock/exit` from the hub: turns the lock mode off (nothing to do
    /// when it is off, traced). The captures are released, the locker
    /// windows go back to their desktops, the keyboard goes back to the
    /// exclusive keyboard layer or the active window (else the topmost
    /// window that is not the locker's) and the pointer focus follows the
    /// pointer again.
    pub fn lock_exit(&mut self) {
        if !self.lock.on {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: exit while not locked, nothing to do");
            return;
        }
        let locker = self.lock.pid;
        self.lock = crate::lock::LockState::default();
        self.set_capture_hold(CaptureHold::Lock, false);
        self.sync_space();
        self._focus_after_unlock(locker);
        self.refresh_pointer_focus();
        self.notify_watchers();
        opusdm_ipc::debug_log!(LOG_TAG, "lock: off (locker pid {locker:?})");
    }

    /// True when the window `info` belongs to the locker: a Wayland
    /// toplevel whose client's socket credentials have the locker pid
    /// while locked. An X11 window never is (its pid is client-set).
    pub fn is_locker_info(&self, info: &WindowInfo) -> bool {
        self.is_locker_window(&info.window)
    }

    /// True when `window` is a Wayland toplevel of the locker (see
    /// `is_locker_info`).
    pub fn is_locker_window(&self, window: &Window) -> bool {
        if window.is_x11() { return false; }
        window_wl(window).is_some_and(|wl| self.is_locker_surface(&wl))
    }

    /// True when the client of `surface` (any surface: a toplevel, a
    /// popup, a subsurface, a cursor) is the locker process. Quiet: asked
    /// for every focus change and frame while locked.
    pub fn is_locker_surface(&self, surface: &WlSurface) -> bool {
        self._locker_client_of(surface).is_some()
    }

    /// The client of `surface` when it is the locker's (credentials pid =
    /// locker pid while locked), quiet.
    fn _locker_client_of(&self, surface: &WlSurface) -> Option<ClientId> {
        let pid = self.lock.locker_pid()?;
        let client = self.display_handle.get_client(surface.id()).ok()?;
        let ok = client.get_credentials(&self.display_handle).is_ok_and(|c| u32::try_from(c.pid).is_ok_and(|p| p == pid));
        ok.then(|| client.id())
    }

    /// While locked: a key or button press of the user (`input.rs`); from
    /// now on the keyboard stays where the user put it (`focus_locker`).
    pub fn lock_note_user_input(&mut self) {
        if !self.lock.on || self.lock.user_input { return; }
        self.lock.user_input = true;
        opusdm_ipc::debug_log!(LOG_TAG, "lock: user input, the keyboard stays on the locker window it is on");
    }

    /// The locker windows in the space, bottom to top.
    pub fn locker_windows(&self) -> Vec<Window> {
        self.space.elements().filter(|w| !is_override_redirect(w) && self.is_locker_window(w)).cloned().collect()
    }

    /// While locked: `focus_window(window)` lands here. A locker window is
    /// raised and gets the keyboard (a click, its own activation, its
    /// map); any other window (or none) is refused with a debug line and
    /// the locker keeps or takes the keyboard (`focus_locker`).
    pub fn lock_focus_window(&mut self, window: Option<Window>) {
        match window {
            Some(w) if self.is_locker_window(&w) => self._lock_set_focus(Some(w)),
            Some(_) => {
                opusdm_ipc::debug_log!(LOG_TAG, "lock: focus of a window that is not the locker's refused");
                self.focus_locker();
            }
            None => self.focus_locker(),
        }
    }

    /// While locked: gives the keyboard to a locker window (every native
    /// locker window has a password prompt). Once the user typed or clicked
    /// while locked (`lock_note_user_input`) the window that has it keeps
    /// it; otherwise (at `lock/enter`, when a locker window maps) the one
    /// on the output under the pointer, else on the primary output, else
    /// the topmost. With no locker window the keyboard goes to nothing.
    /// The choice is a debug line. The locker's clients are recorded first
    /// (`_note_locker_clients`).
    pub fn focus_locker(&mut self) {
        // Every locker map comes here: its client is known before it can go.
        self._note_locker_clients();
        let lockers = self.locker_windows();
        let focused = self.seat.get_keyboard().and_then(|k| k.current_focus());
        let current = focused.and_then(|f| lockers.iter().find(|w| window_wl(w).as_ref() == Some(&f)).cloned());
        let kept = current.filter(|_| self.lock.user_input);
        let primary = self.outputs.primary().clone();
        let pointer = self.pointer_output();
        let on = |output: &smithay::output::Output| {
            lockers.iter().rev().find(|w| window_wl(w).is_some_and(|wl| self.output_of_window(&wl) == *output)).cloned()
        };
        let (target, why) = match kept {
            Some(w) => (Some(w), "kept: the user chose it"),
            None => match on(&pointer) {
                Some(w) => (Some(w), "on the pointer's output"),
                None => match on(&primary) {
                    Some(w) => (Some(w), "on the primary output"),
                    None => (lockers.last().cloned(), "the topmost"),
                },
            },
        };
        match target.as_ref().and_then(window_wl).and_then(|wl| self.windows.get(&wl)) {
            Some(info) => opusdm_ipc::debug_log!(LOG_TAG, "lock: keyboard to locker window {} ({why})", info.id.0),
            None => opusdm_ipc::debug_log!(LOG_TAG, "lock: the locker has no window yet, the keyboard goes to nothing"),
        }
        self._lock_set_focus(target);
    }

    /// Sets the keyboard focus to the locker window `window` (raised and
    /// activated) or to nothing, ending a popup grab of another surface
    /// first; the active window of the desktop is left as it is (it gets
    /// the keyboard back at `lock/exit`).
    fn _lock_set_focus(&mut self, window: Option<Window>) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the seat has no keyboard, focus not set");
            return;
        };
        let target = window.as_ref().and_then(window_wl);
        let root = keyboard.grab_start_data().and_then(|d| d.focus).filter(|r| Some(r) != target.as_ref());
        if let Some(root) = root {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: ending the popup grab rooted at {}", root.id());
            self.dismiss_popups_and_grabs(&root);
        }
        if let Some(w) = &window {
            self.raise_in_stack(w);
            self.space.raise_element(w, true);
        }
        let to_nothing = target.is_none();
        keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        self.update_selection_focus();
        if to_nothing {
            self.x11_focus_changed(None);
        }
        if let Some(toplevel) = window.as_ref().and_then(|w| w.toplevel()) {
            toplevel.send_pending_configure();
        }
    }

    /// After `lock/exit`: the exclusive keyboard layer, else the active
    /// window when it is still shown, else the topmost shown window that
    /// is not one of the old locker's (`locker`) gets the keyboard.
    fn _focus_after_unlock(&mut self, locker: Option<u32>) {
        if let Some(layer) = self.exclusive_layer.clone() {
            self.focus_layer(&layer);
            return;
        }
        let active = self.active_window.and_then(|id| self.window_by_id(id)).map(|(_, i)| i.window.clone());
        let active = active.filter(|w| self.space.element_location(w).is_some());
        let not_locker = |w: &&Window| {
            let pid = window_wl(w).and_then(|wl| self.windows.get(&wl)).and_then(|i| i.pid);
            locker.is_none() || pid != locker
        };
        let top = self.space.elements().rev().filter(|w| !is_override_redirect(w)).find(not_locker).cloned();
        self.focus_window(active.or(top));
    }

    /// Sends a pointer motion at the current position (no idle activity:
    /// not user input), so the pointer focus follows what the hit test
    /// finds now (the locker while locked, the desktop after; also before a
    /// press or a scroll, `input.rs`).
    pub fn refresh_pointer_focus(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            opusdm_ipc::err_log!(LOG_TAG, "the seat has no pointer, pointer focus not refreshed");
            return;
        };
        let location = pointer.current_location();
        let under = self.surface_under(location).map(|hit| (hit.surface, hit.location));
        let time = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
        let event = MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time };
        pointer.motion(self, under, &event);
        pointer.frame(self);
    }

    /// The lock work of every `refresh`, while locked: the locker is gone
    /// when every Wayland client of it seen so far disconnected, or when
    /// its pid (checked every `PID_CHECK_PERIOD`) is dead (`locker-gone`), a
    /// keyboard focus on a surface that is not the locker's is logged and
    /// moved to the locker (a safety net for a path that forgot the lock),
    /// and `shown` is sent once the locker has a window with a buffer on
    /// every output.
    pub fn lock_tick(&mut self) {
        if !self.lock.on { return; }
        self._check_locker_alive();
        self._check_lock_focus();
        self._check_lock_black();
        self._check_lock_shown();
    }

    /// The screen of `output` drew a frame (the backends call it after a
    /// successful render): while locked that frame is the lock.
    pub fn lock_frame_drawn(&mut self, output: &smithay::output::Output) {
        if !self.lock.on { return; }
        let name = output.name();
        if self.lock.black_drawn.contains(&name) { return; }
        self.lock.black_drawn.push(name);
    }

    /// Sends `{"event":"lock","state":"black"}` once every output drew a
    /// frame since the lock went on (with or without a locker), or at once
    /// while no output can draw (the session paused on another VT, the
    /// outputs powered off): nothing shows the desktop then, and the first
    /// frame drawn again is the lock (a suspend must not wait for a frame
    /// that cannot come). Without a hub it is logged once and tried again
    /// next time.
    fn _check_lock_black(&mut self) {
        if self.lock.black_sent { return; }
        // Nested: `set_power` is a no-op, so with `outputs_off` set "black"
        // may be reported while the host window still shows the last frame
        // (sandbox only; DRM really draws nothing while off or paused).
        let undrawable = !self.session_active || self.outputs_off;
        if !undrawable && !self.outputs.iter().all(|o| self.lock.black_drawn.contains(&o.name())) { return; }
        if !self.ipc.send_to_hub(&json!({"event": "lock", "state": "black"})) {
            if !self.lock.black_no_hub_logged {
                opusdm_ipc::err_log!(LOG_TAG, "lock: every output is black but no hub is connected to tell");
                self.lock.black_no_hub_logged = true;
            }
            return;
        }
        self.lock.black_sent = true;
        if undrawable {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: black sent with no frame drawn: the outputs cannot be drawn now (session active {}, outputs off {})", self.session_active, self.outputs_off);
            return;
        }
        opusdm_ipc::debug_log!(LOG_TAG, "lock: black drawn on each of {} outputs", self.outputs.iter().count());
    }

    /// Forgets a locker whose process is gone and tells the hub
    /// (`locker-gone`); the lock stays. The client ids were recorded when
    /// the windows came (no credentials read here, every frame).
    fn _check_locker_alive(&mut self) {
        let Some(pid) = self.lock.pid else { return };
        let backend = self.display_handle.backend_handle();
        let disconnected = !self.lock.clients.is_empty() && self.lock.clients.iter().all(|c| backend.get_client_data(c.clone()).is_err());
        let why = if disconnected {
            "its Wayland client disconnected"
        } else {
            if self.lock.last_pid_check.is_some_and(|t| t.elapsed() < PID_CHECK_PERIOD) { return; }
            self.lock.last_pid_check = Some(Instant::now());
            if _pid_alive(pid) { return; }
            "its process is gone"
        };
        self.lock.pid = None;
        self.lock.clients.clear();
        opusdm_ipc::err_log!(LOG_TAG, "lock: the locker (pid {pid}) is gone ({why}), the session stays locked (black, no input)");
        if !self.ipc.send_to_hub(&json!({"event": "lock", "state": "locker-gone", "pid": pid})) {
            opusdm_ipc::err_log!(LOG_TAG, "lock: no hub connected to tell that the locker is gone");
        }
        self.focus_locker();
        self.refresh_pointer_focus();
    }

    /// While locked: a new toplevel (`surface`, not mapped yet) of the
    /// locker has its client recorded at once, so a disconnect before its
    /// map is noticed too.
    pub fn lock_note_toplevel(&mut self, surface: &WlSurface) {
        if !self.lock.on { return; }
        let Some(id) = self._locker_client_of(surface) else { return };
        if self.lock.clients.contains(&id) { return; }
        opusdm_ipc::debug_log!(LOG_TAG, "lock: locker client {id:?} seen (new toplevel)");
        self.lock.clients.push(id);
    }

    /// Records the client ids of the locker windows (once each).
    fn _note_locker_clients(&mut self) {
        let surfaces: Vec<WlSurface> = self.windows.iter().filter(|(_, i)| !i.window.is_x11()).map(|(wl, _)| wl.clone()).collect();
        for wl in surfaces {
            let Some(id) = self._locker_client_of(&wl) else { continue };
            if self.lock.clients.contains(&id) { continue; }
            opusdm_ipc::debug_log!(LOG_TAG, "lock: locker client {id:?} seen");
            self.lock.clients.push(id);
        }
    }

    /// Moves a keyboard focus that is not on a locker surface to the
    /// locker, with an error line (no path should have set it).
    fn _check_lock_focus(&mut self) {
        let Some(focus) = self.seat.get_keyboard().and_then(|k| k.current_focus()) else { return };
        if self.is_locker_surface(&focus) { return; }
        opusdm_ipc::err_log!(LOG_TAG, "lock: the keyboard was on {}, which is not the locker's: moved to the locker", focus.id());
        self.focus_locker();
    }

    /// Sends `{"event":"lock","state":"shown"}` to the hub once every
    /// output has a locker window with a buffer (its centre on that
    /// output); without a hub it is logged once and tried again next time.
    fn _check_lock_shown(&mut self) {
        if self.lock.shown_sent || self.lock.pid.is_none() { return; }
        let lockers = self.locker_windows();
        let covered = self.outputs.iter().all(|output| {
            lockers.iter().any(|w| crate::state::has_buffer(w) && window_wl(w).is_some_and(|wl| self.output_of_window(&wl) == *output))
        });
        if !covered { return; }
        if !self.ipc.send_to_hub(&json!({"event": "lock", "state": "shown"})) {
            if !self.lock.no_hub_logged {
                opusdm_ipc::err_log!(LOG_TAG, "lock: the locker covers every output but no hub is connected to tell");
                self.lock.no_hub_logged = true;
            }
            return;
        }
        self.lock.shown_sent = true;
        opusdm_ipc::debug_log!(LOG_TAG, "lock: shown (a locker window on each of {} outputs)", self.outputs.iter().count());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_letter_is_read_after_the_command() {
        assert_eq!(_stat_state("1234 (opusdm-lock) S 1 2 3"), Some('S'));
        assert_eq!(_stat_state("1234 (a (b) c) Z 1 2"), Some('Z'), "a command with brackets and spaces");
        assert_eq!(_stat_state("1234 (x)"), None);
        assert_eq!(_stat_state("garbage"), None);
    }

    #[test]
    fn this_process_is_alive_and_a_free_pid_is_not() {
        assert!(_pid_alive(std::process::id()));
        assert!(!_pid_alive(u32::MAX - 1), "no such pid");
    }

    #[test]
    fn the_locker_pid_is_checked() {
        assert!(check_locker_pid(0, 500).is_err());
        assert!(check_locker_pid(1, 500).is_err());
        assert!(check_locker_pid(500, 500).is_err());
        assert_eq!(check_locker_pid(501, 500), Ok(501));
    }

    #[test]
    fn the_locker_pid_counts_only_while_locked() {
        let mut lock = LockState { pid: Some(42), ..LockState::default() };
        assert_eq!(lock.locker_pid(), None);
        lock.on = true;
        assert_eq!(lock.locker_pid(), Some(42));
        lock.pid = None;
        assert_eq!(lock.locker_pid(), None, "a dead locker is no locker");
    }
}
