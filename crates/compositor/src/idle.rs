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
//!
//! The hub timers (`idle/set {"dim_secs", "lock_secs"}`, hub connection
//! only) run on the same input and the same inhibit state: after
//! `dim_secs` without input the hub gets `{"event":"idle","state":"dim"}`
//! and every output gets a black overlay that ramps to `DIM_ALPHA` over
//! `DIM_RAMP` (`State::dim_alpha`, drawn by `backend/scene.rs`, not while
//! locked: the lock is black); after `lock_secs`, `"lock"`. A value of 0
//! never fires; no timer runs before the first `idle/set`. The end of an
//! idle period after a `dim` or `lock` (any input, the start of an
//! inhibition, a new `idle/set`) sends `"active"` and clears the overlay.
//! The inhibit state counts both a shown Wayland inhibitor surface and the
//! external inhibitors the hub reports (`idle/inhibit {"count"}`, D-Bus
//! ScreenSaver clients; dropped to 0 when the hub that reported it goes
//! or is replaced); it holds the hub timers and the
//! `get_idle_notification` ones alike. While locked only the locker's own
//! surfaces can inhibit: nothing else is shown.
//!
//! Ownership of the hub timers: plain data (durations, instants, a count)
//! in `Idle`, owned by `State` for the whole run. No hub object is kept:
//! each event goes through `IpcServer::send_to_hub`; with no hub connected
//! the event is lost and logged, the timers and the overlay go on (any
//! input still clears the overlay), and a new hub sends `idle/set` again.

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

/// Time the dim overlay takes to go from clear to `DIM_ALPHA`.
pub const DIM_RAMP: Duration = Duration::from_secs(2);

/// Opacity of the black dim overlay at the end of the ramp.
pub const DIM_ALPHA: f32 = 0.6;

/// The hub idle timers (`idle/set`) and the external inhibitor count
/// (`idle/inhibit`); see the module comment.
#[derive(Debug)]
struct HubIdle {
    /// Time without input before `dim`; `None` never (0 or no `idle/set`).
    dim: Option<Duration>,
    /// Time without input before `lock`; `None` never.
    lock: Option<Duration>,
    /// Start of the current idle period: the last input, `idle/set`, or
    /// the end of an inhibition.
    since: Instant,
    /// True once `dim` was sent in this idle period.
    dim_sent: bool,
    /// True once `lock` was sent in this idle period.
    lock_sent: bool,
    /// When the dim overlay started (the `dim` event); `None` while undimmed.
    dimmed_at: Option<Instant>,
    /// External inhibitors reported by the hub.
    external: u32,
    /// The hub connection that reported `external`: when the hub goes or
    /// another one takes its place the count is dropped (`idle_tick`).
    external_from: Option<u64>,
}

impl HubIdle {
    /// No timer, no inhibitor.
    fn new(now: Instant) -> HubIdle {
        HubIdle { dim: None, lock: None, since: now, dim_sent: false, lock_sent: false, dimmed_at: None, external: 0, external_from: None }
    }

    /// True when a timer is set.
    fn timers_set(&self) -> bool {
        self.dim.is_some() || self.lock.is_some()
    }

    /// Ends the idle period at `now`: the timers start again, the overlay
    /// goes; true when `dim` or `lock` was sent in it (`active` is due).
    fn end_period(&mut self, now: Instant) -> bool {
        self.since = now;
        self.dimmed_at = None;
        let due = self.dim_sent || self.lock_sent;
        self.dim_sent = false;
        self.lock_sent = false;
        due
    }

    /// The events due at `now` (`dim` before `lock`), not while
    /// `inhibited`; `dim` is skipped once `lock` was sent.
    fn due(&mut self, now: Instant, inhibited: bool) -> Vec<&'static str> {
        if inhibited || !self.timers_set() { return Vec::new(); }
        let idle_for = now.saturating_duration_since(self.since);
        let mut events = Vec::new();
        if !self.dim_sent && !self.lock_sent && self.dim.is_some_and(|d| idle_for >= d) {
            self.dim_sent = true;
            self.dimmed_at = Some(now);
            events.push("dim");
        }
        if !self.lock_sent && self.lock.is_some_and(|l| idle_for >= l) {
            self.lock_sent = true;
            events.push("lock");
        }
        events
    }

    /// The opacity of the dim overlay at `now`: `None` while undimmed, else
    /// the ramp from 0 to `DIM_ALPHA` over `DIM_RAMP`.
    fn dim_alpha(&self, now: Instant) -> Option<f32> {
        let start = self.dimmed_at?;
        let part = now.saturating_duration_since(start).as_secs_f32() / DIM_RAMP.as_secs_f32();
        Some(DIM_ALPHA * part.clamp(0.0, 1.0))
    }
}

/// A timer of `secs` seconds; `None` for 0 (never).
fn _timer(secs: u32) -> Option<Duration> {
    if secs == 0 { return None; }
    Some(Duration::from_secs(u64::from(secs)))
}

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
    /// True while a shown inhibitor surface or an external inhibitor
    /// suspends idle.
    inhibited: bool,
    /// The hub timers and the external inhibitor count.
    hub: HubIdle,
}

impl Idle {
    /// Creates the `ext_idle_notifier_v1` and `zwp_idle_inhibit_manager_v1`
    /// globals on `display`.
    pub fn new(display: &DisplayHandle) -> Idle {
        let global = display.create_global::<State, ExtIdleNotifierV1, ()>(IDLE_NOTIFIER_VERSION, ());
        let inhibit = IdleInhibitManagerState::new::<State>(display);
        Idle { _notifier_global: global, _inhibit_manager: inhibit, notifications: Vec::new(), inhibitors: Vec::new(), inhibited: false, hub: HubIdle::new(Instant::now()) }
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
    /// timers start again at `now`. The hub idle period ends either way;
    /// true when `active` is due to the hub. Nothing when it does not
    /// change.
    fn set_inhibited(&mut self, inhibited: bool, now: Instant) -> bool {
        if self.inhibited == inhibited { return false; }
        self.inhibited = inhibited;
        opusdm_ipc::debug_log!(LOG_TAG, "idle: inhibited {inhibited} ({} inhibitor surface(s), {} external)", self.inhibitors.len(), self.hub.external);
        for n in self.notifications.iter_mut().filter(|n| n.follows_inhibitors) {
            n.since = now;
            if inhibited && n.idle {
                n.idle = false;
                n.resource.resumed();
                opusdm_ipc::debug_log!(LOG_TAG, "idle: notification {} resumed (inhibited)", n.resource.id());
            }
        }
        self.hub.end_period(now)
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
    /// notifications resume and their timers start again, the hub idle
    /// period ends (`active` after a `dim` or `lock`, the dim overlay
    /// goes) and outputs powered off are turned on (not while the session
    /// is paused: the resume comes here again).
    pub fn idle_activity(&mut self) {
        let now = Instant::now();
        self.idle.activity(now);
        if self.idle.hub.end_period(now) {
            self._idle_send("active", "input");
        }
        if !self.outputs_off { return; }
        if !self.session_active {
            // The releases of a session pause; `session_resumed` comes here again.
            opusdm_ipc::debug_log!(LOG_TAG, "idle: activity while the session is paused: the outputs are powered on at the resume");
            return;
        }
        if let Err(e) = self.outputs_power(true, "input") {
            opusdm_ipc::err_log!(LOG_TAG, "idle: input while the outputs are off, but they could not be turned on: {e}");
        }
    }

    /// `idle/set {"dim_secs", "lock_secs"}` from the hub: the hub timers (0 =
    /// never). A new idle period starts now; when `dim` or `lock` was sent
    /// in the one it ends, the hub gets `active` and the overlay goes.
    pub fn idle_set(&mut self, dim_secs: u32, lock_secs: u32) {
        let now = Instant::now();
        self.idle.hub.dim = _timer(dim_secs);
        self.idle.hub.lock = _timer(lock_secs);
        opusdm_ipc::debug_log!(LOG_TAG, "idle: hub timers set: dim after {dim_secs} s, lock after {lock_secs} s (0 = never)");
        if self.idle.hub.end_period(now) {
            self._idle_send("active", "new timers");
        }
        self.idle_tick();
    }

    /// `idle/inhibit {"count"}` from the hub: the number of external
    /// inhibitors (D-Bus ScreenSaver clients). The inhibit state is
    /// evaluated at once.
    pub fn idle_inhibit(&mut self, count: u32) {
        if self.idle.hub.external != count {
            opusdm_ipc::debug_log!(LOG_TAG, "idle: external inhibitors {} -> {count}", self.idle.hub.external);
        }
        self.idle.hub.external = count;
        self.idle.hub.external_from = self.ipc.hub_id();
        self.idle_tick();
    }

    /// Drops the external inhibitor count when the hub that reported it is
    /// gone or replaced (a new hub starts from 0 and may never send
    /// `idle/inhibit {"count":0}`): logged; the inhibit state follows in
    /// the same tick.
    fn _drop_stale_external(&mut self) {
        if self.idle.hub.external == 0 { return; }
        let hub = self.ipc.hub_id();
        if hub.is_some() && hub == self.idle.hub.external_from { return; }
        opusdm_ipc::err_log!(LOG_TAG, "idle: the hub that reported {} external inhibitor(s) is gone, the count is reset to 0", self.idle.hub.external);
        self.idle.hub.external = 0;
        self.idle.hub.external_from = None;
    }

    /// The opacity of the dim overlay now (`None`: not dimmed).
    pub fn dim_alpha(&self) -> Option<f32> {
        self.idle.hub.dim_alpha(Instant::now())
    }

    /// Sends `{"event":"idle","state": state}` to the hub (`why` for the
    /// log); with no hub connected it is lost, logged.
    fn _idle_send(&mut self, state: &'static str, why: &str) {
        if self.ipc.send_to_hub(&serde_json::json!({"event": "idle", "state": state})) {
            opusdm_ipc::debug_log!(LOG_TAG, "idle: {state} sent to the hub ({why})");
            return;
        }
        opusdm_ipc::err_log!(LOG_TAG, "idle: {state} ({why}) not sent: no hub connected");
    }

    /// Run by `refresh` on every tick: drops dead notifications and
    /// inhibitor surfaces, evaluates the inhibit state (a shown inhibitor
    /// surface, `_idle_surface_shown`, or an external inhibitor) and sends
    /// the `idled` and the hub events that are due.
    pub fn idle_tick(&mut self) {
        self._drop_stale_external();
        let hub_idle = self.idle.hub.timers_set() || self.idle.hub.external > 0;
        if self.idle.notifications.is_empty() && self.idle.inhibitors.is_empty() && !self.idle.inhibited && !hub_idle { return; }
        let now = Instant::now();
        self.idle.notifications.retain(|n| n.resource.is_alive());
        let before = self.idle.inhibitors.len();
        self.idle.inhibitors.retain(|s| s.alive());
        if self.idle.inhibitors.len() != before {
            opusdm_ipc::debug_log!(LOG_TAG, "idle: {} dead inhibitor surface(s) dropped", before - self.idle.inhibitors.len());
        }
        let shown = self.idle.inhibitors.iter().any(|s| self._idle_surface_shown(s));
        let inhibited = shown || self.idle.hub.external > 0;
        if self.idle.set_inhibited(inhibited, now) {
            self._idle_send("active", "inhibited");
        }
        self.idle.fire_due(now);
        for event in self.idle.hub.due(now, inhibited) {
            if event == "dim" {
                opusdm_ipc::debug_log!(LOG_TAG, "idle: dim overlay on (ramp {} ms)", DIM_RAMP.as_millis());
            }
            self._idle_send(event, "no input");
        }
    }

    /// True when `surface` is shown: its root surface (subsurface parents,
    /// then the root of a popup) is a window in the space, or a layer
    /// surface with a buffer in the layer map of an output. While locked
    /// only a surface of the locker is shown (the scene is black).
    fn _idle_surface_shown(&self, surface: &WlSurface) -> bool {
        if self.locked() && !self.is_locker_surface(surface) { return false; }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dim_comes_before_lock_and_each_once() {
        let t0 = Instant::now();
        let mut hub = HubIdle::new(t0);
        hub.dim = _timer(1);
        hub.lock = _timer(2);
        assert!(hub.due(t0 + Duration::from_millis(500), false).is_empty());
        assert_eq!(hub.due(t0 + Duration::from_secs(1), false), vec!["dim"]);
        assert!(hub.due(t0 + Duration::from_millis(1500), false).is_empty(), "dim only once");
        assert_eq!(hub.due(t0 + Duration::from_secs(2), false), vec!["lock"]);
        assert!(hub.due(t0 + Duration::from_secs(9), false).is_empty(), "lock only once");
        assert!(hub.end_period(t0 + Duration::from_secs(9)), "active is due");
        assert!(!hub.end_period(t0 + Duration::from_secs(9)), "a second end sends nothing");
    }

    #[test]
    fn both_due_in_one_tick_come_in_order_and_zero_is_never() {
        let t0 = Instant::now();
        let mut hub = HubIdle::new(t0);
        hub.dim = _timer(1);
        hub.lock = _timer(2);
        assert_eq!(hub.due(t0 + Duration::from_secs(5), false), vec!["dim", "lock"]);
        let mut never = HubIdle::new(t0);
        never.dim = _timer(0);
        never.lock = _timer(0);
        assert!(never.due(t0 + Duration::from_secs(3600), false).is_empty());
    }

    #[test]
    fn inhibited_holds_the_hub_timers() {
        let t0 = Instant::now();
        let mut hub = HubIdle::new(t0);
        hub.dim = _timer(1);
        assert!(hub.due(t0 + Duration::from_secs(5), true).is_empty());
        assert_eq!(hub.due(t0 + Duration::from_secs(5), false), vec!["dim"]);
    }

    #[test]
    fn the_dim_ramps_over_two_seconds() {
        let t0 = Instant::now();
        let mut hub = HubIdle::new(t0);
        assert_eq!(hub.dim_alpha(t0), None);
        hub.dim = _timer(1);
        let at = t0 + Duration::from_secs(1);
        hub.due(at, false);
        assert_eq!(hub.dim_alpha(at), Some(0.0));
        let half = hub.dim_alpha(at + DIM_RAMP / 2).unwrap_or(0.0);
        assert!((half - DIM_ALPHA / 2.0).abs() < 0.01, "half way: {half}");
        assert_eq!(hub.dim_alpha(at + DIM_RAMP * 3), Some(DIM_ALPHA));
        hub.end_period(at + DIM_RAMP);
        assert_eq!(hub.dim_alpha(at + DIM_RAMP), None, "input clears the dim");
    }
}
