//! Keyboard and pointer settings of `input.json` (what the Input settings
//! window saves, `opusdm_input_config::InputSettings`): applied at startup
//! (nested and DRM backends), on IPC `input/apply` and, for the pointer
//! settings, to every libinput device added (DRM).
//!
//! The keyboard settings become the XKB names of the seat keyboard
//! (`KeyboardHandle::set_xkb_config`) and its key repeat
//! (`change_repeat_info`). A keymap that does not compile leaves the
//! keyboard as it was: the previous keymap and the previous key repeat
//! (`keyboard_applied` false), logged and reported. Settings given by
//! `input/apply` without a `keyboard` section leave the keyboard as it is
//! (the Input window sends none until the keyboard was changed or read
//! from `input.json`, so a pointer change never resets the layout). The pointer settings go
//! to the libinput devices the DRM backend keeps (`InputDevices`; the
//! nested and headless backends have none): mice get speed, flat / adaptive profile,
//! left-handed and natural scroll; touchpads get speed, tap to click,
//! natural scroll and disable-while-typing. A setting a device does not
//! have is skipped (traced); a setting a device refuses is logged and
//! reported; the other devices and settings are applied anyway. The
//! compositor never writes `input.json`.

use std::path::Path;

use opusdm_input_config::{InputSettings, KeyboardSettings};
use smithay::input::keyboard::XkbConfig;
use smithay::reexports::input::{self as libinput, AccelProfile, DeviceCapability, DeviceConfigError};

use crate::state::{State, LOG_TAG};

/// The XKB layout, variant and options of `k`: the layouts joined with
/// `,`, the variants joined with `,` (one per layout, empty for the
/// default variant), the switch option and the other options joined with
/// `,` with the empty ones dropped.
pub fn xkb_names(k: &KeyboardSettings) -> (String, String, String) {
    let layouts = k.layouts.iter().map(|l| l.layout.as_str()).collect::<Vec<_>>().join(",");
    let variants = k.layouts.iter().map(|l| l.variant.as_str()).collect::<Vec<_>>().join(",");
    let options = std::iter::once(k.switch_option.as_str())
        .chain(k.extra_options.iter().map(String::as_str))
        .filter(|o| !o.is_empty())
        .collect::<Vec<_>>()
        .join(",");
    (layouts, variants, options)
}

/// The key repeat of `k` as Smithay takes it: (rate per second, delay in
/// milliseconds).
pub fn repeat(k: &KeyboardSettings) -> (i32, i32) {
    let rate = i32::try_from(k.repeat_rate).unwrap_or(i32::MAX);
    let delay = i32::try_from(k.repeat_delay_ms).unwrap_or(i32::MAX);
    (rate, delay)
}

/// The settings of `input.json` at `path`, normalized, read only (unlike
/// `opusdm_input_config::store::load_from`, a malformed file is not backed
/// up: the compositor never writes the config directory). `Ok(None)` when
/// the file does not exist; an error naming the file when it cannot be read
/// or parsed.
pub fn read_settings(path: &Path) -> Result<Option<InputSettings>, String> {
    if !path.exists() { return Ok(None); }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: cannot be read: {e}", path.display()))?;
    let settings: InputSettings = serde_json::from_str(&text).map_err(|e| format!("{}: malformed: {e}", path.display()))?;
    Ok(Some(settings.normalized()))
}

/// Path of `input.json` in the OpusDM config directory.
pub fn input_path() -> std::path::PathBuf {
    opusdm_input_config::store::input_path()
}

/// What a pointer device is for the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerKind {
    /// A pointer that is not a touchpad (mouse, trackball, trackpoint).
    Mouse,
    /// A pointer with tap to click.
    Touchpad,
}

/// One setting given to a pointer device.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerSetting {
    /// Pointer speed, -1.0 to 1.0.
    Speed(f64),
    /// Flat (true) or adaptive (false) acceleration profile.
    FlatProfile(bool),
    /// Left and right buttons swapped.
    LeftHanded(bool),
    /// Natural (reversed) scrolling.
    NaturalScroll(bool),
    /// A tap is a click.
    Tap(bool),
    /// The touchpad is ignored while typing.
    DisableWhileTyping(bool),
}

/// The settings of `s` a device of `kind` gets.
pub fn pointer_settings(kind: PointerKind, s: &InputSettings) -> Vec<PointerSetting> {
    match kind {
        PointerKind::Mouse => vec![
            PointerSetting::Speed(s.mouse.speed),
            PointerSetting::FlatProfile(s.mouse.flat_profile),
            PointerSetting::LeftHanded(s.mouse.left_handed),
            PointerSetting::NaturalScroll(s.mouse.natural_scroll),
        ],
        PointerKind::Touchpad => vec![
            PointerSetting::Speed(s.touchpad.speed),
            PointerSetting::Tap(s.touchpad.tap_to_click),
            PointerSetting::NaturalScroll(s.touchpad.natural_scroll),
            PointerSetting::DisableWhileTyping(s.touchpad.disable_while_typing),
        ],
    }
}

/// Why a device did not take a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The device does not have this setting (skipped, traced).
    Unsupported,
    /// The device refused the value (logged and reported).
    Invalid,
}

/// A device the pointer settings are given to: a libinput device, or a
/// recorder in the tests.
pub trait PointerDevice {
    /// Name of the device for the log.
    fn device_name(&self) -> String;
    /// Mouse, touchpad, or `None` for a device that is not a pointer.
    fn pointer_kind(&self) -> Option<PointerKind>;
    /// Gives `setting` to the device.
    fn set(&mut self, setting: PointerSetting) -> Result<(), Refusal>;
}

/// Gives the settings of `s` for its kind to `device`; returns the
/// refusals (each logged). A device that is not a pointer gets nothing.
pub fn configure_pointer(device: &mut impl PointerDevice, s: &InputSettings) -> Vec<String> {
    let Some(kind) = device.pointer_kind() else { return Vec::new() };
    let name = device.device_name();
    let mut errors = Vec::new();
    for setting in pointer_settings(kind, s) {
        match device.set(setting) {
            Ok(()) => {}
            Err(Refusal::Unsupported) => opusdm_ipc::debug_log!(LOG_TAG, "input: {name} ({kind:?}) has no {setting:?}, skipped"),
            Err(Refusal::Invalid) => {
                let error = format!("input device '{name}' refused {setting:?}");
                opusdm_ipc::err_log!(LOG_TAG, "{error}");
                errors.push(error);
            }
        }
    }
    opusdm_ipc::debug_log!(LOG_TAG, "input: {name} ({kind:?}) configured, {} refused", errors.len());
    errors
}

/// The refusal of a libinput configuration error.
fn _refusal(e: DeviceConfigError) -> Refusal {
    match e {
        DeviceConfigError::Unsupported => Refusal::Unsupported,
        DeviceConfigError::Invalid => Refusal::Invalid,
    }
}

impl PointerDevice for libinput::Device {
    /// The libinput name and the kernel name of the device.
    fn device_name(&self) -> String {
        format!("{} ({})", self.name(), self.sysname())
    }

    /// A pointer with tap to click is a touchpad (as the usual wlroots-style
    /// tell them apart); another pointer is a mouse.
    fn pointer_kind(&self) -> Option<PointerKind> {
        if !self.has_capability(DeviceCapability::Pointer) { return None; }
        if self.config_tap_finger_count() > 0 { Some(PointerKind::Touchpad) } else { Some(PointerKind::Mouse) }
    }

    /// Gives `setting` to the device through libinput.
    fn set(&mut self, setting: PointerSetting) -> Result<(), Refusal> {
        let result = match setting {
            PointerSetting::Speed(v) => self.config_accel_set_speed(v),
            PointerSetting::FlatProfile(flat) => self.config_accel_set_profile(if flat { AccelProfile::Flat } else { AccelProfile::Adaptive }),
            PointerSetting::LeftHanded(on) => self.config_left_handed_set(on),
            PointerSetting::NaturalScroll(on) => self.config_scroll_set_natural_scroll_enabled(on),
            PointerSetting::Tap(on) => self.config_tap_set_enabled(on),
            PointerSetting::DisableWhileTyping(on) => self.config_dwt_set_enabled(on),
        };
        result.map_err(_refusal)
    }
}

/// Gives a pointer device added later the settings applied last and keeps
/// it in `devices` (once); with no settings applied yet it keeps the
/// libinput defaults. Refusals are logged by `configure_pointer`.
pub fn device_added<T: PointerDevice + PartialEq>(devices: &mut Vec<T>, mut device: T, settings: Option<&InputSettings>) {
    opusdm_ipc::debug_log!(LOG_TAG, "input device added: {}", device.device_name());
    if let Some(settings) = settings {
        let _ = configure_pointer(&mut device, settings);
    }
    if !devices.contains(&device) {
        devices.push(device);
    }
}

/// Forgets the removed `device`.
pub fn device_removed<T: PointerDevice + PartialEq>(devices: &mut Vec<T>, device: &T) {
    opusdm_ipc::debug_log!(LOG_TAG, "input device removed: {}", device.device_name());
    devices.retain(|d| d != device);
}

/// Gives `settings` to every device of `devices`; returns the refusals.
pub fn configure_all<T: PointerDevice>(devices: &mut [T], settings: &InputSettings) -> Vec<String> {
    devices.iter_mut().flat_map(|d| configure_pointer(d, settings)).collect()
}

/// The pointer devices of a backend: the DRM backend keeps its libinput
/// devices (in its `Gpu`, see `backend/drm.rs`); the nested and headless
/// backends have none.
pub trait InputDevices {
    /// Gives `settings` to every device; returns the refusals (each logged).
    fn configure_all(&mut self, settings: &InputSettings) -> Vec<String>;
    /// How many pointer and keyboard devices there are, for the log.
    fn count(&self) -> usize;
}

/// What the compositor keeps about the input settings, owned by `State`
/// for the whole run.
#[derive(Default)]
pub struct InputConfig {
    /// The settings applied last (startup or `input/apply`); a device added
    /// later gets their pointer part. `None` until settings were applied:
    /// the devices keep the libinput defaults then.
    pub settings: Option<InputSettings>,
    /// The devices of the backend: set by the DRM backend for the whole
    /// run (a handle to its shared `Gpu`, which owns the libinput devices
    /// and is released first at exit); `None` on the nested and headless
    /// backends.
    pub devices: Option<Box<dyn InputDevices>>,
}

/// What one apply did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// The problems, each logged: a keymap that does not compile, a
    /// setting a device refused, a file that cannot be read.
    pub errors: Vec<String>,
    /// True when the keyboard got the new keymap and key repeat.
    pub keyboard_applied: bool,
}

impl State {
    /// Applies `settings` (normalized first): the keyboard of the seat and
    /// every libinput device; `why` names the caller in the log. A keymap
    /// that does not compile keeps the previous keymap and key repeat; the
    /// pointer settings are applied anyway.
    pub fn apply_input_settings(&mut self, settings: InputSettings, why: &str) -> Applied {
        self.apply_input_settings_with(settings, true, why)
    }

    /// Like `apply_input_settings`, but with `with_keyboard` false the
    /// keyboard of the seat is left as it is (keymap and key repeat, no
    /// `set_xkb_config`): only the pointer settings are applied and
    /// `keyboard_applied` is false. The keyboard part kept in
    /// `InputConfig::settings` is then the previous one (or the defaults
    /// before any apply; only the pointer part is used later).
    pub fn apply_input_settings_with(&mut self, settings: InputSettings, with_keyboard: bool, why: &str) -> Applied {
        let mut settings = settings.normalized();
        let mut applied = Applied::default();
        if with_keyboard {
            match self._apply_keyboard(&settings.keyboard) {
                Ok(()) => applied.keyboard_applied = true,
                Err(e) => {
                    opusdm_ipc::err_log!(LOG_TAG, "{why}: {e}");
                    applied.errors.push(e);
                }
            }
        } else {
            opusdm_ipc::debug_log!(LOG_TAG, "{why}: no keyboard in the settings: the keyboard is left as it is");
            if let Some(previous) = &self.input.settings {
                settings.keyboard = previous.keyboard.clone();
            }
        }
        let mut count = 0;
        if let Some(devices) = self.input.devices.as_mut() {
            applied.errors.extend(devices.configure_all(&settings));
            count = devices.count();
        }
        opusdm_ipc::debug_log!(
            LOG_TAG,
            "{why}: input settings applied (keyboard {}, {count} devices, {} problems)",
            applied.keyboard_applied,
            applied.errors.len()
        );
        self.input.settings = Some(settings);
        applied
    }

    /// Reads `input.json` at `path` again and applies it. A missing or
    /// unreadable file applies nothing and is reported.
    pub fn apply_saved_input_settings(&mut self, path: &Path, why: &str) -> Applied {
        match read_settings(path) {
            Ok(Some(settings)) => self.apply_input_settings(settings, why),
            Ok(None) => {
                let error = format!("{} does not exist: nothing applied", path.display());
                opusdm_ipc::err_log!(LOG_TAG, "{why}: {error}");
                Applied { errors: vec![error], keyboard_applied: false }
            }
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "{why}: {e}: nothing applied");
                Applied { errors: vec![e], keyboard_applied: false }
            }
        }
    }

    /// At startup: applies `input.json` at `path` when it exists (its
    /// problems are logged); without it the keyboard keeps the compositor
    /// defaults and the devices the libinput defaults.
    pub fn apply_input_at_startup(&mut self, path: &Path) {
        match read_settings(path) {
            Ok(Some(settings)) => {
                self.apply_input_settings(settings, "startup");
            }
            Ok(None) => opusdm_ipc::debug_log!(LOG_TAG, "startup: no {}: compositor keyboard defaults, libinput device defaults", path.display()),
            Err(e) => opusdm_ipc::err_log!(LOG_TAG, "startup: {e}: compositor keyboard defaults, libinput device defaults"),
        }
    }

    /// Sets the XKB names and the key repeat of `k` on the seat keyboard;
    /// the error says why nothing was changed.
    fn _apply_keyboard(&mut self, k: &KeyboardSettings) -> Result<(), String> {
        let keyboard = self.seat.get_keyboard().ok_or("the seat has no keyboard: keyboard settings not applied")?;
        let (layout, variant, options) = xkb_names(k);
        let config = XkbConfig { layout: &layout, variant: &variant, options: Some(options.clone()), ..XkbConfig::default() };
        keyboard.set_xkb_config(self, config).map_err(|e| {
            format!("keyboard layout '{layout}' (variant '{variant}', options '{options}') does not compile ({e}): the previous keymap and key repeat are kept")
        })?;
        let (rate, delay) = repeat(k);
        keyboard.change_repeat_info(rate, delay);
        opusdm_ipc::debug_log!(LOG_TAG, "keyboard: layout '{layout}' variant '{variant}' options '{options}', repeat {rate}/s after {delay} ms");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opusdm_input_config::LayoutEntry;

    /// A layout entry.
    fn entry(layout: &str, variant: &str) -> LayoutEntry {
        LayoutEntry { layout: layout.into(), variant: variant.into() }
    }

    #[test]
    fn xkb_names_join_the_layouts_variants_and_options() {
        let k = KeyboardSettings {
            layouts: vec![entry("us", ""), entry("it", "intl")],
            switch_option: "grp:alt_shift_toggle".into(),
            ..KeyboardSettings::default()
        };
        assert_eq!(xkb_names(&k), ("us,it".to_string(), ",intl".to_string(), "grp:alt_shift_toggle".to_string()));
    }

    #[test]
    fn xkb_names_drop_the_empty_options() {
        let mut k = KeyboardSettings { layouts: vec![entry("it", "")], ..KeyboardSettings::default() };
        assert_eq!(xkb_names(&k), ("it".to_string(), String::new(), String::new()));
        k.extra_options = vec!["caps:escape".into(), String::new(), "compose:ralt".into()];
        assert_eq!(xkb_names(&k).2, "caps:escape,compose:ralt");
        k.switch_option = "grp:win_space_toggle".into();
        assert_eq!(xkb_names(&k).2, "grp:win_space_toggle,caps:escape,compose:ralt");
    }

    #[test]
    fn repeat_is_rate_then_delay() {
        let k = KeyboardSettings { repeat_rate: 40, repeat_delay_ms: 250, ..KeyboardSettings::default() };
        assert_eq!(repeat(&k), (40, 250));
    }

    #[test]
    fn read_settings_is_none_for_a_missing_file_and_never_writes() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_settings(&dir.path().join("input.json")), Ok(None));
        let path = dir.path().join("input.json");
        std::fs::write(&path, "{ not json").unwrap();
        let err = read_settings(&path).unwrap_err();
        assert!(err.contains("input.json") && err.contains("malformed"), "{err}");
        assert!(!dir.path().join("input.json.bak").exists(), "the compositor never writes the config directory");
        std::fs::write(&path, r#"{"keyboard": {"repeat_rate": 1000}}"#).unwrap();
        assert_eq!(read_settings(&path).unwrap().unwrap().keyboard.repeat_rate, 100, "normalized");
    }

    /// A pointer device that records what it gets and refuses what it is told to.
    struct FakeDevice {
        kind: Option<PointerKind>,
        got: Vec<PointerSetting>,
        unsupported: fn(&PointerSetting) -> bool,
        invalid: fn(&PointerSetting) -> bool,
    }

    impl PointerDevice for FakeDevice {
        /// A fixed name.
        fn device_name(&self) -> String {
            "fake".to_string()
        }

        /// The kind given to the fake.
        fn pointer_kind(&self) -> Option<PointerKind> {
            self.kind
        }

        /// Records `setting`, or refuses it.
        fn set(&mut self, setting: PointerSetting) -> Result<(), Refusal> {
            if (self.unsupported)(&setting) { return Err(Refusal::Unsupported); }
            if (self.invalid)(&setting) { return Err(Refusal::Invalid); }
            self.got.push(setting);
            Ok(())
        }
    }

    /// A fake of `kind` that takes everything.
    fn fake(kind: Option<PointerKind>) -> FakeDevice {
        FakeDevice { kind, got: Vec::new(), unsupported: |_| false, invalid: |_| false }
    }

    #[test]
    fn a_mouse_gets_the_mouse_settings_and_a_touchpad_the_touchpad_ones() {
        let mut s = InputSettings::default();
        s.mouse.speed = 0.5;
        s.mouse.flat_profile = true;
        s.touchpad.tap_to_click = true;
        s.touchpad.natural_scroll = true;
        let mut mouse = fake(Some(PointerKind::Mouse));
        assert!(configure_pointer(&mut mouse, &s).is_empty());
        assert_eq!(
            mouse.got,
            vec![PointerSetting::Speed(0.5), PointerSetting::FlatProfile(true), PointerSetting::LeftHanded(false), PointerSetting::NaturalScroll(false)]
        );
        let mut touchpad = fake(Some(PointerKind::Touchpad));
        assert!(configure_pointer(&mut touchpad, &s).is_empty());
        assert_eq!(
            touchpad.got,
            vec![PointerSetting::Speed(0.0), PointerSetting::Tap(true), PointerSetting::NaturalScroll(true), PointerSetting::DisableWhileTyping(true)]
        );
        let mut keyboard = fake(None);
        assert!(configure_pointer(&mut keyboard, &s).is_empty());
        assert!(keyboard.got.is_empty(), "a keyboard gets no pointer setting");
    }

    impl PartialEq for FakeDevice {
        /// Fakes are the same device when they are of the same kind.
        fn eq(&self, other: &Self) -> bool {
            self.kind == other.kind
        }
    }

    #[test]
    fn a_device_added_gets_the_settings_applied_last_once_there_are_some() {
        let mut devices = Vec::new();
        device_added(&mut devices, fake(Some(PointerKind::Mouse)), None);
        assert!(devices[0].got.is_empty(), "no settings applied yet: the libinput defaults stay");
        let mut s = InputSettings::default();
        s.touchpad.tap_to_click = true;
        device_added(&mut devices, fake(Some(PointerKind::Touchpad)), Some(&s));
        assert!(devices[1].got.contains(&PointerSetting::Tap(true)), "{:?}", devices[1].got);
        device_added(&mut devices, fake(Some(PointerKind::Touchpad)), Some(&s));
        assert_eq!(devices.len(), 2, "a device is kept once");
        s.mouse.left_handed = true;
        assert!(configure_all(&mut devices, &s).is_empty());
        assert!(devices[0].got.contains(&PointerSetting::LeftHanded(true)), "every kept device gets a later apply");
        device_removed(&mut devices, &fake(Some(PointerKind::Mouse)));
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].kind, Some(PointerKind::Touchpad));
    }

    #[test]
    fn a_refused_setting_is_reported_and_the_others_still_go() {
        let mut device = FakeDevice {
            kind: Some(PointerKind::Touchpad),
            got: Vec::new(),
            unsupported: |s| matches!(s, PointerSetting::DisableWhileTyping(_)),
            invalid: |s| matches!(s, PointerSetting::Tap(_)),
        };
        let errors = configure_pointer(&mut device, &InputSettings::default());
        assert_eq!(errors.len(), 1, "an unsupported setting is skipped, not an error: {errors:?}");
        assert!(errors[0].contains("fake") && errors[0].contains("Tap"), "{errors:?}");
        assert_eq!(device.got, vec![PointerSetting::Speed(0.0), PointerSetting::NaturalScroll(false)]);
    }
}
