//! System-global hotkeys (F-03) on Wayland, where no client may grab keys.
//! Two ways, picked by the session:
//!
//! - **opusdm-compositor** (it exports `OPUSDM_COMPOSITOR_SOCKET` for its
//!   children, see [`under_native`]): the global hotkeys are sent to the
//!   compositor (`hotkeys/set`) on its private IPC, which reports each press
//!   on the same connection (see `opusdm_wayland::native::watch_hotkeys`).
//! - **other Wayland compositors**: the `org.freedesktop.portal.GlobalShortcuts`
//!   portal (KDE Plasma, GNOME 48+, Hyprland), which asks the user once to
//!   confirm the shortcuts and then reports each press.
//!
//! When neither is there the hub logs it once and the global hotkeys stay
//! inert, as on a session without X.

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};

use opusdm_ipc::bindings::{parse_key, Hotkey};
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

/// The global hotkey backend of this Wayland session.
pub enum GlobalKeysWl {
    /// The hotkey table of opusdm-compositor; the handle feeds the writer
    /// thread of `watch_hotkeys`, whose hotkey thread reports the presses.
    Native(opusdm_wayland::native::HotkeyWatch),
    /// The GlobalShortcuts portal; the thread rebinds what it is sent.
    Portal(mpsc::Sender<Vec<Hotkey>>),
}

impl GlobalKeysWl {
    /// Pick the backend: opusdm-compositor when the hub runs under it, else
    /// the portal. `None` (logged) when there is none. `hooks` get the
    /// other events of the compositor's hub connection (the screen lock);
    /// the portal has none.
    ///
    /// Ownership (native): the returned value is kept by the hub owner
    /// thread for the whole run; the hotkey thread of `watch_hotkeys` owns
    /// `on_hit` and lives as long as the process, reconnecting every 2 s
    /// while the compositor is away.
    pub fn start(on_hit: OnHit, hooks: opusdm_wayland::native::HubHooks) -> Option<GlobalKeysWl> {
        if under_native() {
            return match opusdm_wayland::native::watch_hub(Vec::new(), on_hit, hooks) {
                Ok(watch) => Some(GlobalKeysWl::Native(watch)),
                Err(e) => {
                    opusdm_ipc::err_log!("opusdm-hub", "global hotkeys are not available through opusdm-compositor: {e}");
                    None
                }
            };
        }
        match portal::start(on_hit) {
            Ok(tx) => Some(GlobalKeysWl::Portal(tx)),
            Err(e) => {
                opusdm_ipc::err_log!("opusdm-hub", "global hotkeys are not available on this Wayland session: {e}");
                None
            }
        }
    }

    /// The compositor hub connection, for the requests only the hub may
    /// send (the screen lock); `None` on the portal.
    pub fn native_watch(&self) -> Option<opusdm_wayland::native::HotkeyWatch> {
        match self {
            GlobalKeysWl::Native(watch) => Some(watch.clone()),
            GlobalKeysWl::Portal(_) => None,
        }
    }

    /// Make `globals` the global hotkeys. Never blocks on the compositor
    /// (native: only a channel send).
    pub fn set(&self, globals: &[Hotkey]) {
        match self {
            GlobalKeysWl::Native(watch) => {
                if let Err(e) = watch.set(native_table(globals)) {
                    opusdm_ipc::err_log!("opusdm-hub", "cannot send the global hotkeys to opusdm-compositor: {e}");
                }
            }
            GlobalKeysWl::Portal(tx) => {
                let _ = tx.send(globals.to_vec());
            }
        }
    }
}

// --------------------------------------------------------------------------
// GlobalShortcuts portal
// --------------------------------------------------------------------------

mod portal {
    use super::*;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

    const DESTINATION: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const INTERFACE: &str = "org.freedesktop.portal.GlobalShortcuts";

    /// The live session and what its shortcut ids run.
    #[derive(Default)]
    struct Bound {
        session: Option<OwnedObjectPath>,
        functions: HashMap<String, FunctionId>,
    }

    /// Check the portal is there and start the two threads: one binds the
    /// hotkey sets it is sent, one listens for presses.
    pub fn start(on_hit: OnHit) -> Result<mpsc::Sender<Vec<Hotkey>>, String> {
        let conn = Connection::session().map_err(|e| format!("no session bus: {e}"))?;
        register_app(&conn);
        let portal = Proxy::new(&conn, DESTINATION, PATH, INTERFACE).map_err(|e| e.to_string())?;
        portal.get_property::<u32>("version").map_err(|_| "the desktop portal offers no GlobalShortcuts".to_string())?;
        let bound = Arc::new(Mutex::new(Bound::default()));
        let activated = portal.receive_signal("Activated").map_err(|e| e.to_string())?;
        {
            let bound = bound.clone();
            std::thread::Builder::new()
                .name("global-keys-portal-listen".into())
                .spawn(move || {
                    for message in activated {
                        let Ok((session, id, _, _)) = message.body().deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>() else { continue };
                        let bound = bound.lock().unwrap_or_else(|e| e.into_inner());
                        if bound.session.as_ref() != Some(&session) { continue; }
                        if let Some(function) = bound.functions.get(&id) { on_hit(function.clone()); }
                    }
                })
                .map_err(|e| e.to_string())?;
        }
        let (tx, rx) = mpsc::channel::<Vec<Hotkey>>();
        std::thread::Builder::new()
            .name("global-keys-portal-bind".into())
            .spawn(move || {
                for globals in rx {
                    if let Err(e) = rebind(&conn, &portal, &bound, &globals) {
                        opusdm_ipc::err_log!("opusdm-hub", "cannot bind the global hotkeys through the portal: {e}");
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(tx)
    }

    /// Tell the portal which app this is (needed by some backends for a
    /// process outside a sandbox). Older portals do not have the call.
    fn register_app(conn: &Connection) {
        let options: HashMap<&str, Value> = HashMap::new();
        let _ = conn.call_method(Some(DESTINATION), PATH, Some("org.freedesktop.host.portal.Registry"), "Register", &("opusdm-hub", options));
    }

    /// Replace the session with a new one holding `globals`.
    fn rebind(conn: &Connection, portal: &Proxy, bound: &Mutex<Bound>, globals: &[Hotkey]) -> Result<(), String> {
        let old = bound.lock().unwrap_or_else(|e| e.into_inner()).session.take();
        if let Some(old) = old {
            let _ = conn.call_method(Some(DESTINATION), old.as_str(), Some("org.freedesktop.portal.Session"), "Close", &());
        }
        if globals.is_empty() { return Ok(()); }
        let created = request(conn, "CreateSession", |token| {
            let options: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(token.to_string())), ("session_handle_token", Value::from(token.to_string()))]);
            portal.call_method("CreateSession", &(options,)).map(|_| ())
        })?;
        let session = created.get("session_handle").and_then(session_path).ok_or("the portal gave no session")?;
        let (shortcuts, functions) = shortcuts_for(globals);
        let session_ref = ObjectPath::try_from(session.as_str()).map_err(|e| e.to_string())?;
        request(conn, "BindShortcuts", |token| {
            let options: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(token.to_string()))]);
            portal.call_method("BindShortcuts", &(&session_ref, &shortcuts, "", options)).map(|_| ())
        })?;
        let mut bound = bound.lock().unwrap_or_else(|e| e.into_inner());
        bound.session = Some(session);
        bound.functions = functions;
        Ok(())
    }

    /// The session handle of a `CreateSession` answer (a string or an
    /// object path, depending on the portal version).
    fn session_path(value: &OwnedValue) -> Option<OwnedObjectPath> {
        if let Ok(path) = OwnedObjectPath::try_from(value.clone()) { return Some(path); }
        let text = String::try_from(value.clone()).ok()?;
        OwnedObjectPath::try_from(text).ok()
    }

    /// The portal's shortcut list for `globals` and the function of each id.
    fn shortcuts_for(globals: &[Hotkey]) -> (Vec<(String, HashMap<&'static str, Value<'static>>)>, HashMap<String, FunctionId>) {
        let mut shortcuts = Vec::new();
        let mut functions = HashMap::new();
        for (index, hotkey) in globals.iter().enumerate() {
            let id = format!("opusdm-{index}");
            let mut props: HashMap<&'static str, Value<'static>> = HashMap::from([("description", Value::from(format!("OpusDM: {}", hotkey.function)))]);
            if let Some(trigger) = portal_trigger(&hotkey.key) { props.insert("preferred_trigger", Value::from(trigger)); }
            functions.insert(id.clone(), hotkey.function.clone());
            shortcuts.push((id, props));
        }
        (shortcuts, functions)
    }

    /// Call a portal method that answers through a `Request` object and wait
    /// for its `Response`. `call` gets the handle token to pass.
    fn request(
        conn: &Connection,
        method: &str,
        call: impl FnOnce(&str) -> zbus::Result<()>,
    ) -> Result<HashMap<String, OwnedValue>, String> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let token = format!("opusdm{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let sender = conn.unique_name().map(|n| n.trim_start_matches(':').replace('.', "_")).ok_or("no unique bus name")?;
        let path = format!("{PATH}/request/{sender}/{token}");
        let request = Proxy::new(conn, DESTINATION, path, "org.freedesktop.portal.Request").map_err(|e| e.to_string())?;
        let mut responses = request.receive_signal("Response").map_err(|e| e.to_string())?;
        call(&token).map_err(|e| format!("{method}: {e}"))?;
        let message = responses.next().ok_or_else(|| format!("{method}: no answer"))?;
        let (code, results): (u32, HashMap<String, OwnedValue>) = message.body().deserialize().map_err(|e| e.to_string())?;
        if code != 0 { return Err(format!("{method} was refused or cancelled (code {code})")); }
        Ok(results)
    }
}

/// A hotkey text as a portal trigger (`CTRL+ALT+u`, the XDG shortcuts
/// format: `SHIFT`, `CTRL`, `ALT`, `LOGO`, then the XKB key name).
pub fn portal_trigger(key: &str) -> Option<String> {
    let combo = parse_key(key).ok()?;
    let mut parts: Vec<&str> = Vec::new();
    for (on, name) in [(combo.mods.shift, "SHIFT"), (combo.mods.ctrl, "CTRL"), (combo.mods.alt, "ALT"), (combo.mods.sup, "LOGO")] {
        if on { parts.push(name); }
    }
    parts.push(&combo.name);
    Some(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hotkey(key: &str, function: &str) -> Hotkey {
        Hotkey { key: key.into(), function: function.into(), global: true }
    }

    #[test]
    fn keys_become_portal_names() {
        assert_eq!(portal_trigger("Ctrl+Shift+space").as_deref(), Some("SHIFT+CTRL+space"));
        assert_eq!(portal_trigger("Super+e").as_deref(), Some("LOGO+e"));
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
