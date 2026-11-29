//! The screen lock controller of the hub, for both sessions.
//!
//! [`Lock`] is the state machine: `Unlocked / Dimmed / Locked`, the locker
//! child it expects, and what to do for each trigger. It is pure: every
//! [`LockEvent`] gives a list of [`LockAction`]s and nothing else, so its
//! rules are unit tested here without a compositor, an X server or a
//! locker. [`Controller`] runs the actions on a [`LockSystem`] (the real
//! one is `locker::RealSystem`: `opusdm-lock`, the compositor IPC in
//! native, XScreenSaver / backlight / DPMS in X11, the notification hold)
//! and feeds back what the system answers (the pid of a new locker).
//!
//! The lock fails closed: nothing but the locker that the hub started (or
//! adopted) saying `Unlocked` leaves `Locked`; a dead locker is restarted
//! with no give-up limit. See
//! `docs/superpowers/specs/2026-11-29-screen-lock-design.md`.

pub mod dbus;
pub mod locker;
pub mod native;
pub mod x11;

use std::collections::VecDeque;

/// Log tag of the lock controller.
pub const LOG_TAG: &str = "opusdm-hub";

/// Where the threads of the lock (compositor events, X11 idle poll, locker
/// watchers, retry timers) send their events: into the hub owner loop.
pub type EventSink = std::sync::Arc<dyn Fn(LockEvent) + Send + Sync>;

/// The state of the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockState {
    /// Normal desktop.
    Unlocked,
    /// Idle: the screen is dimmed; any input undims without a password.
    Dimmed,
    /// The lock screen is up; only the locker's `Unlocked` leaves it.
    Locked,
}

/// Which session the hub runs in: it decides how the lock is made safe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    /// X11: the locker holds the grabs; the hub dims the backlight, polls
    /// the idle time and switches the monitors off with DPMS.
    X11,
    /// The native compositor: `lock/enter` makes every output black and
    /// sends the input only to the locker; the compositor dims and tracks
    /// the idle time.
    Native,
}

/// The lock settings (`settings.json` Behavior). 0 = never.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockConfig {
    /// Idle seconds before the dim.
    pub dim_secs: u32,
    /// Idle seconds before the lock.
    pub lock_secs: u32,
    /// Seconds without input on the lock screen before the monitors go off.
    pub screen_off_secs: u32,
    /// Lock before suspend.
    pub lock_on_suspend: bool,
}

impl LockConfig {
    /// The lock fields of `behavior`.
    pub fn from_behavior(behavior: &opusdm_ipc::Behavior) -> LockConfig {
        LockConfig {
            dim_secs: behavior.lock_dim_after_secs,
            lock_secs: behavior.lock_after_secs,
            screen_off_secs: behavior.lock_screen_off_after_secs,
            lock_on_suspend: behavior.lock_on_suspend,
        }
    }
}

/// Something that happened, for the controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockEvent {
    /// The `builtin-lock` function ran (Ctrl+Shift+L by default).
    Hotkey,
    /// The dim timer ran out (compositor `idle dim`, X11 idle poll).
    IdleDim,
    /// The lock timer ran out; while locked it is the screen-off timer.
    IdleLock,
    /// Input after a dim or a lock event.
    Active,
    /// The machine is about to suspend (logind `PrepareForSleep(true)`).
    Suspend,
    /// The wait for a safe lock before the suspend ran out.
    SuspendTimeout,
    /// logind `Session.Lock` (`loginctl lock-session`).
    LogindLock,
    /// logind `Session.Unlock`: ignored, the unlock is by password only.
    LogindUnlock,
    /// The system started the locker asked for: its pid.
    LockerSpawned(u32),
    /// The locker could not be started (the reason); a retry comes later.
    LockerSpawnFailed(String),
    /// Time to try starting the locker again after a failure.
    RetryLocker,
    /// Process `pid` says the lock screen is shown (the locker message, or
    /// the compositor's `lock shown` for the current locker).
    LockerShown { pid: u32 },
    /// Native: the compositor drew the current locker on every output.
    CompositorShown,
    /// Native: the compositor drew the lock (black, with or without a
    /// locker) on every output: the desktop is hidden.
    CompositorBlack,
    /// Native: the compositor lost its locker (`pid`, when it said).
    CompositorLockerGone { pid: Option<u32> },
    /// Process `pid` ended (an exited child, an adopted locker gone).
    LockerGone(u32),
    /// Process `pid` says a right password was typed.
    LockerUnlocked { pid: u32 },
    /// A new hub found the session locked: native, the compositor's
    /// `lock locked`; X11, a live locker in the pid file. `live_locker` is
    /// the pid of a live `opusdm-lock` from the pid file, if any.
    HubAdoptLocked { live_locker: Option<u32> },
    /// Native: the hub connection to the compositor was made (again).
    HubConnected,
    /// The settings were saved.
    SettingsChanged(LockConfig),
    /// The number of `org.freedesktop.ScreenSaver` inhibitors held now.
    Inhibitors(u32),
    /// `org.freedesktop.ScreenSaver.SimulateUserActivity`: as input (undim,
    /// a new idle period), nothing while locked.
    UserActivity,
}

/// Something the system must do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockAction {
    /// Start a new `opusdm-lock`; the system answers `LockerSpawned` or
    /// `LockerSpawnFailed`.
    SpawnLocker,
    /// Send `RetryLocker` after a short wait (a failed start, the reason).
    RetryLockerLater(String),
    /// Watch the adopted locker `pid` (not a child of this hub): send
    /// `LockerGone(pid)` when it ends.
    WatchLocker(u32),
    /// End the locker `pid`: the stale locker of an older hub (native
    /// adoption: a new locker replaces it, so it never shows after the
    /// unlock), or the current locker the compositor lost (`why`).
    StopLocker { pid: u32, why: StopWhy },
    /// Native: `lock/enter {"pid"}`; `None` is `"pid": null`, the lock
    /// with no locker (black, no input target), sent at once on every lock.
    EnterNative(Option<u32>),
    /// Native: `lock/exit`.
    ExitNative,
    /// Dim the screen (X11: backlight; native: the compositor dims itself).
    DimOn,
    /// Undim the screen.
    DimOff,
    /// Switch the monitors off.
    ScreenOff,
    /// Switch the monitors on.
    ScreenOn,
    /// The notification server keeps new notifications in its history,
    /// with no popups.
    HoldNotifications,
    /// Popups again.
    ReleaseNotifications,
    /// The lock is safe (or no lock is wanted): let the suspend go on.
    ReleaseSuspendInhibitor,
    /// Hold (`true`) or drop the logind `sleep` delay inhibitor: it is held
    /// only while `lock_on_suspend` is on.
    WantSuspendInhibitor(bool),
    /// The D-Bus inhibitor count that holds the idle timers: native
    /// `idle/inhibit {"count"}` (the count belongs to the hub connection;
    /// sent at every connection), X11 the idle poll. 0 while locked: the
    /// lock screen's screen-off timer is never held.
    SetInhibitors(u32),
    /// The idle timers: native `idle/set`, X11 the idle poll. While locked
    /// the lock timer is the screen-off timer and nothing dims.
    SetIdle { dim_secs: u32, lock_secs: u32 },
}

/// Why a locker is ended ([`LockAction::StopLocker`]), for the log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopWhy {
    /// The locker of a previous hub, replaced by a new one.
    Stale,
    /// The current locker lost the compositor (`locker-gone`) while its
    /// process still runs; its exit starts a new one.
    LockerGone,
}

/// The lock state machine. Pure: see the module doc.
#[derive(Debug)]
pub struct Lock {
    session: Session,
    config: LockConfig,
    state: LockState,
    /// The pid of the current locker (started or adopted), while locked.
    locker: Option<u32>,
    /// A `SpawnLocker` is out and its answer has not come yet.
    spawning: bool,
    /// The current locker said it is shown.
    shown: bool,
    /// The monitors were switched off on the lock screen.
    screen_off: bool,
    /// A suspend waits for the lock to be safe.
    suspend_pending: bool,
    /// Native: the compositor said the lock is drawn on every output.
    black: bool,
    /// `org.freedesktop.ScreenSaver` inhibitors held by D-Bus clients.
    inhibitors: u32,
}

impl Lock {
    /// A controller for `session`, unlocked, with `config`.
    pub fn new(session: Session, config: LockConfig) -> Lock {
        Lock { session, config, state: LockState::Unlocked, locker: None, spawning: false, shown: false, screen_off: false, suspend_pending: false, black: false, inhibitors: 0 }
    }

    /// The current state.
    pub fn state(&self) -> LockState {
        self.state
    }

    /// The pid of the current locker, while locked.
    pub fn locker(&self) -> Option<u32> {
        self.locker
    }

    /// The inhibitor count the idle timers obey now: none while locked.
    fn inhibit_count(&self) -> u32 {
        if self.state == LockState::Locked { return 0; }
        self.inhibitors
    }

    /// The idle timers for the current state.
    pub fn idle_timers(&self) -> LockAction {
        if self.state == LockState::Locked {
            return LockAction::SetIdle { dim_secs: 0, lock_secs: self.config.screen_off_secs };
        }
        LockAction::SetIdle { dim_secs: self.config.dim_secs, lock_secs: self.config.lock_secs }
    }

    /// What to do for `event`.
    pub fn on(&mut self, event: LockEvent) -> Vec<LockAction> {
        match event {
            LockEvent::Hotkey | LockEvent::LogindLock => self.lock_now(),
            LockEvent::IdleDim => self.idle_dim(),
            LockEvent::IdleLock => self.idle_lock(),
            LockEvent::Active => self.active(),
            LockEvent::Suspend => self.suspend(),
            LockEvent::SuspendTimeout => self.release_suspend(),
            LockEvent::LogindUnlock => Vec::new(),
            LockEvent::LockerSpawned(pid) => self.spawned(pid),
            LockEvent::LockerSpawnFailed(reason) => self.spawn_failed(reason),
            LockEvent::RetryLocker => self.retry(),
            LockEvent::LockerShown { pid } => self.shown(pid),
            LockEvent::CompositorShown => match self.locker {
                Some(pid) => self.shown(pid),
                None => Vec::new(),
            },
            LockEvent::CompositorBlack => self.compositor_black(),
            LockEvent::CompositorLockerGone { pid } => self.compositor_locker_gone(pid),
            LockEvent::LockerGone(pid) => self.gone(pid),
            LockEvent::LockerUnlocked { pid } => self.unlocked(pid),
            LockEvent::HubAdoptLocked { live_locker } => self.adopt(live_locker),
            LockEvent::HubConnected => self.connected(),
            LockEvent::SettingsChanged(config) => self.settings(config),
            LockEvent::Inhibitors(count) => self.inhibitors_changed(count),
            LockEvent::UserActivity => self.user_activity(),
        }
    }

    /// Enter `Locked` from `Unlocked` / `Dimmed`: undim, hold the
    /// notifications, start a locker, the lock-screen timers. Nothing when
    /// already locked.
    fn lock_now(&mut self) -> Vec<LockAction> {
        if self.state == LockState::Locked { return Vec::new(); }
        let mut actions = Vec::new();
        // Native: black at once, before the locker exists (it may never
        // start); its pid follows with a second lock/enter.
        if self.session == Session::Native { actions.push(LockAction::EnterNative(None)); }
        actions.extend(self.enter_locked());
        actions.push(LockAction::SpawnLocker);
        self.spawning = true;
        actions.push(self.idle_timers());
        actions
    }

    /// The common part of every way into `Locked`: the state, the undim,
    /// the notification hold (the caller adds the locker and the timers).
    fn enter_locked(&mut self) -> Vec<LockAction> {
        let mut actions = Vec::new();
        if self.state == LockState::Dimmed { actions.push(LockAction::DimOff); }
        self.state = LockState::Locked;
        self.locker = None;
        self.shown = false;
        self.screen_off = false;
        self.black = false;
        actions.push(LockAction::HoldNotifications);
        // The lock screen's timers are never held by an inhibitor.
        if self.inhibitors > 0 { actions.push(LockAction::SetInhibitors(0)); }
        actions
    }

    /// The dim timer: dim when unlocked and dimming is on.
    fn idle_dim(&mut self) -> Vec<LockAction> {
        if self.state != LockState::Unlocked || self.config.dim_secs == 0 { return Vec::new(); }
        self.state = LockState::Dimmed;
        vec![LockAction::DimOn]
    }

    /// The lock timer: lock (idle lock on), or, on the lock screen, switch
    /// the monitors off (screen-off on).
    fn idle_lock(&mut self) -> Vec<LockAction> {
        if self.state != LockState::Locked {
            if self.config.lock_secs == 0 { return Vec::new(); }
            return self.lock_now();
        }
        if self.config.screen_off_secs == 0 || self.screen_off { return Vec::new(); }
        self.screen_off = true;
        vec![LockAction::ScreenOff]
    }

    /// Input after a dim or lock event: undim, or monitors on again.
    fn active(&mut self) -> Vec<LockAction> {
        match self.state {
            LockState::Dimmed => {
                self.state = LockState::Unlocked;
                vec![LockAction::DimOff]
            }
            LockState::Locked if self.screen_off => {
                self.screen_off = false;
                vec![LockAction::ScreenOn]
            }
            _ => Vec::new(),
        }
    }

    /// Before suspend: lock (when wanted) and release the inhibitor once
    /// the lock is safe.
    fn suspend(&mut self) -> Vec<LockAction> {
        if !self.config.lock_on_suspend { return vec![LockAction::ReleaseSuspendInhibitor]; }
        let mut actions = self.lock_now();
        self.suspend_pending = true;
        actions.extend(self.release_if_safe());
        actions
    }

    /// Whether the lock hides the desktop now: native, the compositor drew
    /// the lock on every output (with or without a locker); X11, the
    /// locker holds its grabs and is on screen.
    fn safe(&self) -> bool {
        if self.state != LockState::Locked { return false; }
        match self.session {
            Session::Native => self.black,
            Session::X11 => self.locker.is_some() && self.shown,
        }
    }

    /// Native: the lock is drawn on every output.
    fn compositor_black(&mut self) -> Vec<LockAction> {
        if self.state != LockState::Locked { return Vec::new(); }
        self.black = true;
        self.release_if_safe()
    }

    /// Native: the compositor lost the locker `pid` while its process may
    /// still run (a locker that lost its display): end it, so the exit
    /// starts a new one. Only for the current locker (an old event about a
    /// replaced locker is ignored).
    fn compositor_locker_gone(&mut self, pid: Option<u32>) -> Vec<LockAction> {
        if self.state != LockState::Locked || pid.is_none() || pid != self.locker { return Vec::new(); }
        pid.map(|pid| LockAction::StopLocker { pid, why: StopWhy::LockerGone }).into_iter().collect()
    }

    /// Release a waiting suspend when the lock is safe.
    fn release_if_safe(&mut self) -> Vec<LockAction> {
        if !self.suspend_pending || !self.safe() { return Vec::new(); }
        self.release_suspend()
    }

    /// Release a waiting suspend (safe, timed out or unlocked).
    fn release_suspend(&mut self) -> Vec<LockAction> {
        if !self.suspend_pending { return Vec::new(); }
        self.suspend_pending = false;
        vec![LockAction::ReleaseSuspendInhibitor]
    }

    /// A locker was started: it is the locker now (native: the compositor
    /// gets its pid). A late answer after the unlock is ignored.
    fn spawned(&mut self, pid: u32) -> Vec<LockAction> {
        self.spawning = false;
        if self.state != LockState::Locked { return Vec::new(); }
        self.locker = Some(pid);
        self.shown = false;
        let mut actions = Vec::new();
        if self.session == Session::Native { actions.push(LockAction::EnterNative(Some(pid))); }
        actions.extend(self.release_if_safe());
        actions
    }

    /// The locker could not be started: try again later, for ever.
    fn spawn_failed(&mut self, reason: String) -> Vec<LockAction> {
        self.spawning = false;
        if self.state != LockState::Locked { return Vec::new(); }
        vec![LockAction::RetryLockerLater(reason)]
    }

    /// The retry wait is over: start a locker if one is still missing.
    fn retry(&mut self) -> Vec<LockAction> {
        if self.state != LockState::Locked || self.locker.is_some() || self.spawning { return Vec::new(); }
        self.spawning = true;
        vec![LockAction::SpawnLocker]
    }

    /// The current locker is on screen.
    fn shown(&mut self, pid: u32) -> Vec<LockAction> {
        if self.state != LockState::Locked || self.locker != Some(pid) { return Vec::new(); }
        self.shown = true;
        self.release_if_safe()
    }

    /// Process `pid` ended: when it was the locker of a lock, a new one.
    fn gone(&mut self, pid: u32) -> Vec<LockAction> {
        if self.state != LockState::Locked || self.locker != Some(pid) { return Vec::new(); }
        self.locker = None;
        self.shown = false;
        self.spawning = true;
        vec![LockAction::SpawnLocker]
    }

    /// A right password in the current locker: unlock.
    fn unlocked(&mut self, pid: u32) -> Vec<LockAction> {
        if self.state != LockState::Locked || self.locker != Some(pid) { return Vec::new(); }
        let mut actions = Vec::new();
        if self.session == Session::Native { actions.push(LockAction::ExitNative); }
        if self.screen_off { actions.push(LockAction::ScreenOn); }
        actions.push(LockAction::ReleaseNotifications);
        self.state = LockState::Unlocked;
        self.locker = None;
        self.shown = false;
        self.screen_off = false;
        self.spawning = false;
        self.black = false;
        actions.extend(self.release_suspend());
        if self.inhibitors > 0 { actions.push(LockAction::SetInhibitors(self.inhibitors)); }
        actions.push(self.idle_timers());
        actions
    }

    /// A new hub found the session locked. X11: the live locker of the pid
    /// file is the locker (it re-sends its messages to this hub). Native:
    /// a new locker (the compositor keeps black meanwhile) and the stale
    /// one ended. Already locked: the compositor gets our locker again.
    fn adopt(&mut self, live_locker: Option<u32>) -> Vec<LockAction> {
        if self.state == LockState::Locked {
            return match (self.session, self.locker) {
                (Session::Native, Some(pid)) => vec![LockAction::EnterNative(Some(pid))],
                _ => Vec::new(),
            };
        }
        let mut actions = self.enter_locked();
        // The compositor was locked before this hub: its black is drawn.
        self.black = self.session == Session::Native;
        match (self.session, live_locker) {
            (Session::X11, Some(pid)) => {
                self.locker = Some(pid);
                self.shown = true;
                actions.push(LockAction::WatchLocker(pid));
            }
            (_, stale) => {
                self.spawning = true;
                actions.push(LockAction::SpawnLocker);
                if let Some(pid) = stale { actions.push(LockAction::StopLocker { pid, why: StopWhy::Stale }); }
            }
        }
        actions.push(self.idle_timers());
        actions
    }

    /// Native: a (new) hub connection to the compositor: the inhibitor
    /// count, the timers and, while locked, the locker pid.
    fn connected(&mut self) -> Vec<LockAction> {
        let mut actions = vec![LockAction::SetInhibitors(self.inhibit_count()), self.idle_timers()];
        // A compositor that came back (or a new one) gets the lock again:
        // with the locker, or black with none while it cannot start.
        if self.state == LockState::Locked && self.session == Session::Native {
            actions.push(LockAction::EnterNative(self.locker));
        }
        actions
    }

    /// New settings: new timers when they changed; the logind delay
    /// inhibitor taken or dropped when `lock_on_suspend` changed.
    fn settings(&mut self, config: LockConfig) -> Vec<LockAction> {
        if config == self.config { return Vec::new(); }
        let before = self.idle_timers();
        let suspend_before = self.config.lock_on_suspend;
        self.config = config;
        let after = self.idle_timers();
        let mut actions = Vec::new();
        if before != after { actions.push(after); }
        if suspend_before != config.lock_on_suspend { actions.push(LockAction::WantSuspendInhibitor(config.lock_on_suspend)); }
        actions
    }

    /// The D-Bus inhibitor count changed: the idle timers obey the new one
    /// (not while locked).
    fn inhibitors_changed(&mut self, count: u32) -> Vec<LockAction> {
        if count == self.inhibitors { return Vec::new(); }
        let before = self.inhibit_count();
        self.inhibitors = count;
        let after = self.inhibit_count();
        if before == after { return Vec::new(); }
        vec![LockAction::SetInhibitors(after)]
    }

    /// A client says the user is active: undim, and a new idle period
    /// (the timers sent again restart it). Nothing on the lock screen.
    fn user_activity(&mut self) -> Vec<LockAction> {
        match self.state {
            LockState::Locked => Vec::new(),
            LockState::Dimmed => {
                self.state = LockState::Unlocked;
                vec![LockAction::DimOff, self.idle_timers()]
            }
            LockState::Unlocked => vec![self.idle_timers()],
        }
    }
}

/// What runs the actions of the controller.
pub trait LockSystem {
    /// Start a new locker; its pid.
    fn spawn_locker(&mut self) -> Result<u32, String>;
    /// Run any other action (never `SpawnLocker`).
    fn perform(&mut self, action: &LockAction);
    /// The state is now `state` (the ScreenSaver `GetActive` answer).
    fn state_changed(&mut self, _state: LockState) {}
    /// The current locker said it is on screen (once per locker).
    fn locker_shown(&mut self) {}
}

/// The state machine and the system that runs its actions. Owned by the
/// hub owner loop for the whole run (`Hub::lock`); every event reaches it
/// on that thread, so it needs no lock of its own.
pub struct Controller {
    lock: Lock,
    system: Box<dyn LockSystem + Send>,
}

impl Controller {
    /// A controller for `session` with `config`, running its actions on
    /// `system`.
    pub fn new(session: Session, config: LockConfig, system: Box<dyn LockSystem + Send>) -> Controller {
        Controller { lock: Lock::new(session, config), system }
    }

    /// The current state.
    pub fn state(&self) -> LockState {
        self.lock.state()
    }

    /// The pid of the current locker, while locked.
    pub fn locker(&self) -> Option<u32> {
        self.lock.locker()
    }

    /// Handle `event` and everything the system answers, in order. Every
    /// state change is logged with the event that caused it.
    pub fn handle(&mut self, event: LockEvent) {
        let mut events = VecDeque::from([event]);
        while let Some(event) = events.pop_front() {
            let before = self.lock.state();
            let shown_before = self.lock.shown;
            let what = format!("{event:?}");
            let actions = self.lock.on(event);
            let after = self.lock.state();
            if !shown_before && self.lock.shown { self.system.locker_shown(); }
            if before != after {
                opusdm_ipc::err_log!(LOG_TAG, "lock: {before:?} -> {after:?} ({what})");
                self.system.state_changed(after);
            } else {
                opusdm_ipc::debug_log!(LOG_TAG, "lock: {what} in {after:?}: {actions:?}");
            }
            for action in actions {
                if action != LockAction::SpawnLocker {
                    self.system.perform(&action);
                    continue;
                }
                match self.system.spawn_locker() {
                    Ok(pid) => events.push_back(LockEvent::LockerSpawned(pid)),
                    Err(e) => events.push_back(LockEvent::LockerSpawnFailed(e)),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use LockAction::*;

    const LOCKER: u32 = 4242;

    /// The test settings: dim at 5 s, lock at 10 s, screen off after 30 s.
    fn config() -> LockConfig {
        LockConfig { dim_secs: 5, lock_secs: 10, screen_off_secs: 30, lock_on_suspend: true }
    }

    /// A machine for `session`, already told the hub is connected.
    fn machine(session: Session) -> Lock {
        let mut lock = Lock::new(session, config());
        lock.on(LockEvent::HubConnected);
        lock
    }

    /// Lock `lock` with the hotkey and answer the spawn with `LOCKER`.
    fn locked(session: Session) -> Lock {
        let mut lock = machine(session);
        lock.on(LockEvent::Hotkey);
        lock.on(LockEvent::LockerSpawned(LOCKER));
        lock
    }

    #[test]
    fn hotkey_locks() {
        let mut lock = machine(Session::Native);
        let actions = lock.on(LockEvent::Hotkey);
        assert_eq!(lock.state(), LockState::Locked);
        assert_eq!(actions, vec![EnterNative(None), HoldNotifications, SpawnLocker, SetIdle { dim_secs: 0, lock_secs: 30 }]);
        assert_eq!(lock.on(LockEvent::LockerSpawned(LOCKER)), vec![EnterNative(Some(LOCKER))]);
        assert_eq!(lock.locker(), Some(LOCKER));
        // X11 has no lock/enter: the locker's grabs are the lock.
        let mut x = machine(Session::X11);
        x.on(LockEvent::Hotkey);
        assert_eq!(x.on(LockEvent::LockerSpawned(LOCKER)), vec![]);
        // A second hotkey while locked does nothing.
        assert_eq!(lock.on(LockEvent::Hotkey), vec![]);
        assert_eq!(lock.on(LockEvent::LogindLock), vec![]);
    }

    #[test]
    fn idle_dims_then_locks() {
        let mut lock = Lock::new(Session::X11, config());
        assert_eq!(lock.on(LockEvent::HubConnected), vec![SetInhibitors(0), SetIdle { dim_secs: 5, lock_secs: 10 }]);
        assert_eq!(lock.on(LockEvent::IdleDim), vec![DimOn]);
        assert_eq!(lock.state(), LockState::Dimmed);
        assert_eq!(lock.on(LockEvent::IdleLock), vec![DimOff, HoldNotifications, SpawnLocker, SetIdle { dim_secs: 0, lock_secs: 30 }]);
        assert_eq!(lock.state(), LockState::Locked);
    }

    #[test]
    fn input_after_dim_undims_without_lock() {
        let mut lock = machine(Session::X11);
        lock.on(LockEvent::IdleDim);
        assert_eq!(lock.on(LockEvent::Active), vec![DimOff]);
        assert_eq!(lock.state(), LockState::Unlocked);
        assert_eq!(lock.on(LockEvent::Active), vec![], "input with nothing dimmed does nothing");
    }

    #[test]
    fn lock_after_zero_never_locks_on_idle() {
        let mut lock = Lock::new(Session::Native, LockConfig { lock_secs: 0, ..config() });
        assert_eq!(lock.on(LockEvent::HubConnected), vec![SetInhibitors(0), SetIdle { dim_secs: 5, lock_secs: 0 }]);
        lock.on(LockEvent::IdleDim);
        assert_eq!(lock.on(LockEvent::IdleLock), vec![]);
        assert_eq!(lock.state(), LockState::Dimmed);
        // Dim 0 never dims either.
        let mut lock = Lock::new(Session::Native, LockConfig { dim_secs: 0, ..config() });
        assert_eq!(lock.on(LockEvent::IdleDim), vec![]);
        assert_eq!(lock.state(), LockState::Unlocked);
    }

    #[test]
    fn unlock_only_from_the_locker() {
        let mut lock = locked(Session::Native);
        for event in [LockEvent::Active, LockEvent::Hotkey, LockEvent::IdleDim, LockEvent::HubConnected, LockEvent::LockerUnlocked { pid: 1 }, LockEvent::LockerGone(1)] {
            lock.on(event);
            assert_eq!(lock.state(), LockState::Locked);
        }
        let actions = lock.on(LockEvent::LockerUnlocked { pid: LOCKER });
        assert_eq!(lock.state(), LockState::Unlocked);
        assert_eq!(actions, vec![ExitNative, ReleaseNotifications, SetIdle { dim_secs: 5, lock_secs: 10 }]);
        assert_eq!(lock.locker(), None);
        // The locker exits after its ack: nothing is restarted.
        assert_eq!(lock.on(LockEvent::LockerGone(LOCKER)), vec![]);
        // X11: no lock/exit.
        let mut x = locked(Session::X11);
        assert_eq!(x.on(LockEvent::LockerUnlocked { pid: LOCKER }), vec![ReleaseNotifications, SetIdle { dim_secs: 5, lock_secs: 10 }]);
    }

    #[test]
    fn logind_unlock_is_ignored() {
        let mut lock = machine(Session::Native);
        assert_eq!(lock.on(LockEvent::LogindLock), vec![EnterNative(None), HoldNotifications, SpawnLocker, SetIdle { dim_secs: 0, lock_secs: 30 }]);
        lock.on(LockEvent::LockerSpawned(LOCKER));
        assert_eq!(lock.on(LockEvent::LogindUnlock), vec![]);
        assert_eq!(lock.state(), LockState::Locked);
    }

    #[test]
    fn locker_gone_while_locked_respawns_and_stays_locked() {
        let mut lock = locked(Session::Native);
        assert_eq!(lock.on(LockEvent::LockerGone(LOCKER)), vec![SpawnLocker]);
        assert_eq!(lock.state(), LockState::Locked);
        assert_eq!(lock.on(LockEvent::LockerSpawned(LOCKER + 1)), vec![EnterNative(Some(LOCKER + 1))]);
        // The old pid means nothing any more.
        assert_eq!(lock.on(LockEvent::LockerUnlocked { pid: LOCKER }), vec![]);
        assert_eq!(lock.state(), LockState::Locked);
        // A failed start is retried, again and again, never given up.
        assert_eq!(lock.on(LockEvent::LockerGone(LOCKER + 1)), vec![SpawnLocker]);
        for _ in 0..5 {
            assert_eq!(lock.on(LockEvent::LockerSpawnFailed("no binary".into())), vec![RetryLockerLater("no binary".into())]);
            assert_eq!(lock.on(LockEvent::RetryLocker), vec![SpawnLocker]);
        }
        assert_eq!(lock.state(), LockState::Locked);
        // A retry after the lock ended does nothing.
        let mut lock = locked(Session::X11);
        lock.on(LockEvent::LockerUnlocked { pid: LOCKER });
        assert_eq!(lock.on(LockEvent::RetryLocker), vec![]);
    }

    #[test]
    fn a_new_hub_adopts_a_locked_native_session() {
        // The compositor tells the new hub it is locked: a new locker, its
        // pid to the compositor, notifications held, the lock timers.
        let mut lock = machine(Session::Native);
        let actions = lock.on(LockEvent::HubAdoptLocked { live_locker: None });
        assert_eq!(lock.state(), LockState::Locked);
        assert_eq!(actions, vec![HoldNotifications, SpawnLocker, SetIdle { dim_secs: 0, lock_secs: 30 }]);
        assert_eq!(lock.on(LockEvent::LockerSpawned(LOCKER)), vec![EnterNative(Some(LOCKER))]);
        // A stale locker of the old hub is replaced and ended.
        let mut lock = machine(Session::Native);
        let actions = lock.on(LockEvent::HubAdoptLocked { live_locker: Some(77) });
        assert_eq!(actions, vec![HoldNotifications, SpawnLocker, StopLocker { pid: 77, why: StopWhy::Stale }, SetIdle { dim_secs: 0, lock_secs: 30 }]);
        // Locked already (the compositor connection came back): the
        // compositor gets our locker again.
        let mut lock = locked(Session::Native);
        assert_eq!(lock.on(LockEvent::HubConnected), vec![SetInhibitors(0), SetIdle { dim_secs: 0, lock_secs: 30 }, EnterNative(Some(LOCKER))]);
        assert_eq!(lock.on(LockEvent::HubAdoptLocked { live_locker: None }), vec![EnterNative(Some(LOCKER))]);
    }

    #[test]
    fn x11_adopts_a_live_locker_from_the_pid_file() {
        let mut lock = machine(Session::X11);
        let actions = lock.on(LockEvent::HubAdoptLocked { live_locker: Some(LOCKER) });
        assert_eq!(lock.state(), LockState::Locked);
        assert_eq!(actions, vec![HoldNotifications, WatchLocker(LOCKER), SetIdle { dim_secs: 0, lock_secs: 30 }]);
        assert_eq!(lock.locker(), Some(LOCKER));
        // Its Unlocked (re-sent to whichever hub answers) unlocks.
        assert_eq!(lock.on(LockEvent::LockerUnlocked { pid: LOCKER }), vec![ReleaseNotifications, SetIdle { dim_secs: 5, lock_secs: 10 }]);
        // Its death while locked starts a new one.
        let mut lock = machine(Session::X11);
        lock.on(LockEvent::HubAdoptLocked { live_locker: Some(LOCKER) });
        assert_eq!(lock.on(LockEvent::LockerGone(LOCKER)), vec![SpawnLocker]);
        // X11 with no live locker: nothing to adopt (the runtime never
        // sends the event then), and a bare event starts a locker.
        let mut lock = machine(Session::X11);
        assert_eq!(lock.on(LockEvent::HubAdoptLocked { live_locker: None }), vec![HoldNotifications, SpawnLocker, SetIdle { dim_secs: 0, lock_secs: 30 }]);
    }

    #[test]
    fn screen_off_after_30_s_on_the_lock_screen() {
        let mut lock = locked(Session::X11);
        lock.on(LockEvent::LockerShown { pid: LOCKER });
        // The lock timer is the screen-off timer while locked (SetIdle 0/30
        // at the lock): when it runs out the monitors go off.
        assert_eq!(lock.on(LockEvent::IdleLock), vec![ScreenOff]);
        assert_eq!(lock.on(LockEvent::IdleLock), vec![]);
        assert_eq!(lock.on(LockEvent::Active), vec![ScreenOn]);
        assert_eq!(lock.state(), LockState::Locked);
        assert_eq!(lock.on(LockEvent::Active), vec![]);
        // Off at the unlock: on again.
        lock.on(LockEvent::IdleLock);
        assert_eq!(lock.on(LockEvent::LockerUnlocked { pid: LOCKER }), vec![ScreenOn, ReleaseNotifications, SetIdle { dim_secs: 5, lock_secs: 10 }]);
        // Screen off 0 = never.
        let mut lock = Lock::new(Session::X11, LockConfig { screen_off_secs: 0, ..config() });
        lock.on(LockEvent::Hotkey);
        lock.on(LockEvent::LockerSpawned(LOCKER));
        assert_eq!(lock.on(LockEvent::IdleLock), vec![]);
    }

    #[test]
    fn suspend_waits_for_a_safe_lock() {
        // Native: safe once the compositor drew the lock on every output,
        // with or without a locker.
        let mut lock = machine(Session::Native);
        assert_eq!(lock.on(LockEvent::Suspend)[0], EnterNative(None));
        assert_eq!(lock.on(LockEvent::LockerSpawned(LOCKER)), vec![EnterNative(Some(LOCKER))]);
        assert_eq!(lock.on(LockEvent::CompositorBlack), vec![ReleaseSuspendInhibitor]);
        // A locker that cannot start does not keep the suspend waiting.
        let mut lock = machine(Session::Native);
        lock.on(LockEvent::Suspend);
        lock.on(LockEvent::LockerSpawnFailed("missing".into()));
        assert_eq!(lock.on(LockEvent::CompositorBlack), vec![ReleaseSuspendInhibitor]);
        // X11: safe when the locker is shown (grabs held).
        let mut lock = machine(Session::X11);
        lock.on(LockEvent::Suspend);
        assert_eq!(lock.on(LockEvent::LockerSpawned(LOCKER)), vec![]);
        assert_eq!(lock.on(LockEvent::LockerShown { pid: LOCKER }), vec![ReleaseSuspendInhibitor]);
        assert_eq!(lock.on(LockEvent::SuspendTimeout), vec![]);
        // Already locked and shown: at once. Timed out: released anyway.
        assert_eq!(lock.on(LockEvent::Suspend), vec![ReleaseSuspendInhibitor]);
        let mut lock = machine(Session::X11);
        lock.on(LockEvent::Suspend);
        assert_eq!(lock.on(LockEvent::SuspendTimeout), vec![ReleaseSuspendInhibitor]);
        // No lock before suspend wanted.
        let mut lock = Lock::new(Session::X11, LockConfig { lock_on_suspend: false, ..config() });
        assert_eq!(lock.on(LockEvent::Suspend), vec![ReleaseSuspendInhibitor]);
        assert_eq!(lock.state(), LockState::Unlocked);
    }

    #[test]
    fn native_locks_black_at_once_even_when_no_locker_starts() {
        let mut lock = machine(Session::Native);
        let actions = lock.on(LockEvent::Hotkey);
        assert_eq!(actions.first(), Some(&EnterNative(None)), "black before the spawn: {actions:?}");
        assert_eq!(lock.on(LockEvent::LockerSpawnFailed("missing".into())), vec![RetryLockerLater("missing".into())]);
        assert_eq!(lock.state(), LockState::Locked);
        assert_eq!(lock.on(LockEvent::Hotkey), vec![], "already locked (black)");
        // A compositor connection made again gets the black lock again.
        assert_eq!(lock.on(LockEvent::HubConnected), vec![SetInhibitors(0), SetIdle { dim_secs: 0, lock_secs: 30 }, EnterNative(None)]);
        // The locker starts at last.
        assert_eq!(lock.on(LockEvent::RetryLocker), vec![SpawnLocker]);
        assert_eq!(lock.on(LockEvent::LockerSpawned(LOCKER)), vec![EnterNative(Some(LOCKER))]);
    }

    #[test]
    fn a_locker_that_lost_its_display_is_ended_only_when_current() {
        let mut lock = locked(Session::Native);
        assert_eq!(lock.on(LockEvent::CompositorLockerGone { pid: Some(LOCKER) }), vec![StopLocker { pid: LOCKER, why: StopWhy::LockerGone }]);
        assert_eq!(lock.on(LockEvent::CompositorLockerGone { pid: Some(LOCKER + 9) }), vec![], "an old locker");
        assert_eq!(lock.on(LockEvent::CompositorLockerGone { pid: None }), vec![]);
        lock.on(LockEvent::LockerUnlocked { pid: LOCKER });
        assert_eq!(lock.on(LockEvent::CompositorLockerGone { pid: Some(LOCKER) }), vec![], "unlocked: nothing");
    }

    #[test]
    fn settings_change_the_timers_but_not_while_locked() {
        let mut lock = machine(Session::Native);
        let newer = LockConfig { dim_secs: 50, lock_secs: 60, ..config() };
        assert_eq!(lock.on(LockEvent::SettingsChanged(config())), vec![], "same values: nothing sent");
        assert_eq!(lock.on(LockEvent::SettingsChanged(newer)), vec![SetIdle { dim_secs: 50, lock_secs: 60 }]);
        let mut lock = locked(Session::Native);
        assert_eq!(lock.on(LockEvent::SettingsChanged(LockConfig { screen_off_secs: 5, ..newer })), vec![SetIdle { dim_secs: 0, lock_secs: 5 }]);
        assert_eq!(lock.on(LockEvent::LockerUnlocked { pid: LOCKER }).last(), Some(&SetIdle { dim_secs: 50, lock_secs: 60 }));
    }

    #[test]
    fn dbus_inhibitors_hold_the_idle_timers_but_not_the_lock_screen() {
        let mut lock = machine(Session::X11);
        assert_eq!(lock.on(LockEvent::Inhibitors(1)), vec![SetInhibitors(1)]);
        assert_eq!(lock.on(LockEvent::Inhibitors(1)), vec![], "no change");
        assert_eq!(lock.on(LockEvent::Inhibitors(2)), vec![SetInhibitors(2)]);
        // Locked: the screen-off timer is never held.
        let actions = lock.on(LockEvent::Hotkey);
        assert!(actions.contains(&SetInhibitors(0)), "{actions:?}");
        assert_eq!(lock.on(LockEvent::Inhibitors(3)), vec![], "counted, not sent while locked");
        lock.on(LockEvent::LockerSpawned(LOCKER));
        let actions = lock.on(LockEvent::LockerUnlocked { pid: LOCKER });
        assert!(actions.contains(&SetInhibitors(3)), "the count again after the unlock: {actions:?}");
        assert_eq!(lock.on(LockEvent::HubConnected)[0], SetInhibitors(3), "a new compositor connection gets the count");
        assert_eq!(lock.on(LockEvent::Inhibitors(0)), vec![SetInhibitors(0)]);
        // No inhibitor: the lock sends nothing new (unchanged actions).
        let mut lock = machine(Session::Native);
        assert!(!lock.on(LockEvent::Hotkey).iter().any(|a| matches!(a, SetInhibitors(_))));
    }

    #[test]
    fn simulate_user_activity_undims_and_restarts_the_timers() {
        let mut lock = machine(Session::Native);
        assert_eq!(lock.on(LockEvent::UserActivity), vec![SetIdle { dim_secs: 5, lock_secs: 10 }]);
        lock.on(LockEvent::IdleDim);
        assert_eq!(lock.on(LockEvent::UserActivity), vec![DimOff, SetIdle { dim_secs: 5, lock_secs: 10 }]);
        assert_eq!(lock.state(), LockState::Unlocked);
        let mut lock = locked(Session::Native);
        assert_eq!(lock.on(LockEvent::UserActivity), vec![], "never on the lock screen");
        assert_eq!(lock.state(), LockState::Locked);
    }

    #[test]
    fn lock_on_suspend_takes_and_drops_the_sleep_inhibitor() {
        let mut lock = machine(Session::Native);
        assert_eq!(lock.on(LockEvent::SettingsChanged(LockConfig { lock_on_suspend: false, ..config() })), vec![WantSuspendInhibitor(false)]);
        assert_eq!(lock.on(LockEvent::Suspend), vec![ReleaseSuspendInhibitor], "no lock before suspend");
        assert_eq!(lock.state(), LockState::Unlocked);
        assert_eq!(lock.on(LockEvent::SettingsChanged(LockConfig { lock_on_suspend: true, dim_secs: 50, ..config() })), vec![SetIdle { dim_secs: 50, lock_secs: 10 }, WantSuspendInhibitor(true)]);
    }

    /// A system that records what it is asked and gives pids from 100.
    struct FakeSystem {
        log: std::sync::Arc<std::sync::Mutex<Vec<LockAction>>>,
        states: std::sync::Arc<std::sync::Mutex<Vec<LockState>>>,
        next_pid: u32,
        fail: bool,
        /// How many times `locker_shown` was called.
        shown: std::sync::Arc<std::sync::Mutex<u32>>,
    }

    impl LockSystem for FakeSystem {
        /// The next pid, or an error when told to fail.
        fn spawn_locker(&mut self) -> Result<u32, String> {
            self.log.lock().unwrap().push(SpawnLocker);
            if self.fail { return Err("no binary".into()); }
            self.next_pid += 1;
            Ok(self.next_pid)
        }

        /// Record `action`.
        fn perform(&mut self, action: &LockAction) {
            self.log.lock().unwrap().push(action.clone());
        }

        /// Record the new state.
        fn state_changed(&mut self, state: LockState) {
            self.states.lock().unwrap().push(state);
        }

        /// Count the call.
        fn locker_shown(&mut self) {
            *self.shown.lock().unwrap() += 1;
        }
    }

    #[test]
    fn the_controller_feeds_the_spawned_pid_back() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let states = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let system = FakeSystem { log: log.clone(), states: states.clone(), next_pid: 100, fail: false, shown: Default::default() };
        let mut c = Controller::new(Session::Native, config(), Box::new(system));
        c.handle(LockEvent::Hotkey);
        assert_eq!(*log.lock().unwrap(), vec![EnterNative(None), HoldNotifications, SpawnLocker, SetIdle { dim_secs: 0, lock_secs: 30 }, EnterNative(Some(101))]);
        c.handle(LockEvent::LockerUnlocked { pid: 101 });
        assert_eq!(c.state(), LockState::Unlocked);
        assert_eq!(*states.lock().unwrap(), vec![LockState::Locked, LockState::Unlocked], "each state change reaches the system");
        let log2 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut c = Controller::new(Session::X11, config(), Box::new(FakeSystem { log: log2.clone(), states: Default::default(), next_pid: 0, fail: true, shown: Default::default() }));
        c.handle(LockEvent::Hotkey);
        assert_eq!(log2.lock().unwrap().last(), Some(&RetryLockerLater("no binary".into())));
        assert_eq!(c.state(), LockState::Locked);
    }

    #[test]
    fn the_system_hears_once_that_the_current_locker_is_shown() {
        let shown = std::sync::Arc::new(std::sync::Mutex::new(0));
        let system = FakeSystem { log: Default::default(), states: Default::default(), next_pid: 100, fail: false, shown: shown.clone() };
        let mut c = Controller::new(Session::X11, config(), Box::new(system));
        c.handle(LockEvent::Hotkey);
        c.handle(LockEvent::LockerShown { pid: 999 });
        assert_eq!(*shown.lock().unwrap(), 0, "not the current locker");
        c.handle(LockEvent::LockerShown { pid: 101 });
        c.handle(LockEvent::LockerShown { pid: 101 });
        assert_eq!(*shown.lock().unwrap(), 1, "once per locker");
        c.handle(LockEvent::LockerGone(101));
        c.handle(LockEvent::LockerShown { pid: 102 });
        assert_eq!(*shown.lock().unwrap(), 2, "the next locker too");
    }
}
