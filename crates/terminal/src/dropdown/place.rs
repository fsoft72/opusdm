//! Where the drop-down window goes: what the X11 window manager is told about
//! it, and its layer surface on Wayland.

use gtk4 as gtk;
use gtk::gdk;
use gtk::prelude::*;
use opusdm_ipc::{PanelPosition, PANEL_HEIGHT};
use opusdm_ui::layer::{self, Anchors, KeyboardMode, Layer, LayerSpec};
use opusdm_ui::MonitorRect;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};

/// Tag of the log lines.
const TAG: &str = "opusdm-terminal";

/// Property marking the drop-down window, so `picom.conf` can leave out its
/// shadow and fade: they would show around the area still see-through. It goes
/// on the window manager's frame too (see [`after_map`]).
const MARK: &str = "_OPUSDM_DROP_DOWN";

/// Property with the opacity of a window, read by the compositor.
const OPACITY: &str = "_NET_WM_WINDOW_OPACITY";

/// Name of the layer surface for the compositor.
const NAMESPACE: &str = "opusdm-drop-down";

/// EWMH states of the window: above the others, not in the task list or pager.
const STATES: [&str; 3] = ["_NET_WM_STATE_ABOVE", "_NET_WM_STATE_SKIP_TASKBAR", "_NET_WM_STATE_SKIP_PAGER"];

/// Position and size of the window on `monitor`: full width, half height, at
/// the top or right under a top panel.
pub fn geometry(monitor: MonitorRect, panel: PanelPosition) -> (i32, i32, i32, i32) {
    let (x, y, width, height) = monitor;
    let top = if panel == PanelPosition::Top { PANEL_HEIGHT } else { 0 };
    (x, y + top, width, height / 2)
}

/// The [`geometry`] for the monitor under the pointer and the panel of the
/// current settings. The first monitor when the pointer is on none (logged);
/// `None` with no monitor at all (logged) or outside X11, where the
/// compositor places the window.
pub fn current_geometry(window: &gtk::ApplicationWindow) -> Option<MonitorRect> {
    if !opusdm_ipc::session::is_x11() { return None; }
    let monitors = opusdm_ui::list_monitors(&gtk::prelude::WidgetExt::display(window));
    let monitor = _pointer().and_then(|point| _monitor_at(point, &monitors)).or_else(|| {
        opusdm_ipc::err_log!(TAG, "drop-down: no monitor under the pointer, using the first one");
        monitors.first().copied()
    });
    let Some(monitor) = monitor else {
        opusdm_ipc::err_log!(TAG, "drop-down: no monitor found, the window is not placed");
        return None;
    };
    Some(geometry(monitor, opusdm_ipc::settings::load_desktop_settings(TAG).panel_position))
}

/// The monitor of `monitors` that contains `point`.
fn _monitor_at(point: (i32, i32), monitors: &[MonitorRect]) -> Option<MonitorRect> {
    let (px, py) = point;
    monitors.iter().copied().find(|&(x, y, w, h)| (x..x + w).contains(&px) && (y..y + h).contains(&py))
}

/// The pointer position on the root window; `None` when the X server does not
/// tell (logged).
fn _pointer() -> Option<(i32, i32)> {
    let queried = opusdm_ui::with_x11(|x11| {
        let reply = x11.conn().query_pointer(x11.root())?.reply()?;
        Ok((i32::from(reply.root_x), i32::from(reply.root_y)))
    });
    queried.inspect_err(|e| opusdm_ipc::err_log!(TAG, "drop-down: cannot read the pointer position: {e}")).ok()
}

/// Give the unmapped `window` its geometry and properties. Needed before every
/// map: the window manager removes them from a window that is unmapped.
pub fn before_map(window: &gtk::ApplicationWindow, geometry: MonitorRect) {
    let (x, y, w, h) = geometry;
    window.set_default_size(w, h);
    gtk::prelude::WidgetExt::realize(window);
    let Some(xid) = _xid(window) else { return };
    let prepared = opusdm_ui::with_x11(|x11| {
        x11.set_type_and_states(xid, "_NET_WM_WINDOW_TYPE_NORMAL", &STATES)?;
        // Without it the window manager uses the current desktop.
        x11.set_cardinal(xid, "_NET_WM_DESKTOP", None)?;
        x11.set_cardinal(xid, MARK, Some(1))?;
        x11.set_fixed_geometry(xid, x, y, w.max(1) as u32, h.max(1) as u32)
    });
    if let Err(e) = prepared {
        opusdm_ipc::err_log!(TAG, "drop-down: cannot prepare the window: {e}");
    }
}

/// Assert the geometry and the states of the mapped `window` again, for a
/// window manager that placed it by itself or dropped the states, and mark its
/// frame. On a hide openbox takes the window out of the frame before the
/// compositor is done with it: with the mark only on the window, picom would
/// fade out the empty frame, a dark flash as big as the window.
pub fn after_map(window: &gtk::ApplicationWindow, geometry: MonitorRect) {
    let (x, y, w, h) = geometry;
    let Some(xid) = _xid(window) else { return };
    let pinned = opusdm_ui::with_x11(|x11| {
        if let Some(frame) = x11.frame_of(xid)? { x11.set_cardinal(frame, MARK, Some(1))?; }
        x11.pin_geometry(xid, x, y, w.max(1) as u32, h.max(1) as u32)?;
        x11.add_wm_states(xid, &STATES)
    });
    if let Err(e) = pinned {
        opusdm_ipc::err_log!(TAG, "drop-down: cannot place the window: {e}");
    }
}

/// Make the frame of `window` see-through, just before the window is hidden.
/// The window manager hides its frame a moment after GTK hides the window: a
/// compositor that draws in between shows the empty frame, a dark flash. Only
/// the frame is changed: every map gets a new one.
pub fn before_unmap(window: &gtk::ApplicationWindow) {
    if !opusdm_ipc::session::is_x11() { return; }
    let Some(xid) = _xid(window) else { return };
    // Waits for the server: GTK hides the window over another connection.
    let hidden = opusdm_ui::with_x11(|x11| {
        let Some(frame) = x11.frame_of(xid)? else { return Ok(()) };
        x11.set_cardinal(frame, OPACITY, Some(0))?;
        Ok(opusdm_ui::x11_sync(x11.conn())?)
    });
    if let Err(e) = hidden {
        opusdm_ipc::err_log!(TAG, "drop-down: cannot make the frame see-through, the hide may flash: {e}");
    }
}

/// True when the mapped `window` is on a virtual desktop that is not the
/// current one, so nobody sees it. False outside X11, and when the window
/// manager cannot be asked (logged).
pub fn on_another_desktop(window: &gtk::ApplicationWindow) -> bool {
    if !opusdm_ipc::session::is_x11() { return false; }
    let Some(xid) = _xid(window) else { return false };
    let desktops = opusdm_ui::with_x11(|x11| {
        let read = |target: u32, name: &'static str| -> Result<Option<u32>, opusdm_ui::X11Error> {
            let reply = x11.conn().get_property(false, target, x11.atom(name)?, AtomEnum::CARDINAL, 0, 1)?.reply()?;
            Ok(reply.value32().and_then(|mut values| values.next()))
        };
        Ok((read(xid, "_NET_WM_DESKTOP")?, read(x11.root(), "_NET_CURRENT_DESKTOP")?))
    });
    match desktops {
        Ok((of_window, current)) => _is_elsewhere(of_window, current),
        Err(e) => {
            opusdm_ipc::err_log!(TAG, "drop-down: cannot read the virtual desktop of the window: {e}");
            false
        }
    }
}

/// Whether a window on the desktop `of_window` is not on the `current` one. A
/// desktop the window manager does not tell counts as the current one, and a
/// window on all of them is never elsewhere.
fn _is_elsewhere(of_window: Option<u32>, current: Option<u32>) -> bool {
    let (Some(of_window), Some(current)) = (of_window, current) else { return false };
    of_window != opusdm_ui::ALL_DESKTOPS && of_window != current
}

/// Move the mapped `window`, with its dialogs, to the current virtual desktop.
pub fn to_current_desktop(window: &gtk::ApplicationWindow) {
    let Some(xid) = _xid(window) else { return };
    if let Err(e) = opusdm_ui::with_x11(|x11| x11.unstick_to_current_desktop(xid)) {
        opusdm_ipc::err_log!(TAG, "drop-down: cannot move the window to the current desktop: {e}");
    }
}

/// The X11 id of `window`; a missing one is logged.
fn _xid(window: &gtk::ApplicationWindow) -> Option<u32> {
    let xid = opusdm_ui::x11_window_id(window);
    if xid.is_none() { opusdm_ipc::err_log!(TAG, "drop-down: the window has no X11 id, it is not placed"); }
    xid
}

/// The layer of the window. While it has the focus or asks for it (`focus`) it
/// is over everything: a fullscreen window covers the Top layer, and the user
/// would type into a shell nobody sees. Without the focus it goes to Top, not
/// to cover what has the keyboard now (a modal dialog on the Overlay layer).
/// While something of ours is open (`own_open`) it is under the normal
/// windows, because a dialog is one of them.
pub fn layer_for(own_open: bool, focus: bool) -> Layer {
    if own_open { return Layer::Bottom; }
    if focus { Layer::Overlay } else { Layer::Top }
}

/// The window as a layer surface: from the left to the right edge at the top
/// of the monitor the compositor picks (the one under the pointer), clear of a
/// top panel. The height is the one of the window (see [`fit_layer`]).
pub fn layer_spec(keyboard: KeyboardMode, layer: Layer) -> LayerSpec {
    let anchors = Anchors { top: true, left: true, right: true, ..Anchors::default() };
    LayerSpec::new(layer, NAMESPACE).anchors(anchors).keyboard(keyboard)
}

/// On Wayland, make the not yet realized `window` a layer surface with a first
/// height. A compositor without the layer shell gets a normal window (logged).
pub fn init_layer(window: &gtk::ApplicationWindow) {
    if !opusdm_ipc::session::is_wayland() { return; }
    if !layer::init(window, &layer_spec(KeyboardMode::Exclusive, layer_for(false, true))) {
        opusdm_ipc::err_log!(TAG, "drop-down: no layer shell, it is a normal window placed by the compositor");
        return;
    }
    let monitors = gtk::prelude::WidgetExt::display(window).monitors();
    match monitors.item(0).and_downcast::<gdk::Monitor>() {
        Some(monitor) => fit_layer(window, &monitor),
        None => opusdm_ipc::err_log!(TAG, "drop-down: no monitor found, the window has its default height"),
    }
    // The compositor tells the monitor only once the surface is on it.
    let weak = window.downgrade();
    window.connect_realize(move |window| {
        let Some(surface) = window.surface() else {
            opusdm_ipc::err_log!(TAG, "drop-down: no surface, the height does not follow the monitor");
            return;
        };
        let weak = weak.clone();
        surface.connect_enter_monitor(move |_, monitor| match weak.upgrade() {
            Some(window) => fit_layer(&window, monitor),
            None => opusdm_ipc::err_log!(TAG, "drop-down: monitor change ignored, the window is gone"),
        });
    });
}

/// Make the layer `window` half as high as `monitor`; the width comes from the
/// compositor.
fn fit_layer(window: &gtk::ApplicationWindow, monitor: &gdk::Monitor) {
    let area = monitor.geometry();
    window.set_default_size(area.width(), area.height() / 2);
}

/// Change the keyboard mode and the layer of `window`; nothing when it is not
/// a layer surface.
pub fn update_layer(window: &gtk::ApplicationWindow, keyboard: KeyboardMode, layer: Layer) {
    layer::update(window, &layer_spec(keyboard, layer));
}

/// True when the window can be see-through, which the slide needs: a
/// compositor runs and windows have an alpha channel. A failed check is
/// logged and counts as no compositor.
pub fn see_through(window: &gtk::ApplicationWindow) -> bool {
    let display: gdk::Display = gtk::prelude::WidgetExt::display(window);
    if !display.is_rgba() { return false; }
    if !opusdm_ipc::session::is_x11() { return display.is_composited(); }
    opusdm_ui::with_x11(|x11| x11.compositor_running())
        .inspect_err(|e| opusdm_ipc::err_log!(TAG, "drop-down: cannot tell whether a compositor runs: {e}"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opusdm_ui::layer::{Exclusive, Margins};
    use std::io::Write;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{CreateWindowAux, WindowClass};

    #[test]
    fn the_window_is_half_the_monitor_under_a_top_panel() {
        assert_eq!(geometry((1920, 0, 1280, 1024), PanelPosition::Top), (1920, 40, 1280, 512));
        assert_eq!(geometry((0, 0, 1920, 1080), PanelPosition::Bottom), (0, 0, 1920, 540));
    }

    #[test]
    fn the_layer_spec_spans_the_top_edge() {
        let spec = layer_spec(KeyboardMode::Exclusive, Layer::Bottom);
        assert_eq!((spec.keyboard, spec.layer, spec.namespace), (KeyboardMode::Exclusive, Layer::Bottom, "opusdm-drop-down"));
        assert_eq!(spec.anchors, Anchors { top: true, right: true, bottom: false, left: true });
        assert_eq!((spec.exclusive, spec.margins), (Exclusive::None, Margins::default()), "clear of the panel, reserving nothing");
        assert_eq!(spec.monitor, None, "the compositor uses the one under the pointer");
    }

    #[test]
    fn the_layer_is_over_everything_only_for_the_focus() {
        assert_eq!(layer_for(false, true), Layer::Overlay, "over a fullscreen window");
        assert_eq!(layer_for(false, false), Layer::Top, "whatever has the keyboard now must not be covered");
        assert_eq!(layer_for(true, false), Layer::Bottom, "an own dialog is a normal window and must not be covered");
        assert_eq!(layer_for(true, true), Layer::Bottom);
    }

    #[test]
    fn the_monitor_is_the_one_under_the_pointer() {
        let (left, right) = ((0, 0, 1920, 1080), (1920, 0, 1280, 1024));
        assert_eq!(_monitor_at((1919, 1079), &[left, right]), Some(left));
        assert_eq!(_monitor_at((1920, 0), &[left, right]), Some(right));
        assert_eq!(_monitor_at((1920, 1050), &[left, right]), None);
        assert_eq!(_monitor_at((0, 0), &[]), None);
    }

    #[test]
    fn a_window_is_elsewhere_only_on_a_known_other_desktop() {
        assert!(_is_elsewhere(Some(0), Some(1)));
        assert!(!_is_elsewhere(Some(1), Some(1)));
        assert!(!_is_elsewhere(Some(opusdm_ui::ALL_DESKTOPS), Some(1)));
        assert!(!_is_elsewhere(None, Some(1)));
        assert!(!_is_elsewhere(Some(0), None));
    }

    #[test]
    fn the_unmapped_window_gets_its_x11_properties() {
        let ran = crate::gtk_test::run(|| {
            let window = gtk::ApplicationWindow::builder().build();
            gtk::prelude::WidgetExt::realize(&window);
            let xid = opusdm_ui::x11_window_id(&window).expect("an X11 window");
            // Left by an earlier map on another desktop.
            opusdm_ui::with_x11(|x11| x11.set_cardinal(xid, "_NET_WM_DESKTOP", Some(3))).unwrap();
            before_map(&window, (0, 40, 640, 200));
            let read = |name: &'static str| {
                opusdm_ui::with_x11(|x11| {
                    let reply = x11.conn().get_property(false, xid, x11.atom(name)?, AtomEnum::ANY, 0, 16)?.reply()?;
                    Ok(reply.value32().map(|values| values.collect::<Vec<u32>>()))
                })
                .unwrap()
            };
            let states = STATES.map(|name| opusdm_ui::with_x11(|x11| x11.atom(name)).unwrap());
            assert_eq!(read(MARK), Some(vec![1]));
            assert_eq!(read("_NET_WM_STATE"), Some(states.to_vec()));
            assert_eq!(read("_NET_WM_DESKTOP"), None);
            window.destroy();
        });
        if !ran { let _ = writeln!(std::io::stderr(), "SKIPPED: no display, the X11 properties were not read"); }
    }

    /// The first value of the cardinal property `name` of `target`.
    fn _cardinal(target: u32, name: &'static str) -> Option<u32> {
        opusdm_ui::with_x11(|x11| {
            let reply = x11.conn().get_property(false, target, x11.atom(name)?, AtomEnum::CARDINAL, 0, 1)?.reply()?;
            Ok(reply.value32().and_then(|mut values| values.next()))
        })
        .unwrap()
    }

    #[test]
    fn the_frame_is_marked_once_mapped_and_see_through_before_the_unmap() {
        let ran = crate::gtk_test::run(|| {
            let window = gtk::ApplicationWindow::builder().build();
            gtk::prelude::WidgetExt::realize(&window);
            let xid = opusdm_ui::x11_window_id(&window).expect("an X11 window");
            // What a window manager does when it adopts the window.
            let frame = opusdm_ui::with_x11(|x11| {
                let frame = x11.conn().generate_id()?;
                let aux = CreateWindowAux::new().override_redirect(1);
                x11.conn().create_window(x11rb::COPY_DEPTH_FROM_PARENT, frame, x11.root(), 0, 0, 640, 200, 0, WindowClass::INPUT_OUTPUT, 0, &aux)?.check()?;
                x11.conn().reparent_window(xid, frame, 0, 0)?.check()?;
                Ok(frame)
            })
            .unwrap();
            after_map(&window, (0, 40, 640, 200));
            assert_eq!((_cardinal(frame, MARK), _cardinal(frame, OPACITY)), (Some(1), None));
            before_unmap(&window);
            assert_eq!(_cardinal(frame, OPACITY), Some(0));
            assert_eq!(_cardinal(xid, OPACITY), None, "the window stays visible at its next map");
            opusdm_ui::with_x11(|x11| {
                x11.conn().reparent_window(xid, x11.root(), 0, 0)?.check()?;
                Ok(x11.conn().destroy_window(frame)?.check()?)
            })
            .unwrap();
            window.destroy();
        });
        if !ran { let _ = writeln!(std::io::stderr(), "SKIPPED: no display, the frame was not read"); }
    }
}
