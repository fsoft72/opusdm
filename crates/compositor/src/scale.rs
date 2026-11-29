//! The preferred fractional scale of the surfaces: every surface of a
//! window, of a layer surface and of their popups is told the scale of the
//! output it is on (`wp_fractional_scale_v1.preferred_scale`).
//!
//! Ownership: nothing is kept here. The value lives in each surface's own
//! data (`smithay::wayland::fractional_scale`), so a surface that dies takes
//! it along; `State::refresh` calls `refresh_preferred_scales` and only a
//! changed value is sent to the client.

use smithay::{
    desktop::{layer_map_for_output, PopupManager},
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    wayland::{
        compositor::{with_surface_tree_downward, TraversalAction},
        fractional_scale::with_fractional_scale,
    },
};

use crate::state::State;

/// Sets the preferred scale `scale` on `surface` and its subsurfaces.
fn _set_tree(surface: &WlSurface, scale: f64) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, states, _| with_fractional_scale(states, |fractional| fractional.set_preferred_scale(scale)),
        |_, _, _| true,
    );
}

/// Sets the preferred scale `scale` on `surface`, its subsurfaces and its
/// popups (and theirs).
fn _set_with_popups(surface: &WlSurface, scale: f64) {
    _set_tree(surface, scale);
    for (popup, _) in PopupManager::popups_for_surface(surface) {
        _set_tree(popup.wl_surface(), scale);
    }
}

/// The scale a client should draw at on `output`.
fn _scale_of(output: &Output) -> f64 {
    output.current_scale().fractional_scale()
}

impl State {
    /// Tells every window, layer surface and popup the scale of its output
    /// (only a changed value reaches the client). Windows are on the output
    /// that holds the centre of their rectangle (`output_of_window`).
    pub fn refresh_preferred_scales(&mut self) {
        for wl in self.windows.keys() {
            _set_with_popups(wl, _scale_of(&self.output_of_window(wl)));
        }
        for output in self.outputs.iter() {
            let scale = _scale_of(output);
            for layer in layer_map_for_output(output).layers() {
                _set_with_popups(layer.wl_surface(), scale);
            }
        }
    }

    /// The integer scale the compositor drawn images (title bars, menus,
    /// the switcher) are drawn at: the largest output scale rounded up, at
    /// least 1, so on every output such an image is only scaled down and
    /// stays sharp.
    pub fn draw_scale(&self) -> i32 {
        let largest = self.outputs.iter().map(_scale_of).fold(1.0, f64::max);
        (largest.ceil() as i32).clamp(1, 4)
    }
}
