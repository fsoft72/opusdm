//! The X11 side of the lock: one worker thread that polls the idle time
//! with the XScreenSaver extension (the compositor does it in native),
//! dims the laptop backlight through `opusdm-brightness` (saved and
//! restored; no backlight: no dim, logged once) and switches the monitors
//! off and on with DPMS.
//!
//! Ownership: the worker thread owns its own x11rb connection, the
//! backlight and the timers for the whole run of the hub; the controller
//! keeps the [`X11Link`] (the sending end of its command channel). When
//! the link is dropped the worker restores the backlight and ends. When the
//! X connection fails the worker logs it and ends: the lock still works by
//! hotkey (the locker holds the grabs), only the idle events stop.

use super::{EventSink, LockEvent, LOG_TAG};
use opusdm_brightness::Backend;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::dpms::{ConnectionExt as _, DPMSMode};
use x11rb::protocol::screensaver::ConnectionExt as _;

/// Poll interval after a dim or lock event (input must undim quickly).
const FAST_POLL: Duration = Duration::from_millis(200);
/// Wait between two polls in the short in-between states (a timer set but
/// none due: nothing to count down to).
const SLOW_POLL: Duration = Duration::from_secs(1);
/// Wait for a command when no timer runs.
const IDLE_WAIT: Duration = Duration::from_secs(5);
/// Poll interval while the monitors are off (the X server wakes them on
/// input by itself; the hub only needs to notice it).
const SCREEN_OFF_POLL: Duration = Duration::from_secs(2);
/// Server idle time below the expected one (the last value plus the wall
/// time since that poll) by more than this, in ms, means input happened
/// during a long wait even when the idle time grew.
const INPUT_SLACK_MS: u64 = 500;
/// File in `$XDG_RUNTIME_DIR` holding the backlight saved by the dim, so a
/// hub killed while dimmed is undone by the next hub.
pub const BACKLIGHT_STATE_FILE: &str = "opusdm-lock-backlight";
/// Steps of the dim ramp, and the wait between two.
const DIM_STEPS: u32 = 8;
const DIM_STEP: Duration = Duration::from_millis(250);
/// The dimmed backlight, in percent of the saved one.
const DIM_PERCENT: u32 = 40;

/// What the controller asks the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum X11Cmd {
    /// New idle timers, in seconds (0 = never); a new idle period starts.
    SetIdle { dim_secs: u32, lock_secs: u32 },
    /// Dim the backlight.
    DimOn,
    /// Restore the backlight.
    DimOff,
    /// DPMS off.
    ScreenOff,
    /// DPMS on.
    ScreenOn,
    /// The D-Bus inhibitor count: above 0 holds the dim and lock timers.
    Inhibit(u32),
}

/// The idle timers on top of the XScreenSaver idle time: the dim event
/// once, the lock event once, `Active` at the first input after either. A
/// new [`IdleTracker::set`] starts a new idle period (as `idle/set` does in
/// the compositor), so the screen-off timer counts from the lock.
#[derive(Debug, Default)]
pub struct IdleTracker {
    dim_ms: u64,
    lock_ms: u64,
    /// The server idle time when the period started.
    base_ms: u64,
    /// A new period starts at the next poll (after `set`): the base is the
    /// idle time read then, so the timers count from `set`, not from the
    /// last input before it (a hub started on an idle session).
    restart: bool,
    last_ms: u64,
    dim_sent: bool,
    lock_sent: bool,
    /// A D-Bus inhibitor is held: no dim, no lock.
    inhibited: bool,
}

impl IdleTracker {
    /// New timers; returns `Active` when a dim or lock event was out.
    pub fn set(&mut self, dim_secs: u32, lock_secs: u32) -> Option<LockEvent> {
        let was_out = self.dim_sent || self.lock_sent;
        self.dim_ms = u64::from(dim_secs) * 1000;
        self.lock_ms = u64::from(lock_secs) * 1000;
        self.restart = true;
        self.dim_sent = false;
        self.lock_sent = false;
        was_out.then_some(LockEvent::Active)
    }

    /// An inhibitor is held (`true`) or not any more. Each change starts a
    /// new idle period (as in the compositor); returns `Active` when a dim
    /// or lock event was out.
    pub fn inhibit(&mut self, on: bool) -> Option<LockEvent> {
        if self.inhibited == on { return None; }
        self.inhibited = on;
        let was_out = self.dim_sent || self.lock_sent;
        self.restart = true;
        self.dim_sent = false;
        self.lock_sent = false;
        was_out.then_some(LockEvent::Active)
    }

    /// The server says nobody touched anything for `idle_ms`: the events
    /// that are due (none while inhibited). [`IdleTracker::update_after`]
    /// with no wall time since the last poll.
    pub fn update(&mut self, idle_ms: u64) -> Vec<LockEvent> {
        self.update_after(idle_ms, 0)
    }

    /// [`IdleTracker::update`] for a poll `elapsed_ms` after the last one:
    /// an idle time smaller than the last one, or (a long wait) smaller
    /// than the last one plus `elapsed_ms` by more than
    /// [`INPUT_SLACK_MS`], is input since the last poll.
    pub fn update_after(&mut self, idle_ms: u64, elapsed_ms: u64) -> Vec<LockEvent> {
        let mut events = Vec::new();
        let expected = self.last_ms.saturating_add(elapsed_ms);
        if idle_ms < self.last_ms || idle_ms.saturating_add(INPUT_SLACK_MS) < expected {
            // Input since the last poll: a new idle period.
            self.base_ms = 0;
            if self.dim_sent || self.lock_sent { events.push(LockEvent::Active); }
            self.dim_sent = false;
            self.lock_sent = false;
        }
        self.last_ms = idle_ms;
        if self.restart {
            self.base_ms = idle_ms;
            self.restart = false;
        }
        if self.inhibited { return events; }
        let idle = idle_ms.saturating_sub(self.base_ms);
        if !self.lock_sent && self.lock_ms > 0 && idle >= self.lock_ms {
            self.lock_sent = true;
            events.push(LockEvent::IdleLock);
        } else if !self.dim_sent && !self.lock_sent && self.dim_ms > 0 && idle >= self.dim_ms {
            self.dim_sent = true;
            events.push(LockEvent::IdleDim);
        }
        events
    }

    /// How long to wait before the next poll: after a dim or lock event
    /// [`FAST_POLL`] (input must undim quickly); a new period not started
    /// yet (after `set` / `inhibit`) [`FAST_POLL`] too; otherwise the whole
    /// time left to the next timer (at least [`FAST_POLL`]). Input during
    /// that wait only moves the deadline later (the idle time read then is
    /// smaller), so no poll in between is needed: the next one computes
    /// the time left again.
    pub fn next_poll(&self) -> Duration {
        if self.dim_sent || self.lock_sent || self.restart { return FAST_POLL; }
        if self.inhibited { return IDLE_WAIT; }
        let idle = self.last_ms.saturating_sub(self.base_ms);
        let due = [self.dim_ms, self.lock_ms].into_iter().filter(|t| *t > idle).min();
        match due {
            Some(t) => Duration::from_millis(t - idle).max(FAST_POLL),
            None if self.dim_ms == 0 && self.lock_ms == 0 => IDLE_WAIT,
            None => SLOW_POLL,
        }
    }
}

/// The backlight dim: saved at the start (also in `state_file`), ramped
/// down in [`DIM_STEPS`], restored at once. With no backlight it does
/// nothing (logged once).
pub struct Dimmer {
    backlight: Option<Box<dyn Backend>>,
    /// Where the saved value is kept while dimmed (`None`: memory only).
    state_file: Option<std::path::PathBuf>,
    /// The backlight before the dim, while dimmed.
    saved: Option<u8>,
    step: u32,
    no_backlight_logged: bool,
}

impl Dimmer {
    /// A dimmer on `backlight`, keeping the saved value in `state_file`.
    pub fn new(backlight: Option<Box<dyn Backend>>, state_file: Option<std::path::PathBuf>) -> Dimmer {
        Dimmer { backlight, state_file, saved: None, step: 0, no_backlight_logged: false }
    }

    /// Put back a backlight value that a previous hub saved and never
    /// restored (killed while dimmed), then forget it. Logged.
    pub fn restore_leftover(&mut self) {
        let Some(file) = &self.state_file else {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: no runtime dir for the saved backlight, nothing to restore");
            return;
        };
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: cannot read {} ({e}): a backlight left dimmed by a previous hub is not restored", file.display());
                return;
            }
        };
        if let Err(e) = std::fs::remove_file(file) {
            opusdm_ipc::err_log!(LOG_TAG, "lock: cannot remove {} ({e}): its value may be restored again by the next hub", file.display());
        }
        let Ok(percent) = text.trim().parse::<u8>() else {
            opusdm_ipc::err_log!(LOG_TAG, "lock: {} holds {text:?}, not a backlight value; ignored", file.display());
            return;
        };
        let Some(backlight) = &self.backlight else {
            opusdm_ipc::err_log!(LOG_TAG, "lock: a previous hub left the backlight dimmed (saved {percent}%) but there is no backlight now");
            return;
        };
        match backlight.set(percent) {
            Ok(()) => opusdm_ipc::err_log!(LOG_TAG, "lock: restored the backlight to {percent}%, left dimmed by a previous hub"),
            Err(e) => opusdm_ipc::err_log!(LOG_TAG, "lock: cannot restore the backlight to {percent}% left dimmed by a previous hub: {e}"),
        }
    }

    /// Start the dim: save the backlight. Returns whether a ramp runs.
    pub fn on(&mut self) -> bool {
        let Some(backlight) = &self.backlight else {
            if !self.no_backlight_logged {
                opusdm_ipc::err_log!(LOG_TAG, "lock: no laptop backlight, the screen is not dimmed before the lock");
                self.no_backlight_logged = true;
            }
            return false;
        };
        if self.saved.is_some() { return self.step < DIM_STEPS; }
        match backlight.get() {
            Ok(percent) => {
                self.saved = Some(percent);
                self.step = 0;
                if let Some(file) = &self.state_file {
                    if let Err(e) = std::fs::write(file, format!("{percent}\n")) {
                        opusdm_ipc::err_log!(LOG_TAG, "lock: cannot keep the saved backlight in {}: {e} (a hub killed while dimmed leaves it dim)", file.display());
                    }
                }
                true
            }
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "lock: cannot read the backlight, no dim: {e}");
                false
            }
        }
    }

    /// One step of the ramp; returns whether more steps follow.
    pub fn step(&mut self) -> bool {
        let (Some(backlight), Some(saved)) = (&self.backlight, self.saved) else { return false };
        if self.step >= DIM_STEPS { return false; }
        self.step += 1;
        let target = u32::from(saved) * DIM_PERCENT / 100;
        let value = u32::from(saved) - (u32::from(saved) - target) * self.step / DIM_STEPS;
        let percent = opusdm_brightness::clamp_percent(u8::try_from(value).unwrap_or(saved));
        if let Err(e) = backlight.set(percent) {
            opusdm_ipc::err_log!(LOG_TAG, "lock: cannot dim the backlight: {e}");
            return false;
        }
        self.step < DIM_STEPS
    }

    /// Restore the saved backlight (nothing when not dimmed).
    pub fn off(&mut self) {
        let (Some(backlight), Some(saved)) = (&self.backlight, self.saved.take()) else { return };
        if let Err(e) = backlight.set(saved) {
            opusdm_ipc::err_log!(LOG_TAG, "lock: cannot restore the backlight to {saved}%: {e}");
            return;
        }
        if let Some(file) = &self.state_file {
            if let Err(e) = std::fs::remove_file(file) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    opusdm_ipc::err_log!(LOG_TAG, "lock: cannot remove {}: {e}", file.display());
                }
            }
        }
    }
}

/// The controller's handle on the worker.
pub struct X11Link {
    tx: mpsc::Sender<X11Cmd>,
}

impl X11Link {
    /// Send `cmd` to the worker (logged when it is gone).
    pub fn send(&self, cmd: X11Cmd) {
        if self.tx.send(cmd).is_err() {
            opusdm_ipc::err_log!(LOG_TAG, "lock: the X11 idle worker is gone, {cmd:?} not done");
        }
    }
}

/// The backlight of this run: the laptop panel under `/sys/class/backlight`
/// (release builds); debug builds use only `OPUSDM_LOCK_TEST_BACKLIGHT` (a
/// fake sysfs tree for the sandbox), never the real panel.
fn backlight() -> Option<Box<dyn Backend>> {
    #[cfg(debug_assertions)]
    let root = match std::env::var_os("OPUSDM_LOCK_TEST_BACKLIGHT") {
        Some(root) => std::path::PathBuf::from(root),
        None => {
            opusdm_ipc::err_log!(LOG_TAG, "lock: debug build without OPUSDM_LOCK_TEST_BACKLIGHT: the real backlight is never touched, no dim");
            return None;
        }
    };
    #[cfg(not(debug_assertions))]
    let root = std::path::PathBuf::from(opusdm_brightness::backend::SYSFS_ROOT);
    match opusdm_brightness::backend::Sysfs::find(&root) {
        Ok(b) => Some(Box::new(b)),
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "lock: no laptop backlight in {} ({e}), the screen is not dimmed before the lock", root.display());
            None
        }
    }
}

/// Start the worker; `sink` gets its idle events.
pub fn start(sink: EventSink) -> Result<X11Link, String> {
    let (conn, screen) = x11rb::connect(None).map_err(|e| format!("cannot connect to the X server for the idle time: {e}"))?;
    let root = conn.setup().roots.get(screen).map(|s| s.root).ok_or("the X server has no such screen")?;
    let saver = conn
        .screensaver_query_version(1, 1)
        .map_err(|e| e.to_string())
        .and_then(|c| c.reply().map_err(|e| e.to_string()));
    if let Err(e) = &saver {
        opusdm_ipc::err_log!(LOG_TAG, "lock: no XScreenSaver extension ({e}): no dim and no lock on idle (Ctrl+Shift+L still locks)");
    }
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("opusdm-lock-x11".into())
        .spawn(move || {
            let state_file = opusdm_ipc::lock::pid_file().and_then(|p| p.parent().map(|d| d.join(BACKLIGHT_STATE_FILE)));
            let mut dimmer = Dimmer::new(backlight(), state_file);
            dimmer.restore_leftover();
            let mut worker = Worker { conn, root, saver: saver.is_ok(), dimmer, idle: IdleTracker::default(), sink, dpms_enabled_by_us: false, screen_off: false, last_poll: None };
            worker.run(&rx);
        })
        .map_err(|e| format!("cannot start the X11 idle worker: {e}"))?;
    Ok(X11Link { tx })
}

/// The worker thread's state.
struct Worker {
    conn: x11rb::rust_connection::RustConnection,
    root: u32,
    /// The XScreenSaver extension answered.
    saver: bool,
    dimmer: Dimmer,
    idle: IdleTracker,
    sink: EventSink,
    /// DPMS was disabled and the worker enabled it to switch the monitors off.
    dpms_enabled_by_us: bool,
    /// The monitors were switched off (the idle poll slows down).
    screen_off: bool,
    /// When the idle time was last read (input detection over long waits).
    last_poll: Option<Instant>,
}

impl Worker {
    /// Commands and polls until the link is dropped or X fails.
    fn run(&mut self, rx: &mpsc::Receiver<X11Cmd>) {
        let mut ramping = false;
        let mut next_ramp = Instant::now();
        loop {
            let mut wait = match (self.saver, self.screen_off) {
                (false, _) => IDLE_WAIT,
                (true, true) => SCREEN_OFF_POLL,
                (true, false) => self.idle.next_poll(),
            };
            if ramping { wait = wait.min(next_ramp.saturating_duration_since(Instant::now())); }
            match rx.recv_timeout(wait) {
                Ok(cmd) => ramping = self.command(cmd, ramping),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if ramping && Instant::now() >= next_ramp {
                ramping = self.dimmer.step();
                next_ramp = Instant::now() + DIM_STEP;
            }
            if !self.saver { continue; }
            if let Err(e) = self.poll() {
                opusdm_ipc::err_log!(LOG_TAG, "lock: the X11 idle time cannot be read any more ({e}): no dim and no lock on idle from now on");
                self.saver = false;
            }
        }
        self.dimmer.off();
        opusdm_ipc::debug_log!(LOG_TAG, "lock: X11 idle worker stopped");
    }

    /// Run `cmd`; returns whether the dim ramp runs.
    fn command(&mut self, cmd: X11Cmd, ramping: bool) -> bool {
        match cmd {
            X11Cmd::SetIdle { dim_secs, lock_secs } => {
                if let Some(e) = self.idle.set(dim_secs, lock_secs) { (self.sink)(e); }
                ramping
            }
            X11Cmd::DimOn => self.dimmer.on(),
            X11Cmd::DimOff => {
                self.dimmer.off();
                false
            }
            X11Cmd::ScreenOff => {
                self.screen(false);
                ramping
            }
            X11Cmd::ScreenOn => {
                self.screen(true);
                ramping
            }
            X11Cmd::Inhibit(count) => {
                opusdm_ipc::debug_log!(LOG_TAG, "lock: X11 idle timers held by {count} D-Bus inhibitor(s)");
                if let Some(e) = self.idle.inhibit(count > 0) { (self.sink)(e); }
                ramping
            }
        }
    }

    /// Read the idle time and send the events that are due.
    fn poll(&mut self) -> Result<(), String> {
        let info = self.conn.screensaver_query_info(self.root).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
        let now = Instant::now();
        let elapsed = self.last_poll.map_or(0, |t| u64::try_from(now.duration_since(t).as_millis()).unwrap_or(u64::MAX));
        self.last_poll = Some(now);
        for event in self.idle.update_after(u64::from(info.ms_since_user_input), elapsed) {
            (self.sink)(event);
        }
        Ok(())
    }

    /// DPMS on or off; a disabled DPMS is enabled for the off and disabled
    /// again after the on, so the server's own timeouts stay as they were.
    fn screen(&mut self, on: bool) {
        self.screen_off = !on;
        if let Err(e) = self.dpms(on) {
            opusdm_ipc::err_log!(LOG_TAG, "lock: cannot switch the monitors {} with DPMS: {e}", if on { "on" } else { "off" });
        }
    }

    /// [`Worker::screen`] with the errors.
    fn dpms(&mut self, on: bool) -> Result<(), String> {
        let capable = self.conn.dpms_capable().map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
        if !capable.capable { return Err("the X server has no DPMS".into()); }
        if on {
            self.conn.dpms_force_level(DPMSMode::ON).map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())?;
            if self.dpms_enabled_by_us {
                self.conn.dpms_disable().map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())?;
                self.dpms_enabled_by_us = false;
            }
            opusdm_ipc::debug_log!(LOG_TAG, "lock: monitors on (DPMS)");
            return Ok(());
        }
        let info = self.conn.dpms_info().map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
        if !info.state {
            self.conn.dpms_enable().map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())?;
            self.dpms_enabled_by_us = true;
        }
        self.conn.dpms_force_level(DPMSMode::OFF).map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())?;
        opusdm_ipc::err_log!(LOG_TAG, "lock: monitors off (DPMS) on the lock screen");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opusdm_brightness::fake::FakeBackend;

    #[test]
    fn the_idle_tracker_dims_then_locks_once_and_input_is_active() {
        let mut t = IdleTracker::default();
        assert_eq!(t.set(5, 10), None);
        assert_eq!(t.update(0), vec![]);
        assert_eq!(t.update(1000), vec![]);
        assert_eq!(t.update(5000), vec![LockEvent::IdleDim]);
        assert_eq!(t.update(6000), vec![]);
        assert_eq!(t.update(10_000), vec![LockEvent::IdleLock]);
        assert_eq!(t.update(11_000), vec![]);
        assert_eq!(t.next_poll(), FAST_POLL);
        // Input: the server idle time goes back.
        assert_eq!(t.update(100), vec![LockEvent::Active]);
        assert_eq!(t.update(200), vec![]);
    }

    #[test]
    fn a_new_period_starts_at_set_so_the_screen_off_counts_from_the_lock() {
        let mut t = IdleTracker::default();
        t.set(5, 10);
        t.update(0);
        assert_eq!(t.update(10_000), vec![LockEvent::IdleLock]);
        // At the lock: no dim, screen off after 30 s from now, and the lock
        // event that was out is closed with Active.
        assert_eq!(t.set(0, 30), Some(LockEvent::Active));
        assert_eq!(t.update(10_200), vec![]);
        assert_eq!(t.update(40_000), vec![]);
        assert_eq!(t.update(40_200), vec![LockEvent::IdleLock]);
        // 0 = never.
        let mut t = IdleTracker::default();
        t.set(0, 0);
        assert_eq!(t.update(1_000_000), vec![]);
        assert_eq!(t.next_poll(), IDLE_WAIT);
    }

    #[test]
    fn a_hub_started_on_an_idle_session_counts_from_its_start() {
        let mut t = IdleTracker::default();
        t.set(5, 10);
        // Nobody touched the session for an hour before the hub started.
        assert_eq!(t.update(3_600_000), vec![]);
        assert_eq!(t.update(3_604_000), vec![]);
        assert_eq!(t.update(3_605_000), vec![LockEvent::IdleDim]);
        assert_eq!(t.update(3_610_000), vec![LockEvent::IdleLock]);
    }

    #[test]
    fn a_dbus_inhibitor_holds_the_idle_timers_and_its_end_starts_a_new_period() {
        let mut t = IdleTracker::default();
        t.set(5, 10);
        assert_eq!(t.update(0), vec![]);
        assert_eq!(t.update(5_000), vec![LockEvent::IdleDim]);
        // An inhibitor while dimmed: undim, then nothing however long.
        assert_eq!(t.inhibit(true), Some(LockEvent::Active));
        assert_eq!(t.inhibit(true), None, "no change");
        assert_eq!(t.update(6_000), vec![]);
        assert_eq!(t.update(60_000), vec![]);
        assert_eq!(t.next_poll(), IDLE_WAIT);
        // Its end: the timers count from now.
        assert_eq!(t.inhibit(false), None);
        assert_eq!(t.update(61_000), vec![]);
        assert_eq!(t.update(65_000), vec![]);
        assert_eq!(t.update(66_000), vec![LockEvent::IdleDim]);
        assert_eq!(t.update(71_000), vec![LockEvent::IdleLock]);
    }

    #[test]
    fn a_backlight_left_dimmed_by_a_killed_hub_is_restored_at_start() {
        let td = tempfile::tempdir().unwrap();
        let file = td.path().join(BACKLIGHT_STATE_FILE);
        // A hub dimmed from 90% and was killed at 36%.
        let fake = FakeBackend::new(90);
        let mut first = Dimmer::new(Some(Box::new(fake)), Some(file.clone()));
        assert!(first.on());
        while first.step() {}
        drop(first);
        let fake = FakeBackend::new(36);
        let applied = fake.applied_handle();
        let mut next = Dimmer::new(Some(Box::new(fake)), Some(file.clone()));
        next.restore_leftover();
        assert_eq!(*applied.lock().unwrap(), vec![90]);
        assert!(!file.exists());
        // Nothing left: nothing done.
        next.restore_leftover();
        assert_eq!(applied.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_dimmer_saves_ramps_and_restores_the_backlight() {
        let fake = FakeBackend::new(80);
        let applied = fake.applied_handle();
        let td = tempfile::tempdir().unwrap();
        let file = td.path().join(BACKLIGHT_STATE_FILE);
        let mut d = Dimmer::new(Some(Box::new(fake)), Some(file.clone()));
        assert!(d.on());
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), "80", "the saved value is kept on disk while dimmed");
        let mut steps = 0;
        while d.step() { steps += 1; }
        assert_eq!(steps + 1, DIM_STEPS);
        assert_eq!(applied.lock().unwrap().last(), Some(&32), "40% of 80");
        d.off();
        assert_eq!(applied.lock().unwrap().last(), Some(&80), "restored");
        assert!(!file.exists(), "forgotten once restored");
        // Off twice: nothing more.
        let n = applied.lock().unwrap().len();
        d.off();
        assert_eq!(applied.lock().unwrap().len(), n);
        // No backlight: nothing, no panic.
        let mut d = Dimmer::new(None, None);
        assert!(!d.on());
        assert!(!d.step());
        d.off();
    }

    #[test]
    fn the_idle_poll_waits_the_whole_time_left_and_input_moves_the_deadline() {
        let mut t = IdleTracker::default();
        t.set(300, 600);
        assert_eq!(t.next_poll(), FAST_POLL, "the new period starts at the next poll");
        assert_eq!(t.update(0), vec![]);
        assert_eq!(t.next_poll(), Duration::from_secs(300), "the whole time to the dim");
        // The poll comes at the deadline but the user typed meanwhile: the
        // server idle time is small, the dim is 300 s after that input.
        assert_eq!(t.update(40_000), vec![]);
        assert_eq!(t.next_poll(), Duration::from_secs(260));
        assert_eq!(t.update(300_000), vec![LockEvent::IdleDim]);
        assert_eq!(t.next_poll(), FAST_POLL, "dimmed: input must undim quickly");
        // Input: a new period, the whole time again.
        assert_eq!(t.update(100), vec![LockEvent::Active]);
        assert_eq!(t.next_poll(), Duration::from_millis(299_900));
        // Dim off: the lock timer.
        t.set(0, 600);
        t.update(1_000);
        assert_eq!(t.next_poll(), Duration::from_secs(600));
        // Never below the fast poll.
        t.update(600_900);
        assert_eq!(t.next_poll(), FAST_POLL);
        // Inhibited: the long wait; no timers: the long wait.
        t.inhibit(true);
        t.update(600_000);
        assert_eq!(t.next_poll(), IDLE_WAIT);
        let mut t = IdleTracker::default();
        t.set(0, 0);
        t.update(0);
        assert_eq!(t.next_poll(), IDLE_WAIT);
    }

    #[test]
    fn a_leftover_backlight_file_that_cannot_be_read_is_logged_not_fatal() {
        let td = tempfile::tempdir().unwrap();
        // A directory in place of the file: read_to_string fails (not NotFound).
        let file = td.path().join(BACKLIGHT_STATE_FILE);
        std::fs::create_dir(&file).unwrap();
        let fake = FakeBackend::new(50);
        let applied = fake.applied_handle();
        let mut d = Dimmer::new(Some(Box::new(fake)), Some(file.clone()));
        d.restore_leftover();
        assert!(applied.lock().unwrap().is_empty(), "nothing restored");
        assert!(file.exists(), "left in place");
    }

    #[test]
    fn input_during_a_long_wait_is_seen_even_when_the_idle_time_grew() {
        let mut t = IdleTracker::default();
        t.set(0, 600);
        // The period starts on a session idle for 300 s (an inhibitor ended).
        assert_eq!(t.update(300_000), vec![]);
        assert_eq!(t.next_poll(), Duration::from_secs(600));
        // 600 s later the server says 500 s: the user typed 100 s after the
        // start. The lock is 600 s after that input, not after the start.
        assert_eq!(t.update_after(500_000, 600_000), vec![]);
        assert_eq!(t.next_poll(), Duration::from_secs(100));
        // No input: the idle time grew with the wall time (jitter is fine).
        assert_eq!(t.update_after(599_800, 100_000), vec![]);
        assert_eq!(t.update_after(600_000, 200), vec![LockEvent::IdleLock]);
    }
}
