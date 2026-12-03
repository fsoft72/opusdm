//! Screen captures (wlr-screencopy, ext-image-copy-capture) of the backends
//! that draw with GLES (nested window, DRM): the captures queued in `State`
//! are answered from one offscreen render per captured output of the same
//! element list as that output's screen (`scene::scene_elements`), read
//! back with `ExportMem`. Every output of the state can be captured (DRM:
//! each connector that is on). The cursor is not in that list; the snap
//! zone preview is (a capture shows the screen as drawn, minus the cursor).
//! An ext-image-copy-capture frame whose session paints cursors, with the
//! pointer over its output, gets the pointer too (`_pointer_elements`: the
//! software arrow for a named cursor, the client cursor surface, the drag
//! icon): that picture is a second render of the output, made only when
//! such a frame waits, and shared by every such frame of that output.
//! Every other capture of an output in one call (screencopy copies and
//! ext-image-copy-capture frames) shares one render. An
//! ext-image-copy-capture frame of a window is one offscreen render of that
//! window alone at its frame size (`scene::window_capture_elements`, never
//! the pointer), made once per window per call and shared by its frames;
//! a hidden window is drawn from its last committed buffers.
//!
//! Ownership: nothing is kept here. The offscreen texture, its damage
//! tracker and the pictures read back live only for one call of
//! `service_captures` (one per captured output and pointer choice, and one
//! per captured window, dropped at its end); the renderer, the frame parts
//! and the arrow image are the caller's.

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::{memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement}, Kind},
            gles::{GlesRenderer, GlesTexture},
            Bind, ExportMem, Offscreen,
        },
    },
    input::pointer::CursorImageStatus,
    output::Output,
    utils::{Buffer as BufferCoord, Logical, Point, Rectangle, Size, Transform},
};

use super::drm::CURSOR_HOTSPOT;
use super::scene::{cursor_elements, scene_elements, window_capture_elements, ErrorThrottle, SceneElement, SceneParts, CLEAR_COLOR};
use crate::draw::DRAW_SCALE;
use crate::geometry::Rect;
use crate::protocols::image_capture::CaptureSource;
use crate::protocols::screencopy::{crop_xrgb, rgba_to_xrgb};
use crate::state::State;
use crate::wm::WindowId;

/// Pixel format of the offscreen capture texture and of its read back
/// (RGBA bytes, readable on every GLES 2 implementation).
const CAPTURE_FOURCC: Fourcc = Fourcc::Abgr8888;

/// The scale the captures draw the scene at: 1, so a capture of an output
/// is a picture of its logical size whatever the output scale (the
/// protocols, the sizes announced to the clients and the crops are in
/// logical pixels). A client surface of a scaled output is drawn smaller.
const CAPTURE_SCALE: f64 = 1.0;

/// An output picture read back for the captures of one frame: the output,
/// whether the pointer is in it, its size and the picture (or why it could
/// not be drawn).
type Picture = (Output, bool, (i32, i32), Result<Vec<u8>, String>);

/// A window picture read back for the frames of one call: the window and
/// its picture (or why it could not be drawn).
type WindowPicture = (WindowId, Result<Vec<u8>, String>);

/// Answers the screen captures queued in `state`: one offscreen render of
/// the scene per captured output (made once for all the captures of that
/// output in this frame; a second one with the pointer for the
/// ext-image-copy-capture frames that paint it, `arrow` being the software
/// arrow of a named cursor, `None`: no arrow), each screencopy copy cropped
/// to its region, each image copy frame given the whole output. A failed
/// render fails the captures of that output; a capture of an output that
/// is not in the state any more fails (both logged by the completions).
pub fn service_captures(
    renderer: &mut GlesRenderer,
    state: &mut State,
    parts: &SceneParts,
    errors: &mut ErrorThrottle,
    arrow: Option<&MemoryRenderBuffer>,
) {
    let captures = state.take_pending_captures();
    let images = state.take_pending_image_captures();
    if captures.is_empty() && images.is_empty() { return; }
    let mut pictures: Vec<Picture> = Vec::new();
    let mut windows: Vec<WindowPicture> = Vec::new();
    for capture in captures {
        if !state.outputs.contains(&capture.output) {
            let why = format!("output {} is not an output of the compositor any more", capture.output.name());
            state.complete_capture(capture, Err(why));
            continue;
        }
        let index = _picture(renderer, state, &capture.output, false, parts, errors, arrow, &mut pictures);
        let pixels = match pictures.get(index) {
            Some((_, _, size, full)) => _capture_pixels(full, *size, capture.region),
            None => Err(format!("output {}: no picture was drawn", capture.output.name())),
        };
        state.complete_capture(capture, pixels);
    }
    for image in images {
        let output = match &image.source {
            CaptureSource::Output(output) if state.outputs.contains(output) => output.clone(),
            CaptureSource::Output(output) => {
                let why = format!("output {} is not an output of the compositor any more", output.name());
                state.complete_image_capture(image, Err(why));
                continue;
            }
            CaptureSource::Toplevel(id) => {
                let id = *id;
                let pixels = match windows.iter().find(|(w, _)| *w == id) {
                    Some((_, picture)) => picture.clone(),
                    None => {
                        let picture = _capture_window(renderer, state, id, parts, errors);
                        windows.push((id, picture.clone()));
                        picture
                    }
                };
                state.complete_image_capture(image, pixels);
                continue;
            }
        };
        let pointer = state.image_capture_draws_pointer(&image);
        let index = _picture(renderer, state, &output, pointer, parts, errors, arrow, &mut pictures);
        let pixels = match pictures.get(index) {
            Some((_, _, _, full)) => full.clone(),
            None => Err(format!("output {}: no picture was drawn", output.name())),
        };
        state.complete_image_capture(image, pixels);
    }
}

/// The index in `pictures` of the picture of `output` (with the pointer
/// when `pointer`), rendered and added first when it is not there yet.
#[allow(clippy::too_many_arguments)]
fn _picture(
    renderer: &mut GlesRenderer,
    state: &State,
    output: &Output,
    pointer: bool,
    parts: &SceneParts,
    errors: &mut ErrorThrottle,
    arrow: Option<&MemoryRenderBuffer>,
    pictures: &mut Vec<Picture>,
) -> usize {
    if let Some(index) = pictures.iter().position(|(o, p, _, _)| o == output && *p == pointer) {
        return index;
    }
    let area = state.output_rect(output);
    let arrow = if pointer { Some(arrow) } else { None };
    let full = _capture_output(renderer, state, output, parts, errors, arrow);
    pictures.push((output.clone(), pointer, (area.w, area.h), full));
    pictures.len() - 1
}

/// The pixels of `region` cut out of the output picture `full` (of
/// `size`); an error when the render failed.
fn _capture_pixels(full: &Result<Vec<u8>, String>, size: (i32, i32), region: Rect) -> Result<Vec<u8>, String> {
    let full = full.as_ref().map_err(Clone::clone)?;
    crop_xrgb(full, size, region)
}

/// The whole `output` as a top-down `Xrgb8888` picture: its scene rendered
/// into an offscreen texture and read back; with the pointer in front when
/// `pointer` is `Some` (holding the software arrow, if any).
fn _capture_output(
    renderer: &mut GlesRenderer,
    state: &State,
    output: &Output,
    parts: &SceneParts,
    errors: &mut ErrorThrottle,
    pointer: Option<Option<&MemoryRenderBuffer>>,
) -> Result<Vec<u8>, String> {
    let area = state.output_rect(output);
    if area.w <= 0 || area.h <= 0 { return Err(format!("the output has no size ({}x{})", area.w, area.h)); }
    let size = Size::<i32, BufferCoord>::from((area.w, area.h));
    let mut texture: GlesTexture = Offscreen::<GlesTexture>::create_buffer(renderer, CAPTURE_FOURCC, size)
        .map_err(|e| format!("capture texture: {e}"))?;
    let mut elements = match pointer {
        Some(arrow) => _pointer_elements(renderer, state, output, arrow, errors),
        None => Vec::new(),
    };
    elements.extend(scene_elements(renderer, state, output, parts, errors, CAPTURE_SCALE));
    // A texture is not upside down: `Normal` puts the top row first in memory.
    let mut damage = OutputDamageTracker::new((area.w, area.h), CAPTURE_SCALE, Transform::Normal);
    let mut target = renderer.bind(&mut texture).map_err(|e| format!("capture bind: {e}"))?;
    damage
        .render_output(renderer, &mut target, 0, &elements, CLEAR_COLOR)
        .map_err(|e| format!("capture render: {e:?}"))?;
    let mapping = renderer
        .copy_framebuffer(&target, Rectangle::from_size(size), CAPTURE_FOURCC)
        .map_err(|e| format!("capture read back: {e}"))?;
    let rgba = renderer.map_texture(&mapping).map_err(|e| format!("capture map: {e}"))?;
    Ok(rgba_to_xrgb(rgba))
}

/// The window `id` alone as a top-down `Xrgb8888` picture of its frame
/// size (`State::window_capture`, `scene::window_capture_elements`):
/// rendered into an offscreen texture and read back. An error when the
/// window is gone (its session was stopped by the check just before, so not
/// expected) or the render fails.
fn _capture_window(
    renderer: &mut GlesRenderer,
    state: &State,
    id: WindowId,
    parts: &SceneParts,
    errors: &mut ErrorThrottle,
) -> Result<Vec<u8>, String> {
    let capture = state.window_capture(id)?;
    let (w, h) = (capture.frame.w, capture.frame.h);
    if w <= 0 || h <= 0 { return Err(format!("window {} has no size ({w}x{h})", id.0)); }
    let size = Size::<i32, BufferCoord>::from((w, h));
    let mut texture: GlesTexture = Offscreen::<GlesTexture>::create_buffer(renderer, CAPTURE_FOURCC, size)
        .map_err(|e| format!("window capture texture: {e}"))?;
    let elements = window_capture_elements(renderer, state, &capture, parts, errors);
    let mut damage = OutputDamageTracker::new((w, h), f64::from(DRAW_SCALE), Transform::Normal);
    let mut target = renderer.bind(&mut texture).map_err(|e| format!("window capture bind: {e}"))?;
    damage
        .render_output(renderer, &mut target, 0, &elements, CLEAR_COLOR)
        .map_err(|e| format!("window capture render: {e:?}"))?;
    let mapping = renderer
        .copy_framebuffer(&target, Rectangle::from_size(size), CAPTURE_FOURCC)
        .map_err(|e| format!("window capture read back: {e}"))?;
    let rgba = renderer.map_texture(&mapping).map_err(|e| format!("window capture map: {e}"))?;
    Ok(rgba_to_xrgb(rgba))
}

/// The elements of the pointer on `output` in a capture, front to back:
/// the software `arrow` for a named cursor (as the DRM screen draws it),
/// then `cursor_elements` (client cursor surface, drag icon). A texture
/// upload failure is logged (rate limited) and the arrow left out.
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
        let loc = pointer.current_location() - origin - Point::from(CURSOR_HOTSPOT);
        match MemoryRenderBufferRenderElement::from_buffer(renderer, loc.to_physical(1.0), arrow, None, None, None, Kind::Cursor) {
            Ok(element) => elements.push(SceneElement::Image(element)),
            Err(e) => errors.log("capture cursor texture", &e.to_string()),
        }
    }
    elements.extend(cursor_elements(renderer, state, output, errors, CAPTURE_SCALE));
    elements
}
