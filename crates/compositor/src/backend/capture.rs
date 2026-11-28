//! Screen captures (wlr-screencopy) of the backends that draw with GLES
//! (nested window, DRM): the captures queued in `State` are answered from
//! one offscreen render per captured output of the same element list as
//! that output's screen (`scene::scene_elements`), read back with
//! `ExportMem`. Every output of the state can be captured (DRM: each
//! connector that is on). The cursor is not in that list; the snap zone
//! preview is (a capture shows the screen as drawn, minus the cursor).
//!
//! Ownership: nothing is kept here. The offscreen texture, its damage
//! tracker and the pictures read back live only for one call of
//! `service_captures` (one per captured output, dropped at its end); the
//! renderer and the frame parts are the caller's.

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            gles::{GlesRenderer, GlesTexture},
            Bind, ExportMem, Offscreen,
        },
    },
    output::Output,
    utils::{Buffer as BufferCoord, Rectangle, Size, Transform},
};

use super::scene::{scene_elements, ErrorThrottle, SceneParts, CLEAR_COLOR};
use crate::draw::DRAW_SCALE;
use crate::geometry::Rect;
use crate::protocols::screencopy::{crop_xrgb, rgba_to_xrgb};
use crate::state::State;

/// Pixel format of the offscreen capture texture and of its read back
/// (RGBA bytes, readable on every GLES 2 implementation).
const CAPTURE_FOURCC: Fourcc = Fourcc::Abgr8888;

/// An output picture read back for the captures of one frame: the output,
/// its size and the picture (or why it could not be drawn).
type Picture = (Output, (i32, i32), Result<Vec<u8>, String>);

/// Answers the screen captures queued in `state`: one offscreen render of
/// the scene per captured output (made once for all the captures of that
/// output in this frame), each capture cropped to its region. A failed
/// render fails the captures of that output; a capture of an output that
/// is not in the state any more fails (both logged by `complete_capture`).
pub fn service_captures(renderer: &mut GlesRenderer, state: &mut State, parts: &SceneParts, errors: &mut ErrorThrottle) {
    let captures = state.take_pending_captures();
    if captures.is_empty() { return; }
    let mut pictures: Vec<Picture> = Vec::new();
    for capture in captures {
        if !state.outputs.contains(&capture.output) {
            let why = format!("output {} is not an output of the compositor any more", capture.output.name());
            state.complete_capture(capture, Err(why));
            continue;
        }
        if !pictures.iter().any(|(o, _, _)| *o == capture.output) {
            let area = state.output_rect(&capture.output);
            let full = _capture_output(renderer, state, &capture.output, parts, errors);
            pictures.push((capture.output.clone(), (area.w, area.h), full));
        }
        let pixels = match pictures.iter().find(|(o, _, _)| *o == capture.output) {
            Some((_, size, full)) => _capture_pixels(full, *size, capture.region),
            None => Err(format!("output {}: no picture was drawn", capture.output.name())),
        };
        state.complete_capture(capture, pixels);
    }
}

/// Fails every screen capture queued in `state` with `why` (logged by
/// `complete_capture`): nothing can be drawn now (the DRM session is
/// paused).
pub fn fail_captures(state: &mut State, why: &str) {
    for capture in state.take_pending_captures() {
        state.complete_capture(capture, Err(why.to_string()));
    }
}

/// The pixels of `region` cut out of the output picture `full` (of
/// `size`); an error when the render failed.
fn _capture_pixels(full: &Result<Vec<u8>, String>, size: (i32, i32), region: Rect) -> Result<Vec<u8>, String> {
    let full = full.as_ref().map_err(Clone::clone)?;
    crop_xrgb(full, size, region)
}

/// The whole `output` as a top-down `Xrgb8888` picture: its scene (no
/// cursor) rendered into an offscreen texture and read back.
fn _capture_output(
    renderer: &mut GlesRenderer,
    state: &State,
    output: &Output,
    parts: &SceneParts,
    errors: &mut ErrorThrottle,
) -> Result<Vec<u8>, String> {
    let area = state.output_rect(output);
    if area.w <= 0 || area.h <= 0 { return Err(format!("the output has no size ({}x{})", area.w, area.h)); }
    let size = Size::<i32, BufferCoord>::from((area.w, area.h));
    let mut texture: GlesTexture = Offscreen::<GlesTexture>::create_buffer(renderer, CAPTURE_FOURCC, size)
        .map_err(|e| format!("capture texture: {e}"))?;
    let elements = scene_elements(renderer, state, output, parts, errors);
    // A texture is not upside down: `Normal` puts the top row first in memory.
    let mut damage = OutputDamageTracker::new((area.w, area.h), f64::from(DRAW_SCALE), Transform::Normal);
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
