//! Requests and events of the private IPC: what each method does to the
//! compositor state, the JSON of a window, and the events a `watch`
//! connection gets when the windows or the desktops change.

use std::sync::atomic::Ordering;

use serde::{Serialize, Serializer};
use serde_json::{json, Map, Value};
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::keyboard::{xkb, Keycode, Keysym};
use smithay::input::pointer::AxisFrame;

use crate::geometry::Rect;
use crate::state::{State, LOG_TAG};
use crate::wm::WindowId;

/// A window as the IPC shows it (`windows/list`, `window-added`,
/// `window-changed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowView {
    /// Stable id of the window (`WindowId`).
    pub id: u32,
    /// `xdg_toplevel.set_app_id`, empty when unset.
    pub app_id: String,
    /// `xdg_toplevel.set_title`, empty when unset.
    pub title: String,
    /// Pid of the client process, when the socket credentials have one.
    pub pid: Option<u32>,
    /// Position (in the space, or where a hidden window will show again) and
    /// size of the window geometry, as `{"x","y","width","height"}`.
    #[serde(serialize_with = "_serialize_rect")]
    pub geometry: Rect,
    /// 0-based desktop of the window.
    pub desktop: u32,
    /// True while minimized.
    pub minimized: bool,
    /// True while maximized.
    pub maximized: bool,
    /// True while fullscreen.
    pub fullscreen: bool,
    /// True when the window is the active one (the xdg `Activated` state):
    /// the last window that took the keyboard, which stays active while a
    /// layer surface (the panel, the Run window) has the keyboard.
    pub activated: bool,
    /// Opacity in percent the window is drawn with (`window_opacity`): the
    /// override of `window/set-opacity`, else from `desktop.json`.
    pub opacity: u8,
    /// True when an xdg-activation request for the window was refused by
    /// the strict policy: it asks for attention; cleared when it becomes
    /// the active window.
    pub urgent: bool,
    /// Identifier of the window's ext-foreign-toplevel-list handle (the
    /// `(identifier)` xdg-desktop-portal-wlr shows the share chooser):
    /// stable while the window is listed, never reused.
    pub foreign_id: String,
}

/// Writes `rect` as `{"x","y","width","height"}`.
fn _serialize_rect<S: Serializer>(rect: &Rect, serializer: S) -> Result<S::Ok, S::Error> {
    json!({"x": rect.x, "y": rect.y, "width": rect.w, "height": rect.h}).serialize(serializer)
}

/// The JSON object of the window `v`.
pub fn window_json(v: &WindowView) -> Value {
    match serde_json::to_value(v) {
        Ok(value) => value,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "ipc: window {} not serialized: {e}", v.id);
            json!({"id": v.id})
        }
    }
}

/// A parsed request: `{"method": ..., "data": {...}}`.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// The method name.
    pub method: String,
    /// The data object (`{}` when the request has none).
    pub data: Value,
}

/// Parses the body of one message. An error is a protocol error: the body
/// is not a JSON object with a string `method`.
pub fn parse_request(body: &[u8]) -> Result<Request, String> {
    let value: Value = serde_json::from_slice(body).map_err(|e| format!("not JSON: {e}"))?;
    let Value::Object(mut object) = value else { return Err("the request is not a JSON object".to_string()) };
    let Some(Value::String(method)) = object.remove("method") else {
        return Err("the request has no string 'method'".to_string());
    };
    let data = match object.remove("data") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(data) => data,
    };
    Ok(Request { method, data })
}

/// What the connection does after the reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// Nothing: the connection goes on with requests.
    Nothing,
    /// The connection becomes a `watch` event stream.
    Watch,
    /// The connection sent `hotkeys/set`: it is the hub from now on.
    Hub,
}

/// Runs the request `req` of a connection that is not the hub (see
/// `handle_from`).
#[cfg(test)]
pub fn handle(state: &mut State, req: &Request) -> (Value, After) {
    handle_from(state, req, false)
}

/// Runs the request `req` on `state` and returns its reply (`{"ok": true,
/// ...}` or `{"error": "..."}`, logged with `err_log!`) and what the
/// connection does next. `from_hub`: the request came on the hub
/// connection (`IpcServer::hub`), the only one that may send `lock/enter`,
/// `lock/exit`, `idle/set`, `idle/inhibit` and `outputs/power`.
pub fn handle_from(state: &mut State, req: &Request, from_hub: bool) -> (Value, After) {
    opusdm_ipc::debug_log!(LOG_TAG, "ipc request {} {}", req.method, req.data);
    let after = match req.method.as_str() {
        "watch" => After::Watch,
        "hotkeys/set" => After::Hub,
        _ => After::Nothing,
    };
    match _run(state, req, from_hub) {
        Ok(Value::Object(mut fields)) => {
            fields.insert("ok".to_string(), Value::Bool(true));
            (Value::Object(fields), after)
        }
        Ok(other) => (json!({"ok": true, "result": other}), after),
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "ipc {} refused: {e}", req.method);
            (json!({"error": e}), After::Nothing)
        }
    }
}

/// The work of `handle_from`: the extra fields of the reply, or the refusal.
fn _run(state: &mut State, req: &Request, from_hub: bool) -> Result<Value, String> {
    let data = &req.data;
    match req.method.as_str() {
        "windows/list" => {
            let windows: Vec<Value> = state.window_views().iter().map(window_json).collect();
            Ok(json!({"windows": windows}))
        }
        "desktops/list" => Ok(json!({"count": state.desktops.count(), "current": state.desktops.current()})),
        "window/activate" => state.activate_window(_window_id(data)?).map(|_| json!({})),
        "window/minimize" => {
            let id = _window_id(data)?;
            _not_a_locker_window(state, id, "window/minimize")?;
            state.set_minimized(id, _bool(data, "state")?).map(|_| json!({}))
        }
        "window/close" => {
            let id = _window_id(data)?;
            _not_a_locker_window(state, id, "window/close")?;
            state.close_window(id).map(|_| json!({}))
        }
        "window/set-opacity" => {
            let id = _window_id(data)?;
            state.set_window_opacity(id, _opacity(data)?).map(|_| json!({}))
        }
        "window/set-geometry" => {
            let id = _window_id(data)?;
            _not_a_locker_window(state, id, "window/set-geometry")?;
            state.set_window_geometry(id, _rect(data)?).map(|_| json!({}))
        }
        "window/kill" => state.kill_window_pid(_window_id(data)?, "window/kill").map(|pid| json!({"pid": pid})),
        "window/move-to-desktop" => {
            let id = _window_id(data)?;
            _not_a_locker_window(state, id, "window/move-to-desktop")?;
            state.move_to_desktop(id, _u32(data, "desktop")?).map(|_| json!({}))
        }
        "desktops/switch" => state.switch_desktop(_u32(data, "index")?).map(|_| json!({})),
        "desktops/set-count" => Ok(json!({"count": state.set_desktop_count(_u32(data, "count")?)})),
        "lock/enter" => {
            _hub_only(from_hub, "lock/enter")?;
            // An explicit `"pid": null` = the lock with no locker yet; a
            // missing pid is still an error.
            let pid = match data.get("pid") {
                Some(Value::Null) => None,
                _ => Some(_u32(data, "pid")?),
            };
            state.lock_enter(pid).map(|_| json!({}))
        }
        "lock/exit" => {
            _hub_only(from_hub, "lock/exit")?;
            state.lock_exit();
            Ok(json!({}))
        }
        "idle/set" => {
            _hub_only(from_hub, "idle/set")?;
            state.idle_set(_u32(data, "dim_secs")?, _u32(data, "lock_secs")?);
            Ok(json!({}))
        }
        "idle/inhibit" => {
            _hub_only(from_hub, "idle/inhibit")?;
            state.idle_inhibit(_u32(data, "count")?);
            Ok(json!({}))
        }
        "outputs/power" => {
            _hub_only(from_hub, "outputs/power")?;
            state.outputs_power(_bool(data, "on")?, "outputs/power").map(|_| json!({}))
        }
        "session/quit" => {
            opusdm_ipc::debug_log!(LOG_TAG, "session/quit: stopping the compositor");
            state.quit.store(true, Ordering::Relaxed);
            Ok(json!({}))
        }
        "watch" => Ok(json!({})),
        "hotkeys/set" => Ok(json!({"errors": state.hotkeys.set_hub(&_hotkey_entries(data)?)})),
        "reload" => Ok(json!({"errors": state.reload()})),
        "bindings/list" => {
            let bindings: Vec<Value> = state.hotkeys.list().into_iter().map(|(name, key)| json!({"name": name, "key": key})).collect();
            Ok(json!({"bindings": bindings}))
        }
        "debug/key" if data.get("keycode").is_some() => _debug_keycode(state, _u32(data, "keycode")?, _key_state(data)?).map(|_| json!({})),
        "debug/key" => _debug_key(state, _str(data, "key")?, _key_state(data)?).map(|_| json!({})),
        "debug/click" => _debug_click(state, _u32(data, "x")?, _u32(data, "y")?).map(|_| json!({})),
        "debug/pointer" => _debug_pointer(state, _f64(data, "x")?, _f64(data, "y")?).map(|_| json!({})),
        "debug/button" => _debug_button(state, _button(data)?, _pressed(data)?).map(|_| json!({})),
        "debug/wheel" => _debug_wheel(state, _f64(data, "amount")?).map(|_| json!({})),
        "debug/foreign-toplevels" => _debug_foreign_toplevels(state),
        "debug/workspaces" => _debug_workspaces(state),
        "debug/screencopy" => _debug_screencopy(state, data),
        "debug/session" => _debug_session(state, _bool(data, "active")?).map(|_| json!({})),
        "debug/outputs" => _debug_outputs(state, data),
        "debug/scene" => _debug_scene(state),
        "outputs/list" => state.outputs_list(),
        "outputs/apply" => Ok(json!({"errors": state.apply_layout(_layout(data)?, "outputs/apply")})),
        "input/apply" => {
            let applied = match _input_settings(data)? {
                Some((settings, with_keyboard)) => state.apply_input_settings_with(settings, with_keyboard, "input/apply"),
                None => state.apply_saved_input_settings(&crate::input_config::input_path(), "input/apply"),
            };
            Ok(json!({"errors": applied.errors, "keyboard_applied": applied.keyboard_applied}))
        }
        other => Err(format!("unknown method '{other}'")),
    }
}

/// Refuses `method` on the window `id` while locked when it is a locker
/// window: no connection may close, move, resize, minimize or send away
/// the lock screen (the refusal is logged by `handle_from`).
fn _not_a_locker_window(state: &State, id: WindowId, method: &str) -> Result<(), String> {
    if !state.locked() { return Ok(()); }
    let locker = state.window_by_id(id).is_some_and(|(_, info)| state.is_locker_info(info));
    if !locker { return Ok(()); }
    Err(format!("{method}: window {} is the locker's, refused while the session is locked", id.0))
}

/// Refuses `method` unless it came on the hub connection.
fn _hub_only(from_hub: bool, method: &str) -> Result<(), String> {
    if from_hub { return Ok(()); }
    Err(format!("{method} is only accepted from the hub connection (hotkeys/set, then watch)"))
}

/// `debug/scene`: what the scene of each output draws now
/// (`backend::scene::scene_items`, the parts as open in the state): per
/// output its `name`, `black` (the lock backdrop), `dim` (the dim
/// overlay, front), the window ids,
/// the layer namespaces and the compositor parts (`menu`, `switcher`,
/// `preview`), front to back; with `locked`, `dim_alpha` (the overlay
/// opacity now, null when not dimmed) and `outputs_off`. Refused unless
/// the compositor runs with test input (`--headless`).
fn _debug_scene(state: &State) -> Result<Value, String> {
    use crate::backend::scene::{scene_items, PartsShown, SceneItem};
    if !state.test_input { return Err("debug/scene is only available with --headless".to_string()); }
    let dim = state.dim_alpha();
    let parts = PartsShown { switcher: state.switcher.is_some(), menu: state.menu.is_some(), preview: state.snap_preview.is_some(), dim: dim.is_some() };
    let outputs: Vec<Value> = state
        .outputs
        .iter()
        .map(|output| {
            let (mut black, mut dimmed, mut windows, mut layers, mut names) = (false, false, Vec::new(), Vec::new(), Vec::new());
            for item in scene_items(state, output, parts) {
                match item {
                    SceneItem::LockBackdrop => black = true,
                    SceneItem::Dim => dimmed = true,
                    SceneItem::Window(w) => {
                        let id = crate::xwayland::window_wl(&w).and_then(|wl| state.windows.get(&wl)).map(|i| i.id.0);
                        windows.push(json!(id));
                    }
                    SceneItem::Layer(l) => layers.push(json!(l.namespace())),
                    SceneItem::Menu => names.push(json!("menu")),
                    SceneItem::Switcher => names.push(json!("switcher")),
                    SceneItem::Preview => names.push(json!("preview")),
                }
            }
            json!({"name": output.name(), "black": black, "dim": dimmed, "windows": windows, "layers": layers, "parts": names})
        })
        .collect();
    Ok(json!({"outputs": outputs, "locked": state.locked(), "dim_alpha": dim, "outputs_off": state.outputs_off}))
}

/// The `"settings"` of an `input/apply` request: input settings as
/// `input.json` stores them (missing fields take the defaults) and whether
/// they have a `"keyboard"` section (without one the keyboard is left as it
/// is), or `None` without `"settings"` (the compositor reads `input.json`
/// again).
fn _input_settings(data: &Value) -> Result<Option<(opusdm_input_config::InputSettings, bool)>, String> {
    let Some(settings) = data.get("settings") else { return Ok(None) };
    let with_keyboard = settings.get("keyboard").is_some();
    let parsed = serde_json::from_value(settings.clone()).map_err(|e| format!("'settings' is not input settings: {e}"))?;
    Ok(Some((parsed, with_keyboard)))
}

/// The `"layout"` of an `outputs/apply` request: a layout as
/// `screens.json` stores it (`opusdm_screen::Layout`).
fn _layout(data: &Value) -> Result<opusdm_screen::Layout, String> {
    let layout = data.get("layout").ok_or("missing 'layout'")?;
    serde_json::from_value(layout.clone()).map_err(|e| format!("'layout' is not a layout: {e}"))
}

/// The `id` of `data` as a window id.
fn _window_id(data: &Value) -> Result<WindowId, String> {
    _u32(data, "id").map(WindowId)
}

/// The unsigned 32-bit integer `key` of `data`.
fn _u32(data: &Value, key: &str) -> Result<u32, String> {
    let value = data.get(key).ok_or_else(|| format!("missing '{key}'"))?;
    value.as_u64().and_then(|v| u32::try_from(v).ok()).ok_or_else(|| format!("'{key}' must be an unsigned integer, got {value}"))
}

/// The signed 32-bit integer `key` of `data`.
fn _i32(data: &Value, key: &str) -> Result<i32, String> {
    let value = data.get(key).ok_or_else(|| format!("missing '{key}'"))?;
    value.as_i64().and_then(|v| i32::try_from(v).ok()).ok_or_else(|| format!("'{key}' must be an integer, got {value}"))
}

/// The finite number `key` of `data`.
fn _f64(data: &Value, key: &str) -> Result<f64, String> {
    let value = data.get(key).ok_or_else(|| format!("missing '{key}'"))?;
    value.as_f64().filter(|v| v.is_finite()).ok_or_else(|| format!("'{key}' must be a number, got {value}"))
}

/// The `"opacity"` of a `window/set-opacity` request: a percent, or
/// `null` to clear the override (the range is checked by the state).
fn _opacity(data: &Value) -> Result<Option<u8>, String> {
    let value = data.get("opacity").ok_or("missing 'opacity'")?;
    if value.is_null() { return Ok(None); }
    let percent = value.as_u64().ok_or_else(|| format!("'opacity' must be an integer percent or null, got {value}"))?;
    u8::try_from(percent).map(Some).map_err(|_| format!("'opacity' {percent} is out of range"))
}

/// The `"x"`, `"y"`, `"width"`, `"height"` of a `window/set-geometry`
/// request (the size is checked by the state).
fn _rect(data: &Value) -> Result<Rect, String> {
    let w = i32::try_from(_u32(data, "width")?).map_err(|_| "'width' is too big".to_string())?;
    let h = i32::try_from(_u32(data, "height")?).map_err(|_| "'height' is too big".to_string())?;
    Ok(Rect { x: _i32(data, "x")?, y: _i32(data, "y")?, w, h })
}

/// The Linux input code of the `"button"` of a `debug/button` request:
/// `"left"`, `"right"` or `"middle"`.
fn _button(data: &Value) -> Result<u32, String> {
    match _str(data, "button")? {
        "left" => Ok(crate::input::BTN_LEFT),
        "right" => Ok(crate::input::BTN_RIGHT),
        "middle" => Ok(crate::input::BTN_MIDDLE),
        other => Err(format!("'button' must be left, right or middle, got '{other}'")),
    }
}

/// The `"state"` of a `debug/button` request: true for `"press"`, false
/// for `"release"`.
fn _pressed(data: &Value) -> Result<bool, String> {
    match _str(data, "state")? {
        "press" => Ok(true),
        "release" => Ok(false),
        other => Err(format!("'state' must be press or release, got '{other}'")),
    }
}

/// The boolean `key` of `data`.
fn _bool(data: &Value, key: &str) -> Result<bool, String> {
    let value = data.get(key).ok_or_else(|| format!("missing '{key}'"))?;
    value.as_bool().ok_or_else(|| format!("'{key}' must be a boolean, got {value}"))
}

/// The string `key` of `data`.
fn _str<'a>(data: &'a Value, key: &str) -> Result<&'a str, String> {
    let value = data.get(key).ok_or_else(|| format!("missing '{key}'"))?;
    value.as_str().ok_or_else(|| format!("'{key}' must be a string, got {value}"))
}

/// The `hotkeys` of a `hotkeys/set` request as (key, function) pairs: an
/// array of `{"key": string, "function": string}` objects.
fn _hotkey_entries(data: &Value) -> Result<Vec<(String, String)>, String> {
    let list = data.get("hotkeys").ok_or("missing 'hotkeys'")?;
    let items = list.as_array().ok_or_else(|| format!("'hotkeys' must be an array, got {list}"))?;
    items.iter().map(|item| Ok((_str(item, "key")?.to_string(), _str(item, "function")?.to_string()))).collect()
}

/// What `debug/key` does with its key (`"state"` of the request).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyStep {
    /// Presses the modifiers and the key, and releases nothing.
    Press,
    /// Releases the key, then the modifiers.
    Release,
    /// Presses and releases them (the default).
    Tap,
}

/// The `"state"` of a `debug/key` request: `"press"`, `"release"` or
/// `"tap"`; `"tap"` when it is missing.
fn _key_state(data: &Value) -> Result<KeyStep, String> {
    if data.get("state").is_none() { return Ok(KeyStep::Tap); }
    match _str(data, "state")? {
        "press" => Ok(KeyStep::Press),
        "release" => Ok(KeyStep::Release),
        "tap" => Ok(KeyStep::Tap),
        other => Err(format!("'state' must be press, release or tap, got '{other}'")),
    }
}

/// `debug/key`: with `Tap` presses the modifiers of `combo` (`Ctrl+Alt+u`),
/// presses and releases its key, then releases the modifiers; `Press` does
/// only the presses (modifiers, then the key) and `Release` only the
/// releases (the key, then the modifiers), so a key (`Alt_L`) can be held
/// across requests. All through `State::keyboard_key`, so the xkb state
/// stays right. Refused unless the compositor runs with test input
/// (`--headless`).
fn _debug_key(state: &mut State, combo: &str, step: KeyStep) -> Result<(), String> {
    if !state.test_input { return Err("debug/key is only available with --headless".to_string()); }
    let parsed = opusdm_ipc::bindings::parse_key(combo)?;
    let m = parsed.mods;
    // Key names of the held modifiers, in press order.
    let held = [("Control_L", m.ctrl), ("Alt_L", m.alt), ("Shift_L", m.shift), ("Super_L", m.sup)];
    let mut modifiers = Vec::new();
    for (name, _) in held.iter().filter(|(_, on)| *on) {
        modifiers.push(_keycode_for(state, name)?);
    }
    let key = _keycode_for(state, &parsed.normalized_name())?;
    let time = u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
    if step != KeyStep::Release {
        for code in &modifiers {
            state.keyboard_key(*code, true, time);
        }
        state.keyboard_key(key, true, time);
    }
    if step != KeyStep::Press {
        state.keyboard_key(key, false, time);
        for code in modifiers.iter().rev() {
            state.keyboard_key(*code, false, time);
        }
    }
    opusdm_ipc::debug_log!(LOG_TAG, "debug/key {combo} ({step:?}) sent");
    Ok(())
}

/// `debug/key` with a `"keycode"`: presses and / or releases (`step`) the
/// key of the xkb keycode `code` (evdev code + 8) with no modifier, through
/// `State::keyboard_key`: what a key of the keymap gives, whatever the
/// layout. Refused unless the compositor runs with test input
/// (`--headless`).
fn _debug_keycode(state: &mut State, code: u32, step: KeyStep) -> Result<(), String> {
    if !state.test_input { return Err("debug/key is only available with --headless".to_string()); }
    if code < KEYCODE_RANGE.0 || code > KEYCODE_RANGE.1 { return Err(format!("'keycode' {code} is out of range")); }
    let key = Keycode::new(code);
    let time = u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
    if step != KeyStep::Release {
        state.keyboard_key(key, true, time);
    }
    if step != KeyStep::Press {
        state.keyboard_key(key, false, time);
    }
    opusdm_ipc::debug_log!(LOG_TAG, "debug/key keycode {code} ({step:?}) sent");
    Ok(())
}

/// `debug/session`: runs the session pause (`active` false) or resume
/// (`active` true) handler the DRM backend runs on a VT switch
/// (`State::session_paused` / `session_resumed`), and holds or releases
/// the screen captures as the DRM backend does (`set_captures_paused`).
/// Refused unless the compositor runs with test input (`--headless`).
fn _debug_session(state: &mut State, active: bool) -> Result<(), String> {
    if !state.test_input { return Err("debug/session is only available with --headless".to_string()); }
    if active {
        state.session_resumed();
        state.set_captures_paused(false);
    } else {
        state.session_paused();
        state.set_captures_paused(true);
    }
    opusdm_ipc::debug_log!(LOG_TAG, "debug/session active {active} done");
    Ok(())
}

/// `debug/click`: moves the pointer to `(x, y)` (space coordinates), then
/// presses and releases the left button, through `State::pointer_motion`
/// and `State::pointer_button` (click focus, grabs and the client events as
/// for real input). Refused unless the compositor runs with test input
/// (`--headless`).
fn _debug_click(state: &mut State, x: u32, y: u32) -> Result<(), String> {
    if !state.test_input { return Err("debug/click is only available with --headless".to_string()); }
    let time = u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
    state.pointer_motion((f64::from(x), f64::from(y)).into(), time);
    state.pointer_button(crate::input::BTN_LEFT, true, time);
    state.pointer_button(crate::input::BTN_LEFT, false, time);
    opusdm_ipc::debug_log!(LOG_TAG, "debug/click at {x},{y} sent");
    Ok(())
}

/// `debug/pointer`: moves the pointer to `(x, y)` (space coordinates)
/// through `State::pointer_motion`, as the nested backend does with a host
/// motion: the focus, the move / resize grabs and the client events as for
/// real input. Refused unless the compositor runs with test input
/// (`--headless`).
fn _debug_pointer(state: &mut State, x: f64, y: f64) -> Result<(), String> {
    if !state.test_input { return Err("debug/pointer is only available with --headless".to_string()); }
    let time = u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
    state.pointer_motion((x, y).into(), time);
    opusdm_ipc::debug_log!(LOG_TAG, "debug/pointer to {x},{y} sent");
    Ok(())
}

/// `debug/button`: presses or releases the pointer button `button` (a
/// Linux input code) through `State::pointer_button`: click focus, Alt +
/// drag grabs, the window menu and the client events as for real input.
/// Refused unless the compositor runs with test input (`--headless`).
fn _debug_button(state: &mut State, button: u32, pressed: bool) -> Result<(), String> {
    if !state.test_input { return Err("debug/button is only available with --headless".to_string()); }
    let time = u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
    state.pointer_button(button, pressed, time);
    opusdm_ipc::debug_log!(LOG_TAG, "debug/button {button:#x} pressed {pressed} sent");
    Ok(())
}

/// `debug/wheel`: scrolls vertically by `amount` through
/// `State::pointer_axis`, with no pointer motion, as for real input. Refused
/// unless the compositor runs with test input (`--headless`).
fn _debug_wheel(state: &mut State, amount: f64) -> Result<(), String> {
    if !state.test_input { return Err("debug/wheel is only available with --headless".to_string()); }
    let time = u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
    state.pointer_axis(AxisFrame::new(time).source(AxisSource::Wheel).value(Axis::Vertical, amount));
    opusdm_ipc::debug_log!(LOG_TAG, "debug/wheel by {amount} sent");
    Ok(())
}

/// `debug/foreign-toplevels`: how many foreign-toplevel managers and handles
/// the compositor keeps (the tests check that a dead client leaves none).
/// Refused unless the compositor runs with test input (`--headless`).
fn _debug_foreign_toplevels(state: &State) -> Result<Value, String> {
    if !state.test_input { return Err("debug/foreign-toplevels is only available with --headless".to_string()); }
    let (managers, handles) = state.foreign_toplevels.counts();
    Ok(json!({"managers": managers, "handles": handles}))
}

/// `debug/workspaces`: how many workspace managers and workspaces the
/// compositor keeps (the tests check that a dead client leaves none).
/// Refused unless the compositor runs with test input (`--headless`).
fn _debug_workspaces(state: &State) -> Result<Value, String> {
    if !state.test_input { return Err("debug/workspaces is only available with --headless".to_string()); }
    let (managers, workspaces) = state.workspaces.counts();
    Ok(json!({"managers": managers, "workspaces": workspaces}))
}

/// `debug/screencopy`: sets the hold of the screen copy servicing when
/// `data` has a boolean `hold`, then answers how many copies wait in the
/// queue and the hold (the tests check that a dead frame leaves none).
/// Refused unless the compositor runs with test input (`--headless`).
fn _debug_screencopy(state: &mut State, data: &Value) -> Result<Value, String> {
    if !state.test_input { return Err("debug/screencopy is only available with --headless".to_string()); }
    if data.get("hold").is_some() {
        state.screencopy.set_hold(_bool(data, "hold")?);
    }
    Ok(json!({"pending": state.screencopy.pending_count(), "hold": state.screencopy.held()}))
}

/// `debug/outputs`: with `{"remove": name}` removes that output (refused
/// for the last one), with `{"add": {"name", "width", "height", "x", "y"}}`
/// adds a virtual output there (refused when the name is taken, it has no
/// size or it overlaps an output); then answers the outputs (`name`,
/// `rect`, `usable`, `primary`, primary first), the pointer position and
/// the output of the open window switcher (`null` when closed).
/// Refused unless the compositor runs with test input (`--headless`).
fn _debug_outputs(state: &mut State, data: &Value) -> Result<Value, String> {
    if !state.test_input { return Err("debug/outputs is only available with --headless".to_string()); }
    if let Some(name) = data.get("remove") {
        let name = name.as_str().ok_or_else(|| format!("'remove' must be an output name, got {name}"))?;
        state.remove_output(name)?;
    }
    if let Some(add) = data.get("add") {
        let make = state.virtual_output.ok_or("this backend cannot add outputs")?;
        let name = _str(add, "name")?;
        let size = (_i32(add, "width")?, _i32(add, "height")?);
        if size.0 <= 0 || size.1 <= 0 { return Err(format!("output {name} has no size ({}x{})", size.0, size.1)); }
        state.add_output(make(name, size), (_i32(add, "x")?, _i32(add, "y")?))?;
    }
    let primary = state.outputs.primary().name();
    let rect = |r: Rect| json!({"x": r.x, "y": r.y, "width": r.w, "height": r.h});
    let outputs: Vec<Value> = state
        .outputs
        .iter()
        .map(|o| json!({"name": o.name(), "rect": rect(state.output_rect(o)), "usable": rect(state.usable_area_of(o)), "primary": o.name() == primary}))
        .collect();
    let pointer = state.seat.get_pointer().map(|p| p.current_location()).map(|p| json!({"x": p.x, "y": p.y}));
    let switcher = state.switcher.as_ref().map(|s| s.output.clone());
    Ok(json!({"outputs": outputs, "pointer": pointer, "switcher": switcher}))
}

/// Lowest and highest xkb keycode searched for a keysym.
const KEYCODE_RANGE: (u32, u32) = (8, 255);

/// The keycode that gives the keysym named `name` (exact name first, then
/// case-insensitive) at the first level of the active layout of the
/// current keymap.
fn _keycode_for(state: &mut State, name: &str) -> Result<Keycode, String> {
    let mut sym = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
    if sym == Keysym::NoSymbol {
        sym = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
    }
    if sym == Keysym::NoSymbol { return Err(format!("unknown key name '{name}'")); }
    let keyboard = state.seat.get_keyboard().ok_or("the seat has no keyboard")?;
    keyboard.with_xkb_state(state, |ctx| {
        let xkb = ctx.xkb().lock().map_err(|_| "the xkb state lock is poisoned".to_string())?;
        let layout = xkb.active_layout();
        (KEYCODE_RANGE.0..=KEYCODE_RANGE.1)
            .map(Keycode::new)
            .find(|code| xkb.raw_syms_for_key_in_layout(*code, layout).contains(&sym))
            .ok_or_else(|| format!("no key of the keymap gives '{name}'"))
    })
}

/// What the `watch` connections were last told: the windows in stack order
/// and the desktops (count, current).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The windows, in stack order.
    pub windows: Vec<WindowView>,
    /// Desktop count and current desktop.
    pub desktops: (u32, u32),
}

/// The events that turn `last` into the new state (`windows` in stack
/// order, `desktops` as (count, current)) and stores it in `last`:
/// `window-removed` first, then `window-added` / `window-changed` in stack
/// order, then `desktops-changed`.
pub fn snapshot_events(last: &mut Snapshot, windows: Vec<WindowView>, desktops: (u32, u32)) -> Vec<Value> {
    let mut events = Vec::new();
    for old in &last.windows {
        if !windows.iter().any(|w| w.id == old.id) {
            events.push(json!({"event": "window-removed", "id": old.id}));
        }
    }
    for view in &windows {
        match last.windows.iter().find(|w| w.id == view.id) {
            None => events.push(json!({"event": "window-added", "window": window_json(view)})),
            Some(old) if old != view => events.push(json!({"event": "window-changed", "window": window_json(view)})),
            Some(_) => {}
        }
    }
    if last.desktops != desktops {
        events.push(json!({"event": "desktops-changed", "count": desktops.0, "current": desktops.1}));
    }
    *last = Snapshot { windows, desktops };
    events
}

#[cfg(test)]
mod tests {
    use smithay::{
        input::keyboard::XkbConfig,
        output::{Mode, Output, PhysicalProperties, Subpixel},
        reexports::wayland_server::Display,
    };

    use super::*;

    /// A state with `desktops` desktops, an output and a keyboard, no client.
    fn state(desktops: u32) -> (Display<State>, State) {
        let display: Display<State> = Display::new().expect("display");
        let props = PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "t".into(), model: "t".into() };
        let output = Output::new("TEST-1".into(), props);
        let mode = Mode { size: (1920, 1080).into(), refresh: 60_000 };
        output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
        let mut state = State::new(&display.handle(), output, desktops);
        state.seat.add_keyboard(XkbConfig::default(), 600, 25).expect("keyboard");
        (display, state)
    }

    /// Runs `method` with `data` on `s` and returns the reply.
    fn call(s: &mut State, method: &str, data: Value) -> Value {
        handle(s, &Request { method: method.to_string(), data }).0
    }

    /// A window view with the id `id` and the title `title`.
    fn view(id: u32, title: &str) -> WindowView {
        WindowView {
            id,
            app_id: "app".into(),
            title: title.into(),
            pid: Some(7),
            geometry: Rect { x: 1, y: 2, w: 3, h: 4 },
            desktop: 0,
            minimized: false,
            maximized: false,
            fullscreen: false,
            activated: false,
            opacity: 100,
            urgent: false,
            foreign_id: String::new(),
        }
    }

    #[test]
    fn requests_are_parsed_and_bad_ones_are_protocol_errors() {
        let req = parse_request(br#"{"method":"desktops/switch","data":{"index":1}}"#).unwrap();
        assert_eq!(req, Request { method: "desktops/switch".into(), data: json!({"index": 1}) });
        assert_eq!(parse_request(br#"{"method":"windows/list"}"#).unwrap().data, json!({}));
        assert!(parse_request(b"hello").is_err());
        assert!(parse_request(b"[1]").is_err());
        assert!(parse_request(br#"{"method":3}"#).is_err());
    }

    #[test]
    fn the_window_json_has_the_documented_keys() {
        let v = window_json(&view(5, "t"));
        assert_eq!(v["geometry"], json!({"x": 1, "y": 2, "width": 3, "height": 4}));
        for key in ["id", "app_id", "title", "pid", "desktop", "minimized", "maximized", "fullscreen", "activated", "opacity", "foreign_id"] {
            assert!(v.get(key).is_some(), "{key}");
        }
    }

    #[test]
    fn desktops_are_listed_switched_and_counted() {
        let (_d, mut s) = state(4);
        assert_eq!(call(&mut s, "desktops/list", json!({})), json!({"ok": true, "count": 4, "current": 0}));
        assert_eq!(call(&mut s, "desktops/switch", json!({"index": 2})), json!({"ok": true}));
        assert_eq!(call(&mut s, "desktops/set-count", json!({"count": 99})), json!({"ok": true, "count": 16}));
        assert_eq!(call(&mut s, "desktops/list", json!({}))["current"], 2);
    }

    #[test]
    fn refusals_are_error_replies() {
        let (_d, mut s) = state(4);
        for (method, data) in [
            ("bogus", json!({})),
            ("window/activate", json!({"id": 3})),
            ("window/minimize", json!({"id": 3})),
            ("window/kill", json!({"id": 3})),
            ("desktops/switch", json!({"index": -1})),
            ("desktops/switch", json!({"index": 4})),
        ] {
            let reply = call(&mut s, method, data);
            assert!(reply["error"].is_string(), "{method}: {reply}");
        }
    }

    #[test]
    fn debug_key_needs_test_input() {
        let (_d, mut s) = state(4);
        assert!(call(&mut s, "debug/key", json!({"key": "a"}))["error"].is_string());
        s.test_input = true;
        assert_eq!(call(&mut s, "debug/key", json!({"key": "Ctrl+Alt+u"})), json!({"ok": true}));
        assert!(call(&mut s, "debug/key", json!({"key": "Ctrl+NoSuchKey"}))["error"].is_string());
        let keyboard = s.seat.get_keyboard().unwrap();
        assert!(keyboard.pressed_keys().is_empty(), "every key is released");
        assert!(!keyboard.modifier_state().ctrl && !keyboard.modifier_state().alt);
    }

    #[test]
    fn debug_click_needs_test_input() {
        let (_d, mut s) = state(4);
        assert!(call(&mut s, "debug/click", json!({"x": 10, "y": 10}))["error"].is_string());
        s.test_input = true;
        assert_eq!(call(&mut s, "debug/click", json!({"x": 10, "y": 10})), json!({"ok": true}));
        assert!(call(&mut s, "debug/click", json!({"x": -1, "y": 10}))["error"].is_string());
    }

    #[test]
    fn debug_pointer_button_and_wheel_need_test_input() {
        let (_d, mut s) = state(4);
        s.seat.add_pointer();
        assert!(call(&mut s, "debug/pointer", json!({"x": 10, "y": 10}))["error"].is_string());
        assert!(call(&mut s, "debug/button", json!({"button": "left", "state": "press"}))["error"].is_string());
        assert!(call(&mut s, "debug/wheel", json!({"amount": 15}))["error"].is_string());
        s.test_input = true;
        assert_eq!(call(&mut s, "debug/wheel", json!({"amount": 15})), json!({"ok": true}));
        assert_eq!(call(&mut s, "debug/pointer", json!({"x": 10.5, "y": -3})), json!({"ok": true}));
        assert_eq!(call(&mut s, "debug/button", json!({"button": "middle", "state": "press"})), json!({"ok": true}));
        assert_eq!(call(&mut s, "debug/button", json!({"button": "middle", "state": "release"})), json!({"ok": true}));
        assert!(call(&mut s, "debug/button", json!({"button": "left", "state": "tap"}))["error"].is_string());
    }

    #[test]
    fn hotkeys_set_replaces_the_table_and_reports_conflicts() {
        let (_d, mut s) = state(4);
        let data = json!({"hotkeys": [{"key": "Alt+space", "function": "run"}, {"key": "Ctrl+backslash", "function": "terminal"}]});
        let (reply, after) = handle(&mut s, &Request { method: "hotkeys/set".into(), data });
        assert_eq!(after, After::Hub);
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(reply["errors"], json!(["hotkey Alt+space: run conflicts with the built-in window menu, the built-in wins"]));
        let ctrl = opusdm_ipc::bindings::Mods { ctrl: true, ..Default::default() };
        assert_eq!(s.hotkeys.lookup(ctrl, "backslash"), Some(crate::hotkeys::Binding::Hub("terminal".into())));
        for bad in [json!({}), json!({"hotkeys": 3}), json!({"hotkeys": [{"key": "a"}]})] {
            let (reply, after) = handle(&mut s, &Request { method: "hotkeys/set".into(), data: bad });
            assert!(reply["error"].is_string() && after == After::Nothing, "{reply}");
        }
    }

    #[test]
    fn a_matched_key_release_is_swallowed_even_after_its_modifier() {
        let (_d, mut s) = state(4);
        s.test_input = true;
        s.hotkeys.set_hub(&[("Ctrl+backslash".into(), "terminal".into())]);
        let ctrl = _keycode_for(&mut s, "Control_L").unwrap();
        let key = _keycode_for(&mut s, "backslash").unwrap();
        s.keyboard_key(ctrl, true, 0);
        s.keyboard_key(key, true, 0);
        assert!(s.swallowed_keys.contains(&key), "the matched press is recorded");
        s.keyboard_key(ctrl, false, 0);
        s.keyboard_key(key, false, 0);
        assert!(s.swallowed_keys.is_empty(), "its release is swallowed and forgotten");
        let keyboard = s.seat.get_keyboard().unwrap();
        assert!(keyboard.pressed_keys().is_empty());
        s.keyboard_key(key, true, 0);
        assert!(s.swallowed_keys.is_empty(), "backslash without Ctrl is not a hotkey");
        s.keyboard_key(key, false, 0);
    }

    #[test]
    fn a_hotkey_written_with_the_shifted_symbol_matches() {
        let (_d, mut s) = state(4);
        s.test_input = true;
        assert!(s.hotkeys.set_hub(&[("Ctrl+Shift+exclam".into(), "shifted".into())]).is_empty());
        let one = _keycode_for(&mut s, "1").unwrap();
        assert_eq!(call(&mut s, "debug/key", json!({"key": "Ctrl+Shift+1"})), json!({"ok": true}));
        assert!(s.swallowed_keys.is_empty(), "press and release swallowed and forgotten");
        s.hotkeys.set_hub(&[("Ctrl+Shift+1".into(), "base".into())]);
        let ctrl = _keycode_for(&mut s, "Control_L").unwrap();
        let shift = _keycode_for(&mut s, "Shift_L").unwrap();
        for code in [ctrl, shift, one] {
            s.keyboard_key(code, true, 0);
        }
        assert!(s.swallowed_keys.contains(&one), "the base keysym matches first");
        for code in [one, shift, ctrl] {
            s.keyboard_key(code, false, 0);
        }
        assert!(s.swallowed_keys.is_empty());
        s.hotkeys.set_hub(&[("Ctrl+Shift+exclam".into(), "shifted".into())]);
        for code in [ctrl, shift, one] {
            s.keyboard_key(code, true, 0);
        }
        assert!(s.swallowed_keys.contains(&one), "the modified keysym matches when the base one does not");
        for code in [one, shift, ctrl] {
            s.keyboard_key(code, false, 0);
        }
    }

    #[test]
    fn the_quit_binding_sets_the_quit_flag() {
        let (_d, mut s) = state(4);
        s.test_input = true;
        assert_eq!(call(&mut s, "debug/key", json!({"key": "Ctrl+Alt+BackSpace"})), json!({"ok": true}));
        assert!(s.quit.load(Ordering::Relaxed));
        assert!(s.swallowed_keys.is_empty());
    }

    #[test]
    fn session_quit_sets_the_quit_flag_and_watch_turns_the_connection() {
        let (_d, mut s) = state(4);
        let (reply, after) = handle(&mut s, &Request { method: "session/quit".into(), data: json!({}) });
        assert_eq!((reply, after), (json!({"ok": true}), After::Nothing));
        assert!(s.quit.load(Ordering::Relaxed));
        let (reply, after) = handle(&mut s, &Request { method: "watch".into(), data: json!({}) });
        assert_eq!((reply, after), (json!({"ok": true}), After::Watch));
    }

    #[test]
    fn snapshot_events_report_each_difference_once() {
        let mut last = Snapshot { windows: vec![view(1, "a"), view(2, "b")], desktops: (4, 0) };
        let events = snapshot_events(&mut last, vec![view(2, "B"), view(3, "c")], (4, 1));
        let names: Vec<&str> = events.iter().filter_map(|e| e["event"].as_str()).collect();
        assert_eq!(names, ["window-removed", "window-changed", "window-added", "desktops-changed"]);
        assert_eq!(events[0]["id"], 1);
        assert_eq!(events[1]["window"]["title"], "B");
        assert_eq!(events[2]["window"]["id"], 3);
        assert_eq!((events[3]["count"].clone(), events[3]["current"].clone()), (json!(4), json!(1)));
        assert!(snapshot_events(&mut last, vec![view(2, "B"), view(3, "c")], (4, 1)).is_empty());
    }
}
