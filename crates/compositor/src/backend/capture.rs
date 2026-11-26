//! Screen captures (wlr-screencopy) of the backends that draw with GLES
//! (nested window, DRM): the captures queued in `State` are answered from
//! one offscreen render of the same element list as the screen
//! (`scene::scene_elements`), read back with `ExportMem`. The cursor is not
//! in that list; the snap zone preview is (a capture shows the screen as
//! drawn, minus the cursor).
//!
//! Ownership: nothing is kept here. The offscreen texture and its damage
//! tracker live only for one render; the renderer and the frame parts are
//! the caller's.

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            gles::{GlesRenderer, GlesTexture},
            Bind, ExportMem, Offscreen,
        },
    },
    utils::{Buffer as BufferCoord, Rectangle, Size, Transform},
};

use super::scene::{scene_elements, ErrorThrottle, SceneParts, CLEAR_COLOR};
use crate::draw::DRAW_SCALE;
use crate::protocols::screencopy::{crop_xrgb, rgba_to_xrgb, PendingCapture};
use crate::state::State;

/// Pixel format of the offscreen capture texture and of its read back
/// (RGBA bytes, readable on every GLES 2 implementation).
const CAPTURE_FOURCC: Fourcc = Fourcc::Abgr8888;

/// Answers the screen captures queued in `state`: one offscreen render of
/// the scene for all of them, each cropped to its region. A failed render
/// fails every capture of this frame (logged by `complete_capture`).
pub fn service_captures(renderer: &mut GlesRenderer, state: &mut State, parts: &SceneParts, errors: &mut ErrorThrottle) {
    let captures = state.take_pending_captures();
    if captures.is_empty() { return; }
    let area = state.output_rect(state.outputs.primary());
    let full = _capture_output(renderer, state, parts, errors);
    for capture in captures {
        let pixels = _capture_pixels(state, &capture, &full, (area.w, area.h));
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

/// The pixels of `capture` cut out of the output picture `full` (of
/// `size`); an error when the render failed or the capture is not of the
/// drawn output (the primary output: this backend draws one output).
fn _capture_pixels(state: &State, capture: &PendingCapture, full: &Result<Vec<u8>, String>, size: (i32, i32)) -> Result<Vec<u8>, String> {
    let drawn = state.outputs.primary();
    if capture.output != *drawn {
        return Err(format!("output {} is not the drawn output {}", capture.output.name(), drawn.name()));
    }
    let full = full.as_ref().map_err(Clone::clone)?;
    crop_xrgb(full, size, capture.region)
}

/// The whole output as a top-down `Xrgb8888` picture: the scene (no
/// cursor) rendered into an offscreen texture and read back.
fn _capture_output(
    renderer: &mut GlesRenderer,
    state: &State,
    parts: &SceneParts,
    errors: &mut ErrorThrottle,
) -> Result<Vec<u8>, String> {
    let output = state.outputs.primary();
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
