//! System-global hotkeys (F-03) on Wayland, where no client may grab keys.
//!
//! Only under **opusdm-compositor** (it exports `OPUSDM_COMPOSITOR_SOCKET`
//! for its children, see [`under_native`]): the global hotkeys are sent to
//! the compositor (`hotkeys/set`) on its private IPC, which reports each
//! press on the same connection (see `opusdm_wayland::native::watch_hotkeys`).
//!
//! On any other Wayland session the hub logs it once and the global hotkeys
//! stay inert: OpusDM runs only in the X11 session and in its native one.

use std::sync::OnceLock;

use opusdm_ipc::bindings::Hotkey;
use opusdm_ipc::function::FunctionId;

/// Called with the function of each global hotkey pressed.
pub type OnHit = Box<dyn Fn(FunctionId) + Send + Sync>;

/// Whether the hub runs under opusdm-compositor, decided once per process
/// (the environment does not change while it runs). Shared by the global
/// hotkeys and the desktop count of the toolbar.
pub fn under_native() -> bool {
    static UNDER_NATIVE: OnceLock<bool> = OnceLock::new();
    *UNDER_NATIVE.get_or_init(opusdm_wayland::native::under_native)
}

/// The hotkey table of the compositor for `hotkeys`: the global entries
/// only, as (key, function) pairs, in file order.
pub fn native_table(hotkeys: &[Hotkey]) -> Vec<(String, String)> {
    hotkeys.iter().filter(|h| h.global).map(|h| (h.key.clone(), h.function.clone())).collect()
}

/// The global hotkeys of the native session: the hotkey table of
/// opusdm-compositor; the handle feeds the writer thread of
/// `watch_hotkeys`, whose hotkey thread reports the presses.
pub struct GlobalKeysWl(opusdm_wayland::native::HotkeyWatch);

impl GlobalKeysWl {
    /// Connect to opusdm-compositor when the hub runs under it. `None`
    /// (logged) on any other Wayland session or when the connection cannot
    /// start. `hooks` get the other events of the compositor's hub
    /// connection (the screen lock).
    ///
    /// Ownership: the returned value is kept by the hub owner thread for the
    /// whole run; the hotkey thread of `watch_hotkeys` owns `on_hit` and
    /// lives as long as the process, reconnecting every 2 s while the
    /// compositor is away.
    pub fn start(on_hit: OnHit, hooks: opusdm_wayland::native::HubHooks) -> Option<GlobalKeysWl> {
        if !under_native() {
            opusdm_ipc::err_log!("opusdm-hub", "global hotkeys on Wayland need the OpusDM native session: they stay inert here");
            return None;
        }
        match opusdm_wayland::native::watch_hub(Vec::new(), on_hit, hooks) {
            Ok(watch) => Some(GlobalKeysWl(watch)),
            Err(e) => {
                opusdm_ipc::err_log!("opusdm-hub", "global hotkeys are not available through opusdm-compositor: {e}");
                None
            }
        }
    }

    /// The compositor hub connection, for the requests only the hub may
    /// send (the screen lock).
    pub fn native_watch(&self) -> opusdm_wayland::native::HotkeyWatch {
        self.0.clone()
    }

    /// Make `globals` the global hotkeys. Never blocks on the compositor
    /// (only a channel send).
    pub fn set(&self, globals: &[Hotkey]) {
        if let Err(e) = self.0.set(native_table(globals)) {
            opusdm_ipc::err_log!("opusdm-hub", "cannot send the global hotkeys to opusdm-compositor: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hotkey(key: &str, function: &str) -> Hotkey {
        Hotkey { key: key.into(), function: function.into(), global: true }
    }

    #[test]
    fn the_native_table_is_the_global_entries_in_file_order() {
        let local = Hotkey { key: "Ctrl+q".into(), function: "lister:quit".into(), global: false };
        let hotkeys = [
            hotkey("Ctrl+backslash", "exec:opusdm-term"),
            local,
            hotkey("Alt+1", "desktop:1"),
            hotkey("Ctrl+Shift+space", "opusdm:run"),
        ];
        let expected: Vec<(String, String)> = [
            ("Ctrl+backslash", "exec:opusdm-term"),
            ("Alt+1", "desktop:1"),
            ("Ctrl+Shift+space", "opusdm:run"),
        ]
        .iter()
        .map(|(k, f)| (k.to_string(), f.to_string()))
        .collect();
        assert_eq!(native_table(&hotkeys), expected);
        assert!(native_table(&[]).is_empty());
    }
}
