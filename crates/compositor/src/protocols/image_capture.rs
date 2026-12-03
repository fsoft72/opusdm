//! ext-image-copy-capture-v1 (`ext_image_copy_capture_manager_v1`,
//! version 1) with the output and the toplevel sources of
//! ext-image-capture-source-v1 (`ext_output_image_capture_source_manager_v1`
//! and `ext_foreign_toplevel_image_capture_source_manager_v1`, version 1):
//! the screen and window casts of xdg-desktop-portal-wlr. Hand-written like
//! `screencopy`: Smithay 0.7.0 has no helper for it.
//!
//! A source names an output (`create_source` on a `wl_output` of an output
//! of the compositor) or a window (`create_source` on an open
//! ext-foreign-toplevel handle, `foreign_toplevel_list`: the window whose
//! handle it is, xdg or X11); any other (an unknown output, a closed
//! handle) gives a source whose sessions stop at once (logged). A session
//! announces its buffer constraints on creation and on every size change of
//! its source: `buffer_size` (the output size; for a window its frame size:
//! the window with its server side title bar and border when it has them),
//! `shm_format` `Xrgb8888` and `Argb8888`, `done`. shm only: no dmabuf.
//!
//! A window capture (`State::window_capture`, drawn by
//! `backend::scene::window_capture_elements`) is the window alone: its
//! surface tree (subsurfaces), its xdg popups and its frame, opaque, at the
//! origin of its frame; never the pointer (`paint_cursors` is ignored), no
//! other window, no layer surface. A window that is minimized, on another
//! desktop or covered is drawn the same way, from the last buffers its
//! surfaces committed (Smithay keeps them in `RendererSurfaceState` while
//! the window is out of the space). The window stops being a source when
//! its handle closes (it is unmapped, destroyed, or an X11 window unmapped
//! in X: a window mapped again has a new handle, a new source is needed):
//! `stop_image_captures_of_window` from `foreign_toplevel_list`, and the
//! check of every session on each servicing.
//!
//! A frame (one per session at a time, else the `duplicate_frame` protocol
//! error; a frame answered `ready` or `failed` no longer counts, alive or
//! not, as in wlroots: xdg-desktop-portal-wlr creates the next frame before
//! it destroys the answered one when its PipeWire stream renegotiates) is
//! answered only when its source has new content since the
//! previous successful frame of its session (the first one always): the
//! "content changed" test compares a hash of the inputs of the scene of
//! the output (`_output_signature`) with the hash of the previous ready.
//! Hashed, for the output: its place, size and transform, the current
//! desktop; every window whose box (with popups) or frame reaches the
//! output, in stacking order: place, box, frame, activation, id, fullscreen,
//! opacity, title and app id, and each surface of its tree and popups (id,
//! Smithay commit counter, surface view: viewport source / destination and
//! size, subsurface offset); the frames drawn on it (`decor_views`: frame,
//! insets, title, activation, hovered and pressed title bar buttons,
//! alpha); the title bar layout, the opacity settings and the frame and
//! menu themes; its layer surfaces (geometry and trees with popups); the
//! window menu (window, selection, place, area), the switcher (rows,
//! selection, output) and the snap preview; and, when the session paints
//! cursors and the pointer is over the output, the pointer position, its
//! cursor (named, hidden or a client surface tree) and the drag icon. The
//! hash is taken when the backend services the queue, so a change of any of
//! those counts whatever code path made it. Anything else the scene draws
//! must be added here too (`backend::scene::scene_elements` and
//! `SceneCache::parts` are the list). For a window source the hash is that
//! window's only (`_window_signature`): its frame size and the place of the
//! client in it, its frame as drawn (title, activation, hovered and pressed
//! buttons, insets), the title bar layout and frame theme, its surface tree
//! and its popups (as above). A change elsewhere on the screen, a move of
//! the window or the pointer does not wake a window capture
//! (`window_capture_elements` is its list). A frame waiting for new content
//! stays in the queue; nothing blocks the event loop. The keepalive: a
//! waiting frame is answered anyway once the last ready of its session is
//! `CAPTURE_KEEPALIVE` (1 s) old, so an idle source still sends one frame
//! per second per session (one render and copy), never more: a consumer
//! that lost a frame (xdg-desktop-portal-wlr drops one while its PipeWire
//! stream renegotiates) gets the picture of a static window or an idle
//! screen within a second instead of never. The pause holds keepalives too.
//!
//! The answer: `transform(normal)`, `damage` of the whole buffer,
//! `presentation_time` (monotonic now) and `ready`. A buffer that is not shm
//! `Xrgb8888` / `Argb8888` of the session size (stride at least `width *
//! 4`), checked at `capture` and again at the copy, or destroyed before the
//! copy, gets `failed(buffer_constraints)`; a frame of a stopped session gets
//! `failed(stopped)`. `failed(unknown)` is only for a render that failed:
//! xdg-desktop-portal-wlr ends the whole cast on it.
//!
//! The source goes (output removed: `stop_image_captures_of_output` from
//! `remove_output`; window handle closed: `stop_image_captures_of_window`;
//! and the check of every session on each servicing) -> `stopped`, its
//! waiting frame `failed(stopped)`, one log line per session.
//! `create_pointer_cursor_session` is not supported: its capture session is
//! stopped at once (logged).
//!
//! The backend services the queue once per frame tick
//! (`take_pending_image_captures`, then `complete_image_capture` with the
//! whole output or window picture, `Xrgb8888` top-down) with the same render
//! as screencopy (`backend::capture`); the headless backend fills a fixed
//! pixel. While the captures are paused (`State::set_captures_paused`) the
//! queue is not serviced: the frames wait, answered after the resume.
//!
//! Ownership: `ImageCapture` lives in `State` (owned by `LoopData`, owned by
//! the backend `run` for the whole run). The client owns the source,
//! session and frame objects; a window source holds only the `WindowId` of
//! its window (never the window or its handle: the window table and
//! `WindowInfo::foreign` own those), so a window that goes is never kept
//! alive by a capture. `ImageCapture` keeps a handle of each live
//! session (`sessions`: its source, options, size, frame, last hash, the
//! `Instant` of its last ready and its ready / keepalive counters)
//! and of each frame waiting for the backend (`pending`), only to answer
//! them. A session leaves `sessions` when its object is destroyed (by the
//! client, or by wayland-server for a client that died: `destroyed`); a
//! stopped session stays there, stopped, until then. A frame leaves
//! `pending` when it is answered, when it is destroyed (`destroyed`), when
//! its session stops, or, dead, at the next servicing (debug line). An
//! output removed or a window gone only stops its sessions; a client that
//! goes takes its sessions and frames with it.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use smithay::{
    backend::renderer::utils::{CommitCounter, RendererSurfaceStateUserData},
    desktop::{layer_map_for_output, PopupManager, Window},
    input::pointer::CursorImageStatus,
    output::Output,
    reexports::{
        wayland_protocols::ext::{
            image_capture_source::v1::server::{
                ext_foreign_toplevel_image_capture_source_manager_v1::{self, ExtForeignToplevelImageCaptureSourceManagerV1},
                ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
                ext_output_image_capture_source_manager_v1::{self, ExtOutputImageCaptureSourceManagerV1},
            },
            image_copy_capture::v1::server::{
                ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
                ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
                ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
                ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
            },
        },
        wayland_server::{
            backend::{ClientId, GlobalId},
            protocol::{wl_buffer::WlBuffer, wl_output, wl_shm, wl_surface::WlSurface},
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
        },
    },
    utils::{Clock, Monotonic},
    wayland::{
        compositor::{with_surface_tree_downward, SubsurfaceCachedState, TraversalAction},
        foreign_toplevel_list::ForeignToplevelHandle,
        shm::{with_buffer_contents, with_buffer_contents_mut, BufferData},
    },
};

use crate::decor::geometry::Insets;
use crate::decor::render::TitleState;
use crate::decor::DecorView;
use crate::geometry::Rect;
use crate::state::{State, LOG_TAG};
use crate::wm::WindowId;
use crate::xwayland::{window_activated, window_names, window_wl};

/// Version of the `ext_output_image_capture_source_manager_v1` global.
pub const OUTPUT_SOURCE_VERSION: u32 = 1;

/// Version of the `ext_foreign_toplevel_image_capture_source_manager_v1` global.
pub const TOPLEVEL_SOURCE_VERSION: u32 = 1;

/// Version of the `ext_image_copy_capture_manager_v1` global.
pub const COPY_CAPTURE_VERSION: u32 = 1;

/// A frame waiting on a source with no new content is answered anyway
/// once the last ready of its session is this old (the keepalive): a
/// consumer that lost a frame (xdg-desktop-portal-wlr drops one while its
/// PipeWire stream renegotiates) still gets the picture of a static window
/// or an idle screen. At most one such answer per session per period.
pub const CAPTURE_KEEPALIVE: Duration = Duration::from_secs(1);

/// Bytes of one `Xrgb8888` / `Argb8888` pixel.
const BYTES_PER_PIXEL: i32 = 4;

/// The shm formats a session announces, the formats a buffer may have.
const SHM_FORMATS: [wl_shm::Format; 2] = [wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888];

/// What a source captures (the user data of an `ext_image_capture_source_v1`,
/// `None` there for a source of an unknown output).
#[derive(Debug, Clone, PartialEq)]
pub enum CaptureSource {
    /// An output of the compositor.
    Output(Output),
    /// A window (the toplevel source manager: the window of an open
    /// ext-foreign-toplevel handle).
    Toplevel(WindowId),
}

/// What a window capture draws (`State::window_capture`): the window, its
/// toplevel surface, its frame and client rectangles (in the space, or
/// where a hidden window shows again; only their difference and sizes are
/// used) and its frame as drawn, opaque (`None` without one: client side,
/// fullscreen).
#[derive(Debug, Clone)]
pub struct WindowCapture {
    /// The window id.
    pub id: WindowId,
    /// The Smithay window.
    pub window: Window,
    /// Its toplevel surface.
    pub surface: WlSurface,
    /// The frame rectangle: the picture is this size, its origin at the frame origin.
    pub frame: Rect,
    /// The client rectangle (the window geometry) inside `frame`.
    pub client: Rect,
    /// The frame drawn around the client, alpha 1.
    pub decor: Option<DecorView>,
}

/// A `capture` waiting for the backend: the frame, the client buffer to
/// fill (checked at `capture`), the source and the `paint_cursors` option
/// of its session.
#[derive(Debug)]
pub struct PendingImageCapture {
    /// The frame to answer.
    pub frame: ExtImageCopyCaptureFrameV1,
    /// The client shm buffer.
    pub buffer: WlBuffer,
    /// What is captured.
    pub source: CaptureSource,
    /// Draw the pointer into an output capture when it is over the output.
    pub paint_cursors: bool,
}

/// What a frame resource knows: its session, its buffer and whether
/// `capture` came.
#[derive(Debug)]
pub struct FrameData {
    /// The session that created the frame.
    session: ExtImageCopyCaptureSessionV1,
    /// The buffer attached and the `capture` flag.
    inner: Mutex<FrameInner>,
}

/// The mutable part of `FrameData`.
#[derive(Debug, Default)]
struct FrameInner {
    /// The last buffer attached.
    buffer: Option<WlBuffer>,
    /// True once `capture` came.
    captured: bool,
    /// True once `ready` or `failed` was sent: the frame no longer holds
    /// its session's slot (`duplicate_frame` check).
    answered: bool,
}

/// One live session (see the module comment for its lifetime).
#[derive(Debug)]
struct SessionEntry {
    /// The session object.
    session: ExtImageCopyCaptureSessionV1,
    /// What it captures; `None` once stopped.
    source: Option<CaptureSource>,
    /// The `paint_cursors` option.
    paint_cursors: bool,
    /// The buffer size last announced.
    size: (i32, i32),
    /// Its last frame (`duplicate_frame` check: it holds the slot while it
    /// is alive and not yet answered, see `_holds_slot`).
    frame: Option<ExtImageCopyCaptureFrameV1>,
    /// Content hash of its last ready frame (`None` before the first one).
    last: Option<u64>,
    /// Content hash of the frame handed to the backend, kept as `last` on ready.
    offered: Option<u64>,
    /// When its last frame was ready (`None` before the first one): the keepalive clock.
    last_ready: Option<Instant>,
    /// True when the frame handed to the backend is a keepalive (nothing new).
    offered_keepalive: bool,
    /// Frames of the session answered `ready`, and how many of them were keepalives
    /// (the debug line when the session is destroyed).
    readies: u64,
    /// See `readies`.
    keepalives: u64,
    /// What it captures, named for the always-on start / end log lines
    /// (`output NESTED-1`, `window 3 (app foot)`); fixed at creation so the
    /// end line still names a window that is gone by then.
    label: String,
}

impl SessionEntry {
    /// A new entry of `session`, with no source yet and no frame answered.
    fn new(session: ExtImageCopyCaptureSessionV1, paint_cursors: bool) -> SessionEntry {
        SessionEntry {
            session,
            source: None,
            paint_cursors,
            size: (0, 0),
            frame: None,
            last: None,
            offered: None,
            last_ready: None,
            offered_keepalive: false,
            readies: 0,
            keepalives: 0,
            label: "no source".to_string(),
        }
    }

    /// True when a frame of this session with nothing new on its source
    /// may be answered now: its last ready is `CAPTURE_KEEPALIVE` old.
    fn keepalive_due(&self) -> bool {
        self.last_ready.is_some_and(|t| t.elapsed() >= CAPTURE_KEEPALIVE)
    }
}

/// The two globals, the live sessions and the frames waiting for the backend.
#[derive(Debug)]
pub struct ImageCapture {
    /// The output source manager global, kept for the whole run.
    _output_sources: GlobalId,
    /// The toplevel source manager global, kept for the whole run.
    _toplevel_sources: GlobalId,
    /// The copy capture manager global, kept for the whole run.
    _manager: GlobalId,
    /// Every live session.
    sessions: Vec<SessionEntry>,
    /// Frames queued by `capture`, in order, serviced by the backend.
    pending: Vec<PendingImageCapture>,
}

impl ImageCapture {
    /// Creates the `ext_output_image_capture_source_manager_v1`,
    /// `ext_foreign_toplevel_image_capture_source_manager_v1` and
    /// `ext_image_copy_capture_manager_v1` globals on `display`.
    pub fn new(display: &DisplayHandle) -> ImageCapture {
        let sources = display.create_global::<State, ExtOutputImageCaptureSourceManagerV1, ()>(OUTPUT_SOURCE_VERSION, ());
        let toplevels = display.create_global::<State, ExtForeignToplevelImageCaptureSourceManagerV1, ()>(TOPLEVEL_SOURCE_VERSION, ());
        let manager = display.create_global::<State, ExtImageCopyCaptureManagerV1, ()>(COPY_CAPTURE_VERSION, ());
        ImageCapture { _output_sources: sources, _toplevel_sources: toplevels, _manager: manager, sessions: Vec::new(), pending: Vec::new() }
    }

    /// Number of frames waiting for the backend (the pause / resume log).
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// The index of the entry of `session`.
    fn _index(&self, session: &ExtImageCopyCaptureSessionV1) -> Option<usize> {
        self.sessions.iter().position(|e| &e.session == session)
    }

    /// Stops the session at `index` (`stopped`, logged with `why`): its
    /// waiting frames get `failed(stopped)`.
    fn _stop(&mut self, index: usize, why: &str) {
        let Some(entry) = self.sessions.get_mut(index) else {
            opusdm_ipc::err_log!(LOG_TAG, "image copy: stop ({why}) of session index {index} which is not in the table");
            return;
        };
        // Already stopped: nothing to tell twice.
        if entry.source.take().is_none() { return; }
        entry.session.stopped();
        let session = entry.session.clone();
        let (failed, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.pending).into_iter().partition(|c| _session_of(&c.frame).as_ref() == Some(&session));
        self.pending = kept;
        for c in &failed {
            _fail(&c.frame, FailureReason::Stopped);
        }
        opusdm_ipc::err_log!(LOG_TAG, "image copy: session {} stopped: {why} ({} waiting frame(s) failed)", session.id(), failed.len());
    }
}

/// The session of `frame` (from its user data).
fn _session_of(frame: &ExtImageCopyCaptureFrameV1) -> Option<ExtImageCopyCaptureSessionV1> {
    frame.data::<FrameData>().map(|d| d.session.clone())
}

/// Marks `frame` answered (`ready` or `failed` is being sent): from now on
/// it no longer holds its session's slot, a new `create_frame` is accepted
/// (as wlroots, which frees `session->frame` on ready and fail).
fn _mark_answered(frame: &ExtImageCopyCaptureFrameV1) {
    let Some(data) = frame.data::<FrameData>() else {
        opusdm_ipc::err_log!(LOG_TAG, "image copy: frame {} has no frame data, cannot mark it answered", frame.id());
        return;
    };
    data.inner.lock().unwrap_or_else(PoisonError::into_inner).answered = true;
}

/// Sends `failed(reason)` on `frame` and marks it answered.
fn _fail(frame: &ExtImageCopyCaptureFrameV1, reason: FailureReason) {
    _mark_answered(frame);
    frame.failed(reason);
}

/// True when `frame` holds its session's slot: alive and not yet answered
/// (a `create_frame` now is the `duplicate_frame` protocol error).
fn _holds_slot(frame: &ExtImageCopyCaptureFrameV1) -> bool {
    if !frame.is_alive() { return false; }
    frame.data::<FrameData>().is_some_and(|d| !d.inner.lock().unwrap_or_else(PoisonError::into_inner).answered)
}

impl State {
    /// Takes the frames the backend must answer now. First every session
    /// is checked: a source that is gone stops it, a size change sends its
    /// new constraints. Nothing is taken while the captures are paused
    /// (`set_captures_paused`: they stay queued). A dead frame is dropped
    /// (debug line); a frame of a stopped or destroyed session gets
    /// `failed(stopped)`, one whose buffer is gone or no longer of the
    /// session size `failed(buffer_constraints)` (logged); a frame whose
    /// source has no new content since its session's last ready stays queued
    /// until that ready is `CAPTURE_KEEPALIVE` old (then it is taken: the
    /// keepalive).
    pub fn take_pending_image_captures(&mut self) -> Vec<PendingImageCapture> {
        self._check_image_sessions();
        if self.captures_paused() || self.image_capture.pending.is_empty() { return Vec::new(); }
        let pending = std::mem::take(&mut self.image_capture.pending);
        let mut hashes: Vec<((Output, bool), u64)> = Vec::new();
        let mut window_hashes: Vec<(WindowId, Option<u64>)> = Vec::new();
        let mut taken = Vec::new();
        for c in pending {
            // Answered or dropped (logged) by `_ready_index`.
            let Some((index, last)) = self._ready_index(&c) else { continue };
            let hash = match &c.source {
                CaptureSource::Output(output) => {
                    let key = (output.clone(), self.image_capture_draws_pointer(&c));
                    match hashes.iter().find(|(k, _)| *k == key) {
                        Some((_, h)) => Some(*h),
                        None => {
                            let h = _output_signature(self, output, key.1);
                            hashes.push((key, h));
                            Some(h)
                        }
                    }
                }
                CaptureSource::Toplevel(id) => match window_hashes.iter().find(|(k, _)| k == id) {
                    Some((_, h)) => *h,
                    None => {
                        let h = _window_signature(self, *id);
                        window_hashes.push((*id, h));
                        h
                    }
                },
            };
            let idle = hash.is_some() && last == hash;
            // Not expected (`_ready_index` just found it): answered once, never requeued.
            let Some(entry) = self.image_capture.sessions.get_mut(index) else {
                opusdm_ipc::err_log!(LOG_TAG, "image copy: frame {} failed: its session (index {index}) vanished from the table", c.frame.id());
                _fail(&c.frame, FailureReason::Stopped);
                continue;
            };
            if idle && !entry.keepalive_due() {
                self.image_capture.pending.push(c);
                continue;
            }
            entry.offered = hash;
            entry.offered_keepalive = idle;
            taken.push(c);
        }
        taken
    }

    /// Answers the frame `c` with `pixels` (the whole source, `Xrgb8888`
    /// top-down, rows of `width * 4` bytes): writes them into the client
    /// buffer and sends `transform(normal)`, `damage` (the whole buffer),
    /// `presentation_time` and `ready`. An `Err` (the render failed) sends
    /// `failed(unknown)`; pixels that cannot be written (the buffer changed)
    /// `failed(buffer_constraints)`, a session stopped or destroyed meanwhile
    /// `failed(stopped)`; all logged. A frame gone meanwhile is dropped
    /// (debug line).
    pub fn complete_image_capture(&mut self, c: PendingImageCapture, pixels: Result<Vec<u8>, String>) {
        if !c.frame.is_alive() {
            opusdm_ipc::debug_log!(LOG_TAG, "image copy: frame {} is gone, dropped", c.frame.id());
            return;
        }
        let pixels = match pixels {
            Ok(p) => p,
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "image copy: frame {} failed: {e}", c.frame.id());
                _fail(&c.frame, FailureReason::Unknown);
                return;
            }
        };
        let index = _session_of(&c.frame).and_then(|s| self.image_capture._index(&s));
        let Some((index, (w, h))) = index.and_then(|i| self.image_capture.sessions.get(i).filter(|e| e.source.is_some()).map(|e| (i, e.size))) else {
            opusdm_ipc::debug_log!(LOG_TAG, "image copy: frame {} failed: its session stopped or was destroyed meanwhile", c.frame.id());
            _fail(&c.frame, FailureReason::Stopped);
            return;
        };
        if let Err(e) = _write_buffer(&c.buffer, (w, h), &pixels) {
            opusdm_ipc::err_log!(LOG_TAG, "image copy: frame {} failed: {e}", c.frame.id());
            _fail(&c.frame, FailureReason::BufferConstraints);
            return;
        }
        c.frame.transform(wl_output::Transform::Normal);
        c.frame.damage(0, 0, w, h);
        let now = Duration::from(Clock::<Monotonic>::new().now());
        let secs = now.as_secs();
        c.frame.presentation_time((secs >> 32) as u32, (secs & 0xffff_ffff) as u32, now.subsec_nanos());
        _mark_answered(&c.frame);
        c.frame.ready();
        let mut keepalive = false;
        if let Some(entry) = self.image_capture.sessions.get_mut(index) {
            entry.last = entry.offered.take();
            entry.last_ready = Some(Instant::now());
            keepalive = std::mem::take(&mut entry.offered_keepalive);
            entry.readies += 1;
            entry.keepalives += u64::from(keepalive);
        }
        let kind = if keepalive { ", keepalive: nothing new" } else { "" };
        opusdm_ipc::debug_log!(LOG_TAG, "image copy: frame {} ready ({w}x{h}{kind})", c.frame.id());
    }

    /// Stops every session of `output` (`stopped`, one log line each with
    /// `why`); their waiting frames get `failed(stopped)`. Called when the
    /// output leaves (`remove_output`).
    pub fn stop_image_captures_of_output(&mut self, output: &Output, why: &str) {
        let of_output = |e: &SessionEntry| matches!(&e.source, Some(CaptureSource::Output(o)) if o == output);
        let indexes: Vec<usize> = self.image_capture.sessions.iter().enumerate().filter(|(_, e)| of_output(e)).map(|(i, _)| i).collect();
        for index in indexes {
            self.image_capture._stop(index, why);
        }
    }

    /// Stops every session of the window `id` (`stopped`, one log line each
    /// with `why`); their waiting frames get `failed(stopped)`. Called when
    /// the ext-foreign-toplevel handle of the window closes
    /// (`foreign_toplevel_list`: unmapped, destroyed, gone from the table).
    pub fn stop_image_captures_of_window(&mut self, id: WindowId, why: &str) {
        let of_window = |e: &SessionEntry| matches!(&e.source, Some(CaptureSource::Toplevel(w)) if *w == id);
        let indexes: Vec<usize> = self.image_capture.sessions.iter().enumerate().filter(|(_, e)| of_window(e)).map(|(i, _)| i).collect();
        for index in indexes {
            self.image_capture._stop(index, why);
        }
    }

    /// The size of the pictures of `source` (see `_source_size`): what the
    /// backend fills for it (the headless backend); an error when it is gone.
    pub fn image_capture_source_size(&self, source: &CaptureSource) -> Result<(i32, i32), String> {
        self._source_size(source)
    }

    /// What a capture of the window `id` draws: the window with its frame
    /// rectangle (from its place in the space, or the place a hidden window
    /// shows again, or the origin for one never placed), its client
    /// rectangle and its frame as the screen draws it (`decor_views`; for a
    /// hidden window built the same way, with no hovered button), opaque.
    /// An error when the window is not in the table, has no size or is no
    /// longer listed (its ext-foreign-toplevel handle closed).
    pub fn window_capture(&self, id: WindowId) -> Result<WindowCapture, String> {
        let (wl, info) = self.window_by_id(id).ok_or_else(|| format!("window {} is gone", id.0))?;
        if self.foreign_id_of(id).is_none() { return Err(format!("window {} is no longer listed (its handle is closed)", id.0)); }
        let size = info.window.geometry().size;
        if size.w <= 0 || size.h <= 0 { return Err(format!("window {} has no size", id.0)); }
        let client = self.window_rect_of(wl).unwrap_or(Rect { x: 0, y: 0, w: size.w, h: size.h });
        let frame = self.frame_rect_of(wl, client);
        let insets = self.insets_of(wl);
        let decor = if insets == Insets::default() {
            None
        } else {
            let shown = self.decor_views().into_iter().find(|v| v.id == id);
            let mut view = shown.unwrap_or_else(|| {
                let (_, text) = window_names(&info.window, wl);
                let title = TitleState { title: text, active: window_activated(&info.window), width: frame.w, hovered: None, pressed: None };
                DecorView { id, frame, insets, title, alpha: 1.0 }
            });
            view.alpha = 1.0;
            Some(view)
        };
        Ok(WindowCapture { id, window: info.window.clone(), surface: wl.clone(), frame, client, decor })
    }

    /// Checks every live session: a source that is gone stops it, a source
    /// whose size changed gets its constraints sent again.
    fn _check_image_sessions(&mut self) {
        for index in 0..self.image_capture.sessions.len() {
            // A stopped session (no source) has nothing to check.
            let Some(source) = self.image_capture.sessions.get(index).and_then(|e| e.source.clone()) else { continue };
            match self._source_size(&source) {
                Err(why) => self.image_capture._stop(index, &why),
                Ok(size) => {
                    let Some(entry) = self.image_capture.sessions.get_mut(index) else {
                        opusdm_ipc::err_log!(LOG_TAG, "image copy: session index {index} vanished during the check");
                        continue;
                    };
                    if entry.size == size { continue; }
                    entry.size = size;
                    _send_constraints(&entry.session, size);
                    opusdm_ipc::debug_log!(LOG_TAG, "image copy: new constraints for {}: {}x{}", entry.session.id(), size.0, size.1);
                }
            }
        }
    }

    /// A name of `source` for the always-on log: `output NAME`, or
    /// `window ID (app APP_ID)` (`app ?` when the window is gone or unnamed).
    fn _describe_source(&self, source: &CaptureSource) -> String {
        let CaptureSource::Toplevel(id) = source else { return _label(source) };
        let app = self.window_by_id(*id).map(|(wl, info)| window_names(&info.window, wl).0).filter(|a| !a.is_empty()).unwrap_or_else(|| "?".to_string());
        format!("window {} (app {app})", id.0)
    }

    /// The size of `source` (output size, logical = buffer pixels at scale
    /// 1); an error saying why when it is gone.
    fn _source_size(&self, source: &CaptureSource) -> Result<(i32, i32), String> {
        match source {
            CaptureSource::Output(output) => {
                if !self.outputs.contains(output) { return Err(format!("output {} is gone", output.name())); }
                let rect = self.output_rect(output);
                if rect.w <= 0 || rect.h <= 0 { return Err(format!("output {} has no size", output.name())); }
                Ok((rect.w, rect.h))
            }
            CaptureSource::Toplevel(id) => {
                let frame = self.window_capture(*id)?.frame;
                if frame.w <= 0 || frame.h <= 0 { return Err(format!("window {} has no frame size", id.0)); }
                Ok((frame.w, frame.h))
            }
        }
    }

    /// The index of the session of `c` and the content hash of its last
    /// ready when `c` can be handed to the backend; else `c` is answered or
    /// dropped here, logged (see `take_pending_image_captures`), and `None`.
    fn _ready_index(&mut self, c: &PendingImageCapture) -> Option<(usize, Option<u64>)> {
        if !c.frame.is_alive() {
            opusdm_ipc::debug_log!(LOG_TAG, "image copy: frame {} is gone, dropped", c.frame.id());
            return None;
        }
        let index = _session_of(&c.frame).and_then(|s| self.image_capture._index(&s));
        let Some(entry) = index.and_then(|i| self.image_capture.sessions.get(i)).filter(|e| e.source.is_some()) else {
            opusdm_ipc::debug_log!(LOG_TAG, "image copy: frame {} failed: its session is stopped or destroyed", c.frame.id());
            _fail(&c.frame, FailureReason::Stopped);
            return None;
        };
        if let Err(e) = _check_buffer(&c.buffer, entry.size) {
            opusdm_ipc::err_log!(LOG_TAG, "image copy: frame {} failed: {e}", c.frame.id());
            _fail(&c.frame, FailureReason::BufferConstraints);
            return None;
        }
        index.map(|i| (i, entry.last))
    }

    /// True when the picture of `c` has the pointer in it: an output
    /// source, `paint_cursors`, and the pointer over that output.
    pub fn image_capture_draws_pointer(&self, c: &PendingImageCapture) -> bool {
        let CaptureSource::Output(output) = &c.source else { return false };
        if !c.paint_cursors { return false; }
        let Some(pointer) = self.seat.get_pointer() else { return false };
        self.output_under(pointer.current_location()).as_ref() == Some(output)
    }
}

/// Sends the buffer constraints of a session of `size`: `buffer_size`, the
/// shm formats, `done`.
fn _send_constraints(session: &ExtImageCopyCaptureSessionV1, size: (i32, i32)) {
    session.buffer_size(size.0.unsigned_abs(), size.1.unsigned_abs());
    for format in SHM_FORMATS {
        session.shm_format(format);
    }
    session.done();
}

/// The content hash of `output`: what is drawn there (see the module
/// comment), with the pointer and its cursor when `cursor`.
fn _output_signature(state: &State, output: &Output, cursor: bool) -> u64 {
    let mut h = DefaultHasher::new();
    let area = state.output_rect(output);
    _hash_rect(&mut h, area);
    format!("{:?}", output.current_transform()).hash(&mut h);
    state.desktops.current().hash(&mut h);
    for window in state.space.elements() {
        let Some(loc) = state.space.element_location(window) else { continue };
        let mut bbox = window.bbox_with_popups();
        bbox.loc += loc - window.geometry().loc;
        let bbox = Rect { x: bbox.loc.x, y: bbox.loc.y, w: bbox.size.w, h: bbox.size.h };
        let wl = window_wl(window);
        let frame = wl.as_ref().and_then(|wl| state.window_rect_of(wl).map(|r| state.frame_rect_of(wl, r)));
        if !_overlap(bbox, area) && !frame.is_some_and(|f| _overlap(f, area)) { continue; }
        (loc.x, loc.y).hash(&mut h);
        _hash_rect(&mut h, bbox);
        frame.map(|f| (f.x, f.y, f.w, f.h)).hash(&mut h);
        window_activated(window).hash(&mut h);
        let Some(wl) = wl else { continue };
        if let Some(info) = state.windows.get(&wl) {
            (info.id, info.fullscreen, state.effective_opacity(info)).hash(&mut h);
        }
        window_names(window, &wl).hash(&mut h);
        _hash_tree(&mut h, &wl);
        for (popup, offset) in PopupManager::popups_for_surface(&wl) {
            (offset.x, offset.y).hash(&mut h);
            _hash_tree(&mut h, popup.wl_surface());
        }
    }
    // The frames as the scene draws them (`_decor_draws`): frame, insets,
    // title text, activation, hovered and pressed title bar buttons, alpha.
    for view in state.decor_views().iter().filter(|v| _overlap(v.frame, area)) {
        format!("{view:?}").hash(&mut h);
    }
    // What the compositor-drawn images are made from, read at draw time:
    // the title bar layout and the opacity settings (replaced by `reload`)
    // and the frame and menu themes (read once at startup).
    format!("{:?} {:?} {:?} {:?}", state.title_layout, state.wm, state.decor_theme, state.menu_theme).hash(&mut h);
    let map = layer_map_for_output(output);
    for layer in map.layers() {
        if let Some(geo) = map.layer_geometry(layer) {
            (geo.loc.x, geo.loc.y, geo.size.w, geo.size.h).hash(&mut h);
        }
        _hash_tree(&mut h, layer.wl_surface());
        for (popup, offset) in PopupManager::popups_for_surface(layer.wl_surface()) {
            (offset.x, offset.y).hash(&mut h);
            _hash_tree(&mut h, popup.wl_surface());
        }
    }
    drop(map);
    state.menu.as_ref().map(|m| (m.window, format!("{:?}", m.nav), m.origin, (m.output.x, m.output.y, m.output.w, m.output.h))).hash(&mut h);
    state.switcher.as_ref().map(|s| (format!("{:?}", state.switcher_rows()), s.selected, s.output.clone())).hash(&mut h);
    state.snap_preview.map(|r| (r.x, r.y, r.w, r.h)).hash(&mut h);
    if cursor {
        _hash_pointer(&mut h, state);
    }
    h.finish()
}

/// The content hash of the window `id` (see the module comment): only what
/// its capture draws, never its place on the screen; `None` when it is gone
/// (its session is stopped by the check, the frame is answered then).
fn _window_signature(state: &State, id: WindowId) -> Option<u64> {
    let capture = state.window_capture(id).ok()?;
    let mut h = DefaultHasher::new();
    let (frame, client) = (capture.frame, capture.client);
    (frame.w, frame.h, client.x - frame.x, client.y - frame.y, client.w, client.h).hash(&mut h);
    let geo = capture.window.geometry().loc;
    (geo.x, geo.y).hash(&mut h);
    if let Some(view) = &capture.decor {
        (format!("{:?} {:?}", view.title, view.insets), view.frame.w, view.frame.h).hash(&mut h);
        format!("{:?} {:?}", state.title_layout, state.decor_theme).hash(&mut h);
    }
    _hash_tree(&mut h, &capture.surface);
    for (popup, offset) in PopupManager::popups_for_surface(&capture.surface) {
        (offset.x, offset.y).hash(&mut h);
        _hash_tree(&mut h, popup.wl_surface());
    }
    Some(h.finish())
}

/// Hashes the pointer position, its cursor (named, hidden or a client
/// surface with its commits) and the drag icon.
fn _hash_pointer(h: &mut DefaultHasher, state: &State) {
    if let Some(pointer) = state.seat.get_pointer() {
        let at = pointer.current_location();
        (at.x.to_bits(), at.y.to_bits()).hash(h);
    }
    match &state.cursor_status {
        CursorImageStatus::Hidden => 0u8.hash(h),
        CursorImageStatus::Named(icon) => format!("{icon:?}").hash(h),
        CursorImageStatus::Surface(surface) => _hash_tree(h, surface),
    }
    if let Some((icon, loc)) = state.drag_icon() {
        (loc.x, loc.y).hash(h);
        _hash_tree(h, &icon);
    }
}

/// Hashes every surface of the tree of `surface`: its id, its commit
/// counter (advanced by each commit with new content) and its subsurface
/// offset.
fn _hash_tree(h: &mut DefaultHasher, surface: &WlSurface) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |s, states, _| {
            s.id().protocol_id().hash(h);
            // The commit counter (new content) and the surface view (viewport
            // source / destination, buffer size: a change without new content).
            let rendered = states.data_map.get::<RendererSurfaceStateUserData>().and_then(|d| d.lock().ok().map(|d| (d.current_commit(), d.view())));
            let commit = rendered.and_then(|(c, _)| c.distance(Some(CommitCounter::from(0))));
            commit.hash(h);
            rendered.map(|(_, view)| format!("{view:?}")).hash(h);
            let offset = states.cached_state.get::<SubsurfaceCachedState>().current().location;
            (offset.x, offset.y).hash(h);
        },
        |_, _, _| true,
    );
}

/// Hashes the fields of `r`.
fn _hash_rect(h: &mut DefaultHasher, r: Rect) {
    (r.x, r.y, r.w, r.h).hash(h);
}

/// True when the rectangles `a` and `b` share at least one pixel.
fn _overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x.saturating_add(b.w) && b.x < a.x.saturating_add(a.w) && a.y < b.y.saturating_add(b.h) && b.y < a.y.saturating_add(a.h)
}

/// `n` as a `usize`; an error for a negative value.
fn _usize(n: i32) -> Result<usize, String> {
    usize::try_from(n).map_err(|_| format!("negative size {n}"))
}

/// Checks that `buffer` is a shm buffer of `Xrgb8888` or `Argb8888` of
/// `size`, stride at least `width * 4`.
fn _check_buffer(buffer: &WlBuffer, size: (i32, i32)) -> Result<(), String> {
    if !buffer.is_alive() { return Err("its buffer was destroyed before the copy".to_string()); }
    let data = with_buffer_contents(buffer, |_, _, data| data).map_err(|e| format!("not a usable shm buffer ({e:?})"))?;
    _check_buffer_data(&data, size)
}

/// Checks the shm `data` of a buffer against the session `size`.
fn _check_buffer_data(data: &BufferData, size: (i32, i32)) -> Result<(), String> {
    let row = size.0.saturating_mul(BYTES_PER_PIXEL);
    if !SHM_FORMATS.contains(&data.format) || data.width != size.0 || data.height != size.1 || data.stride < row {
        return Err(format!(
            "buffer {:?} {}x{} stride {}, expected Xrgb8888 or Argb8888 {}x{} stride >= {row}",
            data.format, data.width, data.height, data.stride, size.0, size.1
        ));
    }
    Ok(())
}

/// Writes `pixels` (rows of `size.0 * 4` bytes) into the shm `buffer`,
/// checked again (the pool may have been resized since `capture`).
fn _write_buffer(buffer: &WlBuffer, size: (i32, i32), pixels: &[u8]) -> Result<(), String> {
    if !buffer.is_alive() { return Err("its buffer was destroyed before the copy".to_string()); }
    let row = _usize(size.0)? * 4;
    let rows = _usize(size.1)?;
    if pixels.len() != row * rows { return Err(format!("{} bytes of pixels for {}x{}", pixels.len(), size.0, size.1)); }
    let written = with_buffer_contents_mut(buffer, |ptr, len, data| -> Result<(), String> {
        _check_buffer_data(&data, size)?;
        let offset = _usize(data.offset)?;
        let stride = _usize(data.stride)?;
        let end = offset.checked_add(stride * rows).ok_or("buffer end overflows")?;
        if end > len { return Err(format!("buffer ends at {end}, past its pool of {len} bytes")); }
        // SAFETY: Smithay hands a pointer to the mapped pool of `len` bytes,
        // valid and not aliased by Rust for the duration of this closure
        // (a SIGBUS from a shrunk file is caught by Smithay).
        let pool = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
        for (i, src) in pixels.chunks_exact(row).enumerate() {
            let start = offset + i * stride;
            let Some(dst) = pool.get_mut(start..start + row) else { return Err(format!("row {i} out of the pool")) };
            dst.copy_from_slice(src);
        }
        Ok(())
    });
    written.map_err(|e| format!("cannot map the buffer ({e:?})"))?
}

/// Registers a new session `session` of `source` and sends its
/// constraints, or `stopped` (logged) when the source is gone already.
fn _new_session(state: &mut State, session: ExtImageCopyCaptureSessionV1, source: Option<CaptureSource>, paint_cursors: bool) {
    let size = source.as_ref().map(|s| state._source_size(s));
    let entry = SessionEntry::new(session.clone(), paint_cursors);
    state.image_capture.sessions.push(entry);
    let index = state.image_capture.sessions.len() - 1;
    let (source, size) = match (source, size) {
        (Some(source), Some(Ok(size))) => (source, size),
        (_, Some(Err(why))) => {
            _stopped_at_creation(&session, &why);
            return;
        }
        _ => {
            _stopped_at_creation(&session, "its source is not an output of the compositor nor an open window handle");
            return;
        }
    };
    let label = state._describe_source(&source);
    if let Some(entry) = state.image_capture.sessions.get_mut(index) {
        entry.source = Some(source.clone());
        entry.size = size;
        entry.label = label.clone();
    }
    _send_constraints(&session, size);
    // Always on (one line per session, none per frame): who captures what.
    opusdm_ipc::err_log!(LOG_TAG, "image copy: new capture {} of {label}, {}x{}, paint_cursors {paint_cursors}", session.id(), size.0, size.1);
}

/// A short name of `source` for the log (`output NESTED-1`, `window 3`).
fn _label(source: &CaptureSource) -> String {
    match source {
        CaptureSource::Output(output) => format!("output {}", output.name()),
        CaptureSource::Toplevel(id) => format!("window {}", id.0),
    }
}

/// Sends `stopped` on a session that never started (logged with `why`).
fn _stopped_at_creation(session: &ExtImageCopyCaptureSessionV1, why: &str) {
    session.stopped();
    opusdm_ipc::err_log!(LOG_TAG, "image copy: session {} stopped: {why}", session.id());
}

/// `capture` on `frame`: protocol errors for a second `capture` and for no
/// buffer; else checks the session and the buffer and queues the frame
/// (`failed(stopped)` / `failed(buffer_constraints)`, logged, otherwise).
fn _capture(state: &mut State, frame: &ExtImageCopyCaptureFrameV1, data: &FrameData) {
    let buffer = {
        let mut inner = data.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.captured {
            opusdm_ipc::err_log!(LOG_TAG, "image copy: second capture on frame {}, protocol error", frame.id());
            frame.post_error(ext_image_copy_capture_frame_v1::Error::AlreadyCaptured, "capture was already sent on this frame");
            return;
        }
        let Some(buffer) = inner.buffer.clone() else {
            opusdm_ipc::err_log!(LOG_TAG, "image copy: capture on frame {} without a buffer, protocol error", frame.id());
            frame.post_error(ext_image_copy_capture_frame_v1::Error::NoBuffer, "capture sent without attach_buffer");
            return;
        };
        inner.captured = true;
        buffer
    };
    let entry = state.image_capture._index(&data.session).and_then(|i| state.image_capture.sessions.get(i));
    let Some((source, size, paint_cursors)) = entry.and_then(|e| e.source.clone().map(|s| (s, e.size, e.paint_cursors))) else {
        opusdm_ipc::debug_log!(LOG_TAG, "image copy: frame {} failed: its session is stopped or destroyed", frame.id());
        _fail(frame, FailureReason::Stopped);
        return;
    };
    if let Err(e) = _check_buffer(&buffer, size) {
        opusdm_ipc::err_log!(LOG_TAG, "image copy: frame {} failed: {e}", frame.id());
        _fail(frame, FailureReason::BufferConstraints);
        return;
    }
    state.image_capture.pending.push(PendingImageCapture { frame: frame.clone(), buffer, source, paint_cursors });
}

/// True (after a protocol error, logged) when `request` on `frame` comes
/// after `capture`.
fn _after_capture(frame: &ExtImageCopyCaptureFrameV1, data: &FrameData, request: &str) -> bool {
    if !data.inner.lock().unwrap_or_else(PoisonError::into_inner).captured { return false; }
    opusdm_ipc::err_log!(LOG_TAG, "image copy: {request} after capture on frame {}, protocol error", frame.id());
    frame.post_error(ext_image_copy_capture_frame_v1::Error::AlreadyCaptured, format!("{request} after capture"));
    true
}

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()> for State {
    /// A client bound the output source manager.
    fn bind(
        _state: &mut State,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, State>,
    ) {
        let manager = data_init.init(resource, ());
        opusdm_ipc::debug_log!(LOG_TAG, "image copy: output source manager {} bound", manager.id());
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for State {
    /// `create_source` on a `wl_output`: a source of that output, or of
    /// nothing (logged) when it is not an output of the compositor.
    fn request(
        state: &mut State,
        _client: &Client,
        _resource: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        use ext_output_image_capture_source_manager_v1::Request;
        match request {
            Request::CreateSource { source, output } => {
                let found = Output::from_resource(&output).filter(|o| state.outputs.contains(o));
                if found.is_none() {
                    opusdm_ipc::err_log!(LOG_TAG, "image copy: source of {} which is not an output of the compositor: its sessions stop", output.id());
                }
                data_init.init(source, found.map(CaptureSource::Output));
            }
            Request::Destroy => {}
            other => opusdm_ipc::err_log!(LOG_TAG, "image copy: unknown output source manager request {other:?} ignored"),
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for State {
    /// A client bound the toplevel source manager.
    fn bind(
        _state: &mut State,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, State>,
    ) {
        let manager = data_init.init(resource, ());
        opusdm_ipc::debug_log!(LOG_TAG, "image copy: toplevel source manager {} bound", manager.id());
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for State {
    /// `create_source` on an ext-foreign-toplevel handle: a source of the
    /// window of that open handle, or of nothing (logged) when the handle is
    /// closed or names no window.
    fn request(
        state: &mut State,
        _client: &Client,
        _resource: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        use ext_foreign_toplevel_image_capture_source_manager_v1::Request;
        match request {
            Request::CreateSource { source, toplevel_handle } => {
                let handle = ForeignToplevelHandle::from_resource(&toplevel_handle);
                let identifier = handle.as_ref().filter(|h| !h.is_closed()).map(ForeignToplevelHandle::identifier);
                let window = identifier.as_deref().and_then(|i| state.window_of_foreign_id(i));
                match (&identifier, window) {
                    (Some(i), Some(id)) => opusdm_ipc::debug_log!(LOG_TAG, "image copy: source of handle {i}: window {}", id.0),
                    (Some(i), None) => opusdm_ipc::err_log!(LOG_TAG, "image copy: source of handle {i} which names no window: its sessions stop"),
                    (None, _) => {
                        opusdm_ipc::err_log!(LOG_TAG, "image copy: source of the closed or unknown handle {}: its sessions stop", toplevel_handle.id());
                    }
                }
                data_init.init(source, window.map(CaptureSource::Toplevel));
            }
            Request::Destroy => {}
            other => opusdm_ipc::err_log!(LOG_TAG, "image copy: unknown toplevel source manager request {other:?} ignored"),
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, Option<CaptureSource>> for State {
    /// Only `destroy`: the sessions made from the source go on.
    fn request(
        _state: &mut State,
        _client: &Client,
        _resource: &ExtImageCaptureSourceV1,
        request: ext_image_capture_source_v1::Request,
        _data: &Option<CaptureSource>,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        use ext_image_capture_source_v1::Request;
        match request {
            Request::Destroy => {}
            other => opusdm_ipc::err_log!(LOG_TAG, "image copy: unknown source request {other:?} ignored"),
        }
    }
}

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, ()> for State {
    /// A client bound the copy capture manager.
    fn bind(
        _state: &mut State,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, State>,
    ) {
        let manager = data_init.init(resource, ());
        opusdm_ipc::debug_log!(LOG_TAG, "image copy: manager {} bound", manager.id());
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for State {
    /// `create_session` (an unknown option bit is the `invalid_option`
    /// protocol error); `create_pointer_cursor_session` is not supported.
    fn request(
        state: &mut State,
        _client: &Client,
        _resource: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        use ext_image_copy_capture_manager_v1::{Options, Request};
        match request {
            Request::CreateSession { session, source, options } => {
                let session = data_init.init(session, ());
                let paint_cursors = match options {
                    WEnum::Value(o) => o.contains(Options::PaintCursors),
                    WEnum::Unknown(bits) => {
                        opusdm_ipc::err_log!(LOG_TAG, "image copy: session {} with invalid options {bits:#x}, protocol error", session.id());
                        session.post_error(ext_image_copy_capture_manager_v1::Error::InvalidOption, format!("invalid options {bits:#x}"));
                        return;
                    }
                };
                let source = source.data::<Option<CaptureSource>>().cloned().flatten();
                _new_session(state, session, source, paint_cursors);
            }
            Request::CreatePointerCursorSession { session, .. } => {
                let cursor = data_init.init(session, ());
                opusdm_ipc::err_log!(LOG_TAG, "image copy: cursor session {} is not supported: its capture session stops at once", cursor.id());
            }
            Request::Destroy => {}
            other => opusdm_ipc::err_log!(LOG_TAG, "image copy: unknown manager request {other:?} ignored"),
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for State {
    /// `get_capture_session`: a session stopped at once (not supported).
    fn request(
        state: &mut State,
        _client: &Client,
        _resource: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        use ext_image_copy_capture_cursor_session_v1::Request;
        match request {
            Request::GetCaptureSession { session } => {
                let session = data_init.init(session, ());
                let entry = SessionEntry::new(session.clone(), false);
                state.image_capture.sessions.push(entry);
                _stopped_at_creation(&session, "cursor sessions are not supported");
            }
            Request::Destroy => {}
            other => opusdm_ipc::err_log!(LOG_TAG, "image copy: unknown cursor session request {other:?} ignored"),
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    /// `create_frame`: a second frame while the previous one is alive and
    /// not yet answered (no `ready` / `failed` sent) is the `duplicate_frame`
    /// protocol error; an answered frame frees the session, kept alive or not.
    fn request(
        state: &mut State,
        _client: &Client,
        resource: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        use ext_image_copy_capture_session_v1::Request;
        match request {
            Request::CreateFrame { frame } => {
                let frame = data_init.init(frame, FrameData { session: resource.clone(), inner: Mutex::new(FrameInner::default()) });
                let Some(entry) = state.image_capture._index(resource).and_then(|i| state.image_capture.sessions.get_mut(i)) else {
                    opusdm_ipc::err_log!(LOG_TAG, "image copy: frame {} of an unknown session {}", frame.id(), resource.id());
                    return;
                };
                if entry.frame.as_ref().is_some_and(_holds_slot) {
                    opusdm_ipc::err_log!(LOG_TAG, "image copy: second frame on session {}, protocol error", resource.id());
                    resource.post_error(ext_image_copy_capture_session_v1::Error::DuplicateFrame, "create_frame before the previous frame was answered or destroyed");
                    return;
                }
                if let Some(old) = entry.frame.as_ref().filter(|f| f.is_alive()) {
                    opusdm_ipc::debug_log!(LOG_TAG, "image copy: frame {} on session {} while the answered frame {} is still alive", frame.id(), resource.id(), old.id());
                }
                entry.frame = Some(frame);
            }
            Request::Destroy => {}
            other => opusdm_ipc::err_log!(LOG_TAG, "image copy: unknown session request {other:?} ignored"),
        }
    }

    /// The session is gone (destroyed, or its client died): it leaves the
    /// table; a frame of it still queued gets `failed(stopped)` at the next
    /// servicing (or goes with its client).
    fn destroyed(state: &mut State, _client: ClientId, resource: &ExtImageCopyCaptureSessionV1, _data: &()) {
        let counts = state.image_capture.sessions.iter().find(|e| &e.session == resource).map(|e| (e.readies, e.keepalives, e.label.clone()));
        state.image_capture.sessions.retain(|e| &e.session != resource);
        let (readies, keepalives, label) = counts.unwrap_or_else(|| (0, 0, "unknown session".to_string()));
        // Always on: the normal end of a capture, paired with "new capture".
        opusdm_ipc::err_log!(LOG_TAG, "image copy: capture {} of {label} ended ({readies} frame(s) ready, {keepalives} of them keepalives)", resource.id());
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, FrameData> for State {
    /// `attach_buffer`, `damage_buffer` (checked, the whole buffer is
    /// always written) and `capture`.
    fn request(
        state: &mut State,
        _client: &Client,
        resource: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        data: &FrameData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        use ext_image_copy_capture_frame_v1::Request;
        match request {
            Request::AttachBuffer { buffer } => {
                if _after_capture(resource, data, "attach_buffer") { return; }
                data.inner.lock().unwrap_or_else(PoisonError::into_inner).buffer = Some(buffer);
            }
            Request::DamageBuffer { x, y, width, height } => {
                if _after_capture(resource, data, "damage_buffer") { return; }
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    opusdm_ipc::err_log!(LOG_TAG, "image copy: invalid damage {x},{y} {width}x{height} on frame {}, protocol error", resource.id());
                    resource.post_error(ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage, "invalid buffer damage");
                }
            }
            Request::Capture => _capture(state, resource, data),
            Request::Destroy => {}
            other => opusdm_ipc::err_log!(LOG_TAG, "image copy: unknown frame request {other:?} ignored"),
        }
    }

    /// The frame is gone (destroyed, or its client died): it leaves the
    /// queue and its session may create a new one. An answered frame
    /// destroyed after its session made a newer one touches neither: it is
    /// not in the queue and no longer the session's frame.
    fn destroyed(state: &mut State, _client: ClientId, resource: &ExtImageCopyCaptureFrameV1, data: &FrameData) {
        let before = state.image_capture.pending.len();
        state.image_capture.pending.retain(|c| &c.frame != resource);
        if state.image_capture.pending.len() != before {
            opusdm_ipc::debug_log!(LOG_TAG, "image copy: frame {} destroyed before its copy, dropped", resource.id());
        }
        if let Some(entry) = state.image_capture._index(&data.session).and_then(|i| state.image_capture.sessions.get_mut(i)) {
            if entry.frame.as_ref() == Some(resource) {
                entry.frame = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangles_that_share_a_pixel_overlap() {
        let a = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        assert!(_overlap(a, Rect { x: 1919, y: 1079, w: 5, h: 5 }));
        assert!(!_overlap(a, Rect { x: 1920, y: 0, w: 100, h: 100 }));
        assert!(!_overlap(a, Rect { x: 0, y: 0, w: 0, h: 0 }));
    }

    #[test]
    fn a_negative_size_is_refused() {
        assert_eq!(_usize(4), Ok(4));
        assert!(_usize(-1).is_err());
    }
}
