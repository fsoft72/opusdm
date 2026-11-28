//! Idle: ext-idle-notify (`ext_idle_notifier_v1`, version 2) and
//! idle-inhibit (`zwp_idle_inhibit_manager_v1`, Smithay's
//! `IdleInhibitManagerState`).
//!
//! A notification of `timeout` ms gets `idled` once the seat had no input
//! for that long, and `resumed` on the next input. Input is every key,
//! pointer button, motion and scroll that reaches `State::keyboard_key`,
//! `pointer_button`, `pointer_motion` and `pointer_axis` (`input.rs`), from
//! every backend and the headless `debug/*` input, bindings, grabs and the
//! window menu included: they are reported before anything consumes them.
//! The compositor has one seat, so the seat of a request is not checked.
//!
//! An inhibitor counts while its surface is shown: its root surface (the
//! parent of a subsurface, the toplevel of a popup) is a window in the
//! space (mapped, on the current desktop, not minimized: hidden windows are
//! out of the space) or a layer surface with a buffer in the layer map of
//! an output. While one counts, notifications made by
//! `get_idle_notification` never idle (an idle one gets `resumed`); when
//! the last one stops counting, their timers start again from that moment.
//! `get_input_idle_notification` ones ignore inhibitors.
//!
//! The timers are deadlines checked by `State::idle_tick`, run by
//! `State::refresh` on every frame tick (16 ms on every backend, the DRM
//! one included while its session is paused), so `idled` comes up to one
//! tick late; the inhibit state is evaluated there too, so every change of
//! visibility (desktop switch, minimize, unmap, destroy, output removal)
//! is seen within one tick. Smithay's `IdleNotifierState` is not used: its
//! timers need a `LoopHandle` whose data is the dispatch state (`State`),
//! but the event loop of the compositor runs on `LoopData`.
//!
//! Ownership: `Idle` lives in `State` (owned by `LoopData`, owned by the
//! backend `run` for the whole run). It holds the notification resources
//! only to send events on them and the inhibitor surfaces only to look at
//! them; the clients own the objects. A notification leaves the table when
//! it is destroyed (wayland-server calls `destroyed` for every object of a
//! client that dies too) and every tick drops dead ones; an inhibitor
//! surface leaves it on the inhibitor's `destroy`, and every tick drops
//! dead surfaces (Smithay 0.7.0 calls `uninhibit` only on `destroy`, not
//! when the client dies).

use std::time::{Duration, Instant};

use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    delegate_idle_inhibit,
    desktop::{find_popup_root_surface, layer_map_for_output, WindowSurfaceType},
    reexports::{
        wayland_protocols::ext::idle_notify::v1::server::{
            ext_idle_notification_v1::{self, ExtIdleNotificationV1},
            ext_idle_notifier_v1::{self, ExtIdleNotifierV1},
        },
        wayland_server::{
            backend::{ClientId, GlobalId},
            protocol::wl_surface::WlSurface,
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        },
    },
    utils::IsAlive,
    wayland::{
        compositor::get_parent,
        idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
    },
};

use crate::state::{State, LOG_TAG};
use crate::xwayland::window_wl;

/// Version of the `ext_idle_notifier_v1` global.
pub const IDLE_NOTIFIER_VERSION: u32 = 2;

/// One idle notification of a client.
#[derive(Debug)]
struct Notification {
    /// The notification resource, to send `idled` / `resumed` on.
    resource: ExtIdleNotificationV1,
    /// Time without input before `idled`.
    timeout: Duration,
    /// True for `get_idle_notification` (inhibitors count), false for
    /// `get_input_idle_notification`.
    follows_inhibitors: bool,
    /// Start of the current timer: the last input, the creation, or the end
    /// of an inhibition.
    since: Instant,
    /// True once `idled` was sent and until `resumed`.
    idle: bool,
}

/// The idle globals, the notifications and the inhibitor surfaces.
#[derive(Debug)]
pub struct Idle {
    /// The `ext_idle_notifier_v1` global, kept for the whole run.
    _notifier_global: GlobalId,
    /// The `zwp_idle_inhibit_manager_v1` global, kept for the whole run.
    _inhibit_manager: IdleInhibitManagerState,
    /// Notifications not destroyed.
    notifications: Vec<Notification>,
    /// The surface of every live inhibitor (a surface with two inhibitors
    /// is in it twice).
    inhibitors: Vec<WlSurface>,
    /// True while a shown inhibitor surface suspends idle.
    inhibited: bool,
}

impl Idle {
    /// Creates the `ext_idle_notifier_v1` and `zwp_idle_inhibit_manager_v1`
    /// globals on `display`.
    pub fn new(display: &DisplayHandle) -> Idle {
        let global = display.create_global::<State, ExtIdleNotifierV1, ()>(IDLE_NOTIFIER_VERSION, ());
        let inhibit = IdleInhibitManagerState::new::<State>(display);
        Idle { _notifier_global: global, _inhibit_manager: inhibit, notifications: Vec::new(), inhibitors: Vec::new(), inhibited: false }
    }

    /// Input at `now`: every idle notification gets `resumed` and every timer
    /// starts again.
    fn activity(&mut self, now: Instant) {
        for n in &mut self.notifications {
            n.since = now;
            if !n.idle { continue; }
            n.idle = false;
            n.resource.resumed();
            opusdm_ipc::debug_log!(LOG_TAG, "idle: notification {} resumed (input)", n.resource.id());
        }
    }

    /// Sets the inhibit state at `now`. Inhibited: the idle notifications
    /// that follow inhibitors get `resumed`. Not inhibited any more: their
    /// timers start again at `now`. Nothing when it does not change.
    fn set_inhibited(&mut self, inhibited: bool, now: Instant) {
        if self.inhibited == inhibited { return; }
        self.inhibited = inhibited;
        opusdm_ipc::debug_log!(LOG_TAG, "idle: inhibited {inhibited} ({} inhibitor surface(s))", self.inhibitors.len());
        for n in self.notifications.iter_mut().filter(|n| n.follows_inhibitors) {
            n.since = now;
            if inhibited && n.idle {
                n.idle = false;
                n.resource.resumed();
                opusdm_ipc::debug_log!(LOG_TAG, "idle: notification {} resumed (inhibited)", n.resource.id());
            }
        }
    }

    /// Sends `idled` on every notification whose timeout ran out at `now`
    /// and that is not held by the inhibit state.
    fn fire_due(&mut self, now: Instant) {
        let inhibited = self.inhibited;
        for n in &mut self.notifications {
            if n.idle || (inhibited && n.follows_inhibitors) { continue; }
            if now.saturating_duration_since(n.since) < n.timeout { continue; }
            n.idle = true;
            n.resource.idled();
            opusdm_ipc::debug_log!(LOG_TAG, "idle: notification {} idled after {} ms", n.resource.id(), n.timeout.as_millis());
        }
    }
}

impl State {
    /// User input happened (`input.rs`, `session_resumed`): idle
    /// notifications resume and their timers start again.
    pub fn idle_activity(&mut self) {
        self.idle.activity(Instant::now());
    }

    /// Run by `refresh` on every tick: drops dead notifications and
    /// inhibitor surfaces, evaluates the inhibit state (a shown inhibitor
    /// surface, `_idle_surface_shown`) and sends the `idled` that are due.
    pub fn idle_tick(&mut self) {
        if self.idle.notifications.is_empty() && self.idle.inhibitors.is_empty() && !self.idle.inhibited { return; }
        let now = Instant::now();
        self.idle.notifications.retain(|n| n.resource.is_alive());
        let before = self.idle.inhibitors.len();
        self.idle.inhibitors.retain(|s| s.alive());
        if self.idle.inhibitors.len() != before {
            opusdm_ipc::debug_log!(LOG_TAG, "idle: {} dead inhibitor surface(s) dropped", before - self.idle.inhibitors.len());
        }
        let inhibited = self.idle.inhibitors.iter().any(|s| self._idle_surface_shown(s));
        self.idle.set_inhibited(inhibited, now);
        self.idle.fire_due(now);
    }

    /// True when `surface` is shown: its root surface (subsurface parents,
    /// then the root of a popup) is a window in the space, or a layer
    /// surface with a buffer in the layer map of an output.
    fn _idle_surface_shown(&self, surface: &WlSurface) -> bool {
        let mut root = _root_surface(surface);
        if let Some(popup) = self.popups.find_popup(&root) {
            match find_popup_root_surface(&popup) {
                Ok(top) => root = _root_surface(&top),
                Err(e) => {
                    opusdm_ipc::debug_log!(LOG_TAG, "idle: inhibitor popup {} has no root ({e:?}): not shown", surface.id());
                    return false;
                }
            }
        }
        if self.space.elements().any(|w| window_wl(w).as_ref() == Some(&root)) { return true; }
        let has_buffer = with_renderer_surface_state(&root, |s| s.buffer().is_some()).unwrap_or(false);
        has_buffer && self.outputs.iter().any(|o| layer_map_for_output(o).layer_for_surface(&root, WindowSurfaceType::TOPLEVEL).is_some())
    }
}

/// The root of the subsurface tree `surface` is in (`surface` itself when
/// it is not a subsurface).
fn _root_surface(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}

impl GlobalDispatch<ExtIdleNotifierV1, ()> for State {
    /// A client bound the notifier.
    fn bind(
        _state: &mut State,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtIdleNotifierV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, State>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtIdleNotifierV1, ()> for State {
    /// `get_idle_notification` / `get_input_idle_notification` start a
    /// notification whose timer starts now; `destroy` leaves the
    /// notifications alive (as the protocol says).
    fn request(
        state: &mut State,
        _client: &Client,
        _resource: &ExtIdleNotifierV1,
        request: ext_idle_notifier_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        let (id, timeout, follows_inhibitors) = match request {
            ext_idle_notifier_v1::Request::GetIdleNotification { id, timeout, .. } => (id, timeout, true),
            ext_idle_notifier_v1::Request::GetInputIdleNotification { id, timeout, .. } => (id, timeout, false),
            ext_idle_notifier_v1::Request::Destroy => return,
            other => {
                opusdm_ipc::debug_log!(LOG_TAG, "idle: unknown notifier request {other:?} ignored");
                return;
            }
        };
        let resource = data_init.init(id, ());
        opusdm_ipc::debug_log!(LOG_TAG, "idle: notification {} of {timeout} ms (inhibitors count: {follows_inhibitors})", resource.id());
        let timeout = Duration::from_millis(u64::from(timeout));
        state.idle.notifications.push(Notification { resource, timeout, follows_inhibitors, since: Instant::now(), idle: false });
    }
}

impl Dispatch<ExtIdleNotificationV1, ()> for State {
    /// `destroy` only: the notification leaves the table in `destroyed`.
    fn request(
        _state: &mut State,
        _client: &Client,
        _resource: &ExtIdleNotificationV1,
        request: ext_idle_notification_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            ext_idle_notification_v1::Request::Destroy => {}
            other => opusdm_ipc::debug_log!(LOG_TAG, "idle: unknown notification request {other:?} ignored"),
        }
    }

    /// The notification was destroyed (or its client died): forgotten.
    fn destroyed(state: &mut State, _client: ClientId, resource: &ExtIdleNotificationV1, _data: &()) {
        state.idle.notifications.retain(|n| &n.resource != resource);
    }
}

impl IdleInhibitHandler for State {
    /// An inhibitor was made on `surface`: it counts from the next tick
    /// while the surface is shown.
    fn inhibit(&mut self, surface: WlSurface) {
        opusdm_ipc::debug_log!(LOG_TAG, "idle: inhibitor on {}", surface.id());
        self.idle.inhibitors.push(surface);
        self.idle_tick();
    }

    /// An inhibitor of `surface` was destroyed: one entry of the surface
    /// goes. A dead surface missing from the table is the legal order
    /// "surface destroyed, tick dropped its entry, inhibitor destroyed"
    /// (debug line); a live one missing is a bookkeeping error (logged).
    fn uninhibit(&mut self, surface: WlSurface) {
        match self.idle.inhibitors.iter().position(|s| s == &surface) {
            Some(i) => {
                self.idle.inhibitors.remove(i);
                opusdm_ipc::debug_log!(LOG_TAG, "idle: inhibitor on {} destroyed", surface.id());
            }
            None if !surface.alive() => {
                opusdm_ipc::debug_log!(LOG_TAG, "idle: inhibitor on {} destroyed after its surface (already dropped by the tick)", surface.id())
            }
            None => opusdm_ipc::err_log!(LOG_TAG, "idle: inhibitor on {} destroyed but not in the table", surface.id()),
        }
        self.idle_tick();
    }
}

delegate_idle_inhibit!(State);
