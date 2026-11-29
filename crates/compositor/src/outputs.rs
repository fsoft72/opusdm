//! Several outputs: the set of outputs of the state (`OutputSet`), the pure
//! placement rules (`output_for`, `rehome`) and the operations of the state
//! on outputs (which output a point, a window or the pointer is on, the
//! usable area of an output, adding and removing an output).
//!
//! Ownership: `State::outputs` owns every `Output` and its `wl_output`
//! global for the whole run; there is always at least one output (the
//! last one cannot be removed). The rectangle of an output in the global
//! space is read from the `Space` (where `space.map_output` put it) and
//! its usable area from its layer map, so neither can drift from what is
//! drawn and hit. A removed output leaves the space at once; its global is
//! disabled at once and destroyed `RETIRED_GLOBAL_DELAY` later (clients
//! may still bind it meanwhile), by `State::refresh`.

use std::time::{Duration, Instant};

use smithay::{
    desktop::layer_map_for_output,
    output::{Mode as OutputMode, Output},
    desktop::WindowSurfaceType,
    reexports::wayland_server::{backend::GlobalId, protocol::wl_surface::WlSurface, Resource},
    utils::{Logical, Point, Transform},
};

use crate::geometry::Rect;
use crate::state::{State, LOG_TAG};

/// How long the global of a removed output stays (disabled) before it is
/// destroyed: clients that saw it may still bind it meanwhile.
const RETIRED_GLOBAL_DELAY: Duration = Duration::from_secs(5);

/// Why the window menu closes when its output goes away (also in the tests).
const MENU_OUTPUT_REMOVED: &str = "its output was removed";

/// Why the window menu closes when its output moves or changes its mode.
const MENU_OUTPUT_CHANGED: &str = "its output changed";

/// A change of an output that exists: its new mode, transform and place
/// in the global space (`State::change_outputs`).
#[derive(Debug, Clone)]
pub struct OutputChange {
    /// The output (in the set).
    pub output: Output,
    /// Its new mode.
    pub mode: OutputMode,
    /// Its new transform (rotation).
    pub transform: Transform,
    /// Its new Wayland scale (1.0 for a normal output).
    pub scale: f64,
    /// Its new top left corner in the global space.
    pub loc: (i32, i32),
}

/// One output of the set and its `wl_output` global.
#[derive(Debug)]
struct OutputEntry {
    /// The output (its layer map lives in its user data).
    output: Output,
    /// Its `wl_output` global.
    global: GlobalId,
}

/// Every output of the compositor, the primary one first. Never empty.
#[derive(Debug)]
pub struct OutputSet {
    /// The primary output: windows of a removed output go there.
    primary: OutputEntry,
    /// The other outputs, in the order they were added.
    others: Vec<OutputEntry>,
    /// Globals of removed outputs, disabled, with when they were disabled.
    retired: Vec<(GlobalId, Instant)>,
}

impl OutputSet {
    /// A set with one output, `output` (primary), whose global is `global`.
    pub fn new(output: Output, global: GlobalId) -> OutputSet {
        OutputSet { primary: OutputEntry { output, global }, others: Vec::new(), retired: Vec::new() }
    }

    /// The primary output.
    pub fn primary(&self) -> &Output {
        &self.primary.output
    }

    /// Every output, the primary one first.
    pub fn iter(&self) -> impl Iterator<Item = &Output> {
        std::iter::once(&self.primary.output).chain(self.others.iter().map(|e| &e.output))
    }

    /// The output named `name`.
    pub fn get(&self, name: &str) -> Option<&Output> {
        self.iter().find(|o| o.name() == name)
    }

    /// True when `output` is in the set.
    pub fn contains(&self, output: &Output) -> bool {
        self.iter().any(|o| o == output)
    }

    /// Number of outputs (at least 1).
    pub fn len(&self) -> usize {
        1 + self.others.len()
    }

    /// Makes the output `name` the primary one (the old primary goes
    /// where it was among the others); refused for an unknown name.
    fn set_primary(&mut self, name: &str) -> Result<(), String> {
        if self.primary.output.name() == name { return Ok(()); }
        let entry = self.others.iter_mut().find(|e| e.output.name() == name).ok_or_else(|| format!("no output named {name}"))?;
        std::mem::swap(&mut self.primary, entry);
        Ok(())
    }

    /// Adds `output`, its global made by `make_global` only once the
    /// output is accepted; refused (no global made) when its name is taken.
    fn add(&mut self, output: Output, make_global: impl FnOnce(&Output) -> GlobalId) -> Result<(), String> {
        if self.get(&output.name()).is_some() { return Err(format!("an output named {} already exists", output.name())); }
        let global = make_global(&output);
        self.others.push(OutputEntry { output, global });
        Ok(())
    }

    /// Removes the output `name` and retires its global at `now` (the
    /// caller disables the returned global now; `take_expired_globals`
    /// gives it back to destroy later); when it was the primary output the
    /// first remaining one becomes primary. Refused for an unknown name and
    /// for the last output.
    fn remove(&mut self, name: &str, now: Instant) -> Result<(Output, GlobalId), String> {
        if self.get(name).is_none() { return Err(format!("no output named {name}")); }
        if self.others.is_empty() { return Err(format!("output {name} is the last output, not removed")); }
        let entry = if self.primary.output.name() == name {
            let next = self.others.remove(0);
            std::mem::replace(&mut self.primary, next)
        } else {
            let index = self.others.iter().position(|e| e.output.name() == name).ok_or_else(|| format!("no output named {name}"))?;
            self.others.remove(index)
        };
        self.retired.push((entry.global.clone(), now));
        Ok((entry.output, entry.global))
    }

    /// The retired globals disabled for at least `RETIRED_GLOBAL_DELAY` at
    /// `now`, taken out of the set (the caller destroys them).
    fn take_expired_globals(&mut self, now: Instant) -> Vec<GlobalId> {
        let (expired, kept) = std::mem::take(&mut self.retired)
            .into_iter()
            .partition(|(_, since)| now.saturating_duration_since(*since) >= RETIRED_GLOBAL_DELAY);
        self.retired = kept;
        expired.into_iter().map(|(global, _)| global).collect()
    }
}

/// The output of `rects` that contains `point`, else the nearest one (by
/// the distance from `point` to its rectangle; the first one on a tie).
/// `None` only when `rects` is empty.
pub fn output_for(rects: &[(String, Rect)], point: Point<i32, Logical>) -> Option<String> {
    _nearest(rects.iter().map(|(name, r)| (name, *r)), point).cloned()
}

/// The item of `items` whose rectangle contains `point`, else the nearest
/// one (the first one on a tie); `None` only when `items` is empty. The
/// rule of `output_for`, without collecting the rectangles.
fn _nearest<T>(items: impl Iterator<Item = (T, Rect)>, point: Point<i32, Logical>) -> Option<T> {
    let distance = |r: &Rect| -> i64 {
        let (px, py) = (i64::from(point.x), i64::from(point.y));
        let (x0, y0) = (i64::from(r.x), i64::from(r.y));
        let (x1, y1) = (x0 + i64::from(r.w) - 1, y0 + i64::from(r.h) - 1);
        let dx = (x0 - px).max(0).max(px - x1);
        let dy = (y0 - py).max(0).max(py - y1);
        dx * dx + dy * dy
    };
    items.min_by_key(|(_, r)| distance(r)).map(|(item, _)| item)
}

/// `window` moved from the output `from` to the output `to`: the same
/// offset from the output origin, its size shrunk to `to` when larger,
/// then moved fully inside `to`.
pub fn rehome(window: Rect, from: Rect, to: Rect) -> Rect {
    let w = window.w.min(to.w);
    let h = window.h.min(to.h);
    let x = to.x.saturating_add(window.x.saturating_sub(from.x));
    let y = to.y.saturating_add(window.y.saturating_sub(from.y));
    let x = x.min(to.x.saturating_add(to.w).saturating_sub(w)).max(to.x);
    let y = y.min(to.y.saturating_add(to.h).saturating_sub(h)).max(to.y);
    Rect { x, y, w, h }
}

/// Centre of `rect`.
fn _centre(rect: Rect) -> Point<i32, Logical> {
    Point::from((rect.x.saturating_add(rect.w / 2), rect.y.saturating_add(rect.h / 2)))
}

impl State {
    /// The rectangle of every output in the global space, primary first;
    /// an output not mapped in the space is left out (logged).
    pub fn output_rects(&self) -> Vec<(String, Rect)> {
        self.outputs.iter().filter_map(|o| self._mapped_rect(o).map(|r| (o.name(), r))).collect()
    }

    /// The rectangle of `output` in the global space; empty (logged) when
    /// it is not mapped in the space.
    pub fn output_rect(&self, output: &Output) -> Rect {
        self._mapped_rect(output).unwrap_or_default()
    }

    /// The rectangle of `output` in the space, `None` (logged) when it is
    /// not mapped.
    fn _mapped_rect(&self, output: &Output) -> Option<Rect> {
        let Some(geo) = self.space.output_geometry(output) else {
            opusdm_ipc::err_log!(LOG_TAG, "output {} is not mapped in the space", output.name());
            return None;
        };
        Some(Rect { x: geo.loc.x, y: geo.loc.y, w: geo.size.w, h: geo.size.h })
    }

    /// The output that contains `point`, else the nearest one (`output_for`);
    /// runs per window per frame, so the rectangles are not collected.
    pub fn output_at(&self, point: Point<i32, Logical>) -> Output {
        let mapped = self.outputs.iter().filter_map(|o| self._mapped_rect(o).map(|r| (o, r)));
        _nearest(mapped, point).unwrap_or_else(|| self.outputs.primary()).clone()
    }

    /// The output that contains `point` (`None` outside every output).
    pub fn output_under(&self, point: Point<f64, Logical>) -> Option<Output> {
        self.outputs.iter().find(|o| self.space.output_geometry(o).is_some_and(|g| g.to_f64().contains(point))).cloned()
    }

    /// The rectangle of the output at `point` (`output_at`).
    pub fn output_rect_at(&self, point: (i32, i32)) -> Rect {
        self.output_rect(&self.output_at(point.into()))
    }

    /// The output under the pointer (the nearest one, as `output_at`); the
    /// primary output when the seat has no pointer (logged).
    pub fn pointer_output(&self) -> Output {
        let Some(pointer) = self.seat.get_pointer() else {
            opusdm_ipc::err_log!(LOG_TAG, "pointer output: the seat has no pointer, primary output used");
            return self.outputs.primary().clone();
        };
        self.output_at(pointer.current_location().to_i32_round())
    }

    /// The rectangle of the toplevel `wl` (its window geometry): where it is
    /// in the space, or where a hidden window shows again; `None` for a
    /// window with no position (not mapped yet) or not in the table.
    pub fn window_rect_of(&self, wl: &WlSurface) -> Option<Rect> {
        let info = self.windows.get(wl)?;
        let size = info.window.geometry().size;
        let (x, y) = match self.space.element_location(&info.window) {
            Some(loc) => (loc.x, loc.y),
            None => info.last_position?,
        };
        Some(Rect { x, y, w: size.w, h: size.h })
    }

    /// The output of the toplevel `wl`: the one that contains the centre of
    /// its rectangle (the nearest one), the output under the pointer for a
    /// window with no position yet; an unmapped window that asked for
    /// fullscreen on an output before its map (`WindowInfo::fullscreen_output`,
    /// set only while unmapped) is on that output, even with an old place.
    pub fn output_of_window(&self, wl: &WlSurface) -> Output {
        let requested = self.windows.get(wl).and_then(|i| i.fullscreen_output.as_deref()).and_then(|name| self.outputs.get(name));
        if let Some(output) = requested { return output.clone(); }
        match self.window_rect_of(wl) {
            Some(rect) => self.output_at(_centre(rect)),
            None => self.pointer_output(),
        }
    }

    /// Area of `output` where windows are placed: its rectangle minus the
    /// exclusive zones of its layer surfaces (`non_exclusive_zone`).
    pub fn usable_area_of(&self, output: &Output) -> Rect {
        let rect = self.output_rect(output);
        let zone = layer_map_for_output(output).non_exclusive_zone();
        Rect { x: rect.x + zone.loc.x, y: rect.y + zone.loc.y, w: zone.size.w, h: zone.size.h }
    }

    /// The usable area of the output of the toplevel `wl` (`output_of_window`).
    pub fn usable_area_for(&self, wl: &WlSurface) -> Rect {
        self.usable_area_of(&self.output_of_window(wl))
    }

    /// The usable area of every output, by name (for `usable_area_changed`).
    pub fn usable_areas(&self) -> Vec<(String, Rect)> {
        self.outputs.iter().map(|o| (o.name(), self.usable_area_of(o))).collect()
    }

    /// The output whose layer map holds the layer surface `surface`.
    pub fn layer_output(&self, surface: &WlSurface) -> Option<Output> {
        self.outputs
            .iter()
            .find(|o| layer_map_for_output(o).layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).is_some())
            .cloned()
    }

    /// Adds `output` (with a mode) at `loc` of the global space: refused
    /// when its name is taken, it has no size, or it overlaps an output.
    /// Its `wl_output` global is created; desktops span it at once
    /// (workspace groups and foreign toplevels are told).
    pub fn add_output(&mut self, output: Output, loc: (i32, i32)) -> Result<(), String> {
        self._add_output(output, loc, false)
    }

    /// Adds `output` at `loc` as `add_output` does, except that it may
    /// overlap other outputs: the layout it belongs to was sanitised
    /// (`layout::sanitise_layout`), where only mirrors (the same area)
    /// overlap, and outputs that move with it may still be on their way.
    pub fn add_layout_output(&mut self, output: Output, loc: (i32, i32)) -> Result<(), String> {
        self._add_output(output, loc, true)
    }

    /// `add_output`, the overlap check skipped with `allow_overlap`. The
    /// size checked is the size the output takes in the space (turned by
    /// its transform).
    fn _add_output(&mut self, output: Output, loc: (i32, i32), allow_overlap: bool) -> Result<(), String> {
        let name = output.name();
        if self.outputs.get(&name).is_some() { return Err(format!("an output named {name} already exists")); }
        let Some(mode) = output.current_mode() else { return Err(format!("output {name} has no mode")) };
        if mode.size.w <= 0 || mode.size.h <= 0 { return Err(format!("output {name} has no size ({}x{})", mode.size.w, mode.size.h)); }
        let scale = output.current_scale().fractional_scale();
        let size = output.current_transform().transform_size(mode.size);
        let rect = Rect { x: loc.0, y: loc.1, w: (f64::from(size.w) / scale).ceil() as i32, h: (f64::from(size.h) / scale).ceil() as i32 };
        if let (false, Some((other, _))) = (allow_overlap, self.output_rects().into_iter().find(|(_, r)| _overlap(*r, rect))) {
            return Err(format!("output {name} at {rect:?} overlaps output {other}"));
        }
        output.change_current_state(None, None, None, Some(loc.into()));
        let display = self.display_handle.clone();
        self.outputs.add(output.clone(), |o| o.create_global::<State>(&display))?;
        self.space.map_output(&output, loc);
        layer_map_for_output(&output).arrange();
        opusdm_ipc::debug_log!(LOG_TAG, "output {name} added at {rect:?}, {} outputs", self.outputs.len());
        self.notify_watchers();
        Ok(())
    }

    /// Removes the output `name` (refused for an unknown name and for the
    /// last output: the state is kept). The window menu closes when it is
    /// on it; every grab, popup grab and drag in progress ends, also those
    /// on the remaining outputs (deliberate: their windows may move, and a
    /// grab on a moved window would carry on from a stale place); its layer
    /// surfaces get `closed`; every window on it (centre on it, shown or
    /// hidden) goes through `rehome` into the usable area of the primary
    /// remaining output, and a maximized, fullscreen or snapped one fills
    /// its area again there; every other window that reached into the
    /// removed area is moved fully inside the usable area of its own output;
    /// an open switcher shown there moves to the primary output; the pointer
    /// moves onto that output when it was on the removed one; its
    /// ext-image-copy-capture sessions stop (`stop_image_captures_of_output`). The active
    /// window stays as it is (no window is unmapped). Its global is disabled
    /// now and destroyed later (`refresh`).
    pub fn remove_output(&mut self, name: &str) -> Result<(), String> {
        if self.outputs.get(name).is_none() { return Err(format!("no output named {name}")); }
        if self.outputs.len() == 1 { return Err(format!("output {name} is the last output, not removed")); }
        let rects = self.output_rects();
        let from = rects.iter().find(|(n, _)| n == name).map(|(_, r)| *r).unwrap_or_default();
        let on_removed = |rect: Rect| output_for(&rects, _centre(rect)).as_deref() == Some(name);
        let windows: Vec<WlSurface> = self
            .windows
            .keys()
            .filter(|wl| self.window_rect_of(wl).is_some_and(on_removed))
            .cloned()
            .collect();
        // Windows centred on a remaining output whose frame reaches into the removed one.
        let straddling: Vec<WlSurface> = self
            .windows
            .keys()
            .filter(|wl| !windows.contains(wl))
            .filter(|wl| self.window_rect_of(wl).is_some_and(|r| _overlap(self.frame_rect_of(wl, r), from)))
            .cloned()
            .collect();
        let pointer = self.seat.get_pointer().map(|p| p.current_location());
        let pointer_on_removed = pointer.is_some_and(|p| output_for(&rects, p.to_i32_round()).as_deref() == Some(name));
        if self.menu.as_ref().is_some_and(|m| m.output == from) {
            self.close_window_menu(MENU_OUTPUT_REMOVED);
        }
        let time = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
        self.end_drag("an output was removed");
        self.end_grabs(time, "output removed");
        let (output, global) = self.outputs.remove(name, Instant::now())?;
        self.display_handle.disable_global::<State>(global);
        self.stop_image_captures_of_output(&output, &format!("output {name} removed"));
        crate::shell::layer::close_layers_of_output(self, &output);
        self.space.unmap_output(&output);
        let target = self.outputs.primary().clone();
        let to = self.output_rect(&target);
        let usable = self.usable_area_of(&target);
        opusdm_ipc::debug_log!(LOG_TAG, "output {name} removed: {} windows move to {} (usable {usable:?}), {} reached into it", windows.len(), target.name(), straddling.len());
        for wl in windows {
            self._rehome_window(&wl, from, usable, &target);
        }
        for wl in straddling {
            let own = self.output_of_window(&wl);
            let own_usable = self.usable_area_of(&own);
            self._rehome_window(&wl, own_usable, own_usable, &own);
        }
        self._clamp_restores_out_of(from);
        if let Some(switcher) = self.switcher.as_mut().filter(|s| s.output == name) {
            opusdm_ipc::debug_log!(LOG_TAG, "window switcher was on output {name}: shown on {} now", target.name());
            switcher.output = target.name();
        }
        if let (true, Some(p)) = (pointer_on_removed, pointer) {
            let at = rehome(Rect { x: p.x.round() as i32, y: p.y.round() as i32, w: 1, h: 1 }, from, to);
            opusdm_ipc::debug_log!(LOG_TAG, "pointer was on output {name}: moved to {},{}", at.x, at.y);
            self.pointer_motion((f64::from(at.x), f64::from(at.y)).into(), time);
        }
        self.space.refresh();
        self.notify_watchers();
        Ok(())
    }

    /// Moves the toplevel `wl` from the rectangle `from` to the rectangle
    /// `to` (the usable area of the output `target`; `from == to` only
    /// clamps it inside): its frame goes through `rehome` (a frame larger
    /// than `to` is configured smaller), a shown window moves, a
    /// hidden one shows there; its restore geometry follows when it was on
    /// the removed output too; a maximized,
    /// fullscreen or snapped window fills its area of `target` again.
    fn _rehome_window(&mut self, wl: &WlSurface, from: Rect, to: Rect, target: &Output) {
        let Some(client) = self.window_rect_of(wl) else {
            opusdm_ipc::err_log!(LOG_TAG, "rehome {}: the window has no position, not moved", wl.id());
            return;
        };
        let frame = self.frame_rect_of(wl, client);
        let moved = rehome(frame, from, to);
        let (dx, dy) = (moved.x - frame.x, moved.y - frame.y);
        let position = (client.x + dx, client.y + dy);
        let shrunk = (moved.w, moved.h) != (frame.w, frame.h);
        let Some(info) = self.windows.get_mut(wl) else {
            opusdm_ipc::err_log!(LOG_TAG, "rehome {}: not in the window table", wl.id());
            return;
        };
        // A restore geometry on another output (a window dragged across) stays where it is.
        info.restore = info.restore.map(|r| if _contains(from, _centre(r)) { rehome(r, from, to) } else { r });
        let (maximized, fullscreen, snapped) = (info.maximized, info.fullscreen, info.snapped);
        let window = info.window.clone();
        if self.space.element_location(&window).is_some() {
            self.move_window(&window, position);
        } else if let Some(info) = self.windows.get_mut(wl) {
            info.last_position = Some(position);
        }
        opusdm_ipc::debug_log!(LOG_TAG, "rehome {}: frame {frame:?} -> {moved:?}", wl.id());
        if fullscreen {
            let area = self.output_rect(target);
            self.refill_window(wl, area, "fullscreen");
        } else if maximized {
            let area = self.usable_area_of(target);
            self.refill_window(wl, area, "maximized");
        } else if let Some(zone) = snapped {
            let area = self.snap_target_in(zone, target);
            self.refill_window(wl, area, "snapped");
        } else if shrunk {
            let area = self.client_rect_in(wl, moved);
            self.refill_window(wl, area, "rehomed");
        }
    }

    /// Every restore geometry (pre-maximize / pre-snap) that still reaches
    /// into `gone` (the area of a removed output) is moved fully inside the
    /// usable area of the output of its window, so leaving the maximized
    /// or snapped state never puts the window off-screen (logged).
    fn _clamp_restores_out_of(&mut self, gone: Rect) {
        let reaching: Vec<WlSurface> =
            self.windows.iter().filter(|(_, i)| i.restore.is_some_and(|r| _overlap(r, gone))).map(|(wl, _)| wl.clone()).collect();
        for wl in reaching {
            let usable = self.usable_area_for(&wl);
            let Some(info) = self.windows.get_mut(&wl) else { continue };
            let Some(restore) = info.restore else { continue };
            let clamped = rehome(restore, usable, usable);
            opusdm_ipc::debug_log!(LOG_TAG, "restore geometry of {} reached into a removed output: {restore:?} -> {clamped:?}", wl.id());
            info.restore = Some(clamped);
        }
    }

    /// Makes the output `name` the primary one: the windows of a removed
    /// output go there, and the DRM backend draws the software cursor
    /// frames, the screen captures and the frame callbacks with it.
    pub fn set_primary_output(&mut self, name: &str) -> Result<(), String> {
        self.outputs.set_primary(name)?;
        opusdm_ipc::debug_log!(LOG_TAG, "output {name} is the primary output");
        Ok(())
    }

    /// Applies `changes` to outputs of the set at once (an output not in
    /// the set is logged and skipped, one that would not change is
    /// skipped): new mode, transform and place, its layers arranged again.
    /// The output of each window is taken before any output changes, so
    /// outputs that swap places do not mix their windows: every window of
    /// a changed output keeps its offset from the corner of its usable
    /// area and goes through `rehome` into the new usable area (a
    /// maximized, fullscreen or snapped one fills it again); the pointer
    /// follows its output the same way; the window menu on a changed
    /// output closes; every grab and drag ends (as `remove_output`).
    pub fn change_outputs(&mut self, changes: Vec<OutputChange>) {
        let changes: Vec<OutputChange> = changes.into_iter().filter(|c| self._is_change(c)).collect();
        if changes.is_empty() { return; }
        let rects = self.output_rects();
        let usable = self.usable_areas();
        let changed = |name: &str| changes.iter().find(|c| c.output.name() == name).cloned();
        let homes: Vec<(WlSurface, String)> = self
            .windows
            .keys()
            .filter_map(|wl| Some((wl.clone(), output_for(&rects, _centre(self.window_rect_of(wl)?))?)))
            .filter(|(_, name)| changed(name).is_some())
            .collect();
        let pointer = self.seat.get_pointer().map(|p| p.current_location());
        let pointer_home = pointer.and_then(|p| output_for(&rects, p.to_i32_round())).filter(|n| changed(n).is_some());
        let old_rect = |name: &str| rects.iter().find(|(n, _)| n == name).map(|(_, r)| *r).unwrap_or_default();
        let old_usable = |name: &str| usable.iter().find(|(n, _)| n == name).map(|(_, r)| *r).unwrap_or_default();
        if self.menu.as_ref().is_some_and(|m| changes.iter().any(|c| m.output == old_rect(&c.output.name()))) {
            self.close_window_menu(MENU_OUTPUT_CHANGED);
        }
        let time = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
        self.end_drag("an output changed");
        self.end_grabs(time, "output changed");
        for c in &changes {
            c.output.change_current_state(Some(c.mode), Some(c.transform), Some(crate::layout::output_scale(c.scale)), Some(c.loc.into()));
            self.space.map_output(&c.output, c.loc);
            layer_map_for_output(&c.output).arrange();
            opusdm_ipc::debug_log!(LOG_TAG, "output {} changed: {}x{} {:?} at {},{}", c.output.name(), c.mode.size.w, c.mode.size.h, c.transform, c.loc.0, c.loc.1);
        }
        for (wl, name) in homes {
            let Some(c) = changed(&name) else { continue };
            let to = self.usable_area_of(&c.output);
            self._rehome_window(&wl, old_usable(&name), to, &c.output);
        }
        if let (Some(name), Some(p)) = (pointer_home, pointer) {
            let to = self.outputs.get(&name).map(|o| self.output_rect(o)).unwrap_or_default();
            let at = rehome(Rect { x: p.x.round() as i32, y: p.y.round() as i32, w: 1, h: 1 }, old_rect(&name), to);
            opusdm_ipc::debug_log!(LOG_TAG, "pointer follows output {name} to {},{}", at.x, at.y);
            self.pointer_motion((f64::from(at.x), f64::from(at.y)).into(), time);
        }
        self.space.refresh();
        self.notify_watchers();
    }

    /// True when `change` is for an output of the set and changes its
    /// mode, transform or place (an unknown output is logged).
    fn _is_change(&self, change: &OutputChange) -> bool {
        if !self.outputs.contains(&change.output) {
            opusdm_ipc::err_log!(LOG_TAG, "output change: {} is not an output of the set, skipped", change.output.name());
            return false;
        }
        let rect = self.output_rect(&change.output);
        change.output.current_mode() != Some(change.mode) || change.output.current_transform() != change.transform || (change.output.current_scale().fractional_scale() - change.scale).abs() > 1e-6 || (rect.x, rect.y) != change.loc
    }

    /// Destroys the globals of removed outputs once they were disabled for
    /// `RETIRED_GLOBAL_DELAY` (called by `refresh`).
    pub fn drop_retired_output_globals(&mut self) {
        for global in self.outputs.take_expired_globals(Instant::now()) {
            opusdm_ipc::debug_log!(LOG_TAG, "global of a removed output destroyed");
            self.display_handle.remove_global::<State>(global);
        }
    }
}

/// True when `rect` contains `point`.
fn _contains(rect: Rect, point: Point<i32, Logical>) -> bool {
    point.x >= rect.x && point.y >= rect.y && point.x < rect.x.saturating_add(rect.w) && point.y < rect.y.saturating_add(rect.h)
}

/// True when the rectangles `a` and `b` share at least one pixel.
fn _overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x.saturating_add(b.w) && b.x < a.x.saturating_add(a.w) && a.y < b.y.saturating_add(b.h) && b.y < a.y.saturating_add(a.h)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: Rect = Rect { x: 0, y: 0, w: 1920, h: 1080 };
    const RIGHT: Rect = Rect { x: 1920, y: 0, w: 1280, h: 1024 };

    fn rects() -> Vec<(String, Rect)> {
        vec![("A".to_string(), LEFT), ("B".to_string(), RIGHT)]
    }

    #[test]
    fn a_point_inside_an_output_gives_that_output() {
        assert_eq!(output_for(&rects(), (10, 10).into()).as_deref(), Some("A"));
        assert_eq!(output_for(&rects(), (1920, 0).into()).as_deref(), Some("B"));
        assert_eq!(output_for(&rects(), (1919, 1079).into()).as_deref(), Some("A"));
    }

    #[test]
    fn a_point_outside_every_output_gives_the_nearest() {
        assert_eq!(output_for(&rects(), (-50, 500).into()).as_deref(), Some("A"));
        assert_eq!(output_for(&rects(), (5000, 100).into()).as_deref(), Some("B"));
        // Below B (B is 1024 high), closer to B than to A.
        assert_eq!(output_for(&rects(), (2500, 1050).into()).as_deref(), Some("B"));
        // Below both, under A.
        assert_eq!(output_for(&rects(), (100, 2000).into()).as_deref(), Some("A"));
        assert_eq!(output_for(&[], (0, 0).into()), None);
    }

    #[test]
    fn rehome_keeps_the_relative_position() {
        let w = Rect { x: 2020, y: 100, w: 400, h: 300 };
        assert_eq!(rehome(w, RIGHT, LEFT), Rect { x: 100, y: 100, w: 400, h: 300 });
    }

    #[test]
    fn rehome_clamps_the_window_inside_the_target() {
        let w = Rect { x: 1500, y: 900, w: 400, h: 300 };
        let r = rehome(w, LEFT, RIGHT);
        assert_eq!(r, Rect { x: 1920 + 1280 - 400, y: 1024 - 300, w: 400, h: 300 });
        let off = Rect { x: -300, y: -50, w: 400, h: 300 };
        assert_eq!(rehome(off, LEFT, RIGHT), Rect { x: 1920, y: 0, w: 400, h: 300 });
    }

    #[test]
    fn rehome_shrinks_a_window_larger_than_the_target() {
        let w = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        assert_eq!(rehome(w, LEFT, RIGHT), RIGHT);
    }

    #[test]
    fn rehome_always_gives_a_rect_inside_the_target() {
        for (x, y, w, h) in [(0, 0, 10, 10), (1900, 1070, 100, 100), (-5000, 4000, 3000, 50), (100, 100, 5000, 5000)] {
            let r = rehome(Rect { x, y, w, h }, LEFT, RIGHT);
            assert!(r.x >= RIGHT.x && r.y >= RIGHT.y, "{r:?}");
            assert!(r.x + r.w <= RIGHT.x + RIGHT.w && r.y + r.h <= RIGHT.y + RIGHT.h, "{r:?}");
        }
    }

    #[test]
    fn outputs_that_share_a_pixel_overlap() {
        assert!(!_overlap(LEFT, RIGHT));
        assert!(_overlap(LEFT, Rect { x: 1919, y: 0, w: 10, h: 10 }));
    }
}
