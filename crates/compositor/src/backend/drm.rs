//! DRM backend: the compositor on a VT of the real machine. A libseat
//! session (logind or seatd) gives the DRM device and the input devices;
//! the primary GPU (udev) drives every connected connector it has a CRTC
//! for, each through its own `DrmCompositor` (GBM buffers, GLES rendering),
//! one frame per vblank of that CRTC; libinput gives the keyboard and the
//! pointer; the cursor is drawn in software with the scene. At startup the
//! first connected connector is opened at its preferred mode (`pick_mode`),
//! then the layout of `screens.json` (or every monitor side by side) is set
//! through `DrmScreens`, the `OutputBackend` of this backend; a udev change
//! of the GPU (a monitor plugged or unplugged) sets it again
//! (`State::rescan_screens`). Modelled on anvil v0.7.0 `udev.rs`, with one
//! GPU (no multi-GPU renderer), a `DrmCompositor` per CRTC made directly
//! instead of anvil's `DrmOutputManager`, its own connector scan instead of
//! `smithay-drm-extras`, no cursor or overlay plane, no direct scan-out
//! and no non-desktop (VR) connector handling.
//!
//! Ownership (rule 2): the seat is owned by the `LibSeatSessionNotifier`
//! (Smithay keeps the only strong reference there; every `LibSeatSession`,
//! in `run`, in `State::vt` and in the libinput context, is a weak
//! handle), which is the session source of the calloop event loop. The DRM
//! device state (`DrmDeviceInternal`: the restore in `AtomicDrmDevice::drop`,
//! the DRM master release in `InternalDrmDeviceFd::drop`) is shared by the
//! `DrmDevice` handle in the `Gpu` and by the `DrmDeviceNotifier`, the DRM
//! event source, and goes with the last of them. The `Gpu` (renderer,
//! one `DrmOutput` per connector that is on: its `DrmCompositor` with its
//! surface (its CRTC) and GBM allocator; the `DrmDevice` handle, one
//! libinput clone, the scene cache) is in a `ReleaseFirst` slot whose
//! clones are in the session, vblank and timer callbacks and in the
//! `DrmScreens` of `State::screens` and the `DrmInputDevices` of
//! `State::input` (calloop never runs two at once, a failed borrow is
//! logged). The `Gpu` also owns the libinput devices (each holds a clone of
//! the libinput context), so releasing it first releases them too. A `DrmOutput` is dropped when its monitor is
//! turned off or unplugged (`DrmScreens::disable`, after its output left
//! the state): the drop of its surface clears its CRTC while the session is
//! active (while paused the kernel state is left alone and the rescan of
//! the resume drops it). calloop
//! 0.14.5 drops sources only with the last `LoopHandle`, in insertion
//! order, so `run` does not rely on that: `OrderedExit`, declared after
//! the event loop and its handle, runs on a normal return, a setup error
//! and the unwinding of a panic, and (1) releases the `Gpu` (every
//! `DrmCompositor`), (2) removes the udev source, (3) removes the frame
//! timer, (4) removes the DRM event source (device state restored, DRM
//! master dropped, while the seat is still open), (5) removes the libinput
//! source (input devices closed through the seat), (6) removes the
//! session source (seat closed, VT given back). Before it, on
//! a normal return, the startup process group gets SIGTERM
//! (`child::GroupTerminator`, also run while a panic unwinds) and the
//! clients are disconnected. Each step is a `drm exit:` debug line,
//! printed once the step is done.
//!
//! Session pause (VT switched away): `State::session_paused` releases what
//! is held, libinput is suspended, the DRM device paused; input that still
//! comes is dropped, the screen captures are held (`State::set_captures_paused`:
//! they wait, answered after the resume), udev connector changes and
//! the `screens.json` part of a `reload` wait until the resume, and
//! `outputs/apply` is refused (`State::apply_layout`). Resume: libinput resumed, the DRM device
//! activated, the state of every `DrmCompositor` reset, the monitors read
//! again (a monitor unplugged meanwhile leaves, one plugged comes), the
//! captures released and every output redrawn (which answers them).
//!
//! A modeset the kernel refuses (the test commit of `use_mode`, or the
//! `DrmCompositor` of a new connector) falls back to the preferred mode of
//! the connector, reported; when that fails too the output keeps its
//! previous mode (a new connector stays off), reported. Screen captures are
//! answered for every output, on the frames of the primary output.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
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
        udev::{all_gpus, primary_gpu, UdevBackend, UdevEvent},
    },
    desktop::utils::send_frames_surface_tree,
    input::pointer::CursorImageStatus,
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale},
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            LoopHandle, LoopSignal, RegistrationToken,
        },
        drm::control::{connector, crtc, Device as ControlDevice, Mode as DrmMode, ModeFlags, ModeTypeFlags, ResourceHandles},
        input::{
            self as libinput,
            event::{DeviceEvent, EventTrait as LibinputEventTrait},
            Event as LibinputEvent, Libinput,
        },
        rustix::fs::OFlags,
    },
    utils::{DeviceFd, IsAlive, Logical, Point, Transform},
    wayland::dmabuf::{DmabufFeedbackBuilder, DmabufGlobal},
};

use super::capture::service_captures;
use super::scene::{cursor_elements, scene_elements, ErrorThrottle, SceneCache, SceneElement, CLEAR_COLOR};
use opusdm_input_config::InputSettings;
use opusdm_screen::{Layout, Mode as ScreenMode, Monitor, MonitorConfig};

use super::{announce, axis_frame, housekeeping, import_dmabufs, setup_common, stop_on_quit, LoopData};
use crate::args::Args;
use crate::child::GroupTerminator;
use crate::draw::{paint_buffer_with_alpha, DRAW_SCALE};
use crate::geometry::Rect;
use crate::input_config::{configure_all, device_added, device_removed, InputDevices};
use crate::layout::{mode_size, monitor_from_connector, rate_mode, startup_config, OutputBackend};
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

/// The pixel of the cursor image that is at the pointer position (also
/// used by `capture` for the pointer of the captures that paint cursors).
pub(super) const CURSOR_HOTSPOT: (f64, f64) = (1.0, 1.0);

/// Make and model given to the output (no EDID parsing in this stage).
const UNKNOWN: &str = "Unknown";

/// Name of the connector property that holds the EDID blob.
const EDID_PROPERTY: &str = "EDID";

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

/// One connector that is on: its output, its CRTC and its compositor.
struct DrmOutput {
    /// The output of the connector (the state owns it; this is a handle).
    output: Output,
    /// The CRTC that drives it (one per output).
    crtc: crtc::Handle,
    /// The compositor of the CRTC (its surface and GBM allocator inside).
    compositor: OutputCompositor,
    /// When the frame waiting for its vblank was queued; `None` when no
    /// frame is waiting (a new one may be rendered).
    pending_since: Option<Instant>,
}

/// What the outputs own for the whole run (see the module comment).
struct Gpu {
    /// The DRM device: paused and activated with the session.
    device: DrmDevice,
    /// Every connector that is on, the first one opened first.
    outputs: Vec<DrmOutput>,
    /// The GBM device: allocators and framebuffer exporters of new outputs.
    gbm: GbmDevice<DrmDeviceFd>,
    /// The GLES renderer on the GBM device.
    renderer: GlesRenderer,
    /// What the scene keeps between frames (snap preview, title bars).
    scene: SceneCache,
    /// Rate limit of the frame error logs.
    errors: ErrorThrottle,
    /// The software cursor image (`None` when drawing it failed, logged:
    /// then only client cursor surfaces are shown).
    cursor: Option<MemoryRenderBuffer>,
    /// False while the session is paused: nothing is rendered.
    active: bool,
    /// True while the outputs are powered off (`DrmScreens::set_power`):
    /// nothing is rendered or queued (a queued frame would light the CRTC
    /// again) until the power on.
    powered_off: bool,
    /// The libinput context (one clone; the other is in the libinput event
    /// source): suspended and resumed with the session.
    libinput: Libinput,
    /// The libinput devices, from their device added event to their device
    /// removed event (`input_config::device_added`): they get the pointer
    /// settings of `input.json` (through `DrmInputDevices`). Each holds a
    /// clone of the libinput context, so they are released with the `Gpu`,
    /// at the first step of the exit.
    input_devices: Vec<libinput::Device>,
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
pub fn run(args: &Args, xwayland: bool) -> Result<(), String> {
    let (mut session, session_notifier) =
        LibSeatSession::new().map_err(|e| format!("drm: cannot open a seat session (libseat): {e}"))?;
    opusdm_ipc::debug_log!(LOG_TAG, "drm: seat {} opened, active {}", session.seat(), session.is_active());
    let mut libinput = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput
        .udev_assign_seat(&session.seat())
        .map_err(|()| format!("drm: libinput cannot take the input devices of seat {}", session.seat()))?;
    let Opened { mut gpu, notifier: drm_notifier, output } = _open_output(&mut session, libinput.clone())?;
    let gpu_id = gpu.device.device_id();
    let initial_layout = _initial_layout(&output);
    let common = setup_common(output, xwayland)?;
    let mut event_loop = common.event_loop;
    let mut state = common.state;
    state.vt = Some(Box::new(SeatVt(session.clone())));
    gpu.active = session.is_active();
    state.shm_state.update_formats(gpu.renderer.shm_formats());
    let _dmabuf_global = _create_dmabuf_global(&gpu, &mut state);
    let handle = event_loop.handle();
    // Declared after the event loop and its handle: on any return and while a panic unwinds it
    // releases the GPU, then removes the sources in reverse order (see the module comment).
    let mut exit = OrderedExit::new(handle.clone(), ReleaseFirst::new(gpu, "GPU (renderer, compositor, DRM device handle, libinput)"));
    let session_gpu = exit.share();
    let token = handle
        .insert_source(session_notifier, move |event, _, data: &mut LoopData| _on_session(&session_gpu, data, event))
        .map_err(|e| format!("drm: session source: {e}"))?;
    exit.push(token, "session source removed: seat closed, VT given back");
    state.input.devices = Some(Box::new(DrmInputDevices { gpu: exit.share() }));
    state.apply_input_at_startup(&crate::input_config::input_path());
    // The devices libinput opened at udev_assign_seat get input.json now, not at the first input event.
    if let Some(mut gpu) = _borrow(&exit.share(), "startup input devices") {
        _take_queued_devices(&mut gpu, state.input.settings.as_ref(), "startup");
    }
    let input_gpu = exit.share();
    let token = handle
        .insert_source(LibinputInputBackend::new(libinput), move |event, _, data: &mut LoopData| _on_input(&input_gpu, &mut data.state, event))
        .map_err(|e| format!("drm: libinput source: {e}"))?;
    exit.push(token, "libinput source removed: input devices closed through the seat");
    let vblank_gpu = exit.share();
    let token = handle
        .insert_source(drm_notifier, move |event, _, data: &mut LoopData| _on_drm_event(&vblank_gpu, data, event))
        .map_err(|e| format!("drm: DRM event source: {e}"))?;
    exit.push(token, "DRM event source removed: DRM device state restored, DRM master dropped");
    let signal = event_loop.get_signal();
    let tick_gpu = exit.share();
    let token = handle
        .insert_source(Timer::immediate(), move |_, _, data: &mut LoopData| _tick(&tick_gpu, data, &signal))
        .map_err(|e| format!("drm: frame timer: {e}"))?;
    exit.push(token, "frame timer removed");
    match UdevBackend::new(session.seat()) {
        Ok(udev) => {
            let token = handle
                .insert_source(udev, move |event, _, data: &mut LoopData| _on_udev(gpu_id, data, event))
                .map_err(|e| format!("drm: udev source: {e}"))?;
            exit.push(token, "udev source removed");
        }
        Err(e) => opusdm_ipc::err_log!(LOG_TAG, "drm: no udev monitor ({e}): monitors plugged or unplugged are not seen until a restart"),
    }
    state.set_output_backend(Box::new(DrmScreens { gpu: exit.share() }), initial_layout);
    // Every connected monitor, as screens.json saves them (else side by side); problems are logged.
    state.rescan_screens(true);
    announce(&mut state, args, &common.socket_name, true)?;
    // Dropped on any return and while a panic unwinds: the hub never outlives the compositor.
    let children = GroupTerminator::new(state.startup.as_ref().map(std::process::Child::id));
    let mut data = LoopData { state, display: common.display };
    let result = event_loop.run(None, &mut data, |_| {}).map_err(|e| format!("drm: event loop: {e}"));
    opusdm_ipc::debug_log!(LOG_TAG, "drm exit: loop ended");
    // Xwayland goes first, while the clients and the seat are still there (`stop_xwayland`).
    data.state.stop_xwayland();
    drop(children);
    drop(data);
    opusdm_ipc::debug_log!(LOG_TAG, "drm exit: clients disconnected");
    drop(exit);
    drop(handle);
    drop(event_loop);
    drop(session);
    result
}

/// The exit of the DRM backend in the order the hardware needs, run when
/// dropped (a normal return, a setup error, the unwinding of a panic):
/// first the GPU (`ReleaseFirst`: renderer, compositor and its DRM
/// surface, the `DrmDevice` handle, the GBM device, one libinput clone),
/// then the event sources in the reverse order of their insertion, each
/// removed with `LoopHandle::remove`, which drops it at once. calloop
/// 0.14.5 would otherwise drop them only with the last `LoopHandle`, in
/// insertion order, so the seat (owned by the session source) would close
/// before the DRM event source, which holds the last
/// `Arc<DrmDeviceInternal>`: the device restore (`AtomicDrmDevice::drop`)
/// and the DRM master release (`InternalDrmDeviceFd::drop`) would come
/// after the seat is gone. Each step is a `drm exit:` debug line, printed
/// once the step is done.
struct OrderedExit<'l, D, T> {
    /// A handle of the event loop that holds the sources.
    handle: LoopHandle<'l, D>,
    /// The GPU, released first.
    gpu: Option<ReleaseFirst<T>>,
    /// The sources in insertion order, with the log line of their removal.
    sources: Vec<(RegistrationToken, &'static str)>,
}

impl<'l, D, T> OrderedExit<'l, D, T> {
    /// An exit guard for the sources of `handle` and the GPU `gpu`.
    fn new(handle: LoopHandle<'l, D>, gpu: ReleaseFirst<T>) -> OrderedExit<'l, D, T> {
        OrderedExit { handle, gpu: Some(gpu), sources: Vec::new() }
    }

    /// A clone of the shared GPU slot for a callback (empty once released).
    fn share(&self) -> Rc<RefCell<Option<T>>> {
        match &self.gpu {
            Some(gpu) => gpu.share(),
            None => Rc::new(RefCell::new(None)),
        }
    }

    /// Records the source `token` (inserted after the ones already
    /// recorded), removed at exit before them; `done` is the log line of its removal.
    fn push(&mut self, token: RegistrationToken, done: &'static str) {
        self.sources.push((token, done));
    }
}

impl<D, T> Drop for OrderedExit<'_, D, T> {
    /// Releases the GPU, then removes the sources, the last inserted first.
    fn drop(&mut self) {
        drop(self.gpu.take());
        while let Some((token, done)) = self.sources.pop() {
            self.handle.remove(token);
            opusdm_ipc::debug_log!(LOG_TAG, "drm exit: {done}");
        }
    }
}

/// Shares a value with event loop callbacks (`share` hands out clones of
/// the `Rc`) and drops it when the guard itself is dropped, whatever
/// clones are still alive: the callbacks then find it gone (logged). Lets
/// `OrderedExit` drop the `Gpu` first, before the sources whose callbacks
/// hold the clones.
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
/// first connected connector (`libinput` is kept in the `Gpu` for the
/// session pause and resume): DRM device, GBM device, EGL / GLES renderer,
/// the output at the chosen mode and its `DrmCompositor`. Every failure is
/// an error naming the step (the caller returns it; the drops give the VT
/// back).
fn _open_output(session: &mut LibSeatSession, libinput: Libinput) -> Result<Opened, String> {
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
    let compositor = _new_compositor(&mut device, &gbm, &renderer, &output, &connector, crtc, mode)?;
    let first = DrmOutput { output: output.clone(), crtc, compositor, pending_since: None };
    let cursor = match cursor_image() {
        Ok(image) => Some(image),
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "drm: software cursor not drawn ({e}): only client cursors are shown");
            None
        }
    };
    let gpu = Gpu {
        device,
        outputs: vec![first],
        gbm,
        renderer,
        scene: SceneCache::default(),
        errors: ErrorThrottle::default(),
        cursor,
        active: true,
        powered_off: false,
        libinput,
        input_devices: Vec::new(),
    };
    Ok(Opened { gpu, notifier, output })
}

/// The `DrmCompositor` of `output` on the connector `info` driven by
/// `crtc` at `mode`: its DRM surface (the test commit of the mode), a GBM
/// allocator and exporter, no cursor or overlay plane. Every failure is an
/// error naming the output.
fn _new_compositor(
    device: &mut DrmDevice,
    gbm: &GbmDevice<DrmDeviceFd>,
    renderer: &GlesRenderer,
    output: &Output,
    info: &connector::Info,
    crtc: crtc::Handle,
    mode: DrmMode,
) -> Result<OutputCompositor, String> {
    let surface = device
        .create_surface(crtc, mode, &[info.handle()])
        .map_err(|e| format!("drm: surface of {}: {e}", output.name()))?;
    let mut planes = surface.planes().clone();
    planes.cursor.clear();
    planes.overlay.clear();
    let allocator = GbmAllocator::new(gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
    let exporter = GbmFramebufferExporter::new(gbm.clone(), None);
    let render_formats = renderer.egl_context().dmabuf_render_formats().clone();
    OutputCompositor::new(output, surface, Some(planes), allocator, exporter, COLOR_FORMATS, render_formats, device.cursor_size(), None)
        .map_err(|e| format!("drm: compositor of {}: {e}", output.name()))
}

/// The layout of the output opened by `_open_output` before the state
/// existed: on at its mode, at the origin, primary (the EDID id is the
/// name until the first `rescan_screens` reads the monitors).
fn _initial_layout(output: &Output) -> Layout {
    let mode = output.current_mode().map(mode_size).unwrap_or((0, 0));
    Layout { monitors: vec![startup_config(&output.name(), &output.name(), mode, (0, 0), true)] }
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
        match _crtc_for(device, &resources, &info, &[]) {
            Some(crtc) => return Ok((info, crtc)),
            None => opusdm_ipc::err_log!(LOG_TAG, "drm: {name} is connected but has no CRTC, skipped"),
        }
    }
    Err("drm: no connected monitor with a mode and a CRTC".to_string())
}

/// The first CRTC an encoder of `info` can drive that is not in `used`.
fn _crtc_for(device: &DrmDevice, resources: &ResourceHandles, info: &connector::Info, used: &[crtc::Handle]) -> Option<crtc::Handle> {
    info.encoders()
        .iter()
        .filter_map(|handle| match device.get_encoder(*handle) {
            Ok(encoder) => Some(encoder),
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "drm: encoder {handle:?} not read: {e}");
                None
            }
        })
        .find_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()).into_iter().find(|c| !used.contains(c)))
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
/// `CURSOR_HOTSPOT` (also drawn by the nested backend into the captures
/// that paint cursors).
pub(super) fn cursor_image() -> Result<MemoryRenderBuffer, String> {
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
/// every output that awaits no vblank, and does the shared housekeeping. A
/// vblank that did not come within `VBLANK_TIMEOUT` is treated as lost:
/// the queued frame is marked shown with `DrmCompositor::frame_submitted`
/// (the call a vblank makes; Smithay 0.7.0 only submits a new frame once
/// the pending one is cleared that way) and rendering goes on. Logged each
/// time: a frozen screen shows as these lines repeating. The buffer shown
/// before then goes back to the swapchain and may be drawn into while it is
/// still scanned out (a possible single torn frame); a real vblank that
/// comes late after that may also give one logged queue error. Not
/// verified on hardware (no lost vblank seen yet).
fn _tick(gpu: &SharedGpu, data: &mut LoopData, signal: &LoopSignal) -> TimeoutAction {
    if stop_on_quit(data, signal) { return TimeoutAction::Drop; }
    if let Some(mut gpu) = _borrow(gpu, "frame tick") {
        for out in &mut gpu.outputs {
            let Some(since) = out.pending_since.filter(|t| t.elapsed() >= VBLANK_TIMEOUT) else { continue };
            opusdm_ipc::err_log!(LOG_TAG, "drm: {}: no vblank {} ms after the last queued frame: marking it shown and rendering on (if this repeats the screen is frozen: DRM device lost?)", out.output.name(), since.elapsed().as_millis());
            if let Err(e) = out.compositor.frame_submitted() {
                opusdm_ipc::err_log!(LOG_TAG, "drm: {}: the frame without a vblank could not be marked shown: {e}", out.output.name());
            }
            out.pending_since = None;
        }
        _frame(&mut gpu, data, None);
    }
    housekeeping(data);
    TimeoutAction::ToDuration(TICK)
}

/// A DRM event: a vblank ends the frame its CRTC waited for and that
/// output is rendered again at once; an error of the device is logged.
fn _on_drm_event(gpu: &SharedGpu, data: &mut LoopData, event: DrmEvent) {
    match event {
        DrmEvent::VBlank(crtc) => {
            let Some(mut gpu) = _borrow(gpu, "vblank") else { return };
            let Gpu { outputs, errors, .. } = &mut *gpu;
            let Some(out) = outputs.iter_mut().find(|o| o.crtc == crtc) else {
                opusdm_ipc::debug_log!(LOG_TAG, "drm: vblank of CRTC {crtc:?}, which drives no output now (turned off), ignored");
                return;
            };
            if let Err(e) = out.compositor.frame_submitted() {
                errors.log("frame submitted", &e.to_string());
            }
            out.pending_since = None;
            _frame(&mut gpu, data, Some(crtc));
        }
        DrmEvent::Error(e) => opusdm_ipc::err_log!(LOG_TAG, "drm: device error: {e}"),
    }
}

/// One frame: nothing while the session is paused (the waiting screen
/// captures stay queued, `State::set_captures_paused`); else imports the client dmabufs and renders the output of
/// `only` (a vblank), or every output that awaits no vblank (`None`). The
/// primary output's render also answers the screen captures (of every
/// output: one offscreen render each, `service_captures`) and sends the
/// frame callbacks (so clients follow the vblanks of one output); with no
/// `DrmOutput` for the primary output (never expected, logged) every frame
/// does that.
fn _frame(gpu: &mut Gpu, data: &mut LoopData, only: Option<crtc::Handle>) {
    // Not a failure: the captures wait for the resume (logged once by `set_captures_paused`).
    if !gpu.active { return; }
    // Not a failure: the outputs are off (`set_power`), the captures wait for the power on.
    if gpu.powered_off { return; }
    import_dmabufs(&mut gpu.renderer, &mut data.state);
    _reset_dead_cursor(&mut data.state);
    let primary = data.state.outputs.primary().clone();
    let Gpu { outputs, renderer, scene, errors, cursor, .. } = gpu;
    let has_primary = outputs.iter().any(|o| o.output == primary);
    if !has_primary {
        errors.log("primary output", &format!("{} has no DRM output: frame callbacks sent every frame", primary.name()));
    }
    let parts = scene.parts(&mut data.state, errors);
    let mut primary_drawn = false;
    let mut drawn = Vec::new();
    for out in outputs.iter_mut() {
        let wanted = match only {
            Some(crtc) => out.crtc == crtc,
            None => out.pending_since.is_none(),
        };
        if !wanted { continue; }
        if _render(out, renderer, &data.state, cursor.as_ref(), &parts, errors) {
            drawn.push(out.output.clone());
        }
        primary_drawn |= out.output == primary;
    }
    for output in &drawn { data.state.lock_frame_drawn(output); }
    if primary_drawn || !has_primary {
        service_captures(renderer, &mut data.state, &parts, errors, cursor.as_ref());
        data.state.send_frames();
        _send_cursor_frame(&data.state);
    }
}

/// Renders the scene of `out` with the cursor in front through its
/// `DrmCompositor` and queues the frame when something changed (its vblank
/// is then awaited). A failure is logged (rate limited) and the frame is
/// skipped. Returns whether the output shows this scene (rendered, queued
/// or unchanged).
fn _render(
    out: &mut DrmOutput,
    renderer: &mut GlesRenderer,
    state: &State,
    cursor: Option<&MemoryRenderBuffer>,
    parts: &super::scene::SceneParts,
    errors: &mut ErrorThrottle,
) -> bool {
    let mut elements = _pointer_elements(renderer, state, &out.output, cursor, errors);
    elements.extend(scene_elements(renderer, state, &out.output, parts, errors, out.output.current_scale().fractional_scale()));
    let changed = match out.compositor.render_frame(renderer, &elements, CLEAR_COLOR, FrameFlags::empty()) {
        Ok(result) => !result.is_empty,
        Err(e) => {
            errors.log("frame render", &e.to_string());
            return false;
        }
    };
    if !changed { return true; }
    match out.compositor.queue_frame(()) {
        Ok(()) => {
            out.pending_since = Some(Instant::now());
            true
        }
        Err(e) => {
            errors.log("frame queue", &e.to_string());
            false
        }
    }
}

/// The elements drawn with the pointer on `output`, front to back: the
/// software arrow for a named cursor (every named cursor is the arrow in
/// this stage; off the output it is simply not seen), then
/// `cursor_elements` (client cursor surface, drag icon).
fn _pointer_elements(
    renderer: &mut GlesRenderer,
    state: &State,
    output: &Output,
    arrow: Option<&MemoryRenderBuffer>,
    errors: &mut ErrorThrottle,
) -> Vec<SceneElement<GlesRenderer>> {
    let mut elements = Vec::new();
    let named = matches!(state.cursor_status, CursorImageStatus::Named(_));
    if let (true, Some(arrow), Some(pointer)) = (named, arrow, state.seat.get_pointer()) {
        let area = state.output_rect(output);
        let origin = Point::<f64, Logical>::from((f64::from(area.x), f64::from(area.y)));
        let scale = output.current_scale().fractional_scale();
        let loc = pointer.current_location() - origin - Point::from(CURSOR_HOTSPOT);
        match MemoryRenderBufferRenderElement::from_buffer(renderer, loc.to_physical(scale), arrow, None, None, None, Kind::Cursor) {
            Ok(element) => elements.push(SceneElement::Image(element)),
            Err(e) => errors.log("cursor texture", &e.to_string()),
        }
    }
    elements.extend(cursor_elements(renderer, state, output, errors, output.current_scale().fractional_scale()));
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
    let output = state.outputs.primary();
    send_frames_surface_tree(surface, output, state.start_time.elapsed(), Some(Duration::ZERO), |_, _| Some(output.clone()));
}

/// A session event: pause (VT switched away) or activate (VT back). On
/// activate the monitors are read again once the GPU is active (a monitor
/// may have been plugged or unplugged meanwhile: its udev change was
/// left for now), then every output is redrawn.
fn _on_session(gpu: &SharedGpu, data: &mut LoopData, event: SessionEvent) {
    match event {
        SessionEvent::PauseSession => {
            let Some(mut gpu) = _borrow(gpu, "session pause") else { return };
            data.state.session_paused();
            gpu.libinput.suspend();
            gpu.device.pause();
            gpu.active = false;
            data.state.set_captures_paused(true);
            opusdm_ipc::debug_log!(LOG_TAG, "drm: session paused: input suspended, DRM device paused, captures held");
        }
        SessionEvent::ActivateSession => {
            {
                let Some(mut gpu) = _borrow(gpu, "session activate") else { return };
                if gpu.libinput.resume().is_err() {
                    opusdm_ipc::err_log!(LOG_TAG, "drm: libinput did not resume: no input until the next VT switch (Ctrl+Alt+Fn needs input: switch with chvt from another VT)");
                }
                // The devices the resume added again get input.json now, not at the first input event.
                _take_queued_devices(&mut gpu, data.state.input.settings.as_ref(), "session resume");
                if let Err(e) = gpu.device.activate(false) {
                    opusdm_ipc::err_log!(LOG_TAG, "drm: DRM device not activated: {e}");
                }
                for out in &mut gpu.outputs {
                    if let Err(e) = out.compositor.reset_state() {
                        opusdm_ipc::err_log!(LOG_TAG, "drm: {}: compositor state not reset: {e}", out.output.name());
                    }
                    out.compositor.reset_buffers();
                    out.pending_since = None;
                }
                gpu.active = true;
            }
            data.state.session_resumed();
            data.state.rescan_screens(false);
            // After the rescan: a held capture of an output gone meanwhile fails (logged), the others get the redraw below.
            data.state.set_captures_paused(false);
            opusdm_ipc::debug_log!(LOG_TAG, "drm: session active again: input resumed, monitors read again, full redraw");
            if let Some(mut gpu) = _borrow(gpu, "session redraw") {
                _frame(&mut gpu, data, None);
            }
        }
    }
}

/// A udev event: a change of the GPU `gpu_id` (a connector plugged or
/// unplugged) reads the monitors again and sets their layout
/// (`State::rescan_screens`), or waits for the session resume while the
/// session is paused; other GPUs are ignored (one GPU), logged.
fn _on_udev(gpu_id: libc::dev_t, data: &mut LoopData, event: UdevEvent) {
    match event {
        UdevEvent::Changed { device_id } if device_id == gpu_id => {
            if !data.state.session_active {
                opusdm_ipc::debug_log!(LOG_TAG, "drm: connectors changed while the session is paused: read again at the resume");
                return;
            }
            opusdm_ipc::debug_log!(LOG_TAG, "drm: connectors changed, reading the monitors again");
            data.state.rescan_screens(false);
        }
        UdevEvent::Changed { device_id } => opusdm_ipc::debug_log!(LOG_TAG, "drm: udev change of another GPU ({device_id}), ignored"),
        UdevEvent::Added { device_id, path } => opusdm_ipc::debug_log!(LOG_TAG, "drm: GPU {device_id} ({}) added, ignored (one GPU)", path.display()),
        UdevEvent::Removed { device_id } if device_id == gpu_id => {
            opusdm_ipc::err_log!(LOG_TAG, "drm: the GPU was removed: nothing can be shown any more");
        }
        UdevEvent::Removed { device_id } => opusdm_ipc::debug_log!(LOG_TAG, "drm: GPU {device_id} removed, ignored (not ours)"),
    }
}

/// The `OutputBackend` of the DRM backend: the connectors of the GPU. It
/// holds a clone of the shared GPU slot (`ReleaseFirst`): once the GPU is
/// released every call fails, logged.
struct DrmScreens {
    /// The shared GPU.
    gpu: SharedGpu,
}

impl OutputBackend for DrmScreens {
    /// Every connected connector that lists a mode (`_monitor_of`), its
    /// state probed again by the kernel when `probe` (slow), else as the
    /// kernel knows it.
    fn monitors(&mut self, probe: bool) -> Result<Vec<Monitor>, String> {
        let gpu = _borrow(&self.gpu, "monitors").ok_or("the GPU is not available")?;
        let resources = gpu.device.resource_handles().map_err(|e| format!("resources of the device: {e}"))?;
        let mut monitors = Vec::new();
        for handle in resources.connectors() {
            let info = match gpu.device.get_connector(*handle, probe) {
                Ok(info) => info,
                Err(e) => {
                    opusdm_ipc::err_log!(LOG_TAG, "drm: connector {handle:?} not read: {e}");
                    continue;
                }
            };
            if info.state() != connector::State::Connected { continue; }
            if info.modes().is_empty() {
                opusdm_ipc::err_log!(LOG_TAG, "drm: {} is connected but offers no mode, left out", _connector_name(&info));
                continue;
            }
            monitors.push(_monitor_of(&gpu.device, &info));
        }
        Ok(monitors)
    }

    /// The output of the connector `name` at its preferred mode.
    fn new_output(&mut self, name: &str) -> Result<Output, String> {
        let gpu = _borrow(&self.gpu, "new output").ok_or("the GPU is not available")?;
        let info = _connector_named(&gpu.device, name)?;
        Ok(_output_for(&info, _chosen_mode(&info)?))
    }

    /// Sets the mode of `config` (`_drm_mode_for`) on the connector of
    /// `output`: `use_mode` (a test commit) on an output that is on, a new
    /// `DrmCompositor` on a free CRTC for one that is off. A refused mode
    /// falls back to the preferred mode (reported); when that fails too the
    /// output keeps its mode (an output that was off stays off): an error.
    fn enable(&mut self, output: &Output, config: &mut MonitorConfig) -> Result<(OutputMode, Option<String>), String> {
        let mut gpu = _borrow(&self.gpu, "enable").ok_or("the GPU is not available")?;
        if !gpu.active { return Err("the session is paused: no modeset now".to_string()); }
        let info = _connector_named(&gpu.device, &config.name)?;
        let preferred = _chosen_mode(&info)?;
        let wanted = _drm_mode_for(&info, config).unwrap_or_else(|| {
            opusdm_ipc::err_log!(LOG_TAG, "drm: {} has no {}x{} mode, its preferred mode is tried", config.name, config.mode.0, config.mode.1);
            preferred
        });
        // The transform is set by the state once the mode is set (`change_outputs`, `_new_output`).
        let (used, note) = match gpu.outputs.iter_mut().find(|o| o.output == *output) {
            Some(out) => _change_mode(out, wanted, preferred)?,
            None => _open_connector(&mut gpu, output, &info, wanted, preferred)?,
        };
        if used != wanted {
            config.mode = (u32::from(used.size().0), u32::from(used.size().1));
            config.rate = None;
        }
        Ok((OutputMode::from(used), note))
    }

    /// Drops the `DrmOutput` of `name` (its surface clears its CRTC);
    /// logged.
    fn disable(&mut self, name: &str) {
        let Some(mut gpu) = _borrow(&self.gpu, "disable") else { return };
        let before = gpu.outputs.len();
        gpu.outputs.retain(|o| o.output.name() != name);
        if gpu.outputs.len() == before {
            opusdm_ipc::err_log!(LOG_TAG, "drm: {name} turned off, but it had no DRM output");
        } else {
            opusdm_ipc::debug_log!(LOG_TAG, "drm: {name} turned off, its CRTC released");
        }
    }

    /// Off: `DrmCompositor::clear` on every output (DPMS off, planes
    /// disabled, the pending frame dropped) and no frame rendered until the
    /// power on; while the session is paused the kernel is not touched,
    /// only the flag is set (the CRTCs belong to another VT). On: the
    /// state of every `DrmCompositor` reset and its buffers dropped (as at
    /// a session resume: the next render is a full one, its commit sets
    /// the mode again), rendered from the next frame tick. A failure on one
    /// output is logged and the others go on.
    fn set_power(&mut self, on: bool) -> Result<(), String> {
        let mut gpu = _borrow(&self.gpu, "outputs power").ok_or("the GPU is not available")?;
        if !on {
            gpu.powered_off = true;
            if !gpu.active {
                opusdm_ipc::debug_log!(LOG_TAG, "drm: outputs power off while the session is paused: nothing rendered from the resume on");
                return Ok(());
            }
            for out in &mut gpu.outputs {
                match out.compositor.clear() {
                    Ok(()) => opusdm_ipc::debug_log!(LOG_TAG, "drm: {} powered off (CRTC {:?} cleared)", out.output.name(), out.crtc),
                    Err(e) => opusdm_ipc::err_log!(LOG_TAG, "drm: {}: power off failed ({e}): it keeps showing its last frame", out.output.name()),
                }
                out.pending_since = None;
            }
            return Ok(());
        }
        gpu.powered_off = false;
        for out in &mut gpu.outputs {
            if let Err(e) = out.compositor.reset_state() {
                opusdm_ipc::err_log!(LOG_TAG, "drm: {}: compositor state not reset at power on: {e}", out.output.name());
            }
            out.compositor.reset_buffers();
            out.pending_since = None;
            opusdm_ipc::debug_log!(LOG_TAG, "drm: {} powered on, full redraw at the next frame", out.output.name());
        }
        Ok(())
    }
}

/// `use_mode` of `wanted` on `out` (nothing when it is the mode set now),
/// else of `preferred`: the mode set and the problem of a fallback; an
/// error when both are refused (the mode set before is kept).
fn _change_mode(out: &mut DrmOutput, wanted: DrmMode, preferred: DrmMode) -> Result<(DrmMode, Option<String>), String> {
    if out.compositor.pending_mode() == wanted { return Ok((wanted, None)); }
    let name = out.output.name();
    let refused = match out.compositor.use_mode(wanted) {
        Ok(()) => {
            opusdm_ipc::debug_log!(LOG_TAG, "drm: {name} set to {}", _mode_text(wanted));
            return Ok((wanted, None));
        }
        Err(e) => format!("the kernel refused {} ({e})", _mode_text(wanted)),
    };
    if preferred == wanted { return Err(format!("{refused}: the previous mode is kept")); }
    match out.compositor.use_mode(preferred) {
        Ok(()) => Ok((preferred, Some(format!("{refused}: its preferred mode {} is used", _mode_text(preferred))))),
        Err(e) => Err(format!("{refused}, and its preferred mode {} too ({e}): the previous mode is kept", _mode_text(preferred))),
    }
}

/// Turns on the connector `info` of `output` on a free CRTC at `wanted`,
/// else at `preferred`: a new `DrmOutput` in `gpu`; the mode set and the
/// problem of a fallback; an error when both fail (the connector stays
/// off).
fn _open_connector(gpu: &mut Gpu, output: &Output, info: &connector::Info, wanted: DrmMode, preferred: DrmMode) -> Result<(DrmMode, Option<String>), String> {
    let resources = gpu.device.resource_handles().map_err(|e| format!("resources of the device: {e}"))?;
    let used: Vec<crtc::Handle> = gpu.outputs.iter().map(|o| o.crtc).collect();
    let crtc = _crtc_for(&gpu.device, &resources, info, &used).ok_or("no free CRTC for it (every CRTC drives another monitor)")?;
    let mut note = None;
    let mut attempt = |mode: DrmMode| {
        output.change_current_state(Some(OutputMode::from(mode)), None, None, None);
        _new_compositor(&mut gpu.device, &gpu.gbm, &gpu.renderer, output, info, crtc, mode)
    };
    let (mode, compositor) = match attempt(wanted) {
        Ok(compositor) => (wanted, compositor),
        Err(e) if preferred != wanted => {
            let compositor = attempt(preferred).map_err(|e2| format!("{} refused ({e}), its preferred mode {} too ({e2}): left off", _mode_text(wanted), _mode_text(preferred)))?;
            note = Some(format!("{} refused ({e}): its preferred mode {} is used", _mode_text(wanted), _mode_text(preferred)));
            (preferred, compositor)
        }
        Err(e) => return Err(format!("{} refused ({e}): left off", _mode_text(wanted))),
    };
    opusdm_ipc::debug_log!(LOG_TAG, "drm: {} turned on at {} on CRTC {crtc:?}", output.name(), _mode_text(mode));
    gpu.outputs.push(DrmOutput { output: output.clone(), crtc, compositor, pending_since: None });
    Ok((mode, note))
}

/// `WxH@Hz` of `mode`, for the logs.
fn _mode_text(mode: DrmMode) -> String {
    format!("{}x{}@{:.2}", mode.size().0, mode.size().1, _rate_hz(mode))
}

/// The refresh rate of `mode` in Hz.
fn _rate_hz(mode: DrmMode) -> f64 {
    f64::from(OutputMode::from(mode).refresh) / 1000.0
}

/// The connected connector named `name` (`eDP-1`), read now.
fn _connector_named(device: &DrmDevice, name: &str) -> Result<connector::Info, String> {
    let resources = device.resource_handles().map_err(|e| format!("resources of the device: {e}"))?;
    resources
        .connectors()
        .iter()
        .filter_map(|handle| device.get_connector(*handle, false).ok())
        .find(|info| _connector_name(info) == name && info.state() == connector::State::Connected)
        .ok_or_else(|| format!("no connected connector named {name}"))
}

/// The monitor of the connected connector `info`: its EDID (the `EDID`
/// property blob; none when it cannot be read, logged), its progressive
/// modes and the size of its preferred one (`monitor_from_connector`).
fn _monitor_of(device: &DrmDevice, info: &connector::Info) -> Monitor {
    let name = _connector_name(info);
    let modes: Vec<(u32, u32, f64)> = info
        .modes()
        .iter()
        .filter(|m| !m.flags().contains(ModeFlags::INTERLACE))
        .map(|m| (u32::from(m.size().0), u32::from(m.size().1), _rate_hz(*m)))
        .collect();
    let preferred = info.modes().iter().find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED)).map(|m| (u32::from(m.size().0), u32::from(m.size().1)));
    let edid = _edid_of(device, info.handle());
    if edid.is_none() {
        opusdm_ipc::debug_log!(LOG_TAG, "drm: {name} has no readable EDID: its id is its name");
    }
    monitor_from_connector(&name, edid.as_deref(), &modes, preferred)
}

/// The EDID blob of the connector `handle`; `None` when it has none or it
/// cannot be read.
fn _edid_of(device: &DrmDevice, handle: connector::Handle) -> Option<Vec<u8>> {
    let props = device.get_properties(handle).ok()?;
    let (ids, values) = props.as_props_and_values();
    let index = ids.iter().position(|id| device.get_property(*id).is_ok_and(|p| p.name().to_str() == Ok(EDID_PROPERTY)))?;
    let blob = *values.get(index)?;
    if blob == 0 { return None; }
    device.get_property_blob(blob).ok()
}

/// The mode of the connector `info` for `config`: of its resolution (not
/// interlaced), at the rate nearest to `config.rate` (`rate_mode`); with
/// no rate asked the preferred mode when it has that resolution, else the
/// fastest. `None` when the connector has no mode of that resolution.
fn _drm_mode_for(info: &connector::Info, config: &MonitorConfig) -> Option<DrmMode> {
    let candidates: Vec<DrmMode> = info
        .modes()
        .iter()
        .copied()
        .filter(|m| !m.flags().contains(ModeFlags::INTERLACE) && (u32::from(m.size().0), u32::from(m.size().1)) == config.mode)
        .collect();
    if config.rate.is_none() {
        if let Some(preferred) = candidates.iter().find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED)) {
            return Some(*preferred);
        }
    }
    let mut rates: Vec<f64> = candidates.iter().map(|m| _rate_hz(*m)).collect();
    rates.sort_by(|a, b| b.total_cmp(a));
    let target = rate_mode(&ScreenMode { width: config.mode.0, height: config.mode.1, rates }, config.rate);
    candidates.into_iter().min_by(|a, b| (_rate_hz(*a) - target).abs().total_cmp(&(_rate_hz(*b) - target).abs()))
}

/// Takes the events libinput has queued but not signalled on its fd (the
/// devices opened by `udev_assign_seat` at startup, or added again by a
/// session resume): smithay's libinput source reads them only when the fd
/// becomes readable, at the first input event, so the devices would keep
/// the libinput defaults until then. Device added / removed events update
/// the devices of `gpu` (a device added gets `settings`, the ones applied
/// last); any other event is dropped, traced (the session has just started
/// or resumed). `when` names the caller in the log.
fn _take_queued_devices(gpu: &mut Gpu, settings: Option<&InputSettings>, when: &str) {
    if let Err(e) = gpu.libinput.dispatch() {
        opusdm_ipc::err_log!(LOG_TAG, "drm: {when}: libinput dispatch failed ({e}): the devices get input.json at their first event");
        return;
    }
    let (mut added, mut dropped) = (0, 0);
    let mut queued = Vec::new();
    queued.extend(&mut gpu.libinput);
    for event in queued {
        match event {
            LibinputEvent::Device(DeviceEvent::Added(e)) => {
                added += 1;
                device_added(&mut gpu.input_devices, LibinputEventTrait::device(&e), settings);
            }
            LibinputEvent::Device(DeviceEvent::Removed(e)) => device_removed(&mut gpu.input_devices, &LibinputEventTrait::device(&e)),
            other => {
                dropped += 1;
                opusdm_ipc::debug_log!(LOG_TAG, "drm: {when}: queued libinput event dropped: {other:?}");
            }
        }
    }
    opusdm_ipc::debug_log!(LOG_TAG, "drm: {when}: {added} input devices added ({} kept), {dropped} other queued events dropped", gpu.input_devices.len());
}

/// The libinput devices of the DRM backend, as `State::input` reaches
/// them: a handle to the shared `Gpu` that owns them (as `DrmScreens`).
struct DrmInputDevices {
    /// The shared GPU.
    gpu: SharedGpu,
}

impl InputDevices for DrmInputDevices {
    /// Gives `settings` to every device of the `Gpu`; a GPU that cannot be
    /// borrowed (logged by `_borrow`) is reported.
    fn configure_all(&mut self, settings: &InputSettings) -> Vec<String> {
        let Some(mut gpu) = _borrow(&self.gpu, "input settings") else {
            return vec!["the input devices are not available: pointer settings not applied".to_string()];
        };
        configure_all(&mut gpu.input_devices, settings)
    }

    /// The devices of the `Gpu` (0 when it cannot be borrowed).
    fn count(&self) -> usize {
        self.gpu.try_borrow().ok().and_then(|g| g.as_ref().map(|g| g.input_devices.len())).unwrap_or(0)
    }
}

/// One libinput event, in output (= space) coordinates; dropped (logged)
/// while the session is paused, so the releases libinput sends on suspend
/// are not sent twice (`State::session_paused` already released them).
fn _on_input(gpu: &SharedGpu, state: &mut State, event: InputEvent<LibinputInputBackend>) {
    // Device bookkeeping is not input: it is done while the session is paused too (the suspend removes the devices).
    let event = match event {
        InputEvent::DeviceAdded { device } => {
            if let Some(mut gpu) = _borrow(gpu, "input device added") {
                device_added(&mut gpu.input_devices, device, state.input.settings.as_ref());
            }
            return;
        }
        InputEvent::DeviceRemoved { device } => {
            if let Some(mut gpu) = _borrow(gpu, "input device removed") {
                device_removed(&mut gpu.input_devices, &device);
            }
            return;
        }
        other => other,
    };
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
            // Kept on the output the pointer goes to (the nearest one when it leaves every output).
            let area = state.output_rect_at((to.x.round() as i32, to.y.round() as i32));
            let (x, y) = clamp_to_area(area, to.x, to.y);
            state.pointer_motion((x, y).into(), event.time_msec());
        }
        InputEvent::PointerMotionAbsolute { event } => {
            let area = state.output_rect(state.outputs.primary());
            let local = event.position_transformed((area.w, area.h).into());
            let position = Point::<f64, Logical>::from((f64::from(area.x), f64::from(area.y))) + local;
            state.pointer_motion(position, event.time_msec());
        }
        InputEvent::PointerButton { event } => {
            state.pointer_button(event.button_code(), event.state() == ButtonState::Pressed, event.time_msec());
        }
        InputEvent::PointerAxis { event } => state.pointer_axis(axis_frame(&event)),
        other => _log_ignored_input(&other),
    }
}

/// The kinds of libinput events the DRM backend drops, for the log.
const IGNORED_KINDS: [&str; 5] = ["touch", "tablet", "gesture", "switch", "other"];

/// How many events of each of `IGNORED_KINDS` were dropped in this run.
/// Only the DRM event loop thread touches them (relaxed counters).
static IGNORED_COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The index in `IGNORED_KINDS` of a dropped event.
fn _ignored_kind(event: &InputEvent<LibinputInputBackend>) -> usize {
    match event {
        InputEvent::TouchDown { .. }
        | InputEvent::TouchMotion { .. }
        | InputEvent::TouchUp { .. }
        | InputEvent::TouchCancel { .. }
        | InputEvent::TouchFrame { .. } => 0,
        InputEvent::TabletToolAxis { .. }
        | InputEvent::TabletToolProximity { .. }
        | InputEvent::TabletToolTip { .. }
        | InputEvent::TabletToolButton { .. } => 1,
        InputEvent::GestureSwipeBegin { .. }
        | InputEvent::GestureSwipeUpdate { .. }
        | InputEvent::GestureSwipeEnd { .. }
        | InputEvent::GesturePinchBegin { .. }
        | InputEvent::GesturePinchUpdate { .. }
        | InputEvent::GesturePinchEnd { .. }
        | InputEvent::GestureHoldBegin { .. }
        | InputEvent::GestureHoldEnd { .. } => 2,
        InputEvent::SwitchToggle { .. } => 3,
        _ => 4,
    }
}

/// True for the counts that are logged: the first event of a kind, then
/// 10, 100, 1000 ... (a few lines per run instead of one per event).
fn _log_ignored_at(count: u64) -> bool {
    let mut n = count;
    while n >= 10 && n.is_multiple_of(10) {
        n /= 10;
    }
    n == 1
}

/// Counts a libinput event the DRM backend does not handle and logs it
/// (debug) only at the counts `_log_ignored_at` picks.
fn _log_ignored_input(event: &InputEvent<LibinputInputBackend>) {
    let kind = _ignored_kind(event);
    let Some(counter) = IGNORED_COUNTS.get(kind) else {
        opusdm_ipc::err_log!(LOG_TAG, "drm: libinput event ignored, kind {kind} has no counter: {event:?}");
        return;
    };
    let count = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if !_log_ignored_at(count) { return; }
    let name = IGNORED_KINDS.get(kind).copied().unwrap_or("other");
    if count == 1 {
        opusdm_ipc::debug_log!(LOG_TAG, "drm: libinput {name} events are ignored (first one: {event:?}); only counts are logged from now on");
    } else {
        opusdm_ipc::debug_log!(LOG_TAG, "drm: {count} libinput {name} events ignored so far");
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
    fn ignored_input_is_logged_at_the_first_event_and_powers_of_ten() {
        let logged = (1..=10_000).filter(|c| _log_ignored_at(*c)).collect::<Vec<u64>>();
        assert_eq!(logged, vec![1, 10, 100, 1000, 10_000]);
        assert!(!_log_ignored_at(0) && !_log_ignored_at(20) && !_log_ignored_at(110));
        assert_eq!(IGNORED_KINDS.len(), IGNORED_COUNTS.len());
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

    /// A real calloop loop with stand-ins of the sources of `run`, inserted
    /// in the same order (session, libinput, DRM, timer), each callback
    /// holding what the real one holds (the seat in the session source, the
    /// DRM device state in the DRM source, the GPU slot), and a second
    /// `LoopHandle` kept alive as `run` keeps one. Returns the loop, the
    /// handle and the exit guard.
    fn loop_like_run(
        order: &Rc<RefCell<Vec<&'static str>>>,
    ) -> (smithay::reexports::calloop::EventLoop<'static, ()>, LoopHandle<'static, ()>, OrderedExit<'static, (), Noted>) {
        let event_loop = smithay::reexports::calloop::EventLoop::<()>::try_new().unwrap();
        let handle = event_loop.handle();
        let mut exit = OrderedExit::new(handle.clone(), ReleaseFirst::new(Noted("gpu", Rc::clone(order)), "test gpu"));
        let far = std::time::Duration::from_secs(3600);
        let sources: [(&'static str, &'static str); 4] =
            [("seat", "session source"), ("input devices", "libinput source"), ("drm device", "DRM source"), ("timer", "timer")];
        for (holds, done) in sources {
            let held = Noted(holds, Rc::clone(order));
            let gpu = exit.share();
            let token = handle
                .insert_source(Timer::from_duration(far), move |_, _, _: &mut ()| {
                    let _ = (&held, &gpu);
                    TimeoutAction::Drop
                })
                .unwrap();
            exit.push(token, done);
        }
        (event_loop, handle, exit)
    }

    #[test]
    fn without_the_ordered_exit_calloop_closes_the_seat_before_the_drm_device_goes() {
        // The order the first version had: the GPU guard, then the loop and its handles.
        let order = Rc::new(RefCell::new(Vec::new()));
        let (event_loop, handle, mut exit) = loop_like_run(&order);
        exit.sources.clear(); // no removal by token
        drop(exit);
        drop(event_loop);
        assert_eq!(*order.borrow(), vec!["gpu"], "a live LoopHandle keeps every source");
        drop(handle);
        assert_eq!(*order.borrow(), vec!["gpu", "seat", "input devices", "drm device", "timer"], "insertion order: seat first");
    }

    #[test]
    fn the_ordered_exit_releases_the_gpu_then_the_drm_device_then_the_seat() {
        let order = Rc::new(RefCell::new(Vec::new()));
        let (event_loop, handle, exit) = loop_like_run(&order);
        drop(exit);
        assert_eq!(*order.borrow(), vec!["gpu", "timer", "drm device", "input devices", "seat"]);
        drop(handle);
        drop(event_loop);
        assert_eq!(order.borrow().len(), 5, "nothing left to drop with the loop");
    }

    #[test]
    fn the_ordered_exit_runs_in_the_same_order_while_a_panic_unwinds() {
        let order = Rc::new(RefCell::new(Vec::new()));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (_event_loop, _handle, _exit) = loop_like_run(&order);
            panic!("a panic in the event loop");
        }));
        assert!(unwound.is_err());
        assert_eq!(*order.borrow(), vec!["gpu", "timer", "drm device", "input devices", "seat"]);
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
        let mut image = cursor_image().expect("the arrow is drawn");
        let bytes = crate::draw::buffer_bytes(&mut image);
        let width = usize::try_from(CURSOR_SIZE.0).unwrap();
        assert_eq!(bytes.len(), width * usize::try_from(CURSOR_SIZE.1).unwrap() * 4);
        let alpha = |x: usize, y: usize| bytes[(y * width + x) * 4 + 3];
        assert!(alpha(2, 4) > 0, "inside the arrow near the tip");
        assert_eq!(alpha(width - 1, 0), 0, "the top right corner is transparent");
    }
}
