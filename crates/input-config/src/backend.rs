//! The boundary to the system. `Backend` is what the session and the hub
//! use; `XBackend` starts the X tools (`xinput`, `setxkbmap`, `xset`),
//! `NativeBackend` talks to opusdm-compositor, [`for_session`] picks the
//! real one (feature `native`).

use std::cell::RefCell;
use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};

use crate::change::Change;
use crate::commands::{commands_for, PointerDevice};
use crate::parse::{self, device_kind, keyboard_from_outputs, parse_pointer_list, parse_props, parse_slave_devices, PointerKind};
use crate::{InputError, InputSettings, KeyboardSettings};

/// Whether a group of settings can be used, and why not.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupStatus {
    /// The group can be edited.
    pub available: bool,
    /// Why it cannot (empty when available).
    pub reason: String,
}

impl GroupStatus {
    /// An editable group.
    pub fn ok() -> Self {
        Self { available: true, reason: String::new() }
    }

    /// A group that cannot be used, with the reason to show.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self { available: false, reason: reason.into() }
    }
}

/// The state of the three groups.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    /// Mouse group.
    pub mouse: GroupStatus,
    /// Touchpad group.
    pub touchpad: GroupStatus,
    /// Keyboard group.
    pub keyboard: GroupStatus,
}

impl Status {
    /// Every group editable.
    pub fn all_ok() -> Self {
        Self { mouse: GroupStatus::ok(), touchpad: GroupStatus::ok(), keyboard: GroupStatus::ok() }
    }
}

/// What reads and changes the system input settings.
pub trait Backend {
    /// Which groups can be used.
    fn status(&self) -> Status;
    /// The settings the system has right now.
    fn read_current(&self) -> InputSettings;
    /// Apply one change.
    fn apply(&self, change: &Change) -> Result<(), InputError>;
    /// A string that changes when a pointer is plugged in or removed.
    fn signature(&self) -> String;
    /// Look at the devices again (after `signature` changed).
    fn refresh(&self);
}

/// Why the session cannot be configured, or `None`. On Wayland the
/// settings belong to the compositor, and OpusDM can write them for labwc
/// and Wayfire only (`known_compositor`).
pub fn session_problem_from(window_system: opusdm_ipc::session::WindowSystem, known_compositor: bool) -> Option<String> {
    use opusdm_ipc::session::WindowSystem;
    match window_system {
        WindowSystem::None => Some("No display: run opusdm-input-config inside the OpusDM session.".to_string()),
        WindowSystem::Wayland if !known_compositor => {
            Some("On Wayland the input settings belong to the compositor: OpusDM can set them under labwc and Wayfire only.".to_string())
        }
        _ => None,
    }
}

/// `session_problem_from` for the current environment. Under
/// opusdm-compositor there is no problem: the compositor takes the settings
/// through its IPC.
#[cfg(feature = "native")]
pub fn session_problem() -> Option<String> {
    if opusdm_wayland::native::under_native() { return None; }
    let known_compositor = opusdm_wayland::labwc::under_labwc() || opusdm_wayland::wayfire::under_wayfire();
    session_problem_from(opusdm_ipc::session::current(), known_compositor)
}

/// The real backend of this session: the native compositor's IPC under
/// opusdm-compositor, Wayfire's or labwc's configuration on other Wayland
/// compositors, the X tools otherwise.
#[cfg(feature = "native")]
pub enum SessionBackend {
    X(XBackend),
    Labwc(crate::labwc::LabwcBackend),
    Wayfire(crate::wayfire::WayfireBackend),
    Native(NativeBackend),
}

/// Which real backend a session uses.
#[cfg(feature = "native")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// opusdm-compositor, through its IPC.
    Native,
    /// The X tools.
    X,
    /// Wayfire's configuration.
    Wayfire,
    /// labwc's configuration.
    Labwc,
}

/// The backend kind for a session: the native compositor first, then the
/// X tools outside Wayland, then Wayfire, then labwc (as before the native
/// compositor existed).
#[cfg(feature = "native")]
fn _kind(native: bool, wayland: bool, wayfire: bool) -> Kind {
    if native { return Kind::Native; }
    if !wayland { return Kind::X; }
    if wayfire { Kind::Wayfire } else { Kind::Labwc }
}

/// The backend for this session (see [`session_problem`] first).
#[cfg(feature = "native")]
pub fn for_session() -> SessionBackend {
    let native = opusdm_wayland::native::under_native();
    let wayland = opusdm_ipc::session::is_wayland();
    // Only asked on Wayland without the native compositor, as before.
    let wayfire = !native && wayland && opusdm_wayland::wayfire::under_wayfire();
    match _kind(native, wayland, wayfire) {
        Kind::Native => SessionBackend::Native(NativeBackend::new()),
        Kind::X => SessionBackend::X(XBackend::new()),
        Kind::Wayfire => SessionBackend::Wayfire(crate::wayfire::WayfireBackend::new()),
        Kind::Labwc => SessionBackend::Labwc(crate::labwc::LabwcBackend::new()),
    }
}

#[cfg(feature = "native")]
impl Backend for SessionBackend {
    /// Ask the backend of the session.
    fn status(&self) -> Status {
        match self {
            SessionBackend::X(b) => b.status(),
            SessionBackend::Labwc(b) => b.status(),
            SessionBackend::Wayfire(b) => b.status(),
            SessionBackend::Native(b) => b.status(),
        }
    }

    /// Ask the backend of the session.
    fn read_current(&self) -> InputSettings {
        match self {
            SessionBackend::X(b) => b.read_current(),
            SessionBackend::Labwc(b) => b.read_current(),
            SessionBackend::Wayfire(b) => b.read_current(),
            SessionBackend::Native(b) => b.read_current(),
        }
    }

    /// Ask the backend of the session.
    fn apply(&self, change: &Change) -> Result<(), InputError> {
        match self {
            SessionBackend::X(b) => b.apply(change),
            SessionBackend::Labwc(b) => b.apply(change),
            SessionBackend::Wayfire(b) => b.apply(change),
            SessionBackend::Native(b) => b.apply(change),
        }
    }

    /// Ask the backend of the session.
    fn signature(&self) -> String {
        match self {
            SessionBackend::X(b) => b.signature(),
            SessionBackend::Labwc(b) => b.signature(),
            SessionBackend::Wayfire(b) => b.signature(),
            SessionBackend::Native(b) => b.signature(),
        }
    }

    /// Ask the backend of the session.
    fn refresh(&self) {
        match self {
            SessionBackend::X(b) => b.refresh(),
            SessionBackend::Labwc(b) => b.refresh(),
            SessionBackend::Wayfire(b) => b.refresh(),
            SessionBackend::Native(b) => b.refresh(),
        }
    }
}

/// Hands the settings to the compositor and says what it applied; with the
/// flag false the keyboard section is left out (the compositor then leaves
/// its keyboard as it is).
#[cfg(feature = "native")]
type SendSettings = Box<dyn Fn(&InputSettings, bool) -> Result<opusdm_wayland::native::InputApplied, String>>;

/// The input backend under opusdm-compositor: it keeps the settings with
/// every change folded in (`change::fold`) and hands the whole settings to
/// the compositor (IPC `input/apply`), which applies them at once without
/// saving them. What the compositor did not apply is not kept: a keymap
/// that does not compile leaves the previous keyboard settings in place
/// (layouts and key repeat, the compositor kept both), and the error is
/// returned. Pointer settings a device refused stay folded in (the other
/// devices took them) and the error is returned.
///
/// The keyboard section is sent only once the keyboard is known: read from
/// `input.json` at the start, or changed in this window and applied by the
/// compositor. With no `input.json` the keyboard shown is the model default
/// (`us`), not what the compositor has, so a mouse or touchpad change must
/// not send it (it would switch the keyboard to `us`).
#[cfg(feature = "native")]
pub struct NativeBackend {
    settings: RefCell<InputSettings>,
    keyboard_known: std::cell::Cell<bool>,
    send: SendSettings,
}

#[cfg(feature = "native")]
impl NativeBackend {
    /// A backend starting from the saved settings (what the compositor
    /// applied at its start), or the defaults when there are none.
    pub fn new() -> Self {
        let saved = crate::store::load_from(&crate::store::input_path());
        let keyboard_known = saved.is_some();
        Self::_with_sender(saved.unwrap_or_default(), keyboard_known, Box::new(_send_to_compositor))
    }

    /// A backend starting from `initial` that hands the settings to `send`
    /// (the tests give a recorder); `keyboard_known` says whether the
    /// keyboard of `initial` is what the compositor has (read from
    /// `input.json`).
    fn _with_sender(initial: InputSettings, keyboard_known: bool, send: SendSettings) -> Self {
        Self { settings: RefCell::new(initial), keyboard_known: std::cell::Cell::new(keyboard_known), send }
    }
}

#[cfg(feature = "native")]
impl Default for NativeBackend {
    /// Same as [`NativeBackend::new`].
    fn default() -> Self {
        Self::new()
    }
}

/// Send `settings` to the running compositor (`input/apply`), without the
/// keyboard section when `with_keyboard` is false.
#[cfg(feature = "native")]
fn _send_to_compositor(settings: &InputSettings, with_keyboard: bool) -> Result<opusdm_wayland::native::InputApplied, String> {
    opusdm_wayland::native::input_apply(Some(&_settings_json(settings, with_keyboard)?))
}

/// `settings` as the JSON of `input/apply`, without the `keyboard` key when
/// `with_keyboard` is false.
#[cfg(feature = "native")]
fn _settings_json(settings: &InputSettings, with_keyboard: bool) -> Result<serde_json::Value, String> {
    let mut value = serde_json::to_value(settings).map_err(|e| format!("the input settings cannot be written as JSON: {e}"))?;
    if with_keyboard { return Ok(value); }
    let Some(object) = value.as_object_mut() else { return Err(format!("the input settings are not a JSON object: {value}")) };
    object.remove("keyboard");
    Ok(value)
}

#[cfg(feature = "native")]
impl Backend for NativeBackend {
    /// The compositor takes every setting (it has no touchpad or mouse
    /// list to show yet).
    fn status(&self) -> Status {
        Status::all_ok()
    }

    /// The settings the compositor applied last (through this backend), or
    /// the saved ones it applied at its start.
    fn read_current(&self) -> InputSettings {
        self.settings.borrow().clone()
    }

    /// Fold the change in and hand the settings to the compositor (the
    /// keyboard section only when the keyboard is known or this is a
    /// keyboard change). A lost compositor changes nothing; a keyboard the
    /// compositor could not apply keeps the previous keyboard settings; any
    /// problem the compositor reports is returned as the error.
    fn apply(&self, change: &Change) -> Result<(), InputError> {
        let with_keyboard = self.keyboard_known.get() || !is_pointer_change(change);
        let mut next = self.settings.borrow().clone();
        crate::change::fold(&mut next, change);
        let applied = (self.send)(&next, with_keyboard).map_err(InputError::Session)?;
        if with_keyboard && applied.keyboard_applied {
            self.keyboard_known.set(true);
        } else {
            next.keyboard = self.settings.borrow().keyboard.clone();
        }
        *self.settings.borrow_mut() = next;
        if applied.errors.is_empty() { return Ok(()); }
        Err(InputError::Session(applied.errors.join("; ")))
    }

    /// The compositor applies the settings to new devices by itself: there
    /// is never anything to reapply after a plug.
    fn signature(&self) -> String {
        "native".to_string()
    }

    /// Nothing to look at again.
    fn refresh(&self) {}
}

/// The Debian package that holds `tool`, for the error message.
fn package_of(tool: &str) -> &'static str {
    match tool {
        "xinput" => "xinput",
        "setxkbmap" => "x11-xkb-utils",
        _ => "x11-xserver-utils",
    }
}

/// Read the output of `child` and wait for it. The wait goes through
/// `opusdm_ipc::reaped`, because the hub's SIGCHLD reaper can collect the
/// child first (a plain wait would then fail with `ECHILD`).
fn collect(mut child: Child) -> std::io::Result<(ExitStatus, String, String)> {
    let stderr = child.stderr.take();
    let stderr_reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut pipe) = stderr {
            let _ = pipe.read_to_string(&mut text);
        }
        text
    });
    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_string(&mut stdout)?;
    }
    let status = opusdm_ipc::reaped::wait(&mut child)?;
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok((status, stdout, stderr))
}

/// Run `argv` and return its stdout.
fn run(argv: &[String]) -> Result<String, InputError> {
    let Some(program) = argv.first() else { return Err(InputError::Session("empty command".to_string())) };
    let failed = |reason: String| InputError::CommandFailed { command: argv.join(" "), stderr: reason };
    let child = Command::new(program).args(&argv[1..]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            InputError::MissingTool { tool: program.clone(), package: package_of(program).to_string() }
        } else {
            failed(e.to_string())
        }
    })?;
    let (status, stdout, stderr) = collect(child).map_err(|e| failed(e.to_string()))?;
    if !status.success() { return Err(failed(stderr.trim().to_string())); }
    Ok(stdout)
}

/// Whether `change` goes to mice or touchpads (and so needs `xinput`).
fn is_pointer_change(change: &Change) -> bool {
    !matches!(change, Change::Layout { .. } | Change::Repeat { .. })
}

/// The signature after a look at the devices: the new listing, or the
/// previous signature when the listing failed (a failure is not a change).
fn next_signature(previous: &str, listing: Result<String, InputError>) -> String {
    match listing {
        Ok(list) => parse_slave_devices(&list).iter().map(|d| format!("{}:{}", d.id, d.name)).collect::<Vec<_>>().join("\n"),
        Err(_) => previous.to_string(),
    }
}

/// `run` for a literal command line.
fn run_str(argv: &[&str]) -> Result<String, InputError> {
    run(&argv.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

/// What one look at the system found.
#[derive(Default)]
struct Probe {
    devices: Vec<PointerDevice>,
    pointer_error: Option<InputError>,
    keyboard: Option<KeyboardSettings>,
    keyboard_error: Option<String>,
}

/// Read the pointers and the keyboard.
fn probe() -> Probe {
    let mut probe = Probe::default();
    match run_str(&["xinput", "list"]) {
        Ok(list) => {
            for raw in parse_pointer_list(&list) {
                let Ok(text) = run_str(&["xinput", "list-props", &raw.id.to_string()]) else { continue };
                let props = parse_props(&text);
                let Some(kind) = device_kind(&props) else { continue };
                probe.devices.push(PointerDevice { id: raw.id, name: raw.name, kind, props });
            }
        }
        Err(e) => probe.pointer_error = Some(e),
    }
    let query = run_str(&["setxkbmap", "-query"]);
    let xset = run_str(&["xset", "q"]);
    match (query, xset) {
        (Ok(q), Ok(x)) => match keyboard_from_outputs(&q, &x) {
            Some(k) => probe.keyboard = Some(k),
            None => probe.keyboard_error = Some("cannot read the keyboard layout".to_string()),
        },
        (Err(e), _) | (_, Err(e)) => probe.keyboard_error = Some(e.to_string()),
    }
    probe
}

/// The real backend: runs the X command line tools.
pub struct XBackend {
    probe: RefCell<Probe>,
    last_signature: RefCell<String>,
}

impl XBackend {
    /// Look at the system once and keep what was found.
    pub fn new() -> Self {
        Self { probe: RefCell::new(probe()), last_signature: RefCell::new(String::new()) }
    }

    /// The group status for devices of `kind`.
    fn pointer_status(&self, kind: PointerKind, none_found: &str) -> GroupStatus {
        let probe = self.probe.borrow();
        if let Some(e) = &probe.pointer_error { return GroupStatus::unavailable(e.to_string()); }
        if probe.devices.iter().any(|d| d.kind == kind) { return GroupStatus::ok(); }
        GroupStatus::unavailable(none_found)
    }
}

impl Default for XBackend {
    /// Same as `new`.
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for XBackend {
    /// Mouse and touchpad need a libinput device, the keyboard needs both tools.
    fn status(&self) -> Status {
        let keyboard = match &self.probe.borrow().keyboard_error {
            Some(e) => GroupStatus::unavailable(e.clone()),
            None => GroupStatus::ok(),
        };
        Status {
            mouse: self.pointer_status(PointerKind::Mouse, "No mouse with libinput settings was found."),
            touchpad: self.pointer_status(PointerKind::Touchpad, "No touchpad was found."),
            keyboard,
        }
    }

    /// The first mouse, the first touchpad and the keyboard as the system has them.
    fn read_current(&self) -> InputSettings {
        let probe = self.probe.borrow();
        let first = |kind: PointerKind| probe.devices.iter().find(|d| d.kind == kind);
        InputSettings {
            mouse: first(PointerKind::Mouse).map(|d| parse::mouse_from_props(&d.props)).unwrap_or_default(),
            touchpad: first(PointerKind::Touchpad).map(|d| parse::touchpad_from_props(&d.props)).unwrap_or_default(),
            keyboard: probe.keyboard.clone().unwrap_or_default(),
        }
    }

    /// Run the commands of `change`; the first failure is returned. A pointer
    /// change fails when `xinput` could not be used at all (no device is then
    /// known), so the hub can log it; no mouse or touchpad is not an error.
    fn apply(&self, change: &Change) -> Result<(), InputError> {
        if is_pointer_change(change) {
            if let Some(e) = &self.probe.borrow().pointer_error { return Err(e.clone()); }
        }
        let commands = commands_for(change, &self.probe.borrow().devices);
        for argv in commands {
            run(&argv)?;
        }
        Ok(())
    }

    /// The pointer and keyboard ids and names, one per line (the last good value when listing fails).
    fn signature(&self) -> String {
        let next = next_signature(&self.last_signature.borrow(), run_str(&["xinput", "list"]));
        *self.last_signature.borrow_mut() = next.clone();
        next
    }

    /// Probe the system again.
    fn refresh(&self) {
        *self.probe.borrow_mut() = probe();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_display_or_an_unknown_wayland_compositor_is_a_problem() {
        use opusdm_ipc::session::WindowSystem;
        assert!(session_problem_from(WindowSystem::None, false).is_some());
        assert!(session_problem_from(WindowSystem::Wayland, false).is_some());
        assert_eq!(session_problem_from(WindowSystem::Wayland, true), None);
        assert_eq!(session_problem_from(WindowSystem::X11, false), None);
    }

    #[cfg(feature = "native")]
    #[test]
    fn the_native_backend_is_chosen_only_under_the_native_compositor() {
        assert_eq!(_kind(true, true, false), Kind::Native);
        assert_eq!(_kind(false, false, false), Kind::X);
        assert_eq!(_kind(false, true, false), Kind::Labwc);
        assert_eq!(_kind(false, true, true), Kind::Wayfire);
    }

    /// What a test compositor got: the settings and whether the keyboard
    /// section was sent.
    #[cfg(feature = "native")]
    type Sent = std::rc::Rc<RefCell<Vec<(InputSettings, bool)>>>;

    /// A native backend starting from the defaults (`keyboard_known` as
    /// given) whose compositor answers `answer` and records every settings
    /// it gets.
    #[cfg(feature = "native")]
    fn native_known(answer: opusdm_wayland::native::InputApplied, keyboard_known: bool) -> (NativeBackend, Sent) {
        let sent: Sent = std::rc::Rc::new(RefCell::new(Vec::new()));
        let log = std::rc::Rc::clone(&sent);
        let send: SendSettings = Box::new(move |s: &InputSettings, with_keyboard: bool| {
            log.borrow_mut().push((s.clone(), with_keyboard));
            Ok(answer.clone())
        });
        (NativeBackend::_with_sender(InputSettings::default(), keyboard_known, send), sent)
    }

    /// `native_known` with a keyboard read from `input.json`.
    #[cfg(feature = "native")]
    fn native_with(answer: opusdm_wayland::native::InputApplied) -> (NativeBackend, Sent) {
        native_known(answer, true)
    }

    #[cfg(feature = "native")]
    #[test]
    fn the_native_backend_sends_the_whole_folded_settings() {
        use opusdm_wayland::native::InputApplied;
        let (b, sent) = native_with(InputApplied { errors: Vec::new(), keyboard_applied: true });
        b.apply(&Change::MouseSpeed(0.5)).unwrap();
        b.apply(&Change::Repeat { delay_ms: 250, rate: 40 }).unwrap();
        let mut expected = InputSettings::default();
        expected.mouse.speed = 0.5;
        assert_eq!(sent.borrow()[0], (expected.clone(), true), "the first change on top of the defaults");
        expected.keyboard.repeat_delay_ms = 250;
        expected.keyboard.repeat_rate = 40;
        assert_eq!(sent.borrow()[1], (expected.clone(), true), "the second change keeps the first one");
        assert_eq!(b.read_current(), expected);
    }

    #[cfg(feature = "native")]
    #[test]
    fn with_no_input_json_a_touchpad_or_mouse_change_sends_no_keyboard() {
        use opusdm_wayland::native::InputApplied;
        // The compositor does not apply a keyboard it was not sent
        let (b, sent) = native_known(InputApplied { errors: Vec::new(), keyboard_applied: false }, false);
        b.apply(&Change::TouchpadTap(true)).unwrap();
        b.apply(&Change::MouseSpeed(0.5)).unwrap();
        assert_eq!(sent.borrow().len(), 2);
        assert!(sent.borrow().iter().all(|(_, with_keyboard)| !with_keyboard), "no keyboard section: {:?}", sent.borrow());
        assert!(b.read_current().touchpad.tap_to_click && b.read_current().mouse.speed == 0.5, "the pointer changes are kept");
        let json = _settings_json(&sent.borrow()[0].0, false).unwrap();
        assert!(json.get("keyboard").is_none() && json.get("touchpad").is_some(), "{json}");
        assert!(_settings_json(&sent.borrow()[0].0, true).unwrap().get("keyboard").is_some());
    }

    #[cfg(feature = "native")]
    #[test]
    fn with_no_input_json_a_keyboard_change_sends_the_keyboard_and_then_it_is_known() {
        use opusdm_wayland::native::InputApplied;
        let (b, sent) = native_known(InputApplied { errors: Vec::new(), keyboard_applied: true }, false);
        b.apply(&Change::TouchpadTap(true)).unwrap();
        let layouts = vec![crate::LayoutEntry { layout: "it".into(), variant: String::new() }];
        b.apply(&Change::Layout { layouts, switch_option: String::new(), extra_options: Vec::new() }).unwrap();
        b.apply(&Change::MouseSpeed(0.5)).unwrap();
        let flags = sent.borrow().iter().map(|(_, k)| *k).collect::<Vec<_>>();
        assert_eq!(flags, vec![false, true, true], "the keyboard goes once it was changed");
        assert_eq!(sent.borrow()[2].0.keyboard.layouts[0].layout, "it");
        assert_eq!(b.read_current().keyboard.layouts[0].layout, "it");
    }

    #[cfg(feature = "native")]
    #[test]
    fn with_no_input_json_a_refused_keyboard_stays_unknown() {
        use opusdm_wayland::native::InputApplied;
        let refused = InputApplied { errors: vec!["keymap 'zz' does not compile".into()], keyboard_applied: false };
        let (b, sent) = native_known(refused, false);
        let layouts = vec![crate::LayoutEntry { layout: "zz".into(), variant: String::new() }];
        assert!(b.apply(&Change::Layout { layouts, switch_option: String::new(), extra_options: Vec::new() }).is_err());
        let _ = b.apply(&Change::TouchpadTap(true));
        let flags = sent.borrow().iter().map(|(_, k)| *k).collect::<Vec<_>>();
        assert_eq!(flags, vec![true, false], "the compositor kept its own keyboard: still not sent for a touchpad change");
    }

    #[cfg(feature = "native")]
    #[test]
    fn a_keyboard_the_compositor_refused_is_not_kept_but_the_pointer_is() {
        use opusdm_wayland::native::InputApplied;
        let refused = InputApplied { errors: vec!["keymap 'zz' does not compile".into()], keyboard_applied: false };
        let (b, sent) = native_with(refused);
        let layouts = vec![crate::LayoutEntry { layout: "zz".into(), variant: String::new() }];
        let err = b.apply(&Change::Layout { layouts, switch_option: String::new(), extra_options: Vec::new() }).unwrap_err();
        assert!(err.to_string().contains("zz"), "{err}");
        assert_eq!(sent.borrow()[0].0.keyboard.layouts[0].layout, "zz", "the compositor was asked");
        assert_eq!(b.read_current().keyboard, InputSettings::default().keyboard, "the previous keyboard is what the compositor has");
        let partial = InputApplied { errors: vec!["touchpad X refused tap".into()], keyboard_applied: true };
        let (b, _) = native_with(partial);
        assert!(b.apply(&Change::TouchpadTap(true)).is_err());
        assert!(b.read_current().touchpad.tap_to_click, "the other devices took it");
    }

    #[cfg(feature = "native")]
    #[test]
    fn a_lost_compositor_changes_nothing() {
        let send: SendSettings = Box::new(|_: &InputSettings, _: bool| Err("cannot connect".to_string()));
        let b = NativeBackend::_with_sender(InputSettings::default(), true, send);
        assert!(matches!(b.apply(&Change::MouseSpeed(0.5)), Err(InputError::Session(_))));
        assert_eq!(b.read_current(), InputSettings::default());
    }

    #[test]
    fn a_missing_tool_is_reported_with_its_package() {
        let err = run_str(&["opusdm-no-such-tool"]).unwrap_err();
        assert!(matches!(err, InputError::MissingTool { .. }));
    }

    #[test]
    fn a_failing_command_reports_its_stderr() {
        let err = run_str(&["sh", "-c", "echo boom >&2; exit 3"]).unwrap_err();
        match err {
            InputError::CommandFailed { stderr, .. } => assert_eq!(stderr, "boom"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_child_reaped_by_the_hub_still_gives_its_output_and_status() {
        use std::os::unix::process::ExitStatusExt;
        use std::process::Stdio;
        // Simulate the hub's SIGCHLD reaper taking the child before we wait for it.
        let child = Command::new("sh").args(["-c", "echo hi; exit 3"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let pid = child.id();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let mut raw = 0;
        // SAFETY: waitpid on our own child with a valid out pointer.
        assert_eq!(unsafe { libc::waitpid(pid as i32, &mut raw, 0) }, pid as i32);
        opusdm_ipc::reaped::record(pid, raw);
        let (status, stdout, _stderr) = collect(child).unwrap();
        assert_eq!(status.code(), Some(3));
        assert_eq!(stdout.trim(), "hi");
        assert_eq!(status.into_raw(), raw);
    }

    #[test]
    fn a_failed_listing_keeps_the_last_good_signature() {
        let listing = "\u{239c}   \u{21b3} mouse\t\tid=9\t[slave  pointer  (2)]\n";
        assert_eq!(next_signature("old", Ok(listing.to_string())), "9:mouse");
        let err = InputError::CommandFailed { command: "xinput list".into(), stderr: "No child processes".into() };
        assert_eq!(next_signature("9:mouse", Err(err)), "9:mouse");
    }

    #[test]
    fn a_missing_xinput_is_an_error_for_pointer_changes_but_no_mouse_is_not() {
        let missing = InputError::MissingTool { tool: "xinput".into(), package: "xinput".into() };
        let broken = XBackend { probe: RefCell::new(Probe { pointer_error: Some(missing.clone()), ..Probe::default() }), last_signature: RefCell::new(String::new()) };
        assert_eq!(broken.apply(&Change::MouseSpeed(0.5)), Err(missing));
        let no_devices = XBackend { probe: RefCell::new(Probe::default()), last_signature: RefCell::new(String::new()) };
        assert_eq!(no_devices.apply(&Change::TouchpadTap(true)), Ok(()));
    }

    #[test]
    fn a_keyboard_plugged_in_changes_the_signature() {
        let pointer = "\u{239c}   \u{21b3} mouse\t\tid=9\t[slave  pointer  (2)]\n";
        let keyboard = "    \u{21b3} USB Keyboard\t\tid=11\t[slave  keyboard (3)]\n";
        let without = next_signature("", Ok(pointer.to_string()));
        let with = next_signature("", Ok(format!("{pointer}{keyboard}")));
        assert_ne!(without, with);
        assert!(with.contains("11:USB Keyboard"));
    }
}
