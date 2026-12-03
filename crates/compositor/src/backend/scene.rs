//! The scene of an output, shared by every backend that draws: the render
//! elements of the windows (with their opacity and frames), the layer
//! surfaces, the snap zone preview, the window menu and the window
//! switcher (`scene_elements`), and what is drawn with the pointer
//! (`cursor_elements`). The nested window, the screen captures and the
//! DRM outputs all draw this one list, so they cannot drift. A window
//! capture draws one window alone (`window_capture_elements`). What the
//! list holds, in order, is decided by `scene_items` (also read by IPC
//! `debug/scene`): while locked (`lock.rs`) only the locker windows on a
//! solid black backdrop, the pointer of other clients and the drag icon
//! left out; while dimmed (`idle.rs`, not locked) a black overlay in
//! front of everything but the pointer, its opacity following the ramp
//! of `State::dim_alpha` (the screen captures get it too: one list).
//!
//! Ownership: a backend owns one `SceneCache` for the whole run, in the
//! state of its frame timer (nested) or of its outputs (DRM). It keeps the
//! snap preview buffer, the black lock backdrop, the dim overlay and the
//! drawn title bars
//! between frames; dropping it
//! only drops those images (they are drawn again on the next frame of a new
//! cache). `SceneParts` lives for one frame: built by `SceneCache::parts`,
//! read by `scene_elements` for the screen and for the captures of that
//! frame, then dropped.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use smithay::{
    backend::renderer::{
        element::{
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            render_elements,
            solid::{SolidColorBuffer, SolidColorRenderElement},
            surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
            AsRenderElements, Kind,
        },
        ImportAll, ImportMem, Renderer,
    },
    desktop::{layer_map_for_output, LayerMap, LayerSurface, PopupManager, Window},
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    output::Output,
    utils::{Logical, Point, Scale},
    wayland::{compositor::with_states, shell::wlr_layer::Layer},
};

use crate::decor::render::WindowDecor;
use crate::draw::DRAW_SCALE;
use crate::geometry::Rect;
use crate::menu::{render::MenuImages, MenuLayout};
use crate::protocols::image_capture::WindowCapture;
use crate::state::{State, LOG_TAG};
use crate::switcher::render::{switcher_rect, switcher_size};
use crate::wm::WindowId;
use crate::xwayland::window_wl;

/// Colour of the output where nothing is drawn (RGBA), on the screen and in
/// the screen captures.
pub const CLEAR_COLOR: [f32; 4] = [0.1, 0.1, 0.1, 1.0];

/// The same kind of frame error is logged at most once in this period.
const ERROR_LOG_PERIOD: Duration = Duration::from_secs(1);

/// Colour of the snap zone preview while a window is dragged: a light blue
/// at 30% (premultiplied RGBA, as `SolidColorRenderElement` draws it).
const SNAP_PREVIEW_COLOR: [f32; 4] = [0.33 * 0.3, 0.6 * 0.3, 0.95 * 0.3, 0.3];

/// Colour of the backdrop of the outputs while locked: opaque black.
const LOCK_BACKDROP_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// One thing the scene of an output draws (`scene_items`).
#[derive(Debug, Clone)]
pub enum SceneItem {
    /// The open window switcher.
    Switcher,
    /// The open window menu (and its submenu).
    Menu,
    /// The snap zone preview.
    Preview,
    /// A layer surface with its popups.
    Layer(LayerSurface),
    /// A window with its popups and frame.
    Window(Window),
    /// The black backdrop of the lock mode, covering the whole output.
    LockBackdrop,
    /// The dim overlay (`idle.rs`), covering the whole output, in front.
    Dim,
}

/// Which compositor drawn parts the frame has (the switcher, the menu and
/// the preview are drawn only when they are open and drew fine).
#[derive(Debug, Clone, Copy, Default)]
pub struct PartsShown {
    /// The window switcher image is there.
    pub switcher: bool,
    /// The window menu images are there.
    pub menu: bool,
    /// The snap zone preview is there.
    pub preview: bool,
    /// The dim overlay is on.
    pub dim: bool,
}

render_elements! {
    /// What a backend draws: client surfaces, the compositor drawn images
    /// (title bars, the window menu, the window switcher) and the solid
    /// colours (snap zone preview, frame borders).
    pub SceneElement<R> where R: ImportAll + ImportMem;
    Surface=WaylandSurfaceRenderElement<R>,
    Image=MemoryRenderBufferRenderElement<R>,
    Solid=SolidColorRenderElement,
}

/// Limits how often one kind of error is logged.
#[derive(Debug, Default)]
pub struct ErrorThrottle {
    /// Last time each kind was logged.
    last: HashMap<&'static str, Instant>,
}

impl ErrorThrottle {
    /// True when an error of `kind` at `now` must be logged: the first one,
    /// or the first one at least `ERROR_LOG_PERIOD` after the last logged.
    fn should_log(&mut self, kind: &'static str, now: Instant) -> bool {
        let due = self.last.get(kind).is_none_or(|t| now.saturating_duration_since(*t) >= ERROR_LOG_PERIOD);
        if due {
            self.last.insert(kind, now);
        }
        due
    }

    /// Logs `message` with `err_log!` unless `kind` was logged less than
    /// `ERROR_LOG_PERIOD` ago.
    pub fn log(&mut self, kind: &'static str, message: &str) {
        if !self.should_log(kind, Instant::now()) { return; }
        opusdm_ipc::err_log!(LOG_TAG, "{kind}: {message}");
    }
}

/// What the scene keeps between frames (see the module comment for who
/// owns it).
pub struct SceneCache {
    /// The snap zone preview (one buffer for the whole run, so its element
    /// keeps its id and the damage tracker follows its size).
    snap_preview: SolidColorBuffer,
    /// The drawn frames of the decorated windows, by window id: an entry
    /// is made when a window is first drawn with a frame and dropped on the
    /// first frame it is not (closed, hidden, no longer decorated).
    decor: HashMap<WindowId, WindowDecor>,
    /// The black backdrop of the lock mode (one buffer for the whole run,
    /// sized to the largest output, so its element keeps its id).
    lock_backdrop: SolidColorBuffer,
    /// The dim overlay (one buffer for the whole run, sized to the largest
    /// output; its colour carries the opacity of the ramp, so each step is
    /// damage).
    dim: SolidColorBuffer,
}

/// What one frame draws for the frame of a decorated window.
pub struct DecorDraw {
    /// The title bar image and its box (`None` when drawing it failed, logged).
    title: Option<(MemoryRenderBuffer, Rect)>,
    /// The border buffers and their boxes.
    borders: Vec<(SolidColorBuffer, Rect)>,
    /// Opacity of the frame (the window's).
    alpha: f32,
}

/// What one frame draws besides the client surfaces, built once per frame
/// (`SceneCache::parts`) and used both for the screen and for the screen
/// captures.
pub struct SceneParts<'a> {
    /// The open window menu: images and layout.
    menu: Option<(MenuImages, MenuLayout)>,
    /// The open window switcher: image and box.
    switcher: Option<(MemoryRenderBuffer, Rect)>,
    /// The snap zone preview: buffer and box.
    preview: Option<(&'a SolidColorBuffer, Rect)>,
    /// The frames of the decorated windows, by window id.
    frames: HashMap<WindowId, DecorDraw>,
    /// The black lock backdrop while locked (`None` when not locked).
    lock_backdrop: Option<&'a SolidColorBuffer>,
    /// The dim overlay while dimmed (`None` when not dimmed).
    dim: Option<&'a SolidColorBuffer>,
}

impl SceneParts<'_> {
    /// Which compositor drawn parts this frame has.
    fn shown(&self) -> PartsShown {
        PartsShown { switcher: self.switcher.is_some(), menu: self.menu.is_some(), preview: self.preview.is_some(), dim: self.dim.is_some() }
    }
}

impl Default for SceneCache {
    /// An empty cache: no title bar drawn yet, an empty preview buffer.
    fn default() -> Self {
        Self {
            snap_preview: SolidColorBuffer::new((0, 0), SNAP_PREVIEW_COLOR),
            decor: HashMap::new(),
            lock_backdrop: SolidColorBuffer::new((0, 0), LOCK_BACKDROP_COLOR),
            dim: SolidColorBuffer::new((0, 0), _dim_color(0.0)),
        }
    }
}

impl SceneCache {
    /// The parts of this frame: the snap zone preview sized to
    /// `State::snap_preview`, the window menu, the window switcher and the
    /// frames of the decorated windows (drawn again only when they
    /// changed), while locked the black backdrop and while dimmed the dim
    /// overlay at the opacity of now, both sized to the largest output. A
    /// part that fails to draw is logged through `errors` (rate limited)
    /// and left out.
    pub fn parts<'a>(&'a mut self, state: &mut State, errors: &mut ErrorThrottle) -> SceneParts<'a> {
        let Self { snap_preview, decor, lock_backdrop, dim } = self;
        let lock_backdrop = state.locked().then(|| {
            lock_backdrop.update(_largest_output(state), LOCK_BACKDROP_COLOR);
            &*lock_backdrop
        });
        let dim = state.dim_alpha().map(|alpha| {
            dim.update(_largest_output(state), _dim_color(alpha));
            &*dim
        });
        let preview = state.snap_preview.map(|rect| {
            snap_preview.update((rect.w, rect.h), SNAP_PREVIEW_COLOR);
            (&*snap_preview, rect)
        });
        let menu = _menu_images(state, errors);
        let switcher = _switcher_image(state, errors);
        let frames = _decor_draws(state, decor, errors);
        SceneParts { menu, switcher, preview, frames, lock_backdrop, dim }
    }
}

/// The premultiplied colour of the black dim overlay at `alpha`.
fn _dim_color(alpha: f32) -> [f32; 4] {
    [0.0, 0.0, 0.0, alpha]
}

/// The largest width and height of the outputs, in logical and in mode
/// pixels (the black backdrop covers every output from its origin, whatever
/// its scale).
fn _largest_output(state: &State) -> (i32, i32) {
    state.outputs.iter().fold((0, 0), |(w, h), output| {
        let rect = state.output_rect(output);
        let mode = output.current_mode().map(|m| (m.size.w, m.size.h)).unwrap_or((0, 0));
        (w.max(rect.w).max(mode.0), h.max(rect.h).max(mode.1))
    })
}

/// The images and the layout of the open window menu, drawn again only
/// when its state changed (`WindowMenu::images`); `None` when no menu is
/// open or drawing failed (logged, rate limited: the menu stays open and
/// usable by keyboard, it is only not shown).
fn _menu_images(state: &mut State, errors: &mut ErrorThrottle) -> Option<(MenuImages, MenuLayout)> {
    let theme = state.menu_theme;
    let draw_scale = state.draw_scale();
    let menu = state.menu.as_mut()?;
    match menu.images(&theme, draw_scale) {
        Ok(images) => Some((images, menu.layout())),
        Err(e) => {
            errors.log("window menu render", &e);
            None
        }
    }
}

/// The image of the open window switcher and its box, centred on the
/// output it opened on (`WindowSwitcher::output`; drawn on every output at
/// that box, so it shows only on that one),
/// drawn again only when its rows, selection or scale changed
/// (`WindowSwitcher::images`); `None` when it is closed or drawing failed
/// (logged, rate limited: the switcher stays usable by keyboard, it is only
/// not shown).
fn _switcher_image(state: &mut State, errors: &mut ErrorThrottle) -> Option<(MemoryRenderBuffer, Rect)> {
    let theme = state.menu_theme;
    let rows = state.switcher_rows()?;
    let output = state.switcher.as_ref().and_then(|s| state.outputs.get(&s.output)).unwrap_or_else(|| state.outputs.primary());
    let rect = switcher_rect(switcher_size(rows.len(), &theme), state.output_rect(output));
    let draw_scale = state.draw_scale();
    let switcher = state.switcher.as_mut()?;
    match switcher.image(rows, &theme, draw_scale) {
        Ok(image) => Some((image, rect)),
        Err(e) => {
            errors.log("window switcher render", &e);
            None
        }
    }
}

/// What to draw for the frames of the decorated windows this frame, by
/// window id (`State::decor_views`), from the cache `decor` (title images
/// drawn again only when their state changed); the cache entries of the
/// windows without a frame now are dropped. A title that fails to draw is
/// logged (rate limited) and left out: the borders are still drawn.
fn _decor_draws(
    state: &State,
    decor: &mut HashMap<WindowId, WindowDecor>,
    errors: &mut ErrorThrottle,
) -> HashMap<WindowId, DecorDraw> {
    let views = state.decor_views();
    decor.retain(|id, _| views.iter().any(|v| v.id == *id));
    let theme = state.decor_theme;
    let mut draws = HashMap::new();
    for view in views {
        let cache = decor.entry(view.id).or_default();
        let (w, h) = crate::decor::render::title_image_size(view.frame.w, &theme);
        let title = match cache.title_image(view.title.clone(), &state.title_layout, &theme, state.draw_scale()) {
            Ok(image) => Some((image, Rect { x: view.frame.x, y: view.frame.y, w, h })),
            Err(e) => {
                errors.log("title bar render", &e);
                None
            }
        };
        let colour = if view.title.active { theme.active_border } else { theme.inactive_border };
        let borders = cache.borders(view.frame, view.insets, colour);
        draws.insert(view.id, DecorDraw { title, borders, alpha: view.alpha });
    }
    draws
}

/// Top left corner of `output` in the space; the origin when the output is
/// not mapped (logged through `errors`, rate limited: it is asked twice a
/// frame, and an unplugged output can be asked for until it is dropped).
fn _output_origin(state: &State, output: &Output, errors: &mut ErrorThrottle) -> Point<i32, Logical> {
    let Some(geo) = state.space.output_geometry(output) else {
        errors.log("output not mapped", &format!("output {} is not mapped in the space", output.name()));
        return Point::from((0, 0));
    };
    geo.loc
}

/// What the scene of `output` draws, front to back (the reverse of the
/// drawing order BACKGROUND, BOTTOM, windows bottom to top, TOP, the
/// topmost window when it is fullscreen, OVERLAY, the snap zone preview,
/// the window menu, its submenu, the window switcher), the compositor drawn
/// parts only when `parts` has them. Popups come with their parent, the
/// frame of a decorated window with it. While locked: only the locker
/// windows, topmost first, then the black backdrop (no layer, no other
/// window, no menu, switcher or preview, no dim: the lock is black). The
/// dim overlay, when `parts` has it, comes first (in front of everything).
/// The order matches the hit test of `input.rs` (the overlay takes no
/// input: any input clears it).
pub fn scene_items(state: &State, output: &Output, parts: PartsShown) -> Vec<SceneItem> {
    if state.locked() {
        let mut items: Vec<SceneItem> = state.locker_windows().into_iter().rev().map(SceneItem::Window).collect();
        items.push(SceneItem::LockBackdrop);
        return items;
    }
    let mut items = Vec::new();
    if parts.dim { items.push(SceneItem::Dim); }
    if parts.switcher { items.push(SceneItem::Switcher); }
    if parts.menu { items.push(SceneItem::Menu); }
    if parts.preview { items.push(SceneItem::Preview); }
    let fullscreen = _fullscreen_top(state, output);
    let (overlay, top, bottom, background) = {
        let map = layer_map_for_output(output);
        let layers = |layer: Layer| -> Vec<LayerSurface> { map.layers_on(layer).rev().cloned().collect() };
        (layers(Layer::Overlay), layers(Layer::Top), layers(Layer::Bottom), layers(Layer::Background))
    };
    items.extend(overlay.into_iter().map(SceneItem::Layer));
    if let Some(window) = &fullscreen {
        items.push(SceneItem::Window(window.clone()));
    }
    items.extend(top.into_iter().map(SceneItem::Layer));
    let shown = |w: &&Window| Some(*w) != fullscreen.as_ref() && !_fullscreen_elsewhere(state, w, output);
    items.extend(state.space.elements().rev().filter(shown).cloned().map(SceneItem::Window));
    items.extend(bottom.into_iter().chain(background).map(SceneItem::Layer));
    items
}

/// Render elements of the scene of `output`, front to back, as
/// `scene_items` lists them; the screen puts the pointer
/// (`cursor_elements`) in front, a screen capture does not. The one list
/// for the screen and the captures, so they cannot drift. `parts` are this
/// frame's (`SceneCache::parts`); a texture upload failure is logged
/// through `errors` (rate limited) and that image is left out.
pub fn scene_elements<R>(
    renderer: &mut R,
    state: &State,
    output: &Output,
    parts: &SceneParts,
    errors: &mut ErrorThrottle,
    scale: f64,
) -> Vec<SceneElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let origin = _output_origin(state, output, errors);
    let frames = &parts.frames;
    let items = scene_items(state, output, parts.shown());
    let map = layer_map_for_output(output);
    let mut elements = Vec::new();
    for item in items {
        match item {
            SceneItem::Switcher => {
                let Some((image, rect)) = &parts.switcher else { continue };
                elements.extend(_image_element(renderer, image, *rect, origin, None, "window switcher texture", errors, scale));
            }
            SceneItem::Menu => {
                let Some((images, layout)) = &parts.menu else { continue };
                elements.extend(_menu_elements(renderer, images, layout, origin, errors, scale));
            }
            SceneItem::Preview => {
                let Some((buffer, rect)) = parts.preview else { continue };
                let loc = (Point::<i32, Logical>::from((rect.x, rect.y)) - origin).to_physical_precise_round(scale);
                let element = SolidColorRenderElement::from_buffer(buffer, loc, Scale::from(scale), 1.0, Kind::Unspecified);
                elements.push(SceneElement::Solid(element));
            }
            SceneItem::Layer(layer) => elements.extend(_layer_elements(renderer, &map, &layer, scale)),
            SceneItem::Window(window) => elements.extend(_window_elements(renderer, state, &window, origin, frames, errors, scale)),
            SceneItem::LockBackdrop => {
                let Some(buffer) = parts.lock_backdrop else {
                    errors.log("lock backdrop", &format!("locked but the frame has no backdrop: output {} shows the clear colour", output.name()));
                    continue;
                };
                let element = SolidColorRenderElement::from_buffer(buffer, (0, 0), Scale::from(1.0), 1.0, Kind::Unspecified);
                elements.push(SceneElement::Solid(element));
            }
            SceneItem::Dim => {
                let Some(buffer) = parts.dim else {
                    errors.log("dim overlay", &format!("dimmed but the frame has no overlay: output {} is not dimmed", output.name()));
                    continue;
                };
                let element = SolidColorRenderElement::from_buffer(buffer, (0, 0), Scale::from(1.0), 1.0, Kind::Unspecified);
                elements.push(SceneElement::Solid(element));
            }
        }
    }
    elements
}

/// Elements of the window menu, front to back: the open submenu, then the
/// menu, each at its box of `layout`. A texture upload failure is logged
/// (rate limited) and that image is left out of the frame.
fn _menu_elements<R>(
    renderer: &mut R,
    images: &MenuImages,
    layout: &MenuLayout,
    origin: Point<i32, Logical>,
    errors: &mut ErrorThrottle,
    scale: f64,
) -> Vec<SceneElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let submenu = images.submenu.as_ref().zip(layout.submenu.as_ref().map(|(_, rect, _)| *rect));
    submenu
        .into_iter()
        .chain([(&images.menu, layout.menu)])
        .filter_map(|(buffer, rect)| _image_element(renderer, buffer, rect, origin, None, "window menu texture", errors, scale))
        .collect()
}

/// The element of the compositor drawn image `buffer` at the box `rect`
/// (output coordinates, placed at the output scale `scale`; the image was
/// drawn at `State::draw_scale`, so it is only ever scaled down), with `alpha` (`None`: opaque); `None` when the texture upload
/// fails (logged as `kind`, rate limited: the image is left out of the
/// frame).
#[allow(clippy::too_many_arguments)]
fn _image_element<R>(
    renderer: &mut R,
    buffer: &MemoryRenderBuffer,
    rect: Rect,
    origin: Point<i32, Logical>,
    alpha: Option<f32>,
    kind: &'static str,
    errors: &mut ErrorThrottle,
    scale: f64,
) -> Option<SceneElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let loc = (Point::<i32, Logical>::from((rect.x, rect.y)) - origin).to_f64().to_physical(scale);
    match MemoryRenderBufferRenderElement::from_buffer(renderer, loc, buffer, alpha, None, None, Kind::Unspecified) {
        Ok(element) => Some(SceneElement::Image(element)),
        Err(e) => {
            errors.log(kind, &e.to_string());
            None
        }
    }
}

/// The topmost window of `output` (the one that contains its centre) when
/// it is fullscreen: drawn above TOP there, as hit.
fn _fullscreen_top(state: &State, output: &Output) -> Option<Window> {
    let top = state.space.elements().rev().find(|w| window_wl(w).is_some_and(|wl| state.windows.contains_key(&wl) && state.output_of_window(&wl) == *output))?;
    let wl = window_wl(top)?;
    state.windows.get(&wl).is_some_and(|i| i.fullscreen).then(|| top.clone())
}

/// True when `window` is fullscreen on an output other than `output`: it
/// is drawn only on its own output.
fn _fullscreen_elsewhere(state: &State, window: &Window, output: &Output) -> bool {
    let Some(wl) = window_wl(window) else { return false };
    state.windows.get(&wl).is_some_and(|i| i.fullscreen) && state.output_of_window(&wl) != *output
}

/// Elements of `window` with its popups and its frame, at its place in the
/// space, front to back (popups first, as Smithay's
/// `Window::render_elements`, then the surface tree, then the frame of
/// `frames`, title image and borders). The toplevel surface tree and the
/// frame are drawn with the window opacity (`State::effective_opacity`,
/// read from `State::wm` every frame); its popups (menus) are always
/// opaque, as picom's menu rule on X11.
fn _window_elements<R>(
    renderer: &mut R,
    state: &State,
    window: &Window,
    origin: Point<i32, Logical>,
    frames: &HashMap<WindowId, DecorDraw>,
    errors: &mut ErrorThrottle,
    scale: f64,
) -> Vec<SceneElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    // Every element of the space has a location: no per-frame log for the impossible case.
    let Some(loc) = state.space.element_location(window) else { return Vec::new() };
    let render_loc = (loc - window.geometry().loc - origin).to_physical_precise_round(scale);
    // An xdg toplevel or an X11 window with its surface; else (an X11 window not associated yet) as Smithay draws it.
    let Some(surface) = window_wl(window) else {
        return AsRenderElements::<R>::render_elements(window, renderer, render_loc, Scale::from(scale), 1.0);
    };
    let surface = &surface;
    let percent = state.windows.get(surface).map_or(100, |info| state.effective_opacity(info));
    let alpha = f32::from(percent) / 100.0;
    let mut elements: Vec<SceneElement<R>> = Vec::new();
    for (popup, popup_offset) in PopupManager::popups_for_surface(surface) {
        let offset = (window.geometry().loc + popup_offset - popup.geometry().loc).to_physical_precise_round(scale);
        elements.extend(render_elements_from_surface_tree(
            renderer,
            popup.wl_surface(),
            render_loc + offset,
            Scale::from(scale),
            1.0,
            Kind::Unspecified,
        ));
    }
    elements.extend(render_elements_from_surface_tree(renderer, surface, render_loc, Scale::from(scale), alpha, Kind::Unspecified));
    let Some(frame) = state.windows.get(surface).and_then(|info| frames.get(&info.id)) else { return elements };
    if let Some((image, rect)) = &frame.title {
        elements.extend(_image_element(renderer, image, *rect, origin, Some(frame.alpha), "title bar texture", errors, scale));
    }
    for (buffer, rect) in &frame.borders {
        let loc = (Point::<i32, Logical>::from((rect.x, rect.y)) - origin).to_physical_precise_round(scale);
        let element = SolidColorRenderElement::from_buffer(buffer, loc, Scale::from(scale), frame.alpha, Kind::Unspecified);
        elements.push(SceneElement::Solid(element));
    }
    elements
}

/// Render elements of a window capture (`State::window_capture`), front to
/// back, in the coordinates of the picture (its origin at the frame
/// origin): the xdg popups of the window, its surface tree, then its frame
/// (title image and borders), all opaque, as `_window_elements` places
/// them. The pointer, the other windows and the layer surfaces are not in
/// it. The frame is the one `parts` drew this frame for a shown window; a
/// hidden window (minimized, on another desktop) has none there, so its
/// frame is drawn here for this capture only. A title that fails to draw or
/// a texture upload failure is logged through `errors` (rate limited) and
/// left out: the rest is still drawn.
pub fn window_capture_elements<R>(
    renderer: &mut R,
    state: &State,
    capture: &WindowCapture,
    parts: &SceneParts,
    errors: &mut ErrorThrottle,
) -> Vec<SceneElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let origin = Point::<i32, Logical>::from((capture.frame.x, capture.frame.y));
    let window = &capture.window;
    let surface = &capture.surface;
    let client = Point::<i32, Logical>::from((capture.client.x, capture.client.y));
    let render_loc = (client - window.geometry().loc - origin).to_physical(1);
    let mut elements: Vec<SceneElement<R>> = Vec::new();
    for (popup, popup_offset) in PopupManager::popups_for_surface(surface) {
        let offset = (window.geometry().loc + popup_offset - popup.geometry().loc).to_physical(1);
        let loc = render_loc + offset;
        elements.extend(render_elements_from_surface_tree(renderer, popup.wl_surface(), loc, Scale::from(1.0), 1.0, Kind::Unspecified));
    }
    elements.extend(render_elements_from_surface_tree(renderer, surface, render_loc, Scale::from(1.0), 1.0, Kind::Unspecified));
    let Some(view) = &capture.decor else { return elements };
    let drawn;
    let frame = match parts.frames.get(&capture.id) {
        Some(frame) => frame,
        None => {
            drawn = _capture_decor_draw(state, view, errors);
            &drawn
        }
    };
    if let Some((image, rect)) = &frame.title {
        elements.extend(_image_element(renderer, image, *rect, origin, None, "window capture title bar texture", errors, 1.0));
    }
    for (buffer, rect) in &frame.borders {
        let loc = (Point::<i32, Logical>::from((rect.x, rect.y)) - origin).to_physical(1);
        elements.push(SceneElement::Solid(SolidColorRenderElement::from_buffer(buffer, loc, Scale::from(1.0), 1.0, Kind::Unspecified)));
    }
    elements
}

/// The frame of `view` drawn for one window capture (a fresh title image
/// and borders, not cached: the window is not on the screen). A title that
/// fails to draw is logged (rate limited) and left out.
fn _capture_decor_draw(state: &State, view: &crate::decor::DecorView, errors: &mut ErrorThrottle) -> DecorDraw {
    let theme = state.decor_theme;
    let mut cache = WindowDecor::default();
    let (w, h) = crate::decor::render::title_image_size(view.frame.w, &theme);
    let title = match cache.title_image(view.title.clone(), &state.title_layout, &theme, DRAW_SCALE) {
        Ok(image) => Some((image, Rect { x: view.frame.x, y: view.frame.y, w, h })),
        Err(e) => {
            errors.log("window capture title bar render", &e);
            None
        }
    };
    let colour = if view.title.active { theme.active_border } else { theme.inactive_border };
    let borders = cache.borders(view.frame, view.insets, colour);
    DecorDraw { title, borders, alpha: 1.0 }
}

/// Elements of the layer surface `layer` with its popups; the surface
/// origin is its layer map geometry minus the bbox offset (as the hit test).
fn _layer_elements<R>(renderer: &mut R, map: &LayerMap, layer: &LayerSurface, scale: f64) -> Vec<SceneElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    // `layer` comes from this map, so it has a geometry: no per-frame log.
    let Some(geo) = map.layer_geometry(layer) else { return Vec::new() };
    let loc = geo.loc - layer.bbox().loc;
    AsRenderElements::<R>::render_elements(layer, renderer, loc.to_physical_precise_round(scale), Scale::from(scale), 1.0)
}

/// Elements drawn with the pointer on `output`, front to back: the client
/// cursor surface at the pointer minus its hotspot (none for a named or
/// hidden cursor: the nested host window shows a named one itself, a
/// backend with a software cursor adds its own image), then the drag icon
/// (not while locked).
/// Not in a screen capture. An unmapped output is logged through `errors`.
pub fn cursor_elements<R>(renderer: &mut R, state: &State, output: &Output, errors: &mut ErrorThrottle, scale: f64) -> Vec<SceneElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let origin = _output_origin(state, output, errors);
    let mut elements = _client_cursor_elements(renderer, state, origin, scale);
    // While locked no drag icon is drawn (the drag ended at `lock/enter`).
    if !state.locked() {
        elements.extend(_drag_icon_elements(renderer, state, origin, scale));
    }
    elements
}

/// Render elements of the drag icon of the drag in progress, at the
/// pointer plus its offset, below the cursor; empty with no drag or no
/// icon. Like the cursor it is not in a screen capture.
fn _drag_icon_elements<R>(renderer: &mut R, state: &State, origin: Point<i32, Logical>, scale: f64) -> Vec<SceneElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let Some((icon, loc)) = state.drag_icon() else { return Vec::new() };
    let loc = loc - origin;
    render_elements_from_surface_tree(renderer, &icon, loc.to_physical_precise_round(scale), Scale::from(scale), 1.0, Kind::Unspecified)
}

/// Render elements of the cursor surface of the client with the pointer
/// (empty for a named or hidden cursor, and while locked for a cursor
/// surface that is not the locker's).
fn _client_cursor_elements<R>(renderer: &mut R, state: &State, origin: Point<i32, Logical>, scale: f64) -> Vec<SceneElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let CursorImageStatus::Surface(surface) = &state.cursor_status else { return Vec::new() };
    if state.locked() && !state.is_locker_surface(surface) { return Vec::new(); }
    // The seat always has a pointer (`add_input_devices`); the input paths log its absence.
    let Some(pointer) = state.seat.get_pointer() else { return Vec::new() };
    let hotspot = with_states(surface, |states| {
        states.data_map.get::<CursorImageSurfaceData>().and_then(|d| d.lock().ok().map(|a| a.hotspot))
    })
    .unwrap_or_default();
    let loc = pointer.current_location().to_i32_round() - hotspot - origin;
    render_elements_from_surface_tree(renderer, surface, loc.to_physical_precise_round(scale), Scale::from(scale), 1.0, Kind::Cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_error_of_a_kind_is_logged() {
        let mut t = ErrorThrottle::default();
        assert!(t.should_log("bind", Instant::now()));
    }

    #[test]
    fn the_same_error_is_logged_at_most_once_per_period() {
        let mut t = ErrorThrottle::default();
        let start = Instant::now();
        assert!(t.should_log("bind", start));
        assert!(!t.should_log("bind", start + Duration::from_millis(500)));
        assert!(t.should_log("bind", start + ERROR_LOG_PERIOD));
        assert!(!t.should_log("bind", start + ERROR_LOG_PERIOD + Duration::from_millis(10)));
    }

    #[test]
    fn each_kind_of_error_has_its_own_period() {
        let mut t = ErrorThrottle::default();
        let start = Instant::now();
        assert!(t.should_log("bind", start));
        assert!(t.should_log("submit", start));
        assert!(!t.should_log("bind", start));
    }
}
