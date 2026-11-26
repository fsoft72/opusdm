//! DRM backend: the compositor on a VT of the real machine. A libseat
//! session (logind or seatd) gives the DRM device and the input devices;
//! the primary GPU (udev) drives one output, the first connected connector
//! at its preferred mode (`pick_mode`), through a `DrmCompositor` (GBM
//! buffers, GLES rendering), one frame per vblank; libinput gives the
//! keyboard and the pointer; the cursor is drawn in software with the
//! scene. Modelled on anvil v0.7.0 `udev.rs`, with one GPU and one output
//! (no multi-GPU renderer, no hot plug: stage 4 task 4), a `DrmCompositor`
//! made directly instead of anvil's `DrmOutputManager`, no cursor or
//! overlay plane and no direct scan-out.
//!
//! Ownership (rule 2): the seat is owned by the `LibSeatSessionNotifier`
//! (Smithay keeps the only strong reference there; every `LibSeatSession`,
//! in `run`, in `State::vt` and in the libinput context, is a weak
//! handle). The notifier is a source of the calloop event loop, so the seat
//! closes (the VT is given back) when `run` drops the event loop. The `Gpu`
//! (DRM device, GBM allocator inside the `DrmCompositor`, the GLES
//! renderer, the scene cache) sits in a `ReleaseFirst`: an
//! `Rc<RefCell<Option<Gpu>>>` whose clones are in the three callbacks that
//! use it (vblank, session pause / resume, frame timer; calloop never runs
//! two at once, a failed borrow is logged), and whose guard, declared after
//! the event loop, takes the `Gpu` out and drops it before the event loop
//! goes: the DRM device restores its state while DRM master and the seat
//! are still held. Exit order, on a normal return and on the unwinding of
//! a panic alike: the startup process group gets SIGTERM
//! (`child::GroupTerminator`), the clients are disconnected, the GPU is
//! released, then the event loop drops and closes the seat. Each step is a
//! `drm exit:` debug line in the log. A setup error drops the same locals
//! in the same order.
//!
//! Session pause (VT switched away): `State::session_paused` releases what
//! is held, libinput is suspended, the DRM device paused; input that still
//! comes is dropped and the screen captures fail until the resume. Resume:
//! libinput resumed, the DRM device activated, the compositor state reset
//! and the whole output redrawn.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::{
    backend::{
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            compositor::{DrmCompositor, FrameFlags},
            exporter::gbm::GbmFramebufferExporter,
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, NodeType,
        },
        egl::{EGLContext, EGLDisplay},
        input::{
            AbsolutePositionEvent, ButtonState, Event, InputEvent, KeyState, KeyboardKeyEvent, PointerButtonEvent,
            PointerMotionEvent,
        },
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Kind,
            },
            gles::GlesRenderer,
            ImportDma, ImportMemWl,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{all_gpus, primary_gpu},
    },
    desktop::utils::send_frames_surface_tree,
    input::pointer::CursorImageStatus,
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale},
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            LoopSignal,
        },
        drm::control::{connector, crtc, Device as ControlDevice, Mode as DrmMode, ModeTypeFlags, ResourceHandles},
        input::Libinput,
        rustix::fs::OFlags,
    },
    utils::{DeviceFd, IsAlive, Logical, Point, Transform},
    wayland::dmabuf::{DmabufFeedbackBuilder, DmabufGlobal},
};

use super::capture::{fail_captures, service_captures};
use super::scene::{cursor_elements, scene_elements, ErrorThrottle, SceneCache, SceneElement, CLEAR_COLOR};
use super::{announce, axis_frame, housekeeping, import_dmabufs, setup_common, stop_on_quit, LoopData};
use crate::args::Args;
use crate::child::GroupTerminator;
use crate::draw::{paint_buffer_with_alpha, DRAW_SCALE};
use crate::geometry::Rect;
use crate::state::{State, VtSwitch, LOG_TAG};

/// Period of the frame timer: housekeeping, the quit check, and a new
/// frame when no vblank is awaited (an idle output, a frame with no damage).
const TICK: Duration = Duration::from_millis(16);

/// A queued frame whose vblank did not come in this time is treated as
/// shown (`_tick`, logged), so rendering does not wait forever.
const VBLANK_TIMEOUT: Duration = Duration::from_secs(1);

/// Colour formats tried, in order, for the swapchain of the primary plane
/// (8 bit, as anvil's `SUPPORTED_FORMATS_8BIT_ONLY`).
const COLOR_FORMATS: [Fourcc; 2] = [Fourcc::Abgr8888, Fourcc::Argb8888];

/// Size of the software cursor image, in logical pixels.
const CURSOR_SIZE: (i32, i32) = (16, 24);

/// The pixel of the cursor image that is at the pointer position.
const CURSOR_HOTSPOT: (f64, f64) = (1.0, 1.0);

/// Make and model given to the output (no EDID parsing in this stage).
const UNKNOWN: &str = "Unknown";

/// Why the screen captures fail while the session is paused.
const PAUSED_CAPTURE: &str = "the session is paused (VT switched away)";

/// The `DrmCompositor` of the output: GBM buffers, framebuffers exported
/// from GBM, no per-frame user data, GBM device type of the cursor plane
/// (unused: no cursor plane).
type OutputCompositor = DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

/// A mode of a connector, as `pick_mode` compares them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeInfo {
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
    /// Refresh rate in mHz.
    pub refresh: i32,
}

/// The index of the mode to use among `modes`: `preferred` (the index of
/// the mode the monitor prefers) when it is valid, else the mode with the
/// largest area, then the highest refresh; `None` when there is no mode.
pub fn pick_mode(modes: &[ModeInfo], preferred: Option<usize>) -> Option<usize> {
    if let Some(index) = preferred.filter(|i| *i < modes.len()) { return Some(index); }
    modes
        .iter()
        .enumerate()
        .max_by_key(|(_, m)| (i64::from(m.width) * i64::from(m.height), m.refresh))
        .map(|(index, _)| index)
}

/// `(x, y)` moved inside `area` (its last pixel included); the corner of
/// an empty area.
pub fn clamp_to_area(area: Rect, x: f64, y: f64) -> (f64, f64) {
    if area.w <= 0 || area.h <= 0 { return (f64::from(area.x), f64::from(area.y)); }
    let max_x = f64::from(area.x) + f64::from(area.w - 1);
    let max_y = f64::from(area.y) + f64::from(area.h - 1);
    (x.clamp(f64::from(area.x), max_x), y.clamp(f64::from(area.y), max_y))
}

/// The libseat session as the VT switcher of `State` (Ctrl+Alt+Fn).
struct SeatVt(LibSeatSession);

impl VtSwitch for SeatVt {
    /// Asks libseat for the virtual terminal `vt`.
    fn change_vt(&mut self, vt: i32) -> Result<(), String> {
        self.0.change_vt(vt).map_err(|e| e.to_string())
    }
}

/// What the output owns for the whole run (see the module comment).
struct Gpu {
    /// The DRM device: paused and activated with the session.
    device: DrmDevice,
    /// The compositor of the one output (its GBM allocator inside).
    compositor: OutputCompositor,
    /// The GLES renderer on the GBM device.
    renderer: GlesRenderer,
    /// What the scene keeps between frames (snap preview, title bars).
    scene: SceneCache,
    /// Rate limit of the frame error logs.
    errors: ErrorThrottle,
    /// The software cursor image (`None` when drawing it failed, logged:
    /// then only client cursor surfaces are shown).
    cursor: Option<MemoryRenderBuffer>,
    /// When the frame waiting for its vblank was queued; `None` when no
    /// frame is waiting (a new one may be rendered).
    pending_since: Option<Instant>,
    /// False while the session is paused: nothing is rendered.
    active: bool,
}

/// What `_open_output` sets up on the GPU before the state exists.
struct Opened {
    /// The GPU objects, moved into the shared `Gpu`.
    gpu: Gpu,
    /// The DRM event source (vblank, errors) of the device.
    notifier: smithay::backend::drm::DrmDeviceNotifier,
    /// The output of the connector, at the chosen mode.
    output: Output,
}

/// Runs the compositor on the DRM device of the seat until the quit
/// binding, `session/quit`, SIGTERM or SIGINT. Every error after the
/// session is opened returns through the drops of `run` (VT given back).
pub fn run(args: &Args) -> Result<(), String> {
    let (mut session, session_notifier) =
        LibSeatSession::new().map_err(|e| format!("drm: cannot open a seat session (libseat): {e}"))?;
    opusdm_ipc::debug_log!(LOG_TAG, "drm: seat {} opened, active {}", session.seat(), session.is_active());
    let Opened { mut gpu, notifier: drm_notifier, output } = _open_output(&mut session)?;
    let common = setup_common(output)?;
    let mut event_loop = common.event_loop;
    let mut state = common.state;
    state.vt = Some(Box::new(SeatVt(session.clone())));
    gpu.active = session.is_active();
    state.shm_state.update_formats(gpu.renderer.shm_formats());
    let _dmabuf_global = _create_dmabuf_global(&gpu, &mut state);
    let mut libinput = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput
        .udev_assign_seat(&session.seat())
        .map_err(|()| format!("drm: libinput cannot take the input devices of seat {}", session.seat()))?;
    // Declared after the event loop: dropped (the GPU released) before it closes the seat.
    let gpu = ReleaseFirst::new(gpu, "GPU (DRM device, compositor, renderer)");
    let handle = event_loop.handle();
    handle
        .insert_source(LibinputInputBackend::new(libinput.clone()), |event, _, data: &mut LoopData| _on_input(&mut data.state, event))
        .map_err(|e| format!("drm: libinput source: {e}"))?;
    let session_gpu = gpu.share();
    handle
        .insert_source(session_notifier, move |event, _, data: &mut LoopData| {
            _on_session(&session_gpu, &mut libinput, data, event);
        })
        .map_err(|e| format!("drm: session source: {e}"))?;
    let vblank_gpu = gpu.share();
    handle
        .insert_source(drm_notifier, move |event, _, data: &mut LoopData| _on_drm_event(&vblank_gpu, data, event))
        .map_err(|e| format!("drm: DRM event source: {e}"))?;
    let signal = event_loop.get_signal();
    let tick_gpu = gpu.share();
    handle
        .insert_source(Timer::immediate(), move |_, _, data: &mut LoopData| _tick(&tick_gpu, data, &signal))
        .map_err(|e| format!("drm: frame timer: {e}"))?;
    announce(&mut state, args, &common.socket_name, true)?;
    // Dropped on any return and while a panic unwinds: the hub never outlives the compositor.
    let children = GroupTerminator::new(state.startup.as_ref().map(std::process::Child::id));
    let mut data = LoopData { state, display: common.display };
    let result = event_loop.run(None, &mut data, |_| {}).map_err(|e| format!("drm: event loop: {e}"));
    opusdm_ipc::debug_log!(LOG_TAG, "drm exit: loop ended");
    drop(children);
    drop(data);
    opusdm_ipc::debug_log!(LOG_TAG, "drm exit: clients disconnected");
    drop(gpu);
    drop(event_loop);
    opusdm_ipc::debug_log!(LOG_TAG, "drm exit: event loop dropped: seat closed, VT given back");
    drop(session);
    result
}

/// Shares a value with event loop callbacks (`share` hands out clones of
/// the `Rc`) and drops it when the guard itself is dropped, whatever
/// clones are still alive: the callbacks then find it gone (logged). Lets
/// `run` drop the `Gpu` at a chosen point (before the event loop, which
/// holds the clones and the seat).
struct ReleaseFirst<T> {
    /// The shared slot; `None` once released.
    slot: Rc<RefCell<Option<T>>>,
    /// What the value is, for the logs.
    what: &'static str,
}

impl<T> ReleaseFirst<T> {
    /// A guard owning `value`, named `what` in the logs.
    fn new(value: T, what: &'static str) -> ReleaseFirst<T> {
        ReleaseFirst { slot: Rc::new(RefCell::new(Some(value))), what }
    }

    /// A clone of the shared slot for a callback.
    fn share(&self) -> Rc<RefCell<Option<T>>> {
        Rc::clone(&self.slot)
    }
}

impl<T> Drop for ReleaseFirst<T> {
    /// Takes the value out of the slot and drops it, logged; a slot that is
    /// borrowed (never, outside a callback) is logged and left to the last clone.
    fn drop(&mut self) {
        let taken = match self.slot.try_borrow_mut() {
            Ok(mut slot) => slot.take(),
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "drm exit: {} is borrowed ({e}): released with its last user instead", self.what);
                return;
            }
        };
        match taken {
            Some(value) => {
                drop(value);
                opusdm_ipc::debug_log!(LOG_TAG, "drm exit: {} released", self.what);
            }
            None => opusdm_ipc::debug_log!(LOG_TAG, "drm exit: {} was already released", self.what),
        }
    }
}

/// Opens the primary GPU of the seat through `session` and sets up the
/// first connected connector: DRM device, GBM device, EGL / GLES renderer,
/// the output at the chosen mode and its `DrmCompositor`. Every failure is
/// an error naming the step (the caller returns it; the drops give the VT
/// back).
fn _open_output(session: &mut LibSeatSession) -> Result<Opened, String> {
    let path = _gpu_path(&session.seat())?;
    opusdm_ipc::debug_log!(LOG_TAG, "drm: GPU {}", path.display());
    let fd = session
        .open(&path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK)
        .map_err(|e| format!("drm: cannot open {} through the seat: {e}", path.display()))?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (mut device, notifier) = DrmDevice::new(fd.clone(), true).map_err(|e| format!("drm: DRM device {}: {e}", path.display()))?;
    let gbm = GbmDevice::new(fd).map_err(|e| format!("drm: GBM device: {e}"))?;
    // SAFETY: the GBM device is a valid native display and is kept alive by the EGL display it is moved into.
    let display = unsafe { EGLDisplay::new(gbm.clone()) }.map_err(|e| format!("drm: EGL display: {e}"))?;
    let context = EGLContext::new(&display).map_err(|e| format!("drm: EGL context: {e}"))?;
    // SAFETY: the context was just made on this thread and is used only by this renderer.
    let renderer = unsafe { GlesRenderer::new(context) }.map_err(|e| format!("drm: GLES renderer: {e}"))?;
    let (connector, crtc) = _connected_connector(&device)?;
    let mode = _chosen_mode(&connector)?;
    let output = _output_for(&connector, mode);
    opusdm_ipc::debug_log!(LOG_TAG, "drm: output {} at {}x{}@{}", output.name(), mode.size().0, mode.size().1, mode.vrefresh());
    let surface = device
        .create_surface(crtc, mode, &[connector.handle()])
        .map_err(|e| format!("drm: surface of {}: {e}", output.name()))?;
    let mut planes = surface.planes().clone();
    planes.cursor.clear();
    planes.overlay.clear();
    let allocator = GbmAllocator::new(gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
    let exporter = GbmFramebufferExporter::new(gbm, None);
    let render_formats = renderer.egl_context().dmabuf_render_formats().clone();
    let compositor = OutputCompositor::new(
        &output,
        surface,
        Some(planes),
        allocator,
        exporter,
        COLOR_FORMATS,
        render_formats,
        device.cursor_size(),
        None,
    )
    .map_err(|e| format!("drm: compositor of {}: {e}", output.name()))?;
    let cursor = match _cursor_image() {
        Ok(image) => Some(image),
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "drm: software cursor not drawn ({e}): only client cursors are shown");
            None
        }
    };
    let gpu = Gpu {
        device,
        compositor,
        renderer,
        scene: SceneCache::default(),
        errors: ErrorThrottle::default(),
        cursor,
        pending_since: None,
        active: true,
    };
    Ok(Opened { gpu, notifier, output })
}

/// The device path of the primary GPU of `seat` (udev `boot_vga`), else of
/// its first GPU.
fn _gpu_path(seat: &str) -> Result<PathBuf, String> {
    match primary_gpu(seat) {
        Ok(Some(path)) => return Ok(path),
        Ok(None) => opusdm_ipc::debug_log!(LOG_TAG, "drm: no primary GPU on seat {seat}, taking the first one"),
        Err(e) => opusdm_ipc::err_log!(LOG_TAG, "drm: primary GPU of seat {seat}: {e}, taking the first one"),
    }
    let gpus = all_gpus(seat).map_err(|e| format!("drm: GPUs of seat {seat}: {e}"))?;
    gpus.into_iter().next().ok_or_else(|| format!("drm: no GPU on seat {seat}"))
}

/// The first connected connector of `device` that has a mode and a free
/// CRTC, with that CRTC. A connector that cannot be read, or has no mode
/// or no CRTC, is logged and skipped; none left is an error.
fn _connected_connector(device: &DrmDevice) -> Result<(connector::Info, crtc::Handle), String> {
    let resources = device.resource_handles().map_err(|e| format!("drm: resources of the device: {e}"))?;
    for handle in resources.connectors() {
        let info = match device.get_connector(*handle, true) {
            Ok(info) => info,
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "drm: connector {handle:?} not read: {e}");
                continue;
            }
        };
        if info.state() != connector::State::Connected { continue; }
        let name = _connector_name(&info);
        if info.modes().is_empty() {
            opusdm_ipc::err_log!(LOG_TAG, "drm: {name} is connected but offers no mode, skipped");
            continue;
        }
        match _crtc_for(device, &resources, &info) {
            Some(crtc) => return Ok((info, crtc)),
            None => opusdm_ipc::err_log!(LOG_TAG, "drm: {name} is connected but has no CRTC, skipped"),
        }
    }
    Err("drm: no connected monitor with a mode and a CRTC".to_string())
}

/// The first CRTC an encoder of `info` can drive.
fn _crtc_for(device: &DrmDevice, resources: &ResourceHandles, info: &connector::Info) -> Option<crtc::Handle> {
    info.encoders()
        .iter()
        .filter_map(|handle| match device.get_encoder(*handle) {
            Ok(encoder) => Some(encoder),
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "drm: encoder {handle:?} not read: {e}");
                None
            }
        })
        .find_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()).into_iter().next())
}

/// The mode of `info` chosen by `pick_mode` (the preferred one, else the
/// largest, then the fastest).
fn _chosen_mode(info: &connector::Info) -> Result<DrmMode, String> {
    let modes = info.modes();
    let infos: Vec<ModeInfo> = modes.iter().map(|m| ModeInfo { width: i32::from(m.size().0), height: i32::from(m.size().1), refresh: OutputMode::from(*m).refresh }).collect();
    let preferred = modes.iter().position(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED));
    let index = pick_mode(&infos, preferred).ok_or_else(|| format!("drm: {} offers no mode", _connector_name(info)))?;
    modes.get(index).copied().ok_or_else(|| format!("drm: mode {index} of {} not found", _connector_name(info)))
}

/// The name of the connector `info` as the clients and xrandr know it (`eDP-1`).
fn _connector_name(info: &connector::Info) -> String {
    format!("{}-{}", info.interface().as_str(), info.interface_id())
}

/// The output of the connector `info` at `mode`: scale 1, normal transform,
/// at the origin, its physical size in millimetres.
fn _output_for(info: &connector::Info, mode: DrmMode) -> Output {
    let (w_mm, h_mm) = info.size().unwrap_or((0, 0));
    let size = (i32::try_from(w_mm).unwrap_or(0), i32::try_from(h_mm).unwrap_or(0));
    let output = Output::new(
        _connector_name(info),
        PhysicalProperties { size: size.into(), subpixel: info.subpixel().into(), make: UNKNOWN.into(), model: UNKNOWN.into() },
    );
    let wl_mode = OutputMode::from(mode);
    output.change_current_state(Some(wl_mode), Some(Transform::Normal), Some(Scale::Integer(1)), Some((0, 0).into()));
    output.set_preferred(wl_mode);
    output
}

/// The `linux-dmabuf` global (version 4, default feedback on the render
/// node of the GPU, else its primary node) with the renderer's formats;
/// `None` (logged: clients use shared memory) when the feedback cannot be
/// built. Kept by `run` for the whole run.
fn _create_dmabuf_global(gpu: &Gpu, state: &mut State) -> Option<DmabufGlobal> {
    let primary = gpu.device.device_id();
    let main_device = match DrmNode::from_dev_id(primary).map(|node| node.node_with_type(NodeType::Render)) {
        Ok(Some(Ok(render))) => render.dev_id(),
        _ => {
            opusdm_ipc::debug_log!(LOG_TAG, "drm: no render node, linux-dmabuf feedback on the primary node");
            primary
        }
    };
    let formats = gpu.renderer.dmabuf_formats();
    let feedback = match DmabufFeedbackBuilder::new(main_device, formats).build() {
        Ok(feedback) => feedback,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "drm: linux-dmabuf not offered (feedback: {e}): clients fall back to shared memory");
            return None;
        }
    };
    opusdm_ipc::debug_log!(LOG_TAG, "drm: linux-dmabuf v4, main device {main_device}");
    let display = state.display_handle.clone();
    Some(state.dmabuf_state.create_global_with_default_feedback::<State>(&display, &feedback))
}

/// The software cursor: a black arrow with a white border, its tip at
/// `CURSOR_HOTSPOT`.
fn _cursor_image() -> Result<MemoryRenderBuffer, String> {
    paint_buffer_with_alpha("cursor", CURSOR_SIZE, DRAW_SCALE, |cr| {
        let points = [(1.0, 1.0), (1.0, 18.0), (5.0, 14.0), (8.0, 21.0), (11.0, 20.0), (8.0, 13.5), (13.5, 13.5)];
        for (index, (x, y)) in points.iter().enumerate() {
            if index == 0 {
                cr.move_to(*x, *y);
            } else {
                cr.line_to(*x, *y);
            }
        }
        cr.close_path();
        cr.set_source_rgb(0.0, 0.0, 0.0);
        cr.fill_preserve()?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.set_line_width(1.0);
        cr.stroke()
    })
}

/// The shared slot of the `Gpu` (`ReleaseFirst`).
type SharedGpu = Rc<RefCell<Option<Gpu>>>;

/// Borrows the shared `Gpu` for one callback; a failed borrow (a callback
/// inside another, which calloop never does) or a GPU already released is
/// logged as `what`.
fn _borrow<'a>(gpu: &'a SharedGpu, what: &str) -> Option<std::cell::RefMut<'a, Gpu>> {
    let slot = match gpu.try_borrow_mut() {
        Ok(slot) => slot,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "drm: {what}: the GPU is already borrowed ({e}), skipped");
            return None;
        }
    };
    match std::cell::RefMut::filter_map(slot, Option::as_mut) {
        Ok(gpu) => Some(gpu),
        Err(_) => {
            opusdm_ipc::err_log!(LOG_TAG, "drm: {what}: the GPU is already released, skipped");
            None
        }
    }
}

/// One frame timer tick: stops the loop on a quit request; else renders
/// when no vblank is awaited, and does the shared housekeeping. A vblank
/// that did not come within `VBLANK_TIMEOUT` is treated as lost: the
/// queued frame is marked shown with `DrmCompositor::frame_submitted` (the
/// call a vblank makes; Smithay 0.7.0 only submits a new frame once the
/// pending one is cleared that way) and rendering goes on. Logged each
/// time: a frozen screen shows as these lines repeating. Not verified on
/// hardware (no lost vblank seen yet).
fn _tick(gpu: &SharedGpu, data: &mut LoopData, signal: &LoopSignal) -> TimeoutAction {
    if stop_on_quit(data, signal) { return TimeoutAction::Drop; }
    if let Some(mut gpu) = _borrow(gpu, "frame tick") {
        if let Some(since) = gpu.pending_since.filter(|t| t.elapsed() >= VBLANK_TIMEOUT) {
            opusdm_ipc::err_log!(LOG_TAG, "drm: no vblank {} ms after the last queued frame: marking it shown and rendering on (if this repeats the screen is frozen: DRM device lost?)", since.elapsed().as_millis());
            if let Err(e) = gpu.compositor.frame_submitted() {
                opusdm_ipc::err_log!(LOG_TAG, "drm: the frame without a vblank could not be marked shown: {e}");
            }
            gpu.pending_since = None;
        }
        if gpu.pending_since.is_none() || !gpu.active {
            _frame(&mut gpu, data);
        }
    }
    housekeeping(data);
    TimeoutAction::ToDuration(TICK)
}

/// A DRM event: a vblank ends the frame waiting for it and the next one is
/// rendered at once; an error of the device is logged.
fn _on_drm_event(gpu: &SharedGpu, data: &mut LoopData, event: DrmEvent) {
    match event {
        DrmEvent::VBlank(_crtc) => {
            let Some(mut gpu) = _borrow(gpu, "vblank") else { return };
            if let Err(e) = gpu.compositor.frame_submitted() {
                gpu.errors.log("frame submitted", &e.to_string());
            }
            gpu.pending_since = None;
            _frame(&mut gpu, data);
        }
        DrmEvent::Error(e) => opusdm_ipc::err_log!(LOG_TAG, "drm: device error: {e}"),
    }
}

/// One frame: while the session is paused only fails the waiting screen
/// captures; else imports the client dmabufs, renders the output, answers
/// the captures and sends the frame callbacks.
fn _frame(gpu: &mut Gpu, data: &mut LoopData) {
    if !gpu.active {
        fail_captures(&mut data.state, PAUSED_CAPTURE);
        return;
    }
    import_dmabufs(&mut gpu.renderer, &mut data.state);
    _render(gpu, &mut data.state);
    data.state.send_frames();
    _send_cursor_frame(&data.state);
}

/// Renders the scene with the cursor in front through the `DrmCompositor`
/// and queues the frame when something changed (its vblank is then
/// awaited); answers the screen captures from the same scene. A failure is
/// logged (rate limited) and the frame is skipped.
fn _render(gpu: &mut Gpu, state: &mut State) {
    _reset_dead_cursor(state);
    let Gpu { compositor, renderer, scene, errors, cursor, pending_since, .. } = gpu;
    let parts = scene.parts(state, errors);
    let mut elements = _pointer_elements(renderer, state, cursor.as_ref(), errors);
    elements.extend(scene_elements(renderer, state, &state.output, &parts, errors));
    let changed = match compositor.render_frame(renderer, &elements, CLEAR_COLOR, FrameFlags::empty()) {
        Ok(result) => !result.is_empty,
        Err(e) => {
            errors.log("frame render", &e.to_string());
            false
        }
    };
    if changed {
        match compositor.queue_frame(()) {
            Ok(()) => *pending_since = Some(Instant::now()),
            Err(e) => errors.log("frame queue", &e.to_string()),
        }
    }
    service_captures(renderer, state, &parts, errors);
}

/// The elements drawn with the pointer, front to back: the software arrow
/// for a named cursor (every named cursor is the arrow in this stage), then
/// `cursor_elements` (client cursor surface, drag icon).
fn _pointer_elements(
    renderer: &mut GlesRenderer,
    state: &State,
    arrow: Option<&MemoryRenderBuffer>,
    errors: &mut ErrorThrottle,
) -> Vec<SceneElement<GlesRenderer>> {
    let mut elements = Vec::new();
    let named = matches!(state.cursor_status, CursorImageStatus::Named(_));
    if let (true, Some(arrow), Some(pointer)) = (named, arrow, state.seat.get_pointer()) {
        let area = state.output_area();
        let origin = Point::<f64, Logical>::from((f64::from(area.x), f64::from(area.y)));
        let loc = pointer.current_location() - origin - Point::from(CURSOR_HOTSPOT);
        match MemoryRenderBufferRenderElement::from_buffer(renderer, loc.to_physical(1.0), arrow, None, None, None, Kind::Cursor) {
            Ok(element) => elements.push(SceneElement::Image(element)),
            Err(e) => errors.log("cursor texture", &e.to_string()),
        }
    }
    elements.extend(cursor_elements(renderer, state, &state.output, errors));
    elements
}

/// A client cursor surface that died is replaced by the default cursor.
fn _reset_dead_cursor(state: &mut State) {
    let CursorImageStatus::Surface(surface) = &state.cursor_status else { return };
    if surface.alive() { return; }
    opusdm_ipc::debug_log!(LOG_TAG, "cursor surface is dead, default cursor");
    state.cursor_status = CursorImageStatus::default_named();
}

/// Sends the frame callbacks of a client cursor surface (animated cursors).
fn _send_cursor_frame(state: &State) {
    let CursorImageStatus::Surface(surface) = &state.cursor_status else { return };
    let output = &state.output;
    send_frames_surface_tree(surface, output, state.start_time.elapsed(), Some(Duration::ZERO), |_, _| Some(output.clone()));
}

/// A session event: pause (VT switched away) or activate (VT back).
fn _on_session(gpu: &SharedGpu, libinput: &mut Libinput, data: &mut LoopData, event: SessionEvent) {
    let Some(mut gpu) = _borrow(gpu, "session event") else { return };
    match event {
        SessionEvent::PauseSession => {
            data.state.session_paused();
            libinput.suspend();
            gpu.device.pause();
            gpu.active = false;
            opusdm_ipc::debug_log!(LOG_TAG, "drm: session paused: input suspended, DRM device paused");
        }
        SessionEvent::ActivateSession => {
            if libinput.resume().is_err() {
                opusdm_ipc::err_log!(LOG_TAG, "drm: libinput did not resume: no input until the next VT switch (Ctrl+Alt+Fn needs input: switch with chvt from another VT)");
            }
            if let Err(e) = gpu.device.activate(false) {
                opusdm_ipc::err_log!(LOG_TAG, "drm: DRM device not activated: {e}");
            }
            if let Err(e) = gpu.compositor.reset_state() {
                opusdm_ipc::err_log!(LOG_TAG, "drm: compositor state not reset: {e}");
            }
            gpu.compositor.reset_buffers();
            gpu.pending_since = None;
            gpu.active = true;
            data.state.session_resumed();
            opusdm_ipc::debug_log!(LOG_TAG, "drm: session active again: input resumed, full redraw");
            _frame(&mut gpu, data);
        }
    }
}

/// One libinput event, in output (= space) coordinates; dropped (logged)
/// while the session is paused, so the releases libinput sends on suspend
/// are not sent twice (`State::session_paused` already released them).
fn _on_input(state: &mut State, event: InputEvent<LibinputInputBackend>) {
    if !state.session_active {
        opusdm_ipc::debug_log!(LOG_TAG, "drm: input while the session is paused, dropped");
        return;
    }
    match event {
        InputEvent::Keyboard { event } => {
            state.keyboard_key(event.key_code(), event.state() == KeyState::Pressed, event.time_msec());
        }
        InputEvent::PointerMotion { event } => {
            let Some(pointer) = state.seat.get_pointer() else {
                opusdm_ipc::err_log!(LOG_TAG, "drm: pointer motion: the seat has no pointer");
                return;
            };
            let to = pointer.current_location() + event.delta();
            let (x, y) = clamp_to_area(state.output_area(), to.x, to.y);
            state.pointer_motion((x, y).into(), event.time_msec());
        }
        InputEvent::PointerMotionAbsolute { event } => {
            let area = state.output_area();
            let local = event.position_transformed((area.w, area.h).into());
            let position = Point::<f64, Logical>::from((f64::from(area.x), f64::from(area.y))) + local;
            state.pointer_motion(position, event.time_msec());
        }
        InputEvent::PointerButton { event } => {
            state.pointer_button(event.button_code(), event.state() == ButtonState::Pressed, event.time_msec());
        }
        InputEvent::PointerAxis { event } => state.pointer_axis(axis_frame(&event)),
        InputEvent::DeviceAdded { device } => opusdm_ipc::debug_log!(LOG_TAG, "drm: input device added: {}", device.name()),
        InputEvent::DeviceRemoved { device } => opusdm_ipc::debug_log!(LOG_TAG, "drm: input device removed: {}", device.name()),
        other => opusdm_ipc::debug_log!(LOG_TAG, "drm: libinput event ignored: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mode of `width` x `height` at `hz` Hz.
    fn mode(width: i32, height: i32, hz: i32) -> ModeInfo {
        ModeInfo { width, height, refresh: hz * 1000 }
    }

    #[test]
    fn the_preferred_mode_wins() {
        let modes = [mode(2560, 1440, 60), mode(1920, 1080, 60), mode(1280, 720, 60)];
        assert_eq!(pick_mode(&modes, Some(1)), Some(1));
    }

    #[test]
    fn with_no_preferred_mode_the_largest_area_wins_over_the_refresh() {
        let modes = [mode(1920, 1080, 144), mode(2560, 1440, 60), mode(1280, 720, 60)];
        assert_eq!(pick_mode(&modes, None), Some(1));
    }

    #[test]
    fn at_the_same_size_the_higher_refresh_wins() {
        let modes = [mode(1920, 1080, 60), mode(1920, 1080, 144), mode(1920, 1080, 120)];
        assert_eq!(pick_mode(&modes, None), Some(1));
    }

    #[test]
    fn no_mode_is_none_and_a_bad_preferred_index_falls_back() {
        assert_eq!(pick_mode(&[], None), None);
        assert_eq!(pick_mode(&[], Some(0)), None);
        let modes = [mode(1280, 720, 60), mode(1920, 1080, 60)];
        assert_eq!(pick_mode(&modes, Some(5)), Some(1));
    }

    /// Records its name in a shared list when dropped.
    struct Noted(&'static str, Rc<RefCell<Vec<&'static str>>>);

    impl Drop for Noted {
        fn drop(&mut self) {
            self.1.borrow_mut().push(self.0);
        }
    }

    #[test]
    fn release_first_drops_the_gpu_before_the_event_loop_that_holds_its_clones_and_the_seat() {
        let order = Rc::new(RefCell::new(Vec::new()));
        {
            // The same declaration order as `run`: the loop (holding the seat and the
            // callbacks' clones) first, the guard after it.
            let mut event_loop: Vec<Box<dyn std::any::Any>> = vec![Box::new(Noted("seat", Rc::clone(&order)))];
            let gpu = ReleaseFirst::new(Noted("gpu", Rc::clone(&order)), "test gpu");
            event_loop.push(Box::new(gpu.share()));
            event_loop.push(Box::new(gpu.share()));
            let _ = (&event_loop, &gpu);
        }
        assert_eq!(*order.borrow(), vec!["gpu", "seat"], "the GPU goes while the seat is still open");
    }

    #[test]
    fn release_first_also_runs_while_a_panic_unwinds_and_the_clones_see_it_gone() {
        let order = Rc::new(RefCell::new(Vec::new()));
        let mut kept = None;
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let gpu = ReleaseFirst::new(Noted("gpu", Rc::clone(&order)), "test gpu");
            kept = Some(gpu.share());
            panic!("a panic in the event loop");
        }));
        assert!(unwound.is_err());
        assert_eq!(*order.borrow(), vec!["gpu"], "dropped during the unwinding");
        assert!(kept.expect("clone kept").borrow().is_none(), "a callback's clone finds the GPU released");
    }

    #[test]
    fn the_pointer_stays_on_the_output() {
        let area = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        assert_eq!(clamp_to_area(area, -5.0, 2000.0), (0.0, 1079.0));
        assert_eq!(clamp_to_area(area, 3000.0, -1.0), (1919.0, 0.0));
        assert_eq!(clamp_to_area(area, 10.5, 20.25), (10.5, 20.25));
        assert_eq!(clamp_to_area(Rect { x: 4, y: 6, w: 0, h: 0 }, 50.0, 50.0), (4.0, 6.0));
    }

    #[test]
    fn the_cursor_arrow_has_its_tip_at_the_hotspot_and_a_transparent_corner() {
        let mut image = _cursor_image().expect("the arrow is drawn");
        let bytes = crate::draw::buffer_bytes(&mut image);
        let width = usize::try_from(CURSOR_SIZE.0).unwrap();
        assert_eq!(bytes.len(), width * usize::try_from(CURSOR_SIZE.1).unwrap() * 4);
        let alpha = |x: usize, y: usize| bytes[(y * width + x) * 4 + 3];
        assert!(alpha(2, 4) > 0, "inside the arrow near the tip");
        assert_eq!(alpha(width - 1, 0), 0, "the top right corner is transparent");
    }
}
