//! Output layouts from `screens.json` (the profiles the screen manager saves).
//! Pure part: the monitor of a connector (`monitor_from_connector`), the
//! layout to use for a set of monitors (`choose_layout`) and its
//! sanitising (`sanitise_layout`), the refresh rate of a mode (`rate_mode`).
//! State part: the connected monitors and the layout set now (`Screens`),
//! the backend that turns monitors on and off (`OutputBackend`), and the
//! operations of the state that set a layout (startup, hot plug, IPC
//! `outputs/apply`, `reload`), the same for every backend: the backend only
//! sets modes, `State::add_layout_output` / `change_outputs` /
//! `remove_output` do the rest.
//!
//! Ownership: `State::screens` owns the `Screens` for the whole run, and
//! with it the backend (`Box<dyn OutputBackend>`); the DRM backend's one
//! holds a clone of the shared GPU slot, which is empty once the GPU is
//! released at exit (every call then fails, logged). The backend is taken
//! out of `Screens` only for the length of `_set_layout` and put back on
//! every path. The compositor never writes `screens.json`.

use std::path::Path;

use opusdm_screen::parse::edid_id_from_hex;
use opusdm_screen::store::{profile_key, profiles_path, Profiles};
use opusdm_screen::{modes, same_rate, Layout, Mode, Monitor, MonitorConfig, Rotation};
use serde_json::{json, Value};
use smithay::output::{Mode as OutputMode, Output, Scale};
use smithay::utils::Transform;

use crate::outputs::OutputChange;
use crate::state::{State, LOG_TAG};

/// The layout scale of a monitor drawn at Wayland scale 1.
const SCALE_ONE: f64 = 1.0;

/// Whether the compositor draws outputs at a scale other than 1: the
/// renderer (scene, damage trackers, cursor) draws at the scale of the
/// output. With it off a scale in the layout is refused and scale 1 is
/// used (the switch for a revert).
pub const FRACTIONAL_SCALE_DRAWN: bool = true;

/// The smallest and the largest Wayland scale an output takes.
const MIN_WL_SCALE: f64 = 1.0;
const MAX_WL_SCALE: f64 = 4.0;

/// The Wayland scale of a layout `scale` (the `xrandr --scale` factor: 0.5
/// is Wayland scale 2), rounded to 1/120 as the `wp_fractional_scale`
/// protocol sends it. A layout scale that is not a positive number gives 1.
pub fn wl_scale(scale: f64) -> f64 {
    if !scale.is_finite() || scale <= 0.0 { return 1.0; }
    (120.0 / scale).round() / 120.0
}

/// The output scale for the Wayland scale `wl`: integer 1 when it is 1,
/// else fractional.
pub fn output_scale(wl: f64) -> Scale {
    if (wl - 1.0).abs() < 1e-6 { Scale::Integer(1) } else { Scale::Fractional(wl) }
}

/// The monitor of the connector `name`: its EDID id (`edid_id_from_hex` of
/// the lowercase hex of `edid`, the name when there is no EDID or it is too
/// short), its resolutions in the order of `modes` (`(width, height, Hz)`,
/// one entry per resolution, its rates highest first, without repeats) and
/// the resolution it prefers.
pub fn monitor_from_connector(name: &str, edid: Option<&[u8]>, modes: &[(u32, u32, f64)], preferred: Option<(u32, u32)>) -> Monitor {
    let hex: String = edid.unwrap_or_default().iter().map(|b| format!("{b:02x}")).collect();
    let mut grouped: Vec<Mode> = Vec::new();
    for (w, h, rate) in modes {
        match grouped.iter_mut().find(|m| (m.width, m.height) == (*w, *h)) {
            Some(mode) if mode.rates.iter().any(|r| same_rate(*r, *rate)) => {}
            Some(mode) => mode.rates.push(*rate),
            None => grouped.push(Mode { width: *w, height: *h, rates: vec![*rate] }),
        }
    }
    for mode in &mut grouped {
        mode.rates.sort_by(|a, b| b.total_cmp(a));
    }
    Monitor { name: name.to_string(), edid_id: edid_id_from_hex(&hex, name), modes: grouped, preferred }
}

/// The rate of `mode` nearest to `rate` (the first listed one, the highest,
/// when no rate is asked); `rate` itself (0 when none) when the mode lists
/// no rate.
pub fn rate_mode(mode: &Mode, rate: Option<f64>) -> f64 {
    let Some(first) = mode.rates.first().copied() else { return rate.unwrap_or(0.0) };
    let Some(wanted) = rate else { return first };
    mode.rates.iter().copied().min_by(|a, b| (a - wanted).abs().total_cmp(&(b - wanted).abs())).unwrap_or(first)
}

/// The layout to set on `monitors`: the profile saved for them in
/// `profiles` (same EDID ids, adapted to their port names: `saved_layout`),
/// else every monitor on side by side (`modes::extend` of the defaults);
/// then made usable by `sanitise_layout`. The problems found are returned.
pub fn choose_layout(monitors: &[Monitor], profiles: Option<&Profiles>) -> (Layout, Vec<String>) {
    choose_layout_from(monitors, profiles, &Layout::default())
}

/// `choose_layout` for a set of monitors that changed while `current` was
/// set (a hot plug): with no saved profile, `modes::extend` of `current`,
/// so the monitors already on keep their left to right order, their
/// settings and the primary one, and a new monitor goes on the right.
pub fn choose_layout_from(monitors: &[Monitor], profiles: Option<&Profiles>, current: &Layout) -> (Layout, Vec<String>) {
    let (usable, mut errors) = _with_modes(monitors);
    let wanted = match profiles.and_then(|p| saved_layout(&usable, p)) {
        Some(layout) => layout,
        None => match modes::extend(&usable, current) {
            Ok(layout) => layout,
            Err(e) => {
                errors.push(format!("the monitors cannot be extended: {e}"));
                Layout::default()
            }
        },
    };
    let (layout, sanitise_errors) = sanitise_layout(wanted, &usable);
    errors.extend(sanitise_errors);
    (layout, errors)
}

/// The monitors of `monitors` that list a resolution, and an error for
/// each one that lists none (it cannot be turned on).
fn _with_modes(monitors: &[Monitor]) -> (Vec<Monitor>, Vec<String>) {
    let (usable, empty): (Vec<Monitor>, Vec<Monitor>) = monitors.iter().cloned().partition(|m| !m.modes.is_empty());
    (usable, empty.iter().map(|m| format!("{} lists no resolution, left off", m.name)).collect())
}

/// The layout of `profiles` saved for `monitors` (the same EDID ids), each
/// setting given the port name of its monitor (by name and EDID id, else by
/// EDID id alone, as `Layout::remapped_to`), not validated: the caller
/// sanitises it, so a bad saved setting is reported instead of skipped.
/// `None` when no profile has the key of `monitors`.
pub fn saved_layout(monitors: &[Monitor], profiles: &Profiles) -> Option<Layout> {
    let key = profile_key(monitors);
    let profile = profiles.profiles.iter().find(|p| p.key == key)?;
    let mut taken: Vec<&str> = Vec::new();
    let mut layout = Layout::default();
    for config in &profile.layout.monitors {
        let pick = |same_name: bool| {
            monitors.iter().find(|m| !taken.contains(&m.name.as_str()) && m.edid_id == config.edid_id && (!same_name || m.name == config.name))
        };
        let Some(monitor) = pick(true).or_else(|| pick(false)) else { continue };
        taken.push(&monitor.name);
        let mut config = config.clone();
        config.name = monitor.name.clone();
        layout.monitors.push(config);
    }
    Some(layout)
}

/// `layout` made usable on `monitors`, with one line per problem: a setting
/// of a monitor that is not connected is dropped; a connected monitor with
/// no setting gets its default one, off; `scale != 1` is set to 1; with no
/// monitor on, the first one is turned on; a resolution the monitor does
/// not list becomes its default one (any rate); the monitors that are on
/// are moved so they start at 0,0 (an error when a position was negative);
/// monitors that overlap (other than mirrors: the same position and size)
/// are laid out left to right, and so are monitors that do not all touch
/// (a gap, for example left by a scale set to 1: the pointer could never
/// reach the monitors across it); exactly one monitor that is on is
/// primary.
pub fn sanitise_layout(layout: Layout, monitors: &[Monitor]) -> (Layout, Vec<String>) {
    let mut errors = Vec::new();
    let mut configs = Vec::new();
    for config in layout.monitors {
        if monitors.iter().any(|m| m.name == config.name) {
            configs.push(config);
        } else {
            errors.push(format!("{} is not connected, its setting is ignored", config.name));
        }
    }
    for monitor in monitors {
        if configs.iter().any(|c| c.name == monitor.name) { continue; }
        let Some(mut config) = MonitorConfig::default_for(monitor) else { continue };
        config.enabled = false;
        errors.push(format!("{} has no setting in the layout, left off", monitor.name));
        configs.push(config);
    }
    for config in &mut configs {
        _sanitise_scale(config, FRACTIONAL_SCALE_DRAWN, &mut errors);
    }
    if !configs.iter().any(|c| c.enabled) {
        if let Some(first) = configs.first_mut() {
            errors.push(format!("no monitor is on: {} turned on", first.name));
            first.enabled = true;
        }
    }
    for config in configs.iter_mut().filter(|c| c.enabled) {
        _fit_mode(config, monitors, &mut errors);
    }
    let mut layout = Layout { monitors: configs };
    let min_x = layout.enabled().map(|m| m.pos.0).min().unwrap_or(0);
    let min_y = layout.enabled().map(|m| m.pos.1).min().unwrap_or(0);
    if min_x < 0 || min_y < 0 {
        errors.push(format!("negative monitor positions (from {min_x},{min_y}): the layout is moved to start at 0,0"));
    }
    layout = layout.shifted_to_origin();
    if let Some((a, b)) = _first_overlap(&layout) {
        errors.push(format!("monitors {a} and {b} overlap: laid out left to right"));
        _left_to_right(&mut layout);
    } else if !_all_touch(&layout) {
        errors.push("the monitors that are on do not touch (a gap between them): laid out left to right".to_string());
        _left_to_right(&mut layout);
    }
    _one_primary(&mut layout);
    (layout, errors)
}

/// Keeps the scale of `config` when it is 1 or, with `drawn`, when its
/// Wayland scale is between `MIN_WL_SCALE` and `MAX_WL_SCALE`; otherwise
/// the scale is set to 1 and the reason goes to `errors`.
fn _sanitise_scale(config: &mut MonitorConfig, drawn: bool, errors: &mut Vec<String>) {
    if config.scale == SCALE_ONE { return; }
    let wl = wl_scale(config.scale);
    if !drawn {
        errors.push(format!("{}: scale {} is not supported, scale 1 used", config.name, config.scale));
        config.scale = SCALE_ONE;
    } else if !(MIN_WL_SCALE..=MAX_WL_SCALE).contains(&wl) {
        errors.push(format!("{}: scale {} (Wayland scale {wl}) is outside {MIN_WL_SCALE}..{MAX_WL_SCALE} (a factor from 1.00 down to 0.25 makes things larger), scale 1 used", config.name, config.scale));
        config.scale = SCALE_ONE;
    }
}

/// Gives the enabled `config` the default resolution of its monitor when
/// that monitor does not list its resolution (logged in `errors`).
fn _fit_mode(config: &mut MonitorConfig, monitors: &[Monitor], errors: &mut Vec<String>) {
    let Some(monitor) = monitors.iter().find(|m| m.name == config.name) else { return };
    if monitor.mode(config.mode).is_some() { return; }
    let Some(size) = monitor.default_size() else { return };
    errors.push(format!("{} has no {}x{} mode: {}x{} used", config.name, config.mode.0, config.mode.1, size.0, size.1));
    config.mode = size;
    config.rate = None;
}

/// The area `config` takes on the desktop: `(x, y, width, height)`.
fn _area(config: &MonitorConfig) -> (i64, i64, i64, i64) {
    let (w, h) = config.desktop_size();
    (i64::from(config.pos.0), i64::from(config.pos.1), i64::from(w), i64::from(h))
}

/// The names of the first two monitors on in `layout` that share a pixel
/// without being mirrors (the same area).
fn _first_overlap(layout: &Layout) -> Option<(String, String)> {
    let on: Vec<&MonitorConfig> = layout.enabled().collect();
    for (i, a) in on.iter().enumerate() {
        for b in on.iter().skip(i + 1) {
            let (ra, rb) = (_area(a), _area(b));
            if ra == rb { continue; }
            let overlap = ra.0 < rb.0 + rb.2 && rb.0 < ra.0 + ra.2 && ra.1 < rb.1 + rb.3 && rb.1 < ra.1 + ra.3;
            if overlap { return Some((a.name.clone(), b.name.clone())); }
        }
    }
    None
}

/// Whether the monitors on in `layout` form one connected area: each one
/// touches another one by an edge or a corner (their closed rectangles
/// meet), directly or through others. Mirrors count as one.
fn _all_touch(layout: &Layout) -> bool {
    let mut areas: Vec<(i64, i64, i64, i64)> = layout.enabled().map(_area).collect();
    areas.sort_unstable();
    areas.dedup();
    let Some(first) = areas.pop() else { return true };
    let mut reached = vec![first];
    let mut index = 0;
    while let Some(a) = reached.get(index).copied() {
        index += 1;
        let (meet, rest): (Vec<_>, Vec<_>) = areas.into_iter().partition(|b| a.0 <= b.0 + b.2 && b.0 <= a.0 + a.2 && a.1 <= b.1 + b.3 && b.1 <= a.1 + a.3);
        reached.extend(meet);
        areas = rest;
    }
    areas.is_empty()
}

/// The monitors on in `layout` side by side from the left in the order of
/// their positions (left first, then top first), tops at 0; mirrors (the
/// same area) stay together.
fn _left_to_right(layout: &mut Layout) {
    let mut areas: Vec<(i64, i64, i64, i64)> = layout.enabled().map(_area).collect();
    areas.sort_by_key(|a| (a.0, a.1));
    areas.dedup();
    let mut x = 0i64;
    let mut placed: Vec<((i64, i64, i64, i64), i32)> = Vec::new();
    for area in areas {
        placed.push((area, i32::try_from(x).unwrap_or(i32::MAX)));
        x += area.2;
    }
    for config in layout.monitors.iter_mut().filter(|m| m.enabled) {
        let area = _area(config);
        if let Some((_, new_x)) = placed.iter().find(|(a, _)| *a == area) {
            config.pos = (*new_x, 0);
        }
    }
}

/// Exactly one monitor on in `layout` is primary: the first one marked so,
/// else the first one on.
fn _one_primary(layout: &mut Layout) {
    let name = layout.enabled().find(|m| m.primary).or_else(|| layout.enabled().next()).map(|m| m.name.clone());
    for config in &mut layout.monitors {
        config.primary = config.enabled && Some(&config.name) == name.as_ref();
    }
}

/// The setting of a monitor when a backend starts, before any layout is
/// set: on at `mode` and `pos` (no rate asked, normal, scale 1), primary
/// when `primary`. Shared by the DRM, nested and headless backends.
pub fn startup_config(name: &str, edid_id: &str, mode: (u32, u32), pos: (i32, i32), primary: bool) -> MonitorConfig {
    MonitorConfig { name: name.to_string(), edid_id: edid_id.to_string(), enabled: true, mode, rate: None, pos, rotation: Rotation::Normal, scale: SCALE_ONE, primary }
}

/// The size of the output mode `mode` as a layout resolution (0 for a
/// negative side, never expected).
pub fn mode_size(mode: OutputMode) -> (u32, u32) {
    (u32::try_from(mode.size.w).unwrap_or(0), u32::try_from(mode.size.h).unwrap_or(0))
}

/// The `wl_output` transform of `rotation` (as `wlr-randr` maps them:
/// left is 90, right is 270).
pub fn transform_of(rotation: Rotation) -> Transform {
    match rotation {
        Rotation::Normal => Transform::Normal,
        Rotation::Left => Transform::_90,
        Rotation::Inverted => Transform::_180,
        Rotation::Right => Transform::_270,
    }
}

/// The profiles of `screens.json` at `path`, read only (unlike
/// `opusdm_screen::store::load_from`, a malformed file is not backed up:
/// the compositor never writes the config directory). `Ok(None)` when the
/// file does not exist; an error naming the file when it cannot be read or
/// parsed.
pub fn read_profiles(path: &Path) -> Result<Option<Profiles>, String> {
    if !path.exists() { return Ok(None); }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: cannot be read: {e}", path.display()))?;
    serde_json::from_str(&text).map(Some).map_err(|e| format!("{}: malformed: {e}", path.display()))
}

/// What a backend does to the monitors: lists them, makes the `Output` of
/// one and sets or clears its mode. The state does the rest (space,
/// windows, globals), the same for every backend.
pub trait OutputBackend {
    /// The monitors connected now; an error when they cannot be read.
    /// `probe` asks the backend to probe its connectors again (DRM: a
    /// forced connector probe, slow); without it the state the kernel
    /// knows is read (a `reload`).
    fn monitors(&mut self, probe: bool) -> Result<Vec<Monitor>, String>;

    /// A new `Output` for the connected monitor `name` (not placed, its mode
    /// set by `enable`).
    fn new_output(&mut self, name: &str) -> Result<Output, String>;

    /// Drives `output` (of the monitor `config.name`) at the mode of
    /// `config`, which is changed to what was really set when the backend
    /// had to fall back (another mode, no rotation); returns that mode and
    /// the problem behind a fallback. An error when nothing could be set:
    /// the monitor then stays as it was (off when it was off).
    fn enable(&mut self, output: &Output, config: &mut MonitorConfig) -> Result<(OutputMode, Option<String>), String>;

    /// Turns the monitor `name` off (its output already left the state).
    fn disable(&mut self, name: &str);

    /// Powers every monitor off (`on` false: nothing is shown, the layout
    /// and the outputs stay) or on again with a full redraw
    /// (`State::outputs_power`); every transition is logged. An error when
    /// the backend could not do it.
    fn set_power(&mut self, on: bool) -> Result<(), String>;
}

/// The connected monitors, the layout set now and the backend that sets it.
#[derive(Default)]
pub struct Screens {
    /// The monitors connected at the last read (`OutputBackend::monitors`).
    pub monitors: Vec<Monitor>,
    /// The layout set now (what really took effect, fallbacks included).
    pub layout: Layout,
    /// The backend; `None` in the unit tests of the state.
    pub backend: Option<Box<dyn OutputBackend>>,
    /// A `reload` came while the DRM session was paused: `screens.json` is
    /// set at the next `rescan_screens` (the resume).
    pub reload_pending: bool,
}

/// Why a layout is not set while the session is paused.
const PAUSED: &str = "the session is paused (another VT is shown): the outputs are not changed now";

/// The JSON of `monitor` for `outputs/list`.
fn _monitor_json(monitor: &Monitor) -> Value {
    let modes: Vec<Value> = monitor.modes.iter().map(|m| json!({"width": m.width, "height": m.height, "rates": m.rates})).collect();
    json!({"name": monitor.name, "edid_id": monitor.edid_id, "modes": modes, "preferred": monitor.preferred.map(|(w, h)| json!([w, h]))})
}

impl State {
    /// Gives the state its output backend and the layout its outputs have
    /// now (`layout`, for outputs the backend already made), and reads the
    /// monitors (an error is logged and the list stays empty).
    pub fn set_output_backend(&mut self, mut backend: Box<dyn OutputBackend>, layout: Layout) {
        match backend.monitors(true) {
            Ok(monitors) => self.screens.monitors = monitors,
            Err(e) => opusdm_ipc::err_log!(LOG_TAG, "screens: the monitors cannot be read: {e}"),
        }
        self.screens.layout = layout;
        self.screens.backend = Some(backend);
    }

    /// The IPC `outputs/list`: the connected monitors and the layout set now.
    pub fn outputs_list(&self) -> Result<Value, String> {
        let monitors: Vec<Value> = self.screens.monitors.iter().map(_monitor_json).collect();
        let layout = serde_json::to_value(&self.screens.layout).map_err(|e| format!("the layout cannot be written as JSON: {e}"))?;
        Ok(json!({"monitors": monitors, "layout": layout}))
    }

    /// Sets `layout` (IPC `outputs/apply`, `screens.json` on `reload`), made
    /// usable first (`sanitise_layout`); `what` names the caller in the
    /// logs. Returns the problems, each logged; at least one output stays
    /// on whatever the layout asks.
    /// Refused while the session is paused (nothing is changed, the
    /// problem is returned and logged).
    pub fn apply_layout(&mut self, layout: Layout, what: &str) -> Vec<String> {
        if !self.session_active { return _refused(what, PAUSED); }
        let (layout, mut errors) = sanitise_layout(layout, &self.screens.monitors);
        errors.extend(self._set_layout(layout));
        _log_errors(what, &errors);
        errors
    }

    /// The `screens.json` part of the IPC `reload` (also the headless and
    /// nested startup): the monitors are read again and the profile saved
    /// for them is set (`saved_layout`, sanitised); with no such profile
    /// the layout is kept as it is. A `screens.json` that cannot be read
    /// or parsed is a problem (returned, logged), and the layout is kept.
    /// The monitors are read without a forced probe (a `reload` comes with
    /// every save of the desktop settings). While the session is paused
    /// nothing is done: it is done at the resume (`reload_pending`), a
    /// problem says so.
    pub fn reload_screens(&mut self) -> Vec<String> {
        if self.screens.backend.is_none() {
            opusdm_ipc::debug_log!(LOG_TAG, "screens: this state has no output backend, screens.json not read");
            return Vec::new();
        }
        if !self.session_active {
            self.screens.reload_pending = true;
            return _refused("screens.json", &format!("{PAUSED}; screens.json is set at the resume"));
        }
        self.screens.reload_pending = false;
        if let Err(e) = self._read_monitors(false) {
            _log_errors("screens.json", std::slice::from_ref(&e));
            return vec![e];
        }
        let profiles = match read_profiles(&profiles_path()) {
            Ok(profiles) => profiles,
            Err(e) => {
                _log_errors("screens.json", std::slice::from_ref(&e));
                return vec![e];
            }
        };
        match profiles.and_then(|p| saved_layout(&self.screens.monitors, &p)) {
            Some(layout) => self.apply_layout(layout, "screens.json"),
            None => {
                opusdm_ipc::debug_log!(LOG_TAG, "screens: no saved profile for {:?}, the layout is kept", profile_key(&self.screens.monitors));
                Vec::new()
            }
        }
    }

    /// The monitors may have changed (DRM startup with `force`, a udev
    /// connector change, a session resume): they are read again and, when
    /// they differ from the last read (always with `force`), the layout of
    /// `choose_layout` is set: the saved profile, else every monitor side
    /// by side (`choose_layout`; a hot plug or a resume keeps the order and
    /// the primary of the layout set now: `choose_layout_from`). A `reload`
    /// left for the resume (`reload_pending`) is done when the monitors did
    /// not change (else the saved profile is set anyway). Refused while the
    /// session is paused (nothing read). Returns the problems, each logged.
    pub fn rescan_screens(&mut self, force: bool) -> Vec<String> {
        if !self.session_active { return _refused("screens", PAUSED); }
        let before = self.screens.monitors.clone();
        if let Err(e) = self._read_monitors(true) {
            _log_errors("screens", std::slice::from_ref(&e));
            return vec![e];
        }
        if !force && self.screens.monitors == before {
            if self.screens.reload_pending {
                opusdm_ipc::debug_log!(LOG_TAG, "screens: the reload asked while the session was paused is done now");
                return self.reload_screens();
            }
            opusdm_ipc::debug_log!(LOG_TAG, "screens: the connected monitors did not change");
            return Vec::new();
        }
        self.screens.reload_pending = false;
        let mut errors = Vec::new();
        let profiles = read_profiles(&profiles_path()).unwrap_or_else(|e| {
            errors.push(e);
            None
        });
        // At startup (`force`) the layout set is only the first connector opened: not kept.
        let (layout, choose_errors) = if force {
            choose_layout(&self.screens.monitors, profiles.as_ref())
        } else {
            choose_layout_from(&self.screens.monitors, profiles.as_ref(), &self.screens.layout)
        };
        errors.extend(choose_errors);
        opusdm_ipc::debug_log!(LOG_TAG, "screens: {} monitors connected, setting {layout:?}", self.screens.monitors.len());
        errors.extend(self._set_layout(layout));
        _log_errors("screens", &errors);
        errors
    }

    /// The output `name` changed its mode by itself (the nested host
    /// window was resized): the monitors are read again and the layout
    /// takes the new mode.
    pub fn screens_follow_output(&mut self, name: &str) {
        if let Err(e) = self._read_monitors(false) {
            opusdm_ipc::err_log!(LOG_TAG, "screens: {e}");
        }
        let Some(mode) = self.outputs.get(name).and_then(Output::current_mode) else {
            opusdm_ipc::err_log!(LOG_TAG, "screens: output {name} is gone or has no mode, the layout is not updated");
            return;
        };
        let Some(config) = self.screens.layout.get_mut(name) else {
            opusdm_ipc::err_log!(LOG_TAG, "screens: output {name} is not in the layout, not updated");
            return;
        };
        config.mode = mode_size(mode);
    }

    /// Reads the connected monitors into `screens.monitors` (kept as they
    /// were on an error), with a forced probe when `probe`.
    fn _read_monitors(&mut self, probe: bool) -> Result<(), String> {
        let backend = self.screens.backend.as_mut().ok_or("this backend cannot list its monitors")?;
        self.screens.monitors = backend.monitors(probe).map_err(|e| format!("the monitors cannot be read: {e}"))?;
        Ok(())
    }

    /// Sets the sanitised `layout` through the backend (taken out of
    /// `screens` for the call and always put back). Returns the problems.
    fn _set_layout(&mut self, layout: Layout) -> Vec<String> {
        let Some(mut backend) = self.screens.backend.take() else {
            return vec!["this backend cannot change its outputs".to_string()];
        };
        let errors = self._set_layout_with(backend.as_mut(), layout);
        self.screens.backend = Some(backend);
        errors
    }

    /// The work of `_set_layout`, in this order so an output is always on:
    /// (1) every monitor on in `layout` gets its mode from the backend: an
    /// existing output only when its mode, rate or rotation change, a new
    /// one gets an `Output` (a failure is a problem: an existing output
    /// keeps its previous setting, a new one stays off); (2) the existing
    /// outputs move / change at once (`change_outputs`), the new ones are
    /// added (`add_layout_output`); (3) the primary monitor of the layout
    /// becomes the primary output (when it could not be turned on, another
    /// monitor that is on); (4) the outputs of monitors that are now off
    /// or gone leave the state (`remove_output`: their windows go to the
    /// primary output) and the backend turns them off; the last output is
    /// never removed. A refused mode change keeps the mode the output had
    /// but takes the new position. When no connected monitor is on in the
    /// end, "nothing is visible" is a problem. `screens.layout` becomes
    /// what was really set.
    fn _set_layout_with(&mut self, backend: &mut dyn OutputBackend, mut layout: Layout) -> Vec<String> {
        let mut errors = Vec::new();
        let previous = self.screens.layout.clone();
        let mut changes = Vec::new();
        let mut added = Vec::new();
        for config in layout.monitors.iter_mut().filter(|c| c.enabled) {
            let existing = self.outputs.get(&config.name).cloned();
            let result = match existing {
                Some(output) => _changed_output(backend, &output, config, previous.get(&config.name), &mut errors).map(|change| changes.push(change)),
                None => _new_output(backend, config, &mut errors).map(|new| added.push(new)),
            };
            let Err(e) = result else { continue };
            errors.push(e);
            match (self.outputs.get(&config.name).cloned(), previous.get(&config.name)) {
                (Some(output), Some(old)) => changes.extend(_kept_mode(&output, config, old)),
                (Some(_), None) => opusdm_ipc::err_log!(LOG_TAG, "screens: {} is on but not in the previous layout", config.name),
                (None, _) => config.enabled = false,
            }
        }
        self.change_outputs(changes);
        for (output, pos) in added {
            let name = output.name();
            if let Err(e) = self.add_layout_output(output, pos) {
                errors.push(format!("{name} cannot be added: {e}"));
                backend.disable(&name);
                if let Some(config) = layout.get_mut(&name) { config.enabled = false; }
            }
        }
        self._set_layout_primary(&mut layout, &mut errors);
        let managed: Vec<String> = previous.monitors.iter().map(|c| c.name.clone()).chain(self.screens.monitors.iter().map(|m| m.name.clone())).collect();
        let off: Vec<String> = self.outputs.iter().map(Output::name).filter(|n| managed.contains(n) && !layout.enabled().any(|c| &c.name == n)).collect();
        for name in off {
            match self.remove_output(&name) {
                Ok(()) => backend.disable(&name),
                Err(e) => {
                    errors.push(format!("{name} stays on: {e}"));
                    _keep_on(&mut layout, &previous, &name);
                }
            }
        }
        self._set_layout_primary(&mut layout, &mut errors);
        if !self.outputs.iter().any(|o| self.screens.monitors.iter().any(|m| m.name == o.name())) {
            let left: Vec<String> = self.outputs.iter().map(Output::name).collect();
            errors.push(format!("nothing is visible: no connected monitor could be turned on, {left:?} kept (Ctrl+Alt+BackSpace ends the session)"));
        }
        opusdm_ipc::debug_log!(LOG_TAG, "screens: layout set {layout:?}, outputs {:?}, {} problems", self.output_rects(), errors.len());
        self.screens.layout = layout;
        errors
    }

    /// Exactly one monitor on in `layout` is primary (`_one_primary`: the
    /// one asked, else the first one on, when the one asked could not be
    /// turned on), and it is the primary output; a refusal goes to
    /// `errors`. Nothing when no monitor of `layout` is on.
    fn _set_layout_primary(&mut self, layout: &mut Layout, errors: &mut Vec<String>) {
        _one_primary(layout);
        let Some(primary) = layout.enabled().find(|c| c.primary).map(|c| c.name.clone()) else { return };
        if self.outputs.primary().name() == primary { return; }
        if let Err(e) = self.set_primary_output(&primary) { errors.push(format!("{primary} cannot be the primary output: {e}")); }
    }
}

/// The existing `output` whose new mode in `config` was refused keeps the
/// mode, rate and rotation of `old` (what it has now) but still goes to
/// the new position of `config`: the change for that (`None`, logged,
/// when the output has no mode).
fn _kept_mode(output: &Output, config: &mut MonitorConfig, old: &MonitorConfig) -> Option<OutputChange> {
    config.mode = old.mode;
    config.rate = old.rate;
    config.rotation = old.rotation;
    let Some(mode) = output.current_mode() else {
        opusdm_ipc::err_log!(LOG_TAG, "screens: {} has no mode, it is not moved", config.name);
        return None;
    };
    Some(OutputChange { output: output.clone(), mode, transform: transform_of(config.rotation), scale: wl_scale(config.scale), loc: config.pos })
}

/// The change of the existing `output` to `config` (its mode set by the
/// backend only when the mode, rate or rotation differ from `previous`,
/// the setting it had); `config` takes what was really set, a fallback
/// problem goes to `errors`.
fn _changed_output(
    backend: &mut dyn OutputBackend,
    output: &Output,
    config: &mut MonitorConfig,
    previous: Option<&MonitorConfig>,
    errors: &mut Vec<String>,
) -> Result<OutputChange, String> {
    let same = previous.is_some_and(|p| p.enabled && p.mode == config.mode && p.rate == config.rate && p.rotation == config.rotation);
    let mode = match (same, output.current_mode()) {
        (true, Some(mode)) => mode,
        _ => _enable(backend, output, config, errors)?,
    };
    Ok(OutputChange { output: output.clone(), mode, transform: transform_of(config.rotation), scale: wl_scale(config.scale), loc: config.pos })
}

/// A new output for the monitor of `config`, its mode set by the backend
/// and placed at `config.pos` (at the scale of `config`); `config` takes what was set, a
/// fallback problem goes to `errors`.
fn _new_output(backend: &mut dyn OutputBackend, config: &mut MonitorConfig, errors: &mut Vec<String>) -> Result<(Output, (i32, i32)), String> {
    let output = backend.new_output(&config.name).map_err(|e| format!("{}: no output: {e}", config.name))?;
    let mode = _enable(backend, &output, config, errors)?;
    output.change_current_state(Some(mode), Some(transform_of(config.rotation)), Some(output_scale(wl_scale(config.scale))), Some(config.pos.into()));
    output.set_preferred(mode);
    Ok((output, config.pos))
}

/// `OutputBackend::enable`, its fallback problem pushed to `errors` (the
/// caller logs them); `config` takes the mode really set.
fn _enable(backend: &mut dyn OutputBackend, output: &Output, config: &mut MonitorConfig, errors: &mut Vec<String>) -> Result<OutputMode, String> {
    let (mode, note) = backend.enable(output, config).map_err(|e| format!("{}: {e}", config.name))?;
    if let Some(note) = note {
        errors.push(format!("{}: {note}", config.name));
    }
    config.mode = mode_size(mode);
    Ok(mode)
}

/// The monitor `name` could not be turned off: `layout` shows it on, as it
/// was in `previous` (else just on).
fn _keep_on(layout: &mut Layout, previous: &Layout, name: &str) {
    let Some(config) = layout.get_mut(name) else { return };
    match previous.get(name) {
        Some(old) => *config = old.clone(),
        None => config.enabled = true,
    }
}

/// The problem `why` of a layout refused for `what`, logged, as the
/// problems returned.
fn _refused(what: &str, why: &str) -> Vec<String> {
    let errors = vec![why.to_string()];
    _log_errors(what, &errors);
    errors
}

/// Logs every problem of `errors`, prefixed with `what`.
fn _log_errors(what: &str, errors: &[String]) {
    for e in errors {
        opusdm_ipc::err_log!(LOG_TAG, "{what}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use opusdm_screen::fake::two_monitors;
    use opusdm_screen::store::Profile;
    use opusdm_screen::{MonitorConfig, Rotation};

    use super::*;

    /// The EDID of the laptop panel of the `DUAL` fixture of
    /// `opusdm_screen::parse` (its first 32 bytes).
    const DUAL_EDP_EDID: &str = "00ffffffffffff0006afa6840000000017200104a52517780308b5ae5242b226";

    /// The bytes of the hex text `hex`.
    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
    }

    /// The config of `name` in `layout`.
    fn get<'a>(layout: &'a Layout, name: &str) -> &'a MonitorConfig {
        layout.get(name).unwrap_or_else(|| panic!("no {name} in {layout:?}"))
    }

    /// A config of the monitor `name` / `edid` on at `mode`, at `pos`.
    fn config(name: &str, edid: &str, mode: (u32, u32), pos: (i32, i32), primary: bool) -> MonitorConfig {
        MonitorConfig { name: name.into(), edid_id: edid.into(), enabled: true, mode, rate: None, pos, rotation: Rotation::Normal, scale: 1.0, primary }
    }

    /// Profiles with one profile, `layout`, for the monitors of `two_monitors`.
    fn saved(layout: Layout) -> Profiles {
        let mut profiles = Profiles::default();
        profiles.set(&two_monitors(), layout);
        profiles
    }

    /// The layout the owner saved: the external monitor on the left, the laptop on its right, lower.
    fn owner_layout() -> Layout {
        Layout { monitors: vec![config("eDP-1", "aaaa", (2560, 1600), (2560, 200), false), config("HDMI-1", "bbbb", (2560, 1440), (0, 0), true)] }
    }

    #[test]
    fn a_connector_with_the_dual_edid_gets_the_xrandr_id() {
        let edid = bytes(DUAL_EDP_EDID);
        let modes = [(2560, 1600, 240.0), (2560, 1600, 60.0), (1920, 1080, 60.0)];
        let m = monitor_from_connector("eDP-1", Some(&edid), &modes, Some((2560, 1600)));
        assert_eq!(m.edid_id, "06afa68400000000");
        assert_eq!(m.name, "eDP-1");
        assert_eq!(m.modes, vec![Mode { width: 2560, height: 1600, rates: vec![240.0, 60.0] }, Mode { width: 1920, height: 1080, rates: vec![60.0] }]);
        assert_eq!(m.preferred, Some((2560, 1600)));
    }

    #[test]
    fn a_connector_without_edid_is_known_by_its_name() {
        let m = monitor_from_connector("HDMI-A-1", None, &[(1920, 1080, 60.0)], None);
        assert_eq!(m.edid_id, "HDMI-A-1");
        let short = monitor_from_connector("DP-1", Some(&[0, 1, 2]), &[(1920, 1080, 60.0)], None);
        assert_eq!(short.edid_id, "DP-1");
    }

    #[test]
    fn rate_mode_gives_the_nearest_listed_rate() {
        let mode = Mode { width: 1920, height: 1080, rates: vec![144.0, 60.0, 59.94] };
        assert_eq!(rate_mode(&mode, Some(59.9)), 59.94);
        assert_eq!(rate_mode(&mode, Some(120.0)), 144.0);
        assert_eq!(rate_mode(&mode, None), 144.0, "no rate asked: the first (highest) one");
        assert_eq!(rate_mode(&Mode { width: 1, height: 1, rates: vec![] }, Some(50.0)), 50.0, "nothing listed: the asked rate");
    }

    #[test]
    fn a_saved_profile_for_these_monitors_keeps_its_positions() {
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(owner_layout())));
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(layout, owner_layout());
    }

    #[test]
    fn a_profile_saved_under_other_port_names_is_remapped() {
        let mut other_ports = owner_layout();
        other_ports.monitors[1].name = "DP-2".into();
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(other_ports)));
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(get(&layout, "HDMI-1").pos, (0, 0));
        assert_eq!(get(&layout, "eDP-1").pos, (2560, 200));
        assert!(layout.get("DP-2").is_none());
    }

    #[test]
    fn with_no_profile_the_monitors_extend_left_to_right() {
        for profiles in [None, Some(Profiles::default())] {
            let (layout, errors) = choose_layout(&two_monitors(), profiles.as_ref());
            assert_eq!(errors, Vec::<String>::new());
            let edp = get(&layout, "eDP-1");
            let hdmi = get(&layout, "HDMI-1");
            assert_eq!((edp.pos, edp.mode, edp.primary), ((0, 0), (2560, 1600), true));
            assert_eq!((hdmi.pos, hdmi.mode, hdmi.primary), ((2560, 0), (2560, 1440), false));
        }
    }

    #[test]
    fn a_mode_the_monitor_does_not_offer_becomes_its_default() {
        let mut bad = owner_layout();
        bad.monitors[1].mode = (3840, 2160);
        bad.monitors[1].rate = Some(30.0);
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(bad)));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("HDMI-1") && errors[0].contains("3840x2160"), "{errors:?}");
        let hdmi = get(&layout, "HDMI-1");
        assert_eq!((hdmi.mode, hdmi.rate, hdmi.pos), ((2560, 1440), None, (0, 0)));
    }

    #[test]
    fn the_layout_scale_is_the_inverse_of_the_wayland_scale_in_120ths() {
        assert_eq!(wl_scale(1.0), 1.0);
        assert_eq!(wl_scale(0.5), 2.0);
        assert_eq!(wl_scale(1.0 / 1.5), 1.5);
        assert_eq!(wl_scale(1.0 / 1.25), 1.25);
        assert_eq!(wl_scale(0.0), 1.0, "a bad scale is 1");
        assert_eq!(wl_scale(f64::NAN), 1.0);
        assert!(matches!(output_scale(1.0), Scale::Integer(1)));
        assert!(matches!(output_scale(1.5), Scale::Fractional(s) if s == 1.5));
    }

    #[test]
    fn a_scale_is_kept_only_when_it_is_drawn_and_in_range() {
        let mut errors = Vec::new();
        let mut config = config("HDMI-1", "e", (3840, 2160), (0, 0), false);
        config.scale = 1.0 / 1.5;
        _sanitise_scale(&mut config, true, &mut errors);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.scale, 1.0 / 1.5, "1.5 is kept when it is drawn");
        _sanitise_scale(&mut config, false, &mut errors);
        assert_eq!(config.scale, 1.0, "refused while it is not drawn");
        assert!(errors[0].contains("not supported"), "{errors:?}");
        for bad in [2.0, 0.2] {
            config.scale = bad;
            errors.clear();
            _sanitise_scale(&mut config, true, &mut errors);
            assert_eq!(config.scale, 1.0, "{bad} is outside 1..4");
            assert!(errors[0].contains("outside"), "{errors:?}");
        }
    }

    #[test]
    fn a_scale_other_than_one_is_treated_as_one_and_the_gap_it_leaves_is_closed() {
        let mut scaled = owner_layout();
        scaled.monitors[1].scale = 2.0;
        scaled.monitors[0].pos = (5120, 0);
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(scaled)));
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].contains("HDMI-1") && errors[0].contains("scale"), "{errors:?}");
        assert!(errors[1].contains("do not touch") && errors[1].contains("left to right"), "{errors:?}");
        assert_eq!(get(&layout, "HDMI-1").scale, 1.0);
        assert_eq!(get(&layout, "HDMI-1").pos, (0, 0));
        assert_eq!(get(&layout, "eDP-1").pos, (2560, 0), "next to HDMI-1, reachable");
    }

    #[test]
    fn monitors_that_do_not_touch_are_laid_out_left_to_right() {
        let mut gap = owner_layout();
        gap.monitors[0].pos = (3000, 0);
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(gap)));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("do not touch"), "{errors:?}");
        assert_eq!(get(&layout, "HDMI-1").pos, (0, 0));
        assert_eq!(get(&layout, "eDP-1").pos, (2560, 0));
    }

    #[test]
    fn monitors_that_touch_by_an_edge_or_a_corner_keep_their_positions() {
        let mut below = owner_layout();
        below.monitors[0].pos = (1000, 1440);
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(below.clone())));
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(layout, below);
        let mut corner = owner_layout();
        corner.monitors[0].pos = (2560, 1440);
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(corner.clone())));
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(layout, corner);
    }

    #[test]
    fn a_hot_plug_with_no_profile_keeps_the_order_and_the_primary_of_the_current_layout() {
        let monitors = two_monitors();
        let reversed = vec![monitors[1].clone(), monitors[0].clone()];
        let current = Layout { monitors: vec![config("eDP-1", "aaaa", (2560, 1600), (0, 0), true)] };
        let (layout, errors) = choose_layout_from(&reversed, None, &current);
        assert_eq!(errors, Vec::<String>::new());
        let edp = get(&layout, "eDP-1");
        let hdmi = get(&layout, "HDMI-1");
        assert_eq!((edp.pos, edp.primary), ((0, 0), true), "eDP-1 does not move and stays primary");
        assert_eq!((hdmi.pos, hdmi.primary, hdmi.enabled), ((2560, 0), false, true), "the new monitor goes on the right");
    }

    #[test]
    fn an_unplug_with_no_profile_moves_the_rest_to_the_origin_and_keeps_the_primary() {
        let monitors = two_monitors();
        let current = Layout { monitors: vec![config("HDMI-1", "bbbb", (2560, 1440), (0, 0), false), config("eDP-1", "aaaa", (2560, 1600), (2560, 0), true)] };
        let (layout, errors) = choose_layout_from(&monitors[..1], None, &current);
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(layout.monitors.len(), 1, "{layout:?}");
        let edp = get(&layout, "eDP-1");
        assert_eq!((edp.pos, edp.primary, edp.enabled), ((0, 0), true, true));
    }

    /// What the fake backend was asked, shared with the test.
    type Calls = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

    /// An `OutputBackend` with fixed monitors that refuses to turn on the
    /// monitors of `failing` and records every call.
    struct FakeOutputs {
        monitors: Vec<Monitor>,
        failing: Vec<String>,
        calls: Calls,
    }

    impl OutputBackend for FakeOutputs {
        fn monitors(&mut self, probe: bool) -> Result<Vec<Monitor>, String> {
            self.calls.borrow_mut().push(format!("monitors {probe}"));
            Ok(self.monitors.clone())
        }

        fn new_output(&mut self, name: &str) -> Result<Output, String> {
            self.calls.borrow_mut().push(format!("new {name}"));
            Ok(test_output(name, (1, 1)))
        }

        fn enable(&mut self, _output: &Output, config: &mut MonitorConfig) -> Result<(OutputMode, Option<String>), String> {
            self.calls.borrow_mut().push(format!("enable {}", config.name));
            if self.failing.contains(&config.name) { return Err("refused".to_string()); }
            let size = (i32::try_from(config.mode.0).unwrap(), i32::try_from(config.mode.1).unwrap());
            Ok((OutputMode { size: size.into(), refresh: 60_000 }, None))
        }

        fn disable(&mut self, name: &str) {
            self.calls.borrow_mut().push(format!("disable {name}"));
        }

        fn set_power(&mut self, on: bool) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("power {on}"));
            Ok(())
        }
    }

    /// An output named `name` at `size`, at the origin.
    fn test_output(name: &str, size: (i32, i32)) -> Output {
        let props = smithay::output::PhysicalProperties { size: (0, 0).into(), subpixel: smithay::output::Subpixel::Unknown, make: "t".into(), model: "t".into() };
        let output = Output::new(name.into(), props);
        output.change_current_state(Some(OutputMode { size: size.into(), refresh: 60_000 }), None, None, Some((0, 0).into()));
        output
    }

    /// The monitors `A` (1920x1080 or 1280x720), `B` (1280x1024) and `C` (1024x768).
    fn abc() -> Vec<Monitor> {
        vec![
            monitor_from_connector("A", None, &[(1920, 1080, 60.0), (1280, 720, 60.0)], Some((1920, 1080))),
            monitor_from_connector("B", None, &[(1280, 1024, 60.0)], Some((1280, 1024))),
            monitor_from_connector("C", None, &[(1024, 768, 60.0)], Some((1024, 768))),
        ]
    }

    /// A state with the output `A` (1920x1080, primary) and a fake backend
    /// with `monitors`, refusing `failing`; its calls.
    fn state_with(monitors: Vec<Monitor>, failing: &[&str]) -> (smithay::reexports::wayland_server::Display<State>, State, Calls) {
        let display = smithay::reexports::wayland_server::Display::<State>::new().expect("display");
        let mut state = State::new(&display.handle(), test_output("A", (1920, 1080)), 1);
        let calls = Calls::default();
        let backend = FakeOutputs { monitors, failing: failing.iter().map(|s| s.to_string()).collect(), calls: calls.clone() };
        state.set_output_backend(Box::new(backend), Layout { monitors: vec![config("A", "A", (1920, 1080), (0, 0), true)] });
        (display, state, calls)
    }

    #[test]
    fn a_refused_mode_change_keeps_the_old_mode_but_takes_the_new_position() {
        let (_display, mut state, _) = state_with(abc(), &["A"]);
        let mut off = config("C", "C", (1024, 768), (0, 0), false);
        off.enabled = false;
        let layout = Layout { monitors: vec![config("A", "A", (1280, 720), (1280, 0), false), config("B", "B", (1280, 1024), (0, 0), true), off] };
        let errors = state.apply_layout(layout, "test");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("refused"), "{errors:?}");
        let a = state.outputs.get("A").cloned().expect("A stays");
        let rect = state.output_rect(&a);
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (1280, 0, 1920, 1080), "old mode, new place");
        let config_a = get(&state.screens.layout, "A");
        assert_eq!((config_a.mode, config_a.pos), ((1920, 1080), (1280, 0)));
    }

    #[test]
    fn a_primary_that_cannot_be_turned_on_leaves_another_output_primary() {
        let (_display, mut state, _) = state_with(abc(), &["C"]);
        let layout = Layout {
            monitors: vec![config("A", "A", (1920, 1080), (0, 0), false), config("B", "B", (1280, 1024), (1920, 0), false), config("C", "C", (1024, 768), (3200, 0), true)],
        };
        let errors = state.apply_layout(layout, "test");
        assert_eq!(errors.len(), 1, "{errors:?}");
        let primaries: Vec<&MonitorConfig> = state.screens.layout.enabled().filter(|c| c.primary).collect();
        assert_eq!(primaries.len(), 1, "{:?}", state.screens.layout);
        assert_eq!(primaries[0].name, state.outputs.primary().name());
        assert!(!get(&state.screens.layout, "C").enabled);
    }

    #[test]
    fn an_unplugged_last_output_with_nothing_else_on_says_nothing_is_visible() {
        let monitors = abc();
        let (_display, mut state, _) = state_with(vec![monitors[1].clone()], &["B"]);
        let errors = state.apply_layout(Layout { monitors: vec![config("B", "B", (1280, 1024), (0, 0), true)] }, "test");
        assert!(errors.iter().any(|e| e.contains("nothing is visible")), "{errors:?}");
        assert!(state.outputs.get("A").is_some(), "the last output is kept");
    }

    #[test]
    fn a_layout_is_refused_while_the_session_is_paused_and_a_reload_waits_for_the_resume() {
        let (_display, mut state, calls) = state_with(abc(), &[]);
        calls.borrow_mut().clear();
        state.session_active = false;
        let errors = state.apply_layout(Layout { monitors: vec![config("A", "A", (1920, 1080), (0, 0), true)] }, "test");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("paused"), "{errors:?}");
        let errors = state.reload_screens();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("paused") && errors[0].contains("resume"), "{errors:?}");
        assert!(state.screens.reload_pending);
        assert!(state.rescan_screens(false).iter().any(|e| e.contains("paused")));
        assert_eq!(*calls.borrow(), Vec::<String>::new(), "the backend is not touched while paused");
    }

    #[test]
    fn a_reload_reads_the_monitors_without_a_forced_probe() {
        let (_display, mut state, calls) = state_with(abc(), &[]);
        calls.borrow_mut().clear();
        let _ = state.reload_screens();
        assert_eq!(calls.borrow().first().map(String::as_str), Some("monitors false"), "{:?}", calls.borrow());
    }

    #[test]
    fn with_every_monitor_off_the_first_one_is_turned_on() {
        let mut off = owner_layout();
        for m in &mut off.monitors {
            m.enabled = false;
        }
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(off)));
        assert_eq!(errors.len(), 1, "{errors:?}");
        let edp = get(&layout, "eDP-1");
        assert!(edp.enabled && edp.primary, "{edp:?}");
        assert_eq!(edp.pos, (0, 0));
        assert!(!get(&layout, "HDMI-1").enabled);
    }

    #[test]
    fn overlapping_monitors_are_laid_out_left_to_right() {
        let mut overlap = owner_layout();
        overlap.monitors[0].pos = (1000, 0);
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(overlap)));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("overlap"), "{errors:?}");
        assert_eq!(get(&layout, "HDMI-1").pos, (0, 0));
        assert_eq!(get(&layout, "eDP-1").pos, (2560, 0));
    }

    #[test]
    fn negative_positions_are_shifted_to_the_origin() {
        let mut negative = owner_layout();
        negative.monitors[1].pos = (-2560, -100);
        negative.monitors[0].pos = (0, 0);
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(negative)));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(get(&layout, "HDMI-1").pos, (0, 0));
        assert_eq!(get(&layout, "eDP-1").pos, (2560, 100));
    }

    #[test]
    fn mirrored_monitors_keep_the_same_position() {
        let mirror = Layout { monitors: vec![config("eDP-1", "aaaa", (1920, 1080), (0, 0), true), config("HDMI-1", "bbbb", (1920, 1080), (0, 0), false)] };
        let (layout, errors) = choose_layout(&two_monitors(), Some(&saved(mirror.clone())));
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(layout, mirror);
    }

    #[test]
    fn a_profile_of_other_monitors_is_not_used() {
        let mut profiles = Profiles::default();
        profiles.profiles.push(Profile { key: vec!["aaaa".into(), "cccc".into()], layout: owner_layout() });
        let (layout, errors) = choose_layout(&two_monitors(), Some(&profiles));
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(get(&layout, "eDP-1").pos, (0, 0), "extended instead");
    }
}
