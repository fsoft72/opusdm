//! Client of the private IPC of opusdm-compositor: a Unix socket whose
//! path the compositor exports to its children as `OPUSDM_COMPOSITOR_SOCKET`.
//! It lists the windows and the desktops, sends the window and desktop
//! requests, follows the changes ([`watch`]) and receives the global hotkeys
//! of the hub ([`watch_hotkeys`]).
//!
//! Wire format (the length-prefixed JSON framing, see `frame.rs`): a 4 byte little-endian
//! length, then JSON. A request is `{"method": ..., "data": {...}}`; the
//! reply is `{"ok": true, ...}` or `{"error": "..."}`. After `watch` the
//! connection also receives events, objects with an `"event"` key; replies
//! never have one, so the reader routes on that key.
//!
//! Nothing here is used unless [`under_native`] is true: the other Wayland
//! sessions and the X11 session never reach this module.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{json, Value};

use crate::frame::{self, send};

/// A rectangle in pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Environment variable opusdm-compositor sets for its children: the path
/// of its IPC socket.
pub const ENV_SOCKET: &str = "OPUSDM_COMPOSITOR_SOCKET";

/// Wait between two attempts to reach the compositor again after the hotkey
/// connection was lost: the loop never spins.
pub const RECONNECT_DELAY: Duration = Duration::from_secs(2);

/// Largest message accepted from the compositor: what it can queue for one
/// connection (`IPC_MAX_PENDING` of the server), a guard against garbage.
const MAX_MESSAGE: usize = 4 * 1024 * 1024;

/// Longest wait for one request to be written or answered: a stalled
/// compositor must not hang the caller forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// Longest wait for an `outputs/apply` answer: a modeset of several DRM
/// monitors takes longer than the other requests.
const APPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Tag of the log lines of this crate.
const LOG_TAG: &str = "opusdm-wayland";

/// Opacity in percent of a window whose compositor does not report one.
const DEFAULT_OPACITY: u8 = 100;

/// A window, as `windows/list` and the window events report it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeWindow {
    /// Stable id of the window for the life of the compositor.
    pub id: u32,
    /// `xdg_toplevel` app id, empty when unset.
    pub app_id: String,
    /// `xdg_toplevel` title, empty when unset.
    pub title: String,
    /// Pid of the client, when the compositor knows it.
    pub pid: Option<u32>,
    /// Position and size of the window geometry.
    pub geometry: Rect,
    /// 0-based desktop of the window.
    pub desktop: u32,
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    /// The window has the keyboard focus.
    pub activated: bool,
    /// Opacity in percent the window is drawn with (100 when the compositor
    /// does not report it).
    pub opacity: u8,
    /// The window asked for attention (false when the compositor does not
    /// report it).
    pub urgent: bool,
    /// Identifier of the window's ext-foreign-toplevel-list handle, the
    /// `(identifier)` of a portal `Window:` offer (`None` when the
    /// compositor does not report it, or reports it empty).
    pub foreign_id: Option<String>,
}

/// Windows and desktops at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeState {
    /// Every window, in stacking order (bottom first).
    pub windows: Vec<NativeWindow>,
    /// Number of desktops.
    pub count: u32,
    /// 0-based desktop shown.
    pub current: u32,
}

impl NativeState {
    /// Read windows and desktops from the running compositor, on a new
    /// connection.
    pub fn read() -> Result<NativeState, String> {
        Client::connect()?.state()
    }

    /// Read windows and desktops from the compositor at `path`.
    fn _read_at(path: &Path) -> Result<NativeState, String> {
        Client::_connect_at(path)?.state()
    }

    /// Build a state from the replies of `windows/list` and `desktops/list`.
    /// A window entry without an id is left out, with a log line.
    fn _from_json(windows: &Value, desktops: &Value) -> Result<NativeState, String> {
        let list = windows.get("windows").and_then(Value::as_array).ok_or("windows/list: no 'windows' array")?;
        let count = _u32(desktops, "count").ok_or("desktops/list: no 'count'")?;
        let current = _u32(desktops, "current").ok_or("desktops/list: no 'current'")?;
        Ok(NativeState { windows: list.iter().filter_map(_parse_window).collect(), count, current })
    }

    /// The window that has the keyboard focus.
    pub fn active(&self) -> Option<&NativeWindow> {
        self.windows.iter().find(|w| w.activated)
    }
}

/// The unsigned 32-bit integer `key` of `v`.
fn _u32(v: &Value, key: &str) -> Option<u32> {
    v.get(key).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok())
}

/// A `{x, y, width, height}` object.
fn _parse_rect(v: &Value) -> Rect {
    let n = |k: &str| v.get(k).and_then(Value::as_i64).and_then(|n| i32::try_from(n).ok()).unwrap_or(0);
    Rect { x: n("x"), y: n("y"), w: n("width"), h: n("height") }
}

/// One window object; `None` (logged) when it has no id.
fn _parse_window(v: &Value) -> Option<NativeWindow> {
    let Some(id) = _u32(v, "id") else {
        opusdm_ipc::err_log!(LOG_TAG, "compositor window without an id left out: {v}");
        return None;
    };
    let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    Some(NativeWindow {
        id,
        app_id: text("app_id"),
        title: text("title"),
        pid: _u32(v, "pid"),
        geometry: v.get("geometry").map(_parse_rect).unwrap_or_default(),
        desktop: _u32(v, "desktop").unwrap_or(0),
        minimized: flag("minimized"),
        maximized: flag("maximized"),
        fullscreen: flag("fullscreen"),
        activated: flag("activated"),
        opacity: v.get("opacity").and_then(Value::as_u64).and_then(|n| u8::try_from(n).ok()).unwrap_or(DEFAULT_OPACITY),
        urgent: flag("urgent"),
        foreign_id: v.get("foreign_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
    })
}

/// The socket named by `value` (the content of `ENV_SOCKET`), when it is
/// set, not empty and the file exists.
fn _socket_from(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|p| !p.is_empty()).map(PathBuf::from).filter(|p| p.exists())
}

/// The compositor's IPC socket, when this process runs under
/// opusdm-compositor.
pub fn socket_path() -> Option<PathBuf> {
    _socket_from(std::env::var_os(ENV_SOCKET))
}

/// Whether this process runs under opusdm-compositor with its IPC socket.
pub fn under_native() -> bool {
    socket_path().is_some()
}

/// The socket path, or the reason there is none.
fn _require_socket() -> Result<PathBuf, String> {
    socket_path().ok_or_else(|| format!("{ENV_SOCKET} is not set or the socket is missing"))
}

/// Open a new connection to the socket at `path`, with no timeout.
fn _open(path: &Path) -> Result<UnixStream, String> {
    UnixStream::connect(path).map_err(|e| format!("cannot connect to {}: {e}", path.display()))
}

/// Read one message from `stream`.
fn _receive(stream: &mut UnixStream) -> Result<Value, String> {
    frame::receive(stream, MAX_MESSAGE)
}

/// The reply as a result: `Err` with the compositor's message when it has
/// `error`.
fn _checked(method: &str, reply: Value) -> Result<Value, String> {
    match reply.get("error").and_then(Value::as_str) {
        Some(e) => Err(format!("{method}: {e}")),
        None => Ok(reply),
    }
}

/// Bound every read and write on `stream` by `timeout` (`None`: no bound).
fn _set_timeouts(stream: &UnixStream, timeout: Option<Duration>) -> Result<(), String> {
    stream.set_read_timeout(timeout).map_err(|e| format!("cannot set the read timeout: {e}"))?;
    stream.set_write_timeout(timeout).map_err(|e| format!("cannot set the write timeout: {e}"))
}

/// One request connection: any number of requests, one after the other,
/// each bounded by a timeout.
pub struct Client {
    stream: UnixStream,
}

impl Client {
    /// Connect to the running compositor.
    pub fn connect() -> Result<Client, String> {
        Client::_connect_at(&_require_socket()?)
    }

    /// Connect to the compositor whose socket is at `path` (for a program
    /// that does not inherit `ENV_SOCKET` and finds the socket itself).
    pub fn connect_at(path: &Path) -> Result<Client, String> {
        Client::_connect_at(path)
    }

    /// Connect to the compositor at `path`.
    fn _connect_at(path: &Path) -> Result<Client, String> {
        Client::_connect_at_with(path, REQUEST_TIMEOUT)
    }

    /// Connect to the compositor at `path`, every request bounded by `timeout`.
    fn _connect_at_with(path: &Path, timeout: Duration) -> Result<Client, String> {
        let stream = _open(path)?;
        _set_timeouts(&stream, Some(timeout))?;
        Ok(Client { stream })
    }

    /// Send request `method` with `data` and return the reply.
    pub fn request(&mut self, method: &str, data: Value) -> Result<Value, String> {
        send(&mut self.stream, method, data)?;
        let reply = _receive(&mut self.stream).map_err(|e| format!("{method}: {e}"))?;
        _checked(method, reply)
    }

    /// Read windows and desktops.
    pub fn state(&mut self) -> Result<NativeState, String> {
        let windows = self.request("windows/list", json!({}))?;
        let desktops = self.request("desktops/list", json!({}))?;
        NativeState::_from_json(&windows, &desktops)
    }
}

/// Send one request on a new connection and return the reply.
pub fn call(method: &str, data: Value) -> Result<Value, String> {
    Client::connect()?.request(method, data)
}

/// Raise and focus window `id`.
pub fn activate(id: u32) -> Result<(), String> {
    call("window/activate", json!({ "id": id })).map(drop)
}

/// Minimize (or restore) window `id`.
pub fn set_minimized(id: u32, minimized: bool) -> Result<(), String> {
    call("window/minimize", json!({ "id": id, "state": minimized })).map(drop)
}

/// Ask window `id` to close, like its close button.
pub fn close(id: u32) -> Result<(), String> {
    call("window/close", json!({ "id": id })).map(drop)
}

/// Kill the process of window `id`.
pub fn kill(id: u32) -> Result<(), String> {
    call("window/kill", json!({ "id": id })).map(drop)
}

/// Move window `id` to desktop `desktop`; the desktop shown does not change.
pub fn move_to_desktop(id: u32, desktop: u32) -> Result<(), String> {
    call("window/move-to-desktop", json!({ "id": id, "desktop": desktop })).map(drop)
}

/// Show desktop `index`.
pub fn switch_desktop(index: u32) -> Result<(), String> {
    call("desktops/switch", json!({ "index": index })).map(drop)
}

/// Set the number of desktops; returns the count the compositor kept (it
/// clamps it to its range).
pub fn set_desktop_count(count: u32) -> Result<u32, String> {
    let reply = call("desktops/set-count", json!({ "count": count }))?;
    _u32(&reply, "count").ok_or_else(|| format!("desktops/set-count: no 'count' in {reply}"))
}

/// Ask the compositor to read `compositor.json` and `desktop.json` again.
/// Returns the problems it found (each is also logged by the compositor).
/// A blocking request (up to the request timeout): never call it on a GTK
/// or owner thread.
pub fn reload() -> Result<Vec<String>, String> {
    _reload_reply(call("reload", json!({}))?)
}

/// The `errors` of a `reload` reply.
fn _reload_reply(reply: Value) -> Result<Vec<String>, String> {
    let errors = reply.get("errors").and_then(Value::as_array).ok_or_else(|| format!("reload: no 'errors' array in {reply}"))?;
    Ok(errors.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

/// The monitors and the layout of the compositor (`outputs/list`): the
/// reply as the compositor sent it, `{"monitors": [...], "layout": {...}}`.
pub fn outputs_list() -> Result<Value, String> {
    _outputs_list_at(&_require_socket()?)
}

/// `outputs_list` on the compositor at `path`.
fn _outputs_list_at(path: &Path) -> Result<Value, String> {
    _outputs_list_reply(Client::_connect_at(path)?.request("outputs/list", json!({}))?)
}

/// The reply of `outputs/list`, checked to have its two parts.
fn _outputs_list_reply(reply: Value) -> Result<Value, String> {
    if !reply.get("monitors").is_some_and(Value::is_array) { return Err(format!("outputs/list: no 'monitors' array in {reply}")); }
    if !reply.get("layout").is_some_and(Value::is_object) { return Err(format!("outputs/list: no 'layout' object in {reply}")); }
    Ok(reply)
}

/// Set the layout of the compositor (`outputs/apply`) from `layout`, a
/// layout as `screens.json` stores it. Returns the problems the compositor
/// found (it sanitises the layout, sets it anyway and logs each one). It
/// does not write `screens.json`. A blocking request (up to
/// `APPLY_TIMEOUT`): never call it on a GTK thread.
pub fn outputs_apply(layout: Value) -> Result<Vec<String>, String> {
    _outputs_apply_at(&_require_socket()?, layout)
}

/// `outputs_apply` on the compositor at `path`.
fn _outputs_apply_at(path: &Path, layout: Value) -> Result<Vec<String>, String> {
    _apply_reply(Client::_connect_at_with(path, APPLY_TIMEOUT)?.request("outputs/apply", json!({ "layout": layout }))?)
}

/// The `errors` of an `outputs/apply` reply. An entry that is not a string
/// is an error: the reply is a contract, not best effort.
fn _apply_reply(reply: Value) -> Result<Vec<String>, String> {
    let errors = reply.get("errors").and_then(Value::as_array).ok_or_else(|| format!("outputs/apply: no 'errors' array in {reply}"))?;
    errors.iter().map(|e| e.as_str().map(str::to_string).ok_or_else(|| format!("outputs/apply: error entry is not a string: {e}"))).collect()
}

/// What the compositor did with an `input/apply`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputApplied {
    /// The problems it found, each also logged by the compositor: a keymap
    /// that does not compile, a setting a device refused.
    pub errors: Vec<String>,
    /// False when the keyboard part was not applied (the keymap did not
    /// compile, or the settings had no `keyboard` section): the compositor
    /// kept its previous layouts and key repeat.
    pub keyboard_applied: bool,
}

/// Apply input settings in the compositor (`input/apply`): `settings`, the
/// whole settings as `input.json` stores them, applied without saving; with
/// `None` the compositor reads `input.json` again. Settings without a
/// `keyboard` section leave the compositor's keyboard as it is (missing
/// mouse or touchpad fields still take the defaults). The keyboard settings go
/// to the keyboard of the seat, the pointer settings to the mice and
/// touchpads it has. A blocking request (up to `APPLY_TIMEOUT`): never call
/// it on a GTK thread.
pub fn input_apply(settings: Option<&Value>) -> Result<InputApplied, String> {
    _input_apply_at(&_require_socket()?, settings)
}

/// `input_apply` on the compositor at `path`.
fn _input_apply_at(path: &Path, settings: Option<&Value>) -> Result<InputApplied, String> {
    let data = match settings {
        Some(s) => json!({ "settings": s }),
        None => json!({}),
    };
    _input_apply_reply(Client::_connect_at_with(path, APPLY_TIMEOUT)?.request("input/apply", data)?)
}

/// The reply of `input/apply`: `errors` (strings only) and
/// `keyboard_applied`. Anything else is a contract error.
fn _input_apply_reply(reply: Value) -> Result<InputApplied, String> {
    let errors = reply.get("errors").and_then(Value::as_array).ok_or_else(|| format!("input/apply: no 'errors' array in {reply}"))?;
    let errors = errors.iter().map(|e| e.as_str().map(str::to_string).ok_or_else(|| format!("input/apply: error entry is not a string: {e}"))).collect::<Result<Vec<_>, _>>()?;
    let keyboard_applied = reply.get("keyboard_applied").and_then(Value::as_bool).ok_or_else(|| format!("input/apply: no boolean 'keyboard_applied' in {reply}"))?;
    Ok(InputApplied { errors, keyboard_applied })
}

/// The built-in key bindings of the compositor as (name, key) pairs; an
/// empty key is a disabled binding.
pub fn builtin_bindings() -> Result<Vec<(String, String)>, String> {
    _bindings_reply(call("bindings/list", json!({}))?)
}

/// The (name, key) pairs of a `bindings/list` reply. An entry without a
/// name or a key is an error: the list is a contract, not best effort.
fn _bindings_reply(reply: Value) -> Result<Vec<(String, String)>, String> {
    let list = reply.get("bindings").and_then(Value::as_array).ok_or_else(|| format!("bindings/list: no 'bindings' array in {reply}"))?;
    let text = |b: &Value, k: &str| b.get(k).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("bindings/list: no '{k}' in {b}"));
    list.iter().map(|b| Ok((text(b, "name")?, text(b, "key")?))).collect()
}

/// Draw window `id` with `percent` opacity (20..=100), or with the
/// opacity of the desktop settings again for `None`.
pub fn set_opacity(id: u32, percent: Option<u8>) -> Result<(), String> {
    call("window/set-opacity", _opacity_data(id, percent)).map(drop)
}

/// The `data` of a `window/set-opacity` request.
fn _opacity_data(id: u32, percent: Option<u8>) -> Value {
    json!({ "id": id, "opacity": percent })
}

/// Move and resize window `id` to `rect`.
pub fn set_geometry(id: u32, rect: Rect) -> Result<(), String> {
    call("window/set-geometry", _geometry_data(id, rect)).map(drop)
}

/// The `data` of a `window/set-geometry` request.
fn _geometry_data(id: u32, rect: Rect) -> Value {
    json!({ "id": id, "x": rect.x, "y": rect.y, "width": rect.w, "height": rect.h })
}

/// Call `on_change` with the current state, then again after every burst of
/// events the compositor sends, from threads of their own. Returns once they
/// run; they stop (with a log line) when the compositor goes away.
///
/// Ownership: both threads own everything they use (the event stream, the
/// channel ends, the request connection, `on_change`) and are detached; they
/// live until the event stream ends (compositor gone: one `err_log!` line
/// each way) or the process exits.
///
/// One thread only reads the event stream; the other waits for it, drops
/// every event already queued (a window drag sends dozens), and re-reads the
/// state once on a request connection it keeps open.
pub fn watch(on_change: impl FnMut(&NativeState) + Send + 'static) -> Result<(), String> {
    _watch_at(_require_socket()?, on_change)
}

/// [`watch`] on the compositor at `path`.
fn _watch_at(path: PathBuf, mut on_change: impl FnMut(&NativeState) + Send + 'static) -> Result<(), String> {
    let mut stream = _open(&path)?;
    _set_timeouts(&stream, Some(REQUEST_TIMEOUT))?;
    send(&mut stream, "watch", json!({}))?;
    _checked("watch", _receive(&mut stream)?)?;
    _set_timeouts(&stream, None)?;
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("opusdm-native-events".into())
        .spawn(move || loop {
            let message = match _receive(&mut stream) {
                Ok(m) => m,
                Err(e) => {
                    opusdm_ipc::err_log!(LOG_TAG, "compositor event watch stopped: {e}");
                    return;
                }
            };
            if message.get("event").is_none() {
                opusdm_ipc::err_log!(LOG_TAG, "compositor watch: unexpected reply ignored: {message}");
                continue;
            }
            if tx.send(()).is_err() {
                opusdm_ipc::err_log!(LOG_TAG, "compositor event watch stopped: the state thread is gone");
                return;
            }
        })
        .map_err(|e| format!("cannot start the compositor event thread: {e}"))?;
    std::thread::Builder::new()
        .name("opusdm-native".into())
        .spawn(move || {
            let mut client: Option<Client> = None;
            let mut last: Option<NativeState> = None;
            loop {
                match _read_state(&path, &mut client) {
                    Ok(state) if last.as_ref() != Some(&state) => {
                        on_change(&state);
                        last = Some(state);
                    }
                    Ok(_) => {}
                    Err(e) => opusdm_ipc::err_log!(LOG_TAG, "compositor state not read: {e}"),
                }
                if !_wait_and_drain(&rx) {
                    opusdm_ipc::err_log!(LOG_TAG, "compositor state thread stopped: the event watch ended");
                    return;
                }
            }
        })
        .map_err(|e| format!("cannot start the compositor state thread: {e}"))?;
    Ok(())
}

/// Read the state on `client`, connecting to `path` first when there is
/// none. A failed read drops the connection, so the next one starts afresh.
fn _read_state(path: &Path, client: &mut Option<Client>) -> Result<NativeState, String> {
    if client.is_none() { *client = Some(Client::_connect_at(path)?); }
    let Some(c) = client.as_mut() else { return Err("no compositor connection".into()) };
    let state = c.state();
    if state.is_err() { *client = None; }
    state
}

/// Block until at least one event arrived on `rx`, then drop all the others
/// already queued. `false` once the event thread has stopped.
fn _wait_and_drain(rx: &mpsc::Receiver<()>) -> bool {
    if rx.recv().is_err() { return false; }
    while rx.try_recv().is_ok() {}
    true
}

/// Failed attempts in a row between two "still lost" log lines while the
/// compositor is away (about once a minute with `RECONNECT_DELAY`).
const RETRY_LOG_EVERY: u32 = 30;

/// What the hotkey thread and the writer thread share. Never locked by
/// [`HotkeyWatch::set`] or [`HotkeyWatch::request`], which only send on a
/// channel, so a slow compositor cannot block the caller.
struct HotkeyShared {
    /// The global hotkey table, as (key, function) pairs: sent on every
    /// (re)connection.
    table: Vec<(String, String)>,
    /// Bumped by every new table: the handshake sends the table it copied
    /// and, once its writer is published, sends the latest one again when
    /// the generation moved meanwhile (a new table is never lost).
    generation: u64,
    /// A second handle on the live hub connection, for the writer thread;
    /// `None` while there is none.
    writer: Option<UnixStream>,
    /// The methods sent on the live connection after the handshake whose
    /// replies have not come yet, oldest first: the compositor answers in
    /// order, so the hotkey thread names the request of each reply. Pushed
    /// under the same lock as the write, cleared at each new connection.
    pending: VecDeque<String>,
}

/// Lock `shared`, going on after a panic of another holder (the data is a
/// table, a counter, a socket and a queue of names: always consistent).
fn _lock(shared: &Mutex<HotkeyShared>) -> MutexGuard<'_, HotkeyShared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The callbacks of the hub connection beyond the hotkeys (the screen
/// lock): every other event the compositor sends to its hub, and every new
/// hub connection. Both run on the hotkey thread, in the order the messages
/// came, so they must not block.
pub struct HubHooks {
    /// An event that is not a `hotkey` (`idle`, `lock`, the `watch` events).
    pub on_event: Box<dyn Fn(&Value) + Send>,
    /// The handshake succeeded: this process is the hub again (called after
    /// every (re)connection, before the events of that connection).
    pub on_connect: Box<dyn Fn() + Send>,
}

impl HubHooks {
    /// Hooks that do nothing (the hotkeys alone).
    pub fn none() -> HubHooks {
        HubHooks { on_event: Box::new(|_| {}), on_connect: Box::new(|| {}) }
    }
}

/// What the [`HotkeyWatch`] handles send to the writer thread.
enum WriterMsg {
    /// A new hotkey table.
    Table(Vec<(String, String)>),
    /// One more request on the hub connection (method, data).
    Request(String, Value),
}

/// Handle on the threads of [`watch_hotkeys`], to change the table and to
/// send other requests on the hub connection. Dropping every handle stops
/// only the writer thread (with a debug line); the hotkey thread goes on
/// with the last table.
#[derive(Clone)]
pub struct HotkeyWatch {
    tx: mpsc::Sender<WriterMsg>,
}

impl HotkeyWatch {
    /// Replace the hotkey table: kept for every reconnection and sent
    /// (`hotkeys/set`) on the live connection, if any, by the writer
    /// thread. Never blocks and never touches the socket: the caller may be
    /// a thread that must not wait on the compositor. The reply comes on
    /// the event stream; its errors are logged by the hotkey thread. A
    /// failed write (timeout, peer gone) shuts the connection down, so the
    /// table is sent on the reconnection. `Err` only when the writer thread
    /// is gone.
    pub fn set(&self, table: Vec<(String, String)>) -> Result<(), String> {
        self.tx.send(WriterMsg::Table(table)).map_err(|_| "the compositor hotkey writer thread is gone".to_string())
    }

    /// Send request `method` with `data` on the hub connection (the
    /// requests only the hub may send: `lock/enter`, `idle/set`, ...),
    /// in order with the tables. Never blocks. Unlike the table, a request
    /// is not kept for a reconnection: with no live connection it is
    /// dropped with an `err_log!` line, and the caller sends its state
    /// again from [`HubHooks::on_connect`]. A refusal in the reply is
    /// logged by the hotkey thread with the method name. `Err` only when
    /// the writer thread is gone.
    pub fn request(&self, method: &str, data: Value) -> Result<(), String> {
        self.tx
            .send(WriterMsg::Request(method.to_string(), data))
            .map_err(|_| format!("the compositor hotkey writer thread is gone, {method} not sent"))
    }
}

/// The `data` of a `hotkeys/set` request for `table`.
fn _hotkeys_data(table: &[(String, String)]) -> Value {
    let list: Vec<Value> = table.iter().map(|(key, function)| json!({ "key": key, "function": function })).collect();
    json!({ "hotkeys": list })
}

/// Make this process the hub of the compositor: send `table` (key,
/// function) with `hotkeys/set`, then `watch` on the same connection, and
/// call `on_hit(function)` for every `hotkey` event, from a thread of its
/// own. When the connection is lost it logs, waits [`RECONNECT_DELAY`] and
/// connects again, sending the table again; it never stops. `Err` only when
/// this process does not run under the compositor or a thread cannot
/// start. The returned [`HotkeyWatch`] changes the table later.
///
/// Ownership: two detached threads share one `Arc<Mutex<HotkeyShared>>`
/// (table, generation, writer, pending replies). The hotkey thread owns
/// `on_hit`, the hooks and its connection and runs for the whole life of
/// the process. The writer thread owns the receiving end of the
/// [`HotkeyWatch`] channel and runs while a handle exists. When the
/// compositor goes away the hotkey thread logs the loss, then one line
/// every `RETRY_LOG_EVERY` attempts, and one line when the connection is
/// back; attempts are `RECONNECT_DELAY` apart.
pub fn watch_hotkeys(table: Vec<(String, String)>, on_hit: impl Fn(String) + Send + 'static) -> Result<HotkeyWatch, String> {
    watch_hub(table, on_hit, HubHooks::none())
}

/// [`watch_hotkeys`] with `hooks` for the other events of the hub
/// connection and for each new connection.
pub fn watch_hub(table: Vec<(String, String)>, on_hit: impl Fn(String) + Send + 'static, hooks: HubHooks) -> Result<HotkeyWatch, String> {
    _watch_hotkeys_at(_require_socket()?, table, on_hit, hooks, RECONNECT_DELAY)
}

/// [`watch_hub`] on the compositor at `path`, waiting `delay` between
/// two attempts.
fn _watch_hotkeys_at(
    path: PathBuf,
    table: Vec<(String, String)>,
    on_hit: impl Fn(String) + Send + 'static,
    hooks: HubHooks,
    delay: Duration,
) -> Result<HotkeyWatch, String> {
    let shared = Arc::new(Mutex::new(HotkeyShared { table, generation: 0, writer: None, pending: VecDeque::new() }));
    let (tx, rx) = mpsc::channel::<WriterMsg>();
    let ours = Arc::clone(&shared);
    // The writer first: if the hotkey thread then fails to start, `tx` is
    // dropped with this `Err`, the writer thread ends on its own and
    // nothing keeps running (a retrying caller never starts a second hub).
    std::thread::Builder::new()
        .name("opusdm-native-hotkey-writer".into())
        .spawn(move || _writer_loop(&ours, &rx))
        .map_err(|e| format!("cannot start the compositor hotkey writer thread: {e}"))?;
    std::thread::Builder::new()
        .name("opusdm-native-hotkeys".into())
        .spawn(move || _hotkey_loop(&path, &shared, &on_hit, &hooks, delay))
        .map_err(|e| format!("cannot start the compositor hotkey thread: {e}"))?;
    Ok(HotkeyWatch { tx })
}

/// The writer thread: store every new table from `rx` (the latest of a
/// burst) and send it on the live connection, if any; send every request
/// in order with the tables. Ends when every [`HotkeyWatch`] is dropped.
fn _writer_loop(shared: &Mutex<HotkeyShared>, rx: &mpsc::Receiver<WriterMsg>) {
    let mut next: Option<WriterMsg> = None;
    loop {
        let message = match next.take() {
            Some(m) => m,
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => break,
            },
        };
        match message {
            WriterMsg::Table(mut table) => {
                // The latest table of a burst; a request met on the way
                // is kept for the next turn, so the order stays.
                loop {
                    match rx.try_recv() {
                        Ok(WriterMsg::Table(newer)) => table = newer,
                        Ok(other) => {
                            next = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                _write_table(shared, table);
            }
            WriterMsg::Request(method, data) => _write_request(shared, &method, data),
        }
    }
    opusdm_ipc::debug_log!(LOG_TAG, "compositor hotkey writer stopped: no HotkeyWatch left, the last table stays");
}

/// Store `table` and send it on the live connection, if any.
fn _write_table(shared: &Mutex<HotkeyShared>, table: Vec<(String, String)>) {
    let mut shared = _lock(shared);
    shared.table = table;
    shared.generation = shared.generation.wrapping_add(1);
    let data = _hotkeys_data(&shared.table);
    let Some(writer) = shared.writer.as_mut() else { return };
    let result = send(writer, "hotkeys/set", data);
    _after_write(&mut shared, "hotkeys/set", result);
}

/// Send request `method` on the live connection; with none it is dropped
/// and logged.
fn _write_request(shared: &Mutex<HotkeyShared>, method: &str, data: Value) {
    let mut shared = _lock(shared);
    let Some(writer) = shared.writer.as_mut() else {
        opusdm_ipc::err_log!(LOG_TAG, "compositor request {method} not sent: no hub connection right now (the hub sends its state again when it is back)");
        return;
    };
    let result = send(writer, method, data);
    _after_write(&mut shared, method, result);
}

/// After a write of `method` on the live connection: remember it for its
/// reply, or, when it failed, shut the connection down. A timed out or
/// partial write leaves the stream useless (maybe half a frame): the hotkey
/// thread then sees the loss, reconnects and sends the stored table.
fn _after_write(shared: &mut HotkeyShared, method: &str, result: Result<(), String>) {
    let Err(e) = result else {
        shared.pending.push_back(method.to_string());
        return;
    };
    opusdm_ipc::err_log!(LOG_TAG, "compositor {method} not sent: {e}; dropping the connection to send the hotkeys again on reconnection");
    let Some(writer) = shared.writer.as_mut() else { return };
    if let Err(e) = writer.shutdown(Shutdown::Both) {
        opusdm_ipc::err_log!(LOG_TAG, "compositor hub connection not shut down: {e}");
    }
}

/// The hotkey thread: one hub session after the other, forever, with
/// `delay` between two attempts and a bounded number of log lines.
fn _hotkey_loop(path: &Path, shared: &Mutex<HotkeyShared>, on_hit: &impl Fn(String), hooks: &HubHooks, delay: Duration) {
    let mut failures: u32 = 0;
    loop {
        let e = match _hub_handshake(path, shared, on_hit, hooks) {
            Ok(mut stream) => {
                if failures > 0 { opusdm_ipc::err_log!(LOG_TAG, "compositor IPC back after {failures} failed attempts"); }
                failures = 0;
                (hooks.on_connect)();
                _hotkey_events(&mut stream, shared, on_hit, hooks)
            }
            Err(e) => e,
        };
        {
            let mut shared = _lock(shared);
            shared.writer = None;
            shared.pending.clear();
        }
        failures = failures.saturating_add(1);
        if failures == 1 {
            opusdm_ipc::err_log!(LOG_TAG, "compositor IPC lost: {e}, retrying");
        } else if failures.is_multiple_of(RETRY_LOG_EVERY) {
            opusdm_ipc::err_log!(LOG_TAG, "compositor IPC still lost after {failures} attempts: {e}, retrying");
        }
        std::thread::sleep(delay);
    }
}

/// Report the hotkey events of a connected hub `stream` until it fails.
/// Returns why it ended.
fn _hotkey_events(stream: &mut UnixStream, shared: &Mutex<HotkeyShared>, on_hit: &impl Fn(String), hooks: &HubHooks) -> String {
    loop {
        let message = match _receive(stream) {
            Ok(m) => m,
            Err(e) => return e,
        };
        let Some(reply) = _dispatch(message, on_hit, hooks) else { continue };
        let method = _lock(shared).pending.pop_front();
        _log_reply(method.as_deref(), reply);
    }
}

/// Connect to `path`, send `hotkeys/set` with a copy of the shared table
/// and `watch`, with no lock held during the I/O, then publish a writer
/// for the writer thread. If a new table came during the handshake, it is
/// sent now, under the lock, so it is never lost. Returns the stream, with
/// no read timeout (events may stay away for hours).
fn _hub_handshake(path: &Path, shared: &Mutex<HotkeyShared>, on_hit: &impl Fn(String), hooks: &HubHooks) -> Result<UnixStream, String> {
    let mut stream = _open(path)?;
    _set_timeouts(&stream, Some(REQUEST_TIMEOUT))?;
    let (generation, data) = {
        let shared = _lock(shared);
        (shared.generation, _hotkeys_data(&shared.table))
    };
    send(&mut stream, "hotkeys/set", data)?;
    // A refusal is logged and the handshake goes on: the connection then
    // watches as a plain watcher, NOT the hub (the server makes a
    // connection the hub only after a hotkeys/set it accepted), so every
    // hub hotkey is swallowed with "no hub connected" until a valid table
    // is set.
    _log_hotkeys_reply(_await_reply(&mut stream, on_hit, hooks).map_err(|e| format!("hotkeys/set: {e}"))?);
    send(&mut stream, "watch", json!({}))?;
    _checked("watch", _await_reply(&mut stream, on_hit, hooks).map_err(|e| format!("watch: {e}"))?)?;
    stream.set_read_timeout(None).map_err(|e| format!("cannot clear the read timeout: {e}"))?;
    let writer = stream.try_clone().map_err(|e| format!("cannot duplicate the hub connection: {e}"))?;
    let mut shared = _lock(shared);
    shared.writer = Some(writer);
    shared.pending.clear();
    if shared.generation != generation {
        let data = _hotkeys_data(&shared.table);
        if let Some(w) = shared.writer.as_mut() { send(w, "hotkeys/set", data)?; }
        shared.pending.push_back("hotkeys/set".to_string());
    }
    Ok(stream)
}

/// Read messages until one is a reply (no `event` key), reporting the
/// events met on the way.
fn _await_reply(stream: &mut UnixStream, on_hit: &impl Fn(String), hooks: &HubHooks) -> Result<Value, String> {
    loop {
        if let Some(reply) = _dispatch(_receive(stream)?, on_hit, hooks) { return Ok(reply); }
    }
}

/// Handle one message of the hub connection: a `hotkey` event calls
/// `on_hit`, every other event goes to `hooks.on_event`; a reply is
/// returned.
fn _dispatch(message: Value, on_hit: &impl Fn(String), hooks: &HubHooks) -> Option<Value> {
    let Some(event) = message.get("event") else { return Some(message) };
    if event.as_str() != Some("hotkey") {
        (hooks.on_event)(&message);
        return None;
    }
    match message.get("function").and_then(Value::as_str) {
        Some(function) => on_hit(function.to_string()),
        None => opusdm_ipc::err_log!(LOG_TAG, "compositor hotkey event without a function: {message}"),
    }
    None
}

/// Log the failures of the reply to `method` (a `hotkeys/set` when the
/// method is not known: the replies of the tables).
fn _log_reply(method: Option<&str>, reply: Value) {
    let method = method.unwrap_or("hotkeys/set");
    if method == "hotkeys/set" {
        _log_hotkeys_reply(reply);
        return;
    }
    match reply.get("error").and_then(Value::as_str) {
        Some(e) => opusdm_ipc::err_log!(LOG_TAG, "compositor refused {method}: {e}"),
        None => opusdm_ipc::debug_log!(LOG_TAG, "compositor accepted {method}"),
    }
}

/// Log the failures a `hotkeys/set` reply reports: a refusal (`error`) or
/// the keys it could not bind (`errors`).
fn _log_hotkeys_reply(reply: Value) {
    if let Some(e) = reply.get("error").and_then(Value::as_str) {
        opusdm_ipc::err_log!(
            LOG_TAG,
            "compositor refused the hotkeys: {e}; until a valid table is set this process may not be the hub and hub hotkeys are swallowed"
        );
        return;
    }
    let errors = reply.get("errors").and_then(Value::as_array).cloned().unwrap_or_default();
    for e in errors {
        opusdm_ipc::err_log!(LOG_TAG, "compositor hotkey not bound: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{frame, receive};
    use std::io::Write;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    /// A directory removed when dropped, for the socket of a fake server.
    struct TempDir(PathBuf);

    impl TempDir {
        /// A new empty directory under the system temp dir.
        fn new() -> TempDir {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("odm-native-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        /// Path of the socket inside it.
        fn socket(&self) -> PathBuf {
            self.0.join("c.sock")
        }
    }

    impl Drop for TempDir {
        /// Remove the directory and its socket.
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Longest wait of the fake server for a client or a message.
    const TEST_WAIT: Duration = Duration::from_secs(5);

    /// Accept one connection on `listener`, panicking after `TEST_WAIT`
    /// (a client that never comes fails the test instead of hanging it).
    fn accept(listener: &UnixListener) -> UnixStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + TEST_WAIT;
        loop {
            match listener.accept() {
                Ok((s, _)) => {
                    s.set_nonblocking(false).unwrap();
                    s.set_read_timeout(Some(TEST_WAIT)).unwrap();
                    return s;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("no client: {e}"),
            }
        }
    }

    /// Write `value` as one framed message on `stream`.
    fn reply(stream: &mut UnixStream, value: Value) {
        stream.write_all(&frame(value.to_string().as_bytes())).unwrap();
    }

    /// A `windows/list` entry.
    fn window(id: u32, activated: bool) -> Value {
        json!({ "id": id, "app_id": "foot", "title": "t", "pid": if id == 1 { json!(42) } else { Value::Null },
                "geometry": { "x": 10, "y": 20, "width": 300, "height": 200 }, "desktop": 1,
                "minimized": false, "maximized": true, "fullscreen": false, "activated": activated })
    }

    #[test]
    fn state_is_read_from_windows_and_desktops() {
        let dir = TempDir::new();
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let server = std::thread::spawn(move || {
            let mut s = accept(&listener);
            let req = receive(&mut s, 1 << 20).unwrap();
            assert_eq!(req["method"], "windows/list");
            reply(&mut s, json!({ "ok": true, "windows": [window(1, false), window(2, true)] }));
            let req = receive(&mut s, 1 << 20).unwrap();
            assert_eq!(req["method"], "desktops/list");
            reply(&mut s, json!({ "ok": true, "count": 4, "current": 2 }));
        });
        let st = NativeState::_read_at(&dir.socket()).unwrap();
        server.join().unwrap();
        assert_eq!((st.count, st.current, st.windows.len()), (4, 2, 2));
        let w = &st.windows[0];
        assert_eq!((w.id, w.app_id.as_str(), w.pid, w.desktop, w.maximized), (1, "foot", Some(42), 1, true));
        assert_eq!(w.geometry, Rect { x: 10, y: 20, w: 300, h: 200 });
        assert_eq!(st.windows[1].pid, None);
        assert_eq!(st.active().map(|w| w.id), Some(2));
    }

    #[test]
    fn a_window_without_opacity_and_urgent_is_opaque_and_calm() {
        let w = _parse_window(&window(1, false)).unwrap();
        assert_eq!((w.opacity, w.urgent), (100, false));
        let mut v = window(2, false);
        v["opacity"] = json!(88);
        v["urgent"] = json!(true);
        let w = _parse_window(&v).unwrap();
        assert_eq!((w.opacity, w.urgent), (88, true));
    }

    #[test]
    fn a_window_foreign_id_is_read_when_the_compositor_sends_one() {
        let w = _parse_window(&window(1, false)).unwrap();
        assert_eq!(w.foreign_id, None, "an older compositor sends no foreign_id");
        let mut v = window(2, false);
        v["foreign_id"] = json!("aB3xYz");
        assert_eq!(_parse_window(&v).unwrap().foreign_id.as_deref(), Some("aB3xYz"));
        v["foreign_id"] = json!("");
        assert_eq!(_parse_window(&v).unwrap().foreign_id, None, "an empty identifier is no identifier");
        v["foreign_id"] = json!(7);
        assert_eq!(_parse_window(&v).unwrap().foreign_id, None, "a non-string identifier is ignored");
    }

    /// Serve one request on a fake compositor: check its method, answer
    /// `answer`, return the request's data.
    fn serve_one(dir: &TempDir, method: &'static str, answer: Value) -> std::thread::JoinHandle<Value> {
        let listener = UnixListener::bind(dir.socket()).unwrap();
        std::thread::spawn(move || {
            let mut s = accept(&listener);
            let req = receive(&mut s, 1 << 20).unwrap();
            assert_eq!(req["method"], method);
            reply(&mut s, answer);
            req["data"].clone()
        })
    }

    #[test]
    fn reload_returns_the_errors_of_the_compositor() {
        let dir = TempDir::new();
        let server = serve_one(&dir, "reload", json!({ "ok": true, "errors": ["bad key", "bad layout"] }));
        let reply = Client::_connect_at(&dir.socket()).unwrap().request("reload", json!({})).unwrap();
        server.join().unwrap();
        assert_eq!(_reload_reply(reply).unwrap(), vec!["bad key".to_string(), "bad layout".to_string()]);
        assert!(_reload_reply(json!({ "ok": true })).is_err());
    }

    #[test]
    fn outputs_list_is_the_reply_of_the_compositor() {
        let dir = TempDir::new();
        let answer = json!({ "ok": true, "monitors": [{ "name": "WL-1", "edid_id": "WL-1", "modes": [], "preferred": null }], "layout": { "monitors": [] } });
        let server = serve_one(&dir, "outputs/list", answer.clone());
        let reply = _outputs_list_at(&dir.socket()).unwrap();
        server.join().unwrap();
        assert_eq!(reply, answer);
        assert!(_outputs_list_reply(json!({ "layout": {} })).is_err());
        assert!(_outputs_list_reply(json!({ "monitors": [] })).is_err());
    }

    #[test]
    fn outputs_apply_sends_the_layout_and_returns_the_errors() {
        let dir = TempDir::new();
        let server = serve_one(&dir, "outputs/apply", json!({ "ok": true, "errors": ["WL-2 is gone"] }));
        let errors = _outputs_apply_at(&dir.socket(), json!({ "monitors": [{ "name": "WL-1" }] })).unwrap();
        let data = server.join().unwrap();
        assert_eq!(data, json!({ "layout": { "monitors": [{ "name": "WL-1" }] } }));
        assert_eq!(errors, vec!["WL-2 is gone".to_string()]);
        assert!(_apply_reply(json!({ "ok": true })).is_err());
    }

    #[test]
    fn a_non_string_error_entry_is_a_contract_error() {
        assert!(_apply_reply(json!({ "errors": ["fine", 3] })).is_err());
        assert_eq!(_apply_reply(json!({ "errors": [] })).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn an_outputs_error_reply_is_an_error() {
        let dir = TempDir::new();
        let server = serve_one(&dir, "outputs/apply", json!({ "error": "'layout' is not a layout" }));
        let err = _outputs_apply_at(&dir.socket(), json!({})).unwrap_err();
        server.join().unwrap();
        assert!(err.contains("outputs/apply") && err.contains("not a layout"), "{err}");
    }

    #[test]
    fn outputs_calls_to_a_missing_socket_fail_with_the_path() {
        let dir = TempDir::new();
        let err = _outputs_list_at(&dir.socket()).unwrap_err();
        assert!(err.contains("cannot connect"), "{err}");
    }

    #[test]
    fn input_apply_sends_the_settings_and_returns_what_was_applied() {
        let dir = TempDir::new();
        let server = serve_one(&dir, "input/apply", json!({ "ok": true, "errors": ["keymap 'zz' does not compile"], "keyboard_applied": false }));
        let applied = _input_apply_at(&dir.socket(), Some(&json!({ "mouse": { "speed": 0.5 } }))).unwrap();
        let data = server.join().unwrap();
        assert_eq!(data, json!({ "settings": { "mouse": { "speed": 0.5 } } }));
        assert_eq!(applied, InputApplied { errors: vec!["keymap 'zz' does not compile".to_string()], keyboard_applied: false });
    }

    #[test]
    fn input_apply_without_a_keyboard_sends_none_and_a_kept_keyboard_is_no_error() {
        let dir = TempDir::new();
        let server = serve_one(&dir, "input/apply", json!({ "ok": true, "errors": [], "keyboard_applied": false }));
        let applied = _input_apply_at(&dir.socket(), Some(&json!({ "touchpad": { "tap_to_click": true } }))).unwrap();
        let data = server.join().unwrap();
        assert!(data["settings"].get("keyboard").is_none(), "no keyboard section is added: {data}");
        assert_eq!(applied, InputApplied { errors: Vec::new(), keyboard_applied: false });
    }

    #[test]
    fn input_apply_without_settings_asks_to_read_the_file() {
        let dir = TempDir::new();
        let server = serve_one(&dir, "input/apply", json!({ "ok": true, "errors": [], "keyboard_applied": true }));
        let applied = _input_apply_at(&dir.socket(), None).unwrap();
        assert_eq!(server.join().unwrap(), json!({}));
        assert_eq!(applied, InputApplied { errors: Vec::new(), keyboard_applied: true });
    }

    #[test]
    fn a_broken_input_apply_reply_is_a_contract_error() {
        assert!(_input_apply_reply(json!({ "ok": true, "keyboard_applied": true })).is_err(), "no errors");
        assert!(_input_apply_reply(json!({ "ok": true, "errors": [] })).is_err(), "no keyboard_applied");
        assert!(_input_apply_reply(json!({ "errors": [1], "keyboard_applied": true })).is_err(), "non-string error");
        let dir = TempDir::new();
        let server = serve_one(&dir, "input/apply", json!({ "error": "'settings' is not input settings" }));
        let err = _input_apply_at(&dir.socket(), Some(&json!(3))).unwrap_err();
        server.join().unwrap();
        assert!(err.contains("input/apply") && err.contains("not input settings"), "{err}");
    }

    #[test]
    fn bindings_are_name_key_pairs() {
        let dir = TempDir::new();
        let answer = json!({ "ok": true, "bindings": [{ "name": "switcher_next", "key": "Alt+Tab" }, { "name": "quit", "key": "" }] });
        let server = serve_one(&dir, "bindings/list", answer);
        let reply = Client::_connect_at(&dir.socket()).unwrap().request("bindings/list", json!({})).unwrap();
        server.join().unwrap();
        let want = vec![("switcher_next".to_string(), "Alt+Tab".to_string()), ("quit".to_string(), String::new())];
        assert_eq!(_bindings_reply(reply).unwrap(), want);
        assert!(_bindings_reply(json!({ "bindings": [{ "name": "x" }] })).is_err());
    }

    #[test]
    fn opacity_and_geometry_requests_have_the_wire_shape() {
        assert_eq!(_opacity_data(3, Some(50)), json!({ "id": 3, "opacity": 50 }));
        assert_eq!(_opacity_data(3, None), json!({ "id": 3, "opacity": null }));
        let rect = Rect { x: -5, y: 6, w: 300, h: 200 };
        assert_eq!(_geometry_data(3, rect), json!({ "id": 3, "x": -5, "y": 6, "width": 300, "height": 200 }));
    }

    #[test]
    fn an_error_reply_is_an_error() {
        let dir = TempDir::new();
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let server = std::thread::spawn(move || {
            let mut s = accept(&listener);
            receive(&mut s, 1 << 20).unwrap();
            reply(&mut s, json!({ "error": "boom" }));
        });
        let err = NativeState::_read_at(&dir.socket()).unwrap_err();
        assert!(err.contains("boom"), "{err}");
        server.join().unwrap();
    }

    /// Accept one connection on `listener`, check it sends `hotkeys/set`
    /// with `table` and then `watch`, answer both; return the stream.
    fn accept_hub(listener: &UnixListener, table: &Value) -> UnixStream {
        let mut s = accept(listener);
        let req = receive(&mut s, 1 << 20).unwrap();
        assert_eq!(req["method"], "hotkeys/set");
        assert_eq!(&req["data"]["hotkeys"], table);
        reply(&mut s, json!({ "ok": true, "errors": [] }));
        let req = receive(&mut s, 1 << 20).unwrap();
        assert_eq!(req["method"], "watch");
        reply(&mut s, json!({ "ok": true }));
        s
    }

    #[test]
    fn hotkeys_are_set_then_watched_and_hits_are_reported_after_a_reconnect() {
        let dir = TempDir::new();
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let table = vec![("Ctrl+backslash".to_string(), "terminal".to_string())];
        let wire = json!([{ "key": "Ctrl+backslash", "function": "terminal" }]);
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let _watch = _watch_hotkeys_at(dir.socket(), table, move |f| tx.lock().unwrap().send(f).unwrap(), HubHooks::none(), Duration::from_millis(50)).unwrap();

        let mut s = accept_hub(&listener, &wire);
        reply(&mut s, json!({ "event": "window-added", "window": window(1, true) }));
        reply(&mut s, json!({ "event": "hotkey", "function": "terminal" }));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "terminal");
        drop(s);

        // The compositor went away and came back: the table is sent again.
        let mut s = accept_hub(&listener, &wire);
        reply(&mut s, json!({ "event": "hotkey", "function": "run" }));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "run");
    }

    #[test]
    fn a_new_table_is_sent_on_the_live_connection_and_on_reconnect() {
        let dir = TempDir::new();
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let first = vec![("Ctrl+backslash".to_string(), "terminal".to_string())];
        let (tx, rx) = mpsc::channel();
        let watch = _watch_hotkeys_at(dir.socket(), first, move |f| tx.send(f).unwrap(), HubHooks::none(), Duration::from_millis(50)).unwrap();
        let mut s = accept_hub(&listener, &json!([{ "key": "Ctrl+backslash", "function": "terminal" }]));

        watch.set(vec![("Alt+F2".to_string(), "run".to_string())]).unwrap();
        let req = receive(&mut s, 1 << 20).unwrap();
        assert_eq!(req["method"], "hotkeys/set");
        assert_eq!(req["data"]["hotkeys"], json!([{ "key": "Alt+F2", "function": "run" }]));
        reply(&mut s, json!({ "ok": true, "errors": ["Alt+F2: taken"] }));
        drop(s);

        // The reply above was read before the loss, so it is handled by now.
        accept_hub(&listener, &json!([{ "key": "Alt+F2", "function": "run" }]));
        assert!(rx.try_recv().is_err(), "a reply is not a hotkey");
    }

    #[test]
    fn set_never_waits_for_a_slow_handshake_and_its_table_is_still_sent() {
        let dir = TempDir::new();
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let first = vec![("Ctrl+backslash".to_string(), "terminal".to_string())];
        let watch = _watch_hotkeys_at(dir.socket(), first, |_| {}, HubHooks::none(), Duration::from_millis(50)).unwrap();
        let mut s = accept(&listener);
        assert_eq!(receive(&mut s, 1 << 20).unwrap()["method"], "hotkeys/set");

        // The handshake waits for the reply now: set() must not.
        let start = std::time::Instant::now();
        watch.set(vec![("Alt+F2".to_string(), "run".to_string())]).unwrap();
        assert!(start.elapsed() < Duration::from_millis(100), "set() blocked for {:?}", start.elapsed());
        std::thread::sleep(Duration::from_millis(300));
        reply(&mut s, json!({ "ok": true, "errors": [] }));
        assert_eq!(receive(&mut s, 1 << 20).unwrap()["method"], "watch");
        reply(&mut s, json!({ "ok": true }));

        let req = receive(&mut s, 1 << 20).unwrap();
        assert_eq!(req["method"], "hotkeys/set");
        assert_eq!(req["data"]["hotkeys"], json!([{ "key": "Alt+F2", "function": "run" }]));
    }

    #[test]
    fn a_failed_table_write_forces_a_reconnection_that_sends_it() {
        let dir = TempDir::new();
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let first = vec![("Ctrl+backslash".to_string(), "terminal".to_string())];
        let watch = _watch_hotkeys_at(dir.socket(), first, |_| {}, HubHooks::none(), Duration::from_millis(50)).unwrap();
        let s = accept_hub(&listener, &json!([{ "key": "Ctrl+backslash", "function": "terminal" }]));

        // The server stops reading but keeps the connection open: the next
        // write fails (EPIPE) while the client's read side stays alive.
        s.shutdown(std::net::Shutdown::Read).unwrap();
        watch.set(vec![("Alt+F2".to_string(), "run".to_string())]).unwrap();
        accept_hub(&listener, &json!([{ "key": "Alt+F2", "function": "run" }]));
        drop(s);
    }

    #[test]
    fn other_events_and_every_connection_reach_the_hooks() {
        let dir = TempDir::new();
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        let (etx, ctx) = (Mutex::new(tx.clone()), Mutex::new(tx));
        let hooks = HubHooks {
            on_event: Box::new(move |v| etx.lock().unwrap().send(v["state"].as_str().unwrap_or("?").to_string()).unwrap()),
            on_connect: Box::new(move || ctx.lock().unwrap().send("connected".into()).unwrap()),
        };
        let _watch = _watch_hotkeys_at(dir.socket(), Vec::new(), |_| {}, hooks, Duration::from_millis(50)).unwrap();
        let mut s = accept_hub(&listener, &json!([]));
        assert_eq!(rx.recv_timeout(TEST_WAIT).unwrap(), "connected");
        reply(&mut s, json!({ "event": "lock", "state": "locked" }));
        reply(&mut s, json!({ "event": "idle", "state": "dim" }));
        assert_eq!(rx.recv_timeout(TEST_WAIT).unwrap(), "locked");
        assert_eq!(rx.recv_timeout(TEST_WAIT).unwrap(), "dim");
        drop(s);
        // A new hub connection calls on_connect again.
        let _s = accept_hub(&listener, &json!([]));
        assert_eq!(rx.recv_timeout(TEST_WAIT).unwrap(), "connected");
    }

    #[test]
    fn a_request_goes_on_the_hub_connection_in_order_with_the_tables() {
        let dir = TempDir::new();
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let watch = _watch_hotkeys_at(dir.socket(), Vec::new(), |_| {}, HubHooks::none(), Duration::from_millis(50)).unwrap();
        let mut s = accept_hub(&listener, &json!([]));
        watch.set(vec![("Alt+F2".to_string(), "run".to_string())]).unwrap();
        watch.request("idle/set", json!({ "dim_secs": 5, "lock_secs": 10 })).unwrap();
        watch.set(vec![("Alt+F3".to_string(), "run".to_string())]).unwrap();
        assert_eq!(receive(&mut s, 1 << 20).unwrap()["method"], "hotkeys/set");
        let req = receive(&mut s, 1 << 20).unwrap();
        assert_eq!(req["method"], "idle/set");
        assert_eq!(req["data"]["lock_secs"], 10);
        let req = receive(&mut s, 1 << 20).unwrap();
        assert_eq!(req["data"]["hotkeys"], json!([{ "key": "Alt+F3", "function": "run" }]));
        // A refused request is logged, and the connection goes on.
        reply(&mut s, json!({ "ok": true, "errors": [] }));
        reply(&mut s, json!({ "error": "only the hub" }));
        reply(&mut s, json!({ "ok": true, "errors": [] }));
        watch.request("lock/exit", json!({})).unwrap();
        assert_eq!(receive(&mut s, 1 << 20).unwrap()["method"], "lock/exit");
    }

    /// Answer one `windows/list` and one `desktops/list` on `s`.
    fn serve_state(s: &mut UnixStream, windows: Value, current: u32) {
        assert_eq!(receive(s, 1 << 20).unwrap()["method"], "windows/list");
        reply(s, json!({ "ok": true, "windows": windows }));
        assert_eq!(receive(s, 1 << 20).unwrap()["method"], "desktops/list");
        reply(s, json!({ "ok": true, "count": 4, "current": current }));
    }

    #[test]
    fn watch_reports_the_state_then_every_change() {
        let dir = TempDir::new();
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let (tx, rx) = mpsc::channel();
        let path = dir.socket();
        let watcher = std::thread::spawn(move || {
            _watch_at(path, move |st: &NativeState| tx.send(st.clone()).unwrap()).unwrap();
        });
        let mut events = accept(&listener);
        assert_eq!(receive(&mut events, 1 << 20).unwrap()["method"], "watch");
        reply(&mut events, json!({ "ok": true }));
        watcher.join().unwrap();

        let mut requests = accept(&listener);
        serve_state(&mut requests, json!([window(1, true)]), 0);
        let st = rx.recv_timeout(TEST_WAIT).unwrap();
        assert_eq!((st.windows.len(), st.current), (1, 0));

        reply(&mut events, json!({ "event": "desktops-changed", "count": 4, "current": 3 }));
        serve_state(&mut requests, json!([window(1, true)]), 3);
        assert_eq!(rx.recv_timeout(TEST_WAIT).unwrap().current, 3);
    }

    #[test]
    fn the_socket_must_be_named_and_exist() {
        let dir = TempDir::new();
        assert_eq!(_socket_from(None), None);
        assert_eq!(_socket_from(Some("".into())), None);
        assert_eq!(_socket_from(Some(dir.socket().into_os_string())), None);
        let _listener = UnixListener::bind(dir.socket()).unwrap();
        assert_eq!(_socket_from(Some(dir.socket().into_os_string())), Some(dir.socket()));
    }
}
