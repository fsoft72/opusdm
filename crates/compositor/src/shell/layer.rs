//! wlr-layer-shell: panels, docks, the Run window and their popups.
//!
//! Every layer surface goes into the layer map of one output: the output it
//! asked for, else the output under the pointer when it is created. The map
//! is arranged on every commit of a layer surface and its non exclusive zone
//! is the usable area of that output (`State::usable_area_of`). The layer
//! surfaces of a removed output get `closed` (`close_layers_of_output`).

use std::cell::Cell;

use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    desktop::{layer_map_for_output, LayerSurface, WindowSurfaceType},
    output::Output,
    reexports::{
        wayland_protocols_wlr::layer_shell::v1::server::{
            zwlr_layer_shell_v1::ZwlrLayerShellV1,
            zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
        },
        wayland_server::{
            backend::ClientId,
            delegate_dispatch, delegate_global_dispatch,
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
            Client, DataInit, Dispatch, DisplayHandle, Resource,
        },
    },
    wayland::{
        compositor::with_states,
        shell::{
            wlr_layer::{
                Anchor, KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface, LayerSurfaceCachedState,
                LayerSurfaceData, WlrLayerShellGlobalData, WlrLayerShellHandler, WlrLayerShellState,
                WlrLayerSurfaceUserData,
            },
            xdg::PopupSurface,
        },
    },
};

use crate::geometry::Rect;
use crate::state::{State, LOG_TAG};

/// Mark in the user data of a layer surface: true once it committed a
/// buffer, until it is hidden by a null buffer.
struct LayerShown(Cell<bool>);

/// Mark in the user data of a layer surface: true while it is on demand after
/// having been exclusive, so it kept the keyboard ([`_end_exclusive_keyboard`]).
struct KeyboardKept(Cell<bool>);

/// A layer surface hidden by a null buffer (its role kept) and the name of
/// the output whose layer map it left (it maps there again).
#[derive(Debug, Clone)]
pub struct HiddenLayer {
    /// The layer surface.
    pub layer: LayerSurface,
    /// Name of the output it was on.
    pub output: String,
}

impl WlrLayerShellHandler for State {
    /// The layer shell state.
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    /// Puts the new layer surface in the layer map of the output it asked
    /// for, else (none asked, or one that is gone) of the output under the
    /// pointer. Its initial configure goes out on its first commit, after
    /// the map is arranged.
    fn new_layer_surface(&mut self, surface: WlrLayerSurface, output: Option<WlOutput>, layer: Layer, namespace: String) {
        let id = surface.wl_surface().id();
        let asked = output.as_ref().and_then(Output::from_resource).filter(|o| self.outputs.contains(o));
        if output.is_some() && asked.is_none() {
            opusdm_ipc::debug_log!(LOG_TAG, "layer {id}: requested output is gone, the output under the pointer is used");
        }
        let target = asked.unwrap_or_else(|| self.pointer_output());
        opusdm_ipc::debug_log!(LOG_TAG, "new layer surface {id} {namespace:?} on {layer:?}, output {}", target.name());
        _clear_roleless_anchor(surface.wl_surface(), layer);
        let mut map = layer_map_for_output(&target);
        if let Err(err) = map.map_layer(&LayerSurface::new(surface, namespace)) {
            opusdm_ipc::err_log!(LOG_TAG, "layer surface {id} not mapped: {err}");
        }
    }

    /// A popup adopted by a layer surface (`zwlr_layer_surface_v1.get_popup`):
    /// now that its parent is known it is kept inside the output. The popup
    /// manager adds it to the tree of the layer on its first commit.
    fn new_popup(&mut self, parent: WlrLayerSurface, popup: PopupSurface) {
        opusdm_ipc::debug_log!(LOG_TAG, "popup {} adopted by layer {}", popup.wl_surface().id(), parent.wl_surface().id());
        self.unconstrain_popup(&popup);
    }

    /// Removes the layer surface from the layer map (or from the hidden
    /// layers); maximized windows follow the new usable area and the keyboard
    /// goes back to the topmost window when the layer had it.
    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let wl = surface.wl_surface().clone();
        let hidden = self.hidden_layers.len();
        self.hidden_layers.retain(|h| h.layer.layer_surface() != &surface);
        if self.hidden_layers.len() != hidden {
            opusdm_ipc::debug_log!(LOG_TAG, "hidden layer surface {} destroyed", wl.id());
        }
        let before = self.usable_areas();
        match self.layer_output(&wl) {
            Some(output) => {
                let mut map = layer_map_for_output(&output);
                let layer = map.layers().find(|l| l.layer_surface() == &surface).cloned();
                if let Some(layer) = layer {
                    map.unmap_layer(&layer);
                }
            }
            None => opusdm_ipc::debug_log!(LOG_TAG, "destroyed layer {} was not in a layer map", wl.id()),
        }
        opusdm_ipc::debug_log!(LOG_TAG, "layer surface {} destroyed", wl.id());
        self.usable_area_changed(&before);
        _release_keyboard(self, &wl);
    }
}

// `delegate_layer_shell!` without its `zwlr_layer_surface_v1` part: that one
// is the `Dispatch` impl below, which wraps Smithay's.
delegate_dispatch!(State: [ZwlrLayerShellV1: ()] => WlrLayerShellState);
delegate_global_dispatch!(State: [ZwlrLayerShellV1: WlrLayerShellGlobalData] => WlrLayerShellState);

impl Dispatch<ZwlrLayerSurfaceV1, WlrLayerSurfaceUserData> for State {
    /// Every request goes to Smithay unchanged.
    fn request(
        state: &mut State,
        client: &Client,
        resource: &ZwlrLayerSurfaceV1,
        request: zwlr_layer_surface_v1::Request,
        data: &WlrLayerSurfaceUserData,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        <WlrLayerShellState as Dispatch<ZwlrLayerSurfaceV1, WlrLayerSurfaceUserData, State>>::request(
            state, client, resource, request, data, dh, data_init,
        );
    }

    /// Smithay's destroy (which calls `layer_destroyed`), then the size check
    /// Smithay keeps on the `wl_surface` is satisfied for the commits of the
    /// now role-less surface (see [`_set_roleless_anchor`]).
    fn destroyed(state: &mut State, client: ClientId, resource: &ZwlrLayerSurfaceV1, data: &WlrLayerSurfaceUserData) {
        let surface = state
            .layer_shell_state
            .layer_surfaces()
            .find(|layer| layer.shell_surface() == resource)
            .map(|layer| layer.wl_surface().clone());
        <WlrLayerShellState as Dispatch<ZwlrLayerSurfaceV1, WlrLayerSurfaceUserData, State>>::destroyed(
            state, client, resource, data,
        );
        let Some(surface) = surface else {
            opusdm_ipc::debug_log!(LOG_TAG, "destroyed layer surface {} was not known", resource.id());
            return;
        };
        _set_roleless_anchor(&surface);
    }
}

/// Smithay 0.7 checks the layer size on every commit of the `wl_surface`
/// (a pre-commit hook that is never removed) and, when the layer surface is
/// destroyed, resets its state to size 0 with no anchor. GTK hides a layer
/// window by destroying the `zwlr_layer_surface_v1` and then committing a
/// null buffer on the same `wl_surface`: the check fails and the client is
/// killed with `invalid_size` (opusdm-notify died this way). Anchoring the
/// pending state to every edge makes the check pass; nothing reads it while
/// the surface has no layer role, and [`_clear_roleless_anchor`] drops it
/// when the surface gets a layer role again.
fn _set_roleless_anchor(surface: &WlSurface) {
    with_states(surface, |states| {
        states.cached_state.get::<LayerSurfaceCachedState>().pending().anchor = Anchor::all();
    });
}

/// A new layer surface on `surface` starts from the default state (as on a
/// fresh `wl_surface`) with its `layer`, not from the anchors left by
/// [`_set_roleless_anchor`]. Called on `get_layer_surface`, before any
/// request of the client on the new layer surface.
fn _clear_roleless_anchor(surface: &WlSurface, layer: Layer) {
    with_states(surface, |states| {
        let mut cached = states.cached_state.get::<LayerSurfaceCachedState>();
        *cached.pending() = LayerSurfaceCachedState { layer, ..Default::default() };
    });
}

/// True when `layer` is over the windows (TOP and OVERLAY).
fn _is_over_windows(layer: &LayerSurface) -> bool {
    matches!(layer.layer(), Layer::Top | Layer::Overlay)
}

/// True when `layer` asks for the keyboard exclusively on a layer where that
/// is honoured (over the windows).
fn _wants_exclusive_keyboard(layer: &LayerSurface) -> bool {
    let exclusive = layer.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive;
    exclusive && _is_over_windows(layer)
}

/// Ends the exclusive keyboard of the mapped layer `layer`, which holds it but
/// may not have it any more. A layer that became OnDemand and is still over the
/// windows keeps the keyboard until something else takes it, as if it had been
/// clicked (the drop-down terminal: OnDemand alone gives it no keyboard when it
/// maps). In every other case the keyboard goes back to the topmost window: a
/// layer under the windows may not be seen.
fn _end_exclusive_keyboard(state: &mut State, layer: &LayerSurface) {
    let surface = layer.wl_surface();
    let on_demand = layer.cached_state().keyboard_interactivity == KeyboardInteractivity::OnDemand;
    if !on_demand || !_is_over_windows(layer) {
        _release_keyboard(state, surface);
        return;
    }
    opusdm_ipc::debug_log!(LOG_TAG, "layer {} is on demand now: not exclusive any more, it keeps the keyboard", surface.id());
    state.exclusive_layer = None;
    _set_keyboard_kept(layer, true);
}

/// Records whether `layer` is on demand after having been exclusive.
fn _set_keyboard_kept(layer: &LayerSurface, kept: bool) {
    layer.user_data().insert_if_missing(|| KeyboardKept(Cell::new(false)));
    match layer.user_data().get::<KeyboardKept>() {
        Some(mark) => mark.0.set(kept),
        None => opusdm_ipc::err_log!(LOG_TAG, "layer {}: keyboard mark not stored", layer.wl_surface().id()),
    }
}

/// The mapped layer of `surface` when it is on demand after having been
/// exclusive; `None` for every other surface (the panel, a window).
fn _keyboard_kept_layer(state: &State, surface: &WlSurface) -> Option<LayerSurface> {
    let output = state.layer_output(surface)?;
    let map = layer_map_for_output(&output);
    let layer = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)?;
    let kept = layer.user_data().get::<KeyboardKept>().is_some_and(|mark| mark.0.get());
    let on_demand = layer.cached_state().keyboard_interactivity == KeyboardInteractivity::OnDemand;
    (kept && on_demand).then(|| layer.clone())
}

/// The owner of the menu that held the keyboard and is gone, when it is a
/// mapped layer on demand after having been exclusive: the keyboard goes back
/// to it and not to the topmost window, as after a menu of a window or of an
/// exclusive layer. `None` for any other owner (the panel), for no menu and
/// while an exclusive layer holds the keyboard.
pub fn menu_owner_with_keyboard(state: &State) -> Option<WlSurface> {
    if state.exclusive_layer.is_some() { return None; }
    let root = state.seat.get_keyboard()?.grab_start_data()?.focus?;
    _keyboard_kept_layer(state, &root).map(|_| root)
}

/// Asks the layer with the keyboard (or whose menu has it) to close, when it
/// is on demand after having been exclusive: for its user it is the active
/// window, and the one below must not be closed. False when there is none.
pub fn close_focused_layer(state: &State) -> bool {
    let Some(keyboard) = state.seat.get_keyboard() else { return false };
    let menu_owner = keyboard.grab_start_data().and_then(|grab| grab.focus);
    let Some(focused) = menu_owner.or_else(|| keyboard.current_focus()) else { return false };
    let Some(layer) = _keyboard_kept_layer(state, &focused) else { return false };
    opusdm_ipc::debug_log!(LOG_TAG, "close: asked to layer {}, which has the keyboard", focused.id());
    layer.layer_surface().send_close();
    true
}

/// True once the initial configure of the layer surface `surface` was sent;
/// `None` (logged) when the surface has no layer surface data.
fn _initial_configure_sent(surface: &WlSurface) -> Option<bool> {
    let sent = with_states(surface, |states| {
        let data = states.data_map.get::<LayerSurfaceData>()?;
        data.lock().ok().map(|attrs| attrs.initial_configure_sent)
    });
    if sent.is_none() {
        opusdm_ipc::err_log!(LOG_TAG, "layer {}: no layer surface data", surface.id());
    }
    sent
}

/// Takes the exclusive keyboard away from the layer `surface` when it has it
/// and moves the keyboard to the topmost window when `surface` (or nothing,
/// or a dead surface) has it.
fn _release_keyboard(state: &mut State, surface: &WlSurface) {
    if state.exclusive_layer.as_ref() == Some(surface) {
        opusdm_ipc::debug_log!(LOG_TAG, "exclusive keyboard layer {} released", surface.id());
        state.exclusive_layer = None;
    }
    if state.focus_is_gone_or(surface) {
        state.focus_topmost();
    }
}

/// Ends the popup grab (an open menu) of another surface before the
/// exclusive layer `layer` takes the keyboard: the popups of the grab root
/// get `popup_done` and the keyboard and pointer grabs are unset. Only the
/// keyboard grab gives the root (a popup grab always sets both grabs, while
/// a pointer grab may be a button hold or a window move, which stay). A grab
/// rooted at `layer` itself (its own menu) is left alone; no grab: nothing.
fn _end_popup_grabs_for(state: &mut State, layer: &WlSurface) {
    let root = state.seat.get_keyboard().and_then(|k| k.grab_start_data().and_then(|d| d.focus.clone()));
    let Some(root) = root.filter(|r| r != layer) else { return };
    opusdm_ipc::debug_log!(LOG_TAG, "exclusive layer {} ends the popup grab rooted at {}", layer.id(), root.id());
    state.dismiss_popups_and_grabs(&root);
}

/// True when the layer surface `layer` committed a buffer and was not
/// hidden since.
fn _is_shown(layer: &LayerSurface) -> bool {
    layer.user_data().get::<LayerShown>().is_some_and(|shown| shown.0.get())
}

/// Records whether the layer surface `layer` shows a buffer.
fn _set_shown(layer: &LayerSurface, shown: bool) {
    layer.user_data().insert_if_missing(|| LayerShown(Cell::new(false)));
    match layer.user_data().get::<LayerShown>() {
        Some(mark) => mark.0.set(shown),
        None => opusdm_ipc::err_log!(LOG_TAG, "layer {}: shown mark not stored", layer.wl_surface().id()),
    }
}

/// A commit of a hidden layer surface (the client's new initial commit):
/// puts it back in the layer map of its output (the output under the
/// pointer, logged, if that one is gone), where the rest of `handle_commit`
/// sends it a fresh initial configure. Not a hidden layer: nothing to do.
fn _map_hidden_again(state: &mut State, surface: &WlSurface) {
    let Some(index) = state.hidden_layers.iter().position(|h| h.layer.wl_surface() == surface) else { return };
    let HiddenLayer { layer, output } = state.hidden_layers.remove(index);
    let target = match state.outputs.get(&output) {
        Some(o) => o.clone(),
        None => {
            opusdm_ipc::err_log!(LOG_TAG, "hidden layer {}: its output {output} is gone, mapped on the output under the pointer", surface.id());
            state.pointer_output()
        }
    };
    opusdm_ipc::debug_log!(LOG_TAG, "hidden layer {} committed again, back in the layer map of {}", surface.id(), target.name());
    let mapped = layer_map_for_output(&target).map_layer(&layer);
    if let Err(err) = mapped {
        opusdm_ipc::err_log!(LOG_TAG, "hidden layer {} not mapped again: {err}", surface.id());
    }
}

/// Hides the layer surface `layer`, which committed a null buffer with its
/// role kept, as an xdg toplevel is unmapped: out of the layer map (its
/// exclusive zone goes), parked in `hidden_layers`, its initial configure
/// marked as not sent (the protocol asks the client for a new initial
/// commit, answered with a configure), its keyboard given back and no longer
/// counted as kept. `output` is its output, `before` the usable areas before
/// the commit.
fn _hide_layer(state: &mut State, layer: &LayerSurface, output: &Output, before: &[(String, Rect)]) {
    let surface = layer.wl_surface().clone();
    layer_map_for_output(output).unmap_layer(layer);
    let reset = with_states(&surface, |states| {
        let data = states.data_map.get::<LayerSurfaceData>()?;
        let mut attrs = data.lock().ok()?;
        attrs.initial_configure_sent = false;
        Some(())
    });
    if reset.is_none() {
        opusdm_ipc::err_log!(LOG_TAG, "hidden layer {}: no layer surface data, initial configure not reset", surface.id());
    }
    _set_shown(layer, false);
    _set_keyboard_kept(layer, false);
    state.hidden_layers.push(HiddenLayer { layer: layer.clone(), output: output.name() });
    opusdm_ipc::debug_log!(LOG_TAG, "layer {} hidden by a null buffer, out of the layer map", surface.id());
    state.usable_area_changed(before);
    _release_keyboard(state, &surface);
}

/// Commit of a layer surface: maps a hidden layer again, arranges the layer
/// map, sends the initial configure on the first commit, hides a shown
/// layer that commits a null buffer, follows a change of the usable area
/// and gives the keyboard to (or takes it from) an exclusive keyboard layer
/// when it maps (buffer attached) or unmaps (null buffer); one that becomes
/// OnDemand keeps it ([`_end_exclusive_keyboard`]). Not a layer surface:
/// nothing to do.
pub fn handle_commit(state: &mut State, surface: &WlSurface) {
    let before = state.usable_areas();
    _map_hidden_again(state, surface);
    let Some(output) = state.layer_output(surface) else {
        // Every surface commit comes here: only a live layer surface outside every map is worth a line
        // (one closed with its removed output, until its client destroys it).
        if state.layer_shell_state.layer_surfaces().any(|l| l.wl_surface() == surface) {
            opusdm_ipc::debug_log!(LOG_TAG, "commit of layer {}: in no layer map (closed with its output), ignored", surface.id());
        }
        return;
    };
    let layer = {
        let mut map = layer_map_for_output(&output);
        let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).cloned() else { return };
        map.arrange();
        layer
    };
    let Some(initial_sent) = _initial_configure_sent(surface) else { return };
    if !initial_sent {
        layer.layer_surface().send_configure();
    }
    let has_buffer = with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false);
    if !has_buffer && _is_shown(&layer) {
        _hide_layer(state, &layer, &output, &before);
        return;
    }
    if has_buffer {
        _set_shown(&layer, true);
    }
    state.usable_area_changed(&before);
    let exclusive = has_buffer && _wants_exclusive_keyboard(&layer);
    let holds = state.exclusive_layer.as_ref() == Some(surface);
    if exclusive && !holds {
        opusdm_ipc::debug_log!(LOG_TAG, "exclusive keyboard layer {} mapped, it takes the keyboard", surface.id());
        _end_popup_grabs_for(state, surface);
        state.close_window_menu("an exclusive keyboard layer mapped");
        state.exclusive_layer = Some(surface.clone());
        _set_keyboard_kept(&layer, false);
        state.focus_layer(surface);
    } else if !exclusive && holds {
        _end_exclusive_keyboard(state, &layer);
    }
}

/// The output `output` was removed: every layer surface of its layer map
/// and every hidden layer surface of it gets `closed` (the protocol asks
/// the client to destroy it) and leaves the map; a layer that had the
/// keyboard gives it back to the topmost window.
pub fn close_layers_of_output(state: &mut State, output: &Output) {
    let name = output.name();
    let mut closed: Vec<WlSurface> = Vec::new();
    {
        let mut map = layer_map_for_output(output);
        let layers: Vec<LayerSurface> = map.layers().cloned().collect();
        for layer in layers {
            layer.layer_surface().send_close();
            map.unmap_layer(&layer);
            closed.push(layer.wl_surface().clone());
        }
    }
    let (hidden, kept): (Vec<HiddenLayer>, Vec<HiddenLayer>) = std::mem::take(&mut state.hidden_layers).into_iter().partition(|h| h.output == name);
    state.hidden_layers = kept;
    for h in hidden {
        h.layer.layer_surface().send_close();
        closed.push(h.layer.wl_surface().clone());
    }
    opusdm_ipc::debug_log!(LOG_TAG, "output {name} removed: {} layer surface(s) closed", closed.len());
    for surface in closed {
        _release_keyboard(state, &surface);
    }
}
