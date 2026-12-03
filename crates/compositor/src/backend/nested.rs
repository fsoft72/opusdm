//! Nested backend: the compositor in a winit window of the host session,
//! rendered with GLES, driven by the host pointer and keyboard.
//!
//! Ownership: the winit event source (input, resize, focus, close) and the
//! frame timer (`Frame`: renderer, damage tracker, cursor) are owned by the
//! calloop event loop of `run` for the whole run. A host window close or a
//! signal sets `State::quit`; the next frame tick stops the loop, `run`
//! returns, and dropping `LoopData` disconnects every client.
//!
//! Screen captures (wlr-screencopy, ext-image-copy-capture): every frame
//! tick, after the window is drawn, the captures queued in `State` are
//! answered by `capture::service_captures` from the same scene as the
//! window. The host window shows a named cursor itself, so the captures
//! that paint cursors get the software arrow of the DRM backend
//! (`Frame::capture_arrow`, drawn once at startup).
//!
//! Layouts (`screens.json`, `outputs/apply`): one monitor, `NESTED-1`, the
//! size of the host window (`NestedScreens`); only its position is applied,
//! a mode or rotation asked is reported and the host window size is kept.

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use smithay::{
    backend::{
        egl::EGLDevice,
        input::{AbsolutePositionEvent, ButtonState, Event, InputEvent, KeyState, KeyboardKeyEvent, PointerButtonEvent},
        renderer::{damage::OutputDamageTracker, element::memory::MemoryRenderBuffer, gles::GlesRenderer, ImportDma, ImportMemWl},
        winit::{self, WinitEvent, WinitGraphicsBackend, WinitInput},
    },
    desktop::{layer_map_for_output, utils::send_frames_surface_tree},
    input::pointer::{CursorIcon, CursorImageStatus},
    output::Mode,
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            LoopSignal,
        },
        winit::{dpi::PhysicalSize, window::Window as WinitWindow},
    },
    utils::{IsAlive, Logical, Physical, Point, Size, Transform},
    wayland::dmabuf::{DmabufFeedbackBuilder, DmabufGlobal},
};

use super::capture::service_captures;
use super::scene::{cursor_elements, scene_elements, ErrorThrottle, SceneCache, SceneElement, SceneParts, CLEAR_COLOR};
use opusdm_screen::{Layout, Monitor, MonitorConfig, Rotation};
use smithay::output::Output;

use super::{announce, axis_frame, housekeeping, import_dmabufs, new_output, setup_common, stop_on_quit, LoopData, REFRESH_MHZ};
use crate::args::Args;
use crate::draw::DRAW_SCALE;
use crate::layout::{monitor_from_connector, startup_config, OutputBackend};
use crate::state::{State, LOG_TAG};

/// Name of the nested output.
const OUTPUT_NAME: &str = "NESTED-1";

/// Title of the host window.
const WINDOW_TITLE: &str = "OpusDM compositor (nested)";

/// Period of the frame timer.
const TICK: Duration = Duration::from_millis(16);

/// The GL framebuffer of the window is upside down: the damage tracker
/// renders with this transform (as smallvil and anvil do), the output
/// advertised to the clients stays `Normal`.
const RENDER_TRANSFORM: Transform = Transform::Flipped180;

/// Cursor shown by the host window itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostCursor {
    /// A named cursor of the host theme.
    Named(CursorIcon),
    /// No host cursor (hidden, or a client surface is drawn instead).
    Hidden,
}

/// What the frame timer owns for the whole run.
struct Frame {
    /// The winit window with its GLES renderer.
    backend: WinitGraphicsBackend<GlesRenderer>,
    /// Damage tracker of the window framebuffer, rebuilt when the size changes.
    damage: OutputDamageTracker,
    /// Size `damage` was built for.
    damage_size: Size<i32, Physical>,
    /// Output scale `damage` was built for.
    damage_scale: f64,
    /// Cursor last applied to the host window.
    host_cursor: Option<HostCursor>,
    /// Rate limit of the frame error logs.
    errors: ErrorThrottle,
    /// True once a frame was submitted: before the first swap the window
    /// surface has no buffer age (Mesa answers EGL BAD_SURFACE).
    presented: bool,
    /// What the scene keeps between frames (snap preview, title bars).
    scene: SceneCache,
    /// The arrow drawn for a named cursor into the captures that paint
    /// cursors (`None` when drawing it failed, logged: then only client
    /// cursor surfaces are painted).
    capture_arrow: Option<MemoryRenderBuffer>,
}

/// Runs the compositor in a window of the host session until the window is
/// closed, SIGTERM or SIGINT.
pub fn run(args: &Args, xwayland: bool) -> Result<(), String> {
    let attributes = WinitWindow::default_attributes()
        .with_inner_size(PhysicalSize::new(args.size.0, args.size.1))
        .with_title(WINDOW_TITLE)
        .with_visible(true);
    let (mut backend, winit_loop) = winit::init_from_attributes::<GlesRenderer>(attributes)
        .map_err(|e| format!("nested backend: cannot open the host window with GLES: {e}"))?;
    let size = backend.window_size();
    let output = new_output(OUTPUT_NAME, "Nested", (size.w, size.h));
    let common = setup_common(output.clone(), xwayland)?;
    let mut event_loop = common.event_loop;
    let mut state = common.state;
    let screens = NestedScreens { output };
    let layout = _startup_layout(&screens.monitor());
    state.set_output_backend(Box::new(screens), layout);
    // Its problems are logged; the output stays at the origin then.
    state.reload_screens();
    // The keyboard of input.json (no libinput devices here: the host has the pointer settings).
    state.apply_input_at_startup(&crate::input_config::input_path());
    state.shm_state.update_formats(backend.renderer().shm_formats());
    let _dmabuf_global = _create_dmabuf_global(&mut backend, &mut state);
    let mut pressed_buttons: HashSet<u32> = HashSet::new();
    event_loop
        .handle()
        .insert_source(winit_loop, move |event, _, data| _on_winit_event(event, data, &mut pressed_buttons))
        .map_err(|e| format!("winit source: {e}"))?;
    let mut frame = Frame {
        damage: OutputDamageTracker::new(size, f64::from(DRAW_SCALE), RENDER_TRANSFORM),
        damage_size: size,
        damage_scale: f64::from(DRAW_SCALE),
        backend,
        host_cursor: None,
        errors: ErrorThrottle::default(),
        presented: false,
        scene: SceneCache::default(),
        capture_arrow: _capture_arrow(),
    };
    let signal = event_loop.get_signal();
    event_loop
        .handle()
        .insert_source(Timer::immediate(), move |_, _, data| _tick(&mut frame, data, &signal))
        .map_err(|e| format!("frame timer: {e}"))?;
    announce(&mut state, args, &common.socket_name, false)?;
    let mut data = LoopData { state, display: common.display };
    let result = event_loop.run(None, &mut data, |_| {}).map_err(|e| format!("event loop: {e}"));
    // Xwayland goes while the clients are still connected (`stop_xwayland`).
    data.state.stop_xwayland();
    opusdm_ipc::debug_log!(LOG_TAG, "nested loop ended, disconnecting the clients");
    result
}

/// The one monitor of the nested backend: the host window, `NESTED-1`.
struct NestedScreens {
    /// The nested output (the state owns it; this is a handle to read its mode).
    output: Output,
}

impl NestedScreens {
    /// The monitor of the host window: its size now, at `REFRESH_MHZ`.
    fn monitor(&self) -> Monitor {
        let size = self.output.current_mode().map(|m| m.size).unwrap_or_default();
        let (w, h) = (u32::try_from(size.w).unwrap_or(0), u32::try_from(size.h).unwrap_or(0));
        monitor_from_connector(OUTPUT_NAME, None, &[(w, h, f64::from(REFRESH_MHZ) / 1000.0)], Some((w, h)))
    }
}

impl OutputBackend for NestedScreens {
    /// The host window (nothing to probe).
    fn monitors(&mut self, _probe: bool) -> Result<Vec<Monitor>, String> {
        Ok(vec![self.monitor()])
    }

    /// Refused: the nested output exists for the whole run.
    fn new_output(&mut self, name: &str) -> Result<Output, String> {
        Err(format!("the nested backend has only {OUTPUT_NAME}, not {name}"))
    }

    /// The mode of the host window: a different mode or a rotation asked
    /// is reported and `config` gets the host window size, normal.
    fn enable(&mut self, _output: &Output, config: &mut MonitorConfig) -> Result<(Mode, Option<String>), String> {
        let mode = self.output.current_mode().ok_or_else(|| format!("{OUTPUT_NAME} has no mode"))?;
        let size = (u32::try_from(mode.size.w).unwrap_or(0), u32::try_from(mode.size.h).unwrap_or(0));
        let note = (config.mode != size || config.rotation != Rotation::Normal).then(|| {
            format!("the nested output follows the host window: {}x{} {:?} not set, only the position is applied", config.mode.0, config.mode.1, config.rotation)
        });
        config.mode = size;
        config.rate = None;
        config.rotation = Rotation::Normal;
        Ok((mode, note))
    }

    /// Never asked (a layout keeps one monitor on, and there is one): logged.
    fn disable(&mut self, name: &str) {
        opusdm_ipc::err_log!(LOG_TAG, "the nested output {name} cannot be turned off, it stays on");
    }

    /// The host window is not a monitor to power: a logged no-op (the
    /// window keeps showing the scene).
    fn set_power(&mut self, on: bool) -> Result<(), String> {
        opusdm_ipc::debug_log!(LOG_TAG, "nested: outputs power {}: no-op (the host window stays)", if on { "on" } else { "off" });
        Ok(())
    }
}

/// The layout of the nested output at startup: on, at the origin, primary.
fn _startup_layout(monitor: &Monitor) -> Layout {
    let mode = monitor.default_size().unwrap_or((0, 0));
    Layout { monitors: vec![startup_config(&monitor.name, &monitor.edid_id, mode, (0, 0), true)] }
}

/// Creates the `linux-dmabuf` global (version 4, default feedback on the
/// render node of the EGL display) with the renderer's dmabuf formats, so
/// GL clients (GTK4) can hand over GPU buffers. A software renderer
/// (llvmpipe) or an EGL display without a known render node gets no
/// global: Mesa llvmpipe fails to map client dmabufs ("dmabuf import failed
/// to mmap") and then crashes the compositor while sampling them; the
/// clients use shared memory instead. Logged once.
fn _create_dmabuf_global(backend: &mut WinitGraphicsBackend<GlesRenderer>, state: &mut State) -> Option<DmabufGlobal> {
    let device = match _hardware_render_device(backend) {
        Ok(device) => device,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "linux-dmabuf not offered ({e}): clients fall back to shared memory");
            return None;
        }
    };
    let formats = backend.renderer().dmabuf_formats();
    let feedback = match DmabufFeedbackBuilder::new(device, formats).build() {
        Ok(feedback) => feedback,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "linux-dmabuf not offered (feedback: {e}): clients fall back to shared memory");
            return None;
        }
    };
    opusdm_ipc::debug_log!(LOG_TAG, "linux-dmabuf v4, main device {device}");
    let display = state.display_handle.clone();
    Some(state.dmabuf_state.create_global_with_default_feedback::<State>(&display, &feedback))
}

/// The `dev_t` of the render node (or else the DRM device) of the EGL
/// display of the window; an error for a software device.
fn _hardware_render_device(backend: &mut WinitGraphicsBackend<GlesRenderer>) -> Result<u64, String> {
    let device = EGLDevice::device_for_display(backend.renderer().egl_context().display())
        .map_err(|e| format!("EGL device: {e}"))?;
    if device.is_software() { return Err("the EGL device is a software renderer".into()); }
    let path = device
        .render_device_path()
        .or_else(|_| device.drm_device_path())
        .map_err(|e| format!("device path: {e}"))?;
    let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(meta.rdev())
}

/// Handles one winit event: input goes to the seat, a resize changes the
/// output mode, losing the focus releases what is held, a close quits.
fn _on_winit_event(event: WinitEvent, data: &mut LoopData, pressed_buttons: &mut HashSet<u32>) {
    let state = &mut data.state;
    match event {
        WinitEvent::Resized { size, .. } => _resize_output(state, size),
        WinitEvent::Focus(true) => opusdm_ipc::debug_log!(LOG_TAG, "host window focused"),
        WinitEvent::Focus(false) => _release_held(state, pressed_buttons),
        WinitEvent::Input(input) => _on_input(state, input, pressed_buttons),
        WinitEvent::CloseRequested => {
            opusdm_ipc::debug_log!(LOG_TAG, "host window closed, quitting");
            state.quit.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        WinitEvent::Redraw => {}
    }
}

/// The host window is now `size`: the output takes that mode, the layer
/// map is arranged again and maximized / fullscreen windows follow.
fn _resize_output(state: &mut State, size: Size<i32, Physical>) {
    if size.w <= 0 || size.h <= 0 {
        opusdm_ipc::debug_log!(LOG_TAG, "host window resized to {size:?}, ignored");
        return;
    }
    let before = state.usable_areas();
    let mode = Mode { size, refresh: REFRESH_MHZ };
    let output = state.outputs.primary().clone();
    output.change_current_state(Some(mode), None, None, None);
    output.set_preferred(mode);
    layer_map_for_output(&output).arrange();
    opusdm_ipc::debug_log!(LOG_TAG, "output {OUTPUT_NAME} resized to {}x{}", size.w, size.h);
    state.output_area_changed(&before);
    state.screens_follow_output(OUTPUT_NAME);
}

/// The host window lost the focus: the host will not send the releases of
/// what is held now, so every pressed button and key is released here (an
/// Alt + drag grab ends, a client does not autorepeat forever); a pressed
/// title bar button is disarmed first, so that release does not run it.
fn _release_held(state: &mut State, pressed_buttons: &mut HashSet<u32>) {
    let time = _now_msec(state);
    // A synthesized release must not run a title bar button the user never released.
    if let Some((id, button)) = state.frame_pointer.pressed.take() {
        opusdm_ipc::debug_log!(LOG_TAG, "host focus lost: title button {button:?} of window {} disarmed", id.0);
    }
    for button in pressed_buttons.drain() {
        opusdm_ipc::debug_log!(LOG_TAG, "host focus lost: releasing button {button:#x}");
        state.pointer_button(button, false, time);
    }
    let Some(keyboard) = state.seat.get_keyboard() else {
        opusdm_ipc::err_log!(LOG_TAG, "host focus lost: the seat has no keyboard, keys not released");
        return;
    };
    for key in keyboard.pressed_keys() {
        opusdm_ipc::debug_log!(LOG_TAG, "host focus lost: releasing key {}", key.raw());
        state.keyboard_key(key, false, time);
    }
}

/// Milliseconds since the compositor started, for synthesized events.
fn _now_msec(state: &State) -> u32 {
    u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX)
}

/// Maps one winit input event to the backend independent input functions.
fn _on_input(state: &mut State, input: InputEvent<WinitInput>, pressed_buttons: &mut HashSet<u32>) {
    match input {
        InputEvent::Keyboard { event } => {
            state.keyboard_key(event.key_code(), event.state() == KeyState::Pressed, event.time_msec());
        }
        InputEvent::PointerMotionAbsolute { event } => {
            let area = state.output_rect(state.outputs.primary());
            let local = event.position_transformed((area.w, area.h).into());
            let position = Point::<f64, Logical>::from((f64::from(area.x), f64::from(area.y))) + local;
            state.pointer_motion(position, event.time_msec());
        }
        InputEvent::PointerButton { event } => {
            let button = event.button_code();
            let pressed = event.state() == ButtonState::Pressed;
            if pressed {
                pressed_buttons.insert(button);
            } else {
                pressed_buttons.remove(&button);
            }
            state.pointer_button(button, pressed, event.time_msec());
        }
        InputEvent::PointerAxis { event } => state.pointer_axis(axis_frame(&event)),
        InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. } => {}
        other => opusdm_ipc::debug_log!(LOG_TAG, "winit input ignored: {other:?}"),
    }
}

/// One frame tick: stops the loop on a quit request, else answers the
/// pending dmabuf imports, renders, sends the frame callbacks and does the
/// shared housekeeping.
fn _tick(frame: &mut Frame, data: &mut LoopData, signal: &LoopSignal) -> TimeoutAction {
    if stop_on_quit(data, signal) { return TimeoutAction::Drop; }
    import_dmabufs(frame.backend.renderer(), &mut data.state);
    _render(frame, &mut data.state);
    data.state.send_frames();
    _send_cursor_frame(&data.state);
    housekeeping(data);
    TimeoutAction::ToDuration(TICK)
}

/// Renders one frame into the host window (`_render_window`), then
/// answers the pending screen captures from the same scene
/// (`capture::service_captures`).
fn _render(frame: &mut Frame, state: &mut State) {
    let host_cursor = _update_cursor(state);
    if frame.host_cursor != Some(host_cursor) {
        _apply_host_cursor(frame.backend.window(), host_cursor);
        frame.host_cursor = Some(host_cursor);
    }
    let size = frame.backend.window_size();
    let scale = state.outputs.primary().current_scale().fractional_scale();
    if size != frame.damage_size || scale != frame.damage_scale {
        frame.damage = OutputDamageTracker::new(size, scale, RENDER_TRANSFORM);
        frame.damage_size = size;
        frame.damage_scale = scale;
    }
    let Frame { backend, damage, errors, presented, scene, capture_arrow, .. } = frame;
    let parts = scene.parts(state, errors);
    if _render_window(backend, damage, presented, state, &parts, errors) {
        let output = state.outputs.primary().clone();
        state.lock_frame_drawn(&output);
    }
    service_captures(backend.renderer(), state, &parts, errors, capture_arrow.as_ref());
}

/// The arrow of the captures that paint cursors (the DRM software cursor);
/// `None` (logged) when it cannot be drawn.
fn _capture_arrow() -> Option<MemoryRenderBuffer> {
    match super::drm::cursor_image() {
        Ok(image) => Some(image),
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "capture cursor arrow not drawn ({e}): captures that paint cursors get only client cursor surfaces");
            None
        }
    }
}

/// Draws the scene `parts` and the client surfaces into the host window:
/// binds, renders the elements in stacking order through the damage
/// tracker and submits the damage. A failure is logged (rate limited) and
/// the frame is skipped. Returns whether the window shows this scene (drawn
/// and submitted, or nothing changed since the last frame).
fn _render_window(
    backend: &mut WinitGraphicsBackend<GlesRenderer>,
    damage: &mut OutputDamageTracker,
    presented: &mut bool,
    state: &State,
    parts: &SceneParts,
    errors: &mut ErrorThrottle,
) -> bool {
    // The buffer age can only be asked while the window surface is current.
    // Smithay's `bind` does not make it current (only rendering does), and
    // an import or a frame with no damage may leave the context on no
    // surface: then Mesa answers EGL BAD_SURFACE, logged by Smithay as an
    // ERROR. In that case the age is unknown, 0 (full redraw), without
    // asking.
    if let Err(e) = backend.bind() {
        errors.log("frame bind", &e.to_string());
        return false;
    }
    let current = backend.egl_surface().is_current();
    let age = if *presented && current { backend.buffer_age().unwrap_or(0) } else { 0 };
    let rendered = {
        let (renderer, mut framebuffer) = match backend.bind() {
            Ok(bound) => bound,
            Err(e) => {
                errors.log("frame bind", &e.to_string());
                return false;
            }
        };
        let output = state.outputs.primary();
        let scale = output.current_scale().fractional_scale();
        let mut elements: Vec<SceneElement<GlesRenderer>> = cursor_elements(renderer, state, output, errors, scale);
        elements.extend(scene_elements(renderer, state, output, parts, errors, scale));
        match damage.render_output(renderer, &mut framebuffer, age, &elements, CLEAR_COLOR) {
            Ok(result) => result.damage.cloned(),
            Err(e) => {
                errors.log("frame render_output", &format!("{e:?}"));
                return false;
            }
        }
    };
    let Some(rects) = rendered else { return true };
    match backend.submit(Some(&rects)) {
        Ok(()) => {
            *presented = true;
            true
        }
        Err(e) => {
            errors.log("frame submit", &e.to_string());
            false
        }
    }
}

/// Resets a cursor surface that died to the default cursor and returns
/// what the host window must show.
fn _update_cursor(state: &mut State) -> HostCursor {
    if let CursorImageStatus::Surface(surface) = &state.cursor_status {
        if !surface.alive() {
            opusdm_ipc::debug_log!(LOG_TAG, "cursor surface is dead, default cursor");
            state.cursor_status = CursorImageStatus::default_named();
        }
    }
    match &state.cursor_status {
        CursorImageStatus::Named(icon) => HostCursor::Named(*icon),
        CursorImageStatus::Hidden | CursorImageStatus::Surface(_) => HostCursor::Hidden,
    }
}

/// Shows `cursor` on the host window.
fn _apply_host_cursor(window: &WinitWindow, cursor: HostCursor) {
    match cursor {
        HostCursor::Named(icon) => {
            window.set_cursor(icon);
            window.set_cursor_visible(true);
        }
        HostCursor::Hidden => window.set_cursor_visible(false),
    }
}

/// Sends the frame callbacks of a client cursor surface (animated cursors).
fn _send_cursor_frame(state: &State) {
    let CursorImageStatus::Surface(surface) = &state.cursor_status else { return };
    let output = state.outputs.primary();
    send_frames_surface_tree(surface, output, state.start_time.elapsed(), Some(Duration::ZERO), |_, _| Some(output.clone()));
}
