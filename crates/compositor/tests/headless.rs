//! Integration tests on the headless backend.

mod common;

use std::time::{Duration, Instant};

use serde_json::json;

use common::ipc::{ipc_hub, ipc_request, ipc_watch};
use common::{Anchor, Compositor, HasSurface, KeyboardInteractivity, Layer, Rect, TestClient, WindowDecorations};

#[test]
fn a_toplevel_gets_configured_and_frame_callbacks() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_frame(&w, Duration::from_secs(2)));
}

#[test]
fn a_client_that_disconnects_abruptly_does_not_take_the_compositor_down() {
    let mut comp = Compositor::start();
    let mut a = TestClient::new(&comp);
    let _w = a.map_toplevel((400, 300));
    drop(a); // socket closed with the objects still alive, like kill -9
    let mut b = TestClient::new(&comp);
    let w = b.map_toplevel((400, 300));
    assert!(b.wait_frame(&w, Duration::from_secs(2)));
    assert!(comp.is_running());
}

#[test]
fn a_minimized_window_loses_the_keyboard_and_still_gets_frames() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    b.xdg().set_minimized();
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()));
    assert!(c.wait_frame(&b, Duration::from_secs(3)));
}

#[test]
fn a_minimized_window_whose_client_dies_leaves_nothing_behind() {
    let comp = Compositor::start();
    let mut app = TestClient::new(&comp);
    let mut other = TestClient::new(&comp);
    let a = app.map_toplevel((400, 300));
    let hidden = other.map_toplevel((400, 300));
    hidden.xdg().set_minimized();
    other.roundtrip();
    drop(hidden);
    drop(other); // killed while its window is minimized
    let b = app.map_toplevel((200, 100));
    assert!(app.wait_keyboard_focus(&b, Duration::from_secs(2)), "a new window must get the keyboard");
    assert!(app.wait_frame(&b, Duration::from_secs(2)));
    assert!(app.wait_frame(&a, Duration::from_secs(2)));
}

#[test]
fn a_minimized_window_unmapped_by_a_null_buffer_maps_again_and_takes_the_keyboard() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    b.xdg().set_minimized();
    c.roundtrip();
    c.unmap(&b);
    assert!(c.remap(&b), "no configure after the new initial commit");
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)), "the mapped window must get the keyboard");
    assert!(c.wait_frame(&b, Duration::from_secs(2)));
}

#[test]
fn minimizing_a_window_with_an_open_menu_gives_the_keyboard_to_the_shown_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    let menu = c.map_popup_with_grab(&b, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    assert_eq!(c.keyboard_focus(), Some(menu.wl_surface().clone()));
    b.xdg().set_minimized();
    c.roundtrip();
    assert!(c.popup_done(&menu), "the menu of a minimized window must be dismissed");
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)), "the keyboard must go to the shown window");
    c.destroy_popup(menu);
    // A few housekeeping ticks: the end of the grab must not give the keyboard back to the hidden window.
    assert!(c.wait_frame(&a, Duration::from_secs(2)));
    assert!(c.wait_frame(&a, Duration::from_secs(2)));
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()));
}

#[test]
fn sigterm_ends_the_compositor_cleanly() {
    let mut comp = Compositor::start();
    comp.signal(libc::SIGTERM); // harness helper, `libc` dev-dependency (workspace)
    assert_eq!(comp.wait_exit(Duration::from_secs(2)), Some(0));
}

#[test]
fn a_toplevel_unmapped_by_a_null_buffer_maps_again() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    c.unmap(&w);
    assert!(c.remap(&w), "no configure after the new initial commit");
    assert!(c.wait_frame(&w, Duration::from_secs(2)));
}

#[test]
fn a_popup_gets_configured_and_shown() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let p = c.map_popup(&w, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    assert_eq!(c.popup_configure(&p).w, 200);
    assert!(c.wait_frame(&p, Duration::from_secs(2)));
}

#[test]
fn a_top_panel_spans_the_output_width() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let p = c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    assert_eq!(c.layer_configure(&p), (1920, 30));
}

#[test]
fn a_maximized_window_leaves_room_for_an_exclusive_zone() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    let w = c.map_toplevel((400, 300));
    w.xdg().set_maximized();
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (1920, 1050));
    w.xdg().unset_maximized();
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (400, 300));
}

#[test]
fn a_fullscreen_window_covers_the_whole_output() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    let w = c.map_toplevel((400, 300));
    w.xdg().set_fullscreen(None);
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (1920, 1080));
}

#[test]
fn an_exclusive_keyboard_layer_gets_the_keyboard() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
}

#[test]
fn a_popup_at_the_bottom_right_corner_stays_inside_the_output() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    // 100x100 surface in the bottom-right corner: its origin is (1820, 980).
    let corner = c.map_layer(Layer::Top, Anchor::BOTTOM | Anchor::RIGHT, (100, 100), 0, KeyboardInteractivity::None);
    let p = c.map_popup(&corner, Rect { x: 99, y: 99, w: 1, h: 1 }, (300, 400));
    let g = c.popup_configure(&p);
    assert!(1820 + g.x >= 0 && 1820 + g.x + 300 <= 1920, "x out of the output: {g:?}");
    assert!(980 + g.y >= 0 && 980 + g.y + 400 <= 1080, "y out of the output: {g:?}");
}

#[test]
fn the_keyboard_goes_back_to_the_window_when_the_exclusive_layer_goes() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
    c.destroy_layer(run);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(w.wl_surface().clone()));
}

#[test]
fn a_window_going_away_does_not_steal_the_keyboard_from_an_exclusive_layer() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.unmap(&b);
    let _late = c.map_toplevel((200, 100));
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
}

#[test]
fn a_layer_surface_hidden_by_destroying_its_role_keeps_the_client_alive() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let note = c.map_layer(Layer::Overlay, Anchor::TOP | Anchor::RIGHT, (300, 80), 0, KeyboardInteractivity::None);
    assert_eq!(c.hide_layer_keeping_surface(&note), Ok(()));
    let w = c.map_toplevel((200, 100));
    assert!(c.wait_frame(&w, Duration::from_secs(2)));
}

#[test]
fn a_layer_surface_created_again_on_the_same_surface_gets_its_own_size() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let note = c.map_layer(Layer::Overlay, Anchor::TOP | Anchor::RIGHT, (300, 80), 0, KeyboardInteractivity::None);
    assert_eq!(c.hide_layer_keeping_surface(&note), Ok(()));
    // The role-less anchors set after the destroy must not leak into the new
    // layer surface: anchored to TOP only, it keeps the asked width.
    let again = c.map_layer_again(&note, Layer::Overlay, Anchor::TOP, (200, 60));
    assert_eq!(c.layer_configure(&again), (200, 60));
    c.roundtrip();
}

#[test]
fn a_layer_surface_created_again_does_not_inherit_the_roleless_anchors() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let note = c.map_layer(Layer::Overlay, Anchor::TOP | Anchor::RIGHT, (300, 80), 0, KeyboardInteractivity::None);
    assert_eq!(c.hide_layer_keeping_surface(&note), Ok(()));
    // No anchor and a width of 0 is a protocol error on a fresh surface; it
    // must be one here too (with the anchors left from the destroy it would
    // silently stretch over the whole output).
    assert!(c.layer_again_without_anchor(&note, (0, 60)).is_err());
    assert!(comp_alive(&comp));
}

/// The compositor still accepts clients.
fn comp_alive(comp: &Compositor) -> bool {
    let mut other = TestClient::new(comp);
    let w = other.map_toplevel((100, 100));
    other.wait_frame(&w, Duration::from_secs(2))
}

#[test]
fn a_maximized_window_grows_when_the_panel_goes_away() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    let w = c.map_toplevel((400, 300));
    w.xdg().set_maximized();
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (1920, 1050));
    c.destroy_layer(panel);
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (1920, 1080));
    assert!(c.wait_frame(&w, Duration::from_secs(2)));
}

#[test]
fn a_window_menu_does_not_take_the_keyboard_from_an_exclusive_layer() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
    let menu = c.map_popup_grabbed(&w, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    assert!(c.popup_dismissed(&menu), "the grab of a window menu must be refused");
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
    c.destroy_popup(menu);
    // A few housekeeping ticks of the compositor go by.
    assert!(c.wait_frame(&run, Duration::from_secs(2)));
    assert!(c.wait_frame(&run, Duration::from_secs(2)));
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
}

#[test]
fn an_exclusive_layer_mapped_over_an_open_menu_keeps_the_keyboard() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let menu = c.map_popup_with_grab(&w, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    assert!(c.popup_done(&menu));
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
}

#[test]
fn a_layer_that_becomes_exclusive_over_an_open_menu_closes_it() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::None);
    let menu = c.map_popup_with_grab(&w, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    assert!(!c.popup_done(&menu), "the menu must be open before the layer turns exclusive");
    c.set_layer_keyboard(&run, KeyboardInteractivity::Exclusive);
    assert!(c.popup_done(&menu));
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
}

#[test]
fn a_menu_of_the_exclusive_layer_gets_its_grab() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    let menu = c.map_popup_grabbed(&run, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    assert!(!c.popup_dismissed(&menu), "the grab of the layer's own menu must be accepted");
    assert_eq!(c.keyboard_focus(), Some(menu.wl_surface().clone()));
    c.destroy_popup(menu);
    // The housekeeping tick moves the keyboard off the dead menu.
    assert!(c.wait_keyboard_focus(&run, Duration::from_secs(2)), "the keyboard did not go back to the layer");
}

#[test]
fn a_maximized_window_grows_when_the_panel_client_is_killed() {
    let comp = Compositor::start();
    let mut app = TestClient::new(&comp);
    let mut panel_client = TestClient::new(&comp);
    let _panel =
        panel_client.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    let w = app.map_toplevel((400, 300));
    w.xdg().set_maximized();
    app.roundtrip();
    assert_eq!(app.last_configure(&w), (1920, 1050));
    drop(panel_client); // socket closed with the panel still mapped, like a killed panel
    assert!(app.wait_configure(&w, (1920, 1080), Duration::from_secs(2)), "got {:?}", app.last_configure(&w));
    assert!(app.wait_frame(&w, Duration::from_secs(2)));
}

#[test]
#[should_panic(expected = "roundtrip: no answer from the compositor")]
fn a_hung_compositor_fails_the_roundtrip_instead_of_hanging() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    comp.signal(libc::SIGSTOP); // the drop of `comp` kills it, stopped or not
    c.roundtrip();
}

#[test]
fn a_panel_hidden_by_a_null_buffer_gives_back_its_zone_and_maps_again() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    let w = c.map_toplevel((400, 300));
    w.xdg().set_maximized();
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (1920, 1050));
    c.hide_layer(&panel);
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)), "got {:?}", c.last_configure(&w));
    assert!(c.show_layer_again(&panel), "the hidden panel got no configure after its new initial commit");
    assert_eq!(c.layer_configure(&panel), (1920, 30));
    assert!(c.wait_configure(&w, (1920, 1050), Duration::from_secs(2)), "got {:?}", c.last_configure(&w));
    assert!(c.wait_frame(&panel, Duration::from_secs(2)));
}

#[test]
fn an_exclusive_layer_hidden_by_a_null_buffer_gives_back_the_keyboard_and_takes_it_again() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    assert!(c.wait_keyboard_focus(&run, Duration::from_secs(2)));
    c.hide_layer(&run);
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)), "the keyboard did not go back to the window");
    assert!(c.show_layer_again(&run), "the hidden layer got no configure after its new initial commit");
    assert!(c.wait_keyboard_focus(&run, Duration::from_secs(2)), "the layer did not get the keyboard again");
}

/// Maps an exclusive layer 600x80 at the top left corner, which takes the
/// keyboard, and makes it on demand: a drop-down window once it is active.
fn map_drop_down(c: &mut TestClient) -> common::TestLayer {
    let layer = c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT, (600, 80), 0, KeyboardInteractivity::Exclusive);
    assert!(c.wait_keyboard_focus(&layer, Duration::from_secs(2)), "the exclusive layer got no keyboard");
    c.set_layer_keyboard(&layer, KeyboardInteractivity::OnDemand);
    layer
}

#[test]
fn an_exclusive_layer_that_becomes_on_demand_keeps_the_keyboard() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let layer = map_drop_down(&mut c);
    assert_eq!(c.keyboard_focus(), Some(layer.wl_surface().clone()), "it keeps the keyboard");
    assert_eq!(active_ids(&comp), vec![1], "the window stays the active one");
    let (x, y) = window_geometry(&comp, 1);
    click(&comp, x + 200, y + 200);
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)), "a click on the window takes it: the layer is not exclusive any more");
}

#[test]
fn an_exclusive_layer_that_becomes_on_demand_under_the_windows_gives_the_keyboard_back() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let layer = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    assert!(c.wait_keyboard_focus(&layer, Duration::from_secs(2)));
    c.set_layer_and_keyboard(&layer, Layer::Bottom, KeyboardInteractivity::OnDemand);
    assert_eq!(c.keyboard_focus(), Some(w.wl_surface().clone()), "the windows may cover the layer now");
}

#[test]
fn an_exclusive_layer_that_becomes_on_demand_from_overlay_to_top_keeps_the_keyboard() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    let layer = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    assert!(c.wait_keyboard_focus(&layer, Duration::from_secs(2)));
    c.set_layer_and_keyboard(&layer, Layer::Top, KeyboardInteractivity::OnDemand);
    assert_eq!(c.keyboard_focus(), Some(layer.wl_surface().clone()));
}

#[test]
fn a_layer_no_longer_exclusive_whose_client_dies_gives_the_keyboard_to_the_topmost_window() {
    let comp = Compositor::start();
    let mut app = TestClient::new(&comp);
    let _a = app.map_toplevel((400, 300));
    let b = app.map_toplevel((400, 300));
    let mut terminal = TestClient::new(&comp);
    let layer = map_drop_down(&mut terminal);
    assert_eq!(terminal.keyboard_focus(), Some(layer.wl_surface().clone()));
    app.roundtrip();
    assert_eq!(app.keyboard_focus(), None);
    drop(layer);
    drop(terminal); // killed with the keyboard on its layer
    assert!(app.wait_keyboard_focus(&b, Duration::from_secs(2)), "the topmost window gets the keyboard");
}

#[test]
fn an_exclusive_layer_that_becomes_none_gives_the_keyboard_back() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    assert!(c.wait_keyboard_focus(&run, Duration::from_secs(2)));
    c.set_layer_keyboard(&run, KeyboardInteractivity::None);
    assert_eq!(c.keyboard_focus(), Some(w.wl_surface().clone()));
}

#[test]
fn a_layer_no_longer_exclusive_gives_way_to_a_new_window_and_to_alt_tab() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = c.map_toplevel((400, 300));
    let layer = map_drop_down(&mut c);
    let b = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)), "the new window takes the keyboard");
    c.set_layer_keyboard(&layer, KeyboardInteractivity::Exclusive);
    c.set_layer_keyboard(&layer, KeyboardInteractivity::OnDemand);
    assert_eq!(c.keyboard_focus(), Some(layer.wl_surface().clone()));
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_ne!(c.keyboard_focus(), Some(layer.wl_surface().clone()), "Alt+Tab gives the keyboard to a window");
}

/// Opens a menu of `layer` and closes it, with no input after that (a key held
/// down for a while): only the housekeeping of the compositor sees it.
fn open_and_close_menu(c: &mut TestClient, layer: &common::TestLayer, frames: &common::TestWindow) {
    let menu = c.map_popup_grabbed(layer, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    c.destroy_popup(menu);
    assert!(c.wait_frame(frames, Duration::from_secs(2)), "no housekeeping tick after the menu went");
    c.roundtrip();
}

#[test]
fn a_closed_menu_of_a_layer_no_longer_exclusive_gives_it_the_keyboard_back() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let layer = map_drop_down(&mut c);
    // The menu needs the serial of an input event.
    click(&comp, 300, 40);
    c.roundtrip();
    open_and_close_menu(&mut c, &layer, &w);
    assert_eq!(c.keyboard_focus(), Some(layer.wl_surface().clone()));
}

#[test]
fn a_closed_menu_of_an_on_demand_panel_gives_the_keyboard_to_the_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = map_panel(&mut c);
    let w = c.map_toplevel((400, 300));
    click(&comp, 960, 20);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(panel.wl_surface().clone()));
    open_and_close_menu(&mut c, &panel, &w);
    assert_eq!(c.keyboard_focus(), Some(w.wl_surface().clone()));
}

#[test]
fn a_hidden_layer_no_longer_exclusive_gives_the_keyboard_back_and_takes_it_again() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    let layer = map_drop_down(&mut c);
    assert_eq!(c.keyboard_focus(), Some(layer.wl_surface().clone()));
    c.hide_layer(&layer);
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)), "the window that had it gets it back");
    c.set_layer_keyboard(&layer, KeyboardInteractivity::Exclusive);
    assert!(c.show_layer_again(&layer));
    assert!(c.wait_keyboard_focus(&layer, Duration::from_secs(2)), "exclusive again, it takes the keyboard at the next map");
}

#[test]
fn a_hidden_exclusive_layer_whose_client_dies_leaves_nothing_behind() {
    let comp = Compositor::start();
    let mut app = TestClient::new(&comp);
    let mut run_client = TestClient::new(&comp);
    let _a = app.map_toplevel((400, 300));
    let run = run_client.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    run_client.hide_layer(&run);
    drop(run);
    drop(run_client); // killed while its layer is hidden
    let b = app.map_toplevel((200, 100));
    assert!(app.wait_keyboard_focus(&b, Duration::from_secs(2)), "a new window must get the keyboard");
    assert!(app.wait_frame(&b, Duration::from_secs(2)));
}

#[test]
fn foreign_toplevels_list_title_app_id_and_states() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    w.xdg().set_title("Lister".into());
    w.xdg().set_app_id("opusdm-lister".into());
    w.wl_surface().commit();
    let t = c.toplevels();
    assert_eq!((t[0].title.as_str(), t[0].app_id.as_str()), ("Lister", "opusdm-lister"));
    assert!(t[0].states.contains(&2)); // activated
    assert_eq!(t[0].outputs, 1);
}

#[test]
fn a_foreign_toplevel_minimize_and_activate_round_trip() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    let t = c.toplevels().remove(0);
    c.minimize(&t);
    assert!(c.toplevels()[0].states.contains(&1));
    c.activate(&t);
    let states = &c.toplevels()[0].states;
    assert!(!states.contains(&1) && states.contains(&2));
}

#[test]
fn a_fullscreen_window_is_reported_fullscreen() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    w.xdg().set_fullscreen(None);
    c.roundtrip();
    assert!(c.toplevels()[0].states.contains(&3));
}

#[test]
fn a_destroyed_window_is_closed_for_foreign_toplevel_clients() {
    let comp = Compositor::start();
    let mut watcher = TestClient::new(&comp);
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert_eq!(watcher.toplevels().len(), 1);
    drop(w);
    c.roundtrip();
    assert_eq!(watcher.toplevels().len(), 0);
}

/// `(managers, handles)` the compositor keeps for foreign-toplevel clients
/// (`debug/foreign-toplevels`).
fn foreign_counts(comp: &Compositor) -> (u64, u64) {
    let reply = ipc_request(comp, "debug/foreign-toplevels", json!({}));
    assert_eq!(reply["ok"], true, "debug/foreign-toplevels refused: {reply}");
    (reply["managers"].as_u64().expect("managers"), reply["handles"].as_u64().expect("handles"))
}

/// Polls `foreign_counts` until it is `want` or 2 s pass; the last value.
fn wait_foreign_counts(comp: &Compositor, want: (u64, u64)) -> (u64, u64) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let counts = foreign_counts(comp);
        if counts == want || Instant::now() >= deadline {
            return counts;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_foreign_toplevel_client_that_dies_leaves_no_handles_behind() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    let mut watcher = TestClient::new(&comp);
    assert_eq!(watcher.toplevels().len(), 1);
    assert_eq!(foreign_counts(&comp), (2, 2));
    drop(watcher); // socket closed with the manager and the handle alive, like kill -9
    assert_eq!(wait_foreign_counts(&comp, (1, 1)), (1, 1));
    drop(c);
    assert_eq!(wait_foreign_counts(&comp, (0, 0)), (0, 0));
}

#[test]
fn a_minimized_window_stays_listed_and_an_unmapped_one_is_closed() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    b.xdg().set_minimized();
    c.roundtrip();
    let t = c.toplevels();
    assert_eq!(t.len(), 2);
    assert!(t[1].states.contains(&1) && !t[1].states.contains(&2));
    c.unmap(&a);
    assert_eq!(c.toplevels().len(), 1);
    assert!(c.remap(&a));
    assert_eq!(c.toplevels().len(), 2);
}

#[test]
fn foreign_toplevel_maximize_and_close_requests_reach_the_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let t = c.toplevels().remove(0);
    t.handle.set_maximized();
    c.roundtrip();
    assert!(c.toplevels()[0].states.contains(&0));
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)));
    t.handle.unset_maximized();
    c.roundtrip();
    assert!(!c.toplevels()[0].states.contains(&0));
    t.handle.close();
    assert!(c.wait_close_request(&w, Duration::from_secs(2)));
}

#[test]
fn four_workspaces_with_the_first_active() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let ws = c.workspaces();
    assert_eq!(ws.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(), ["1", "2", "3", "4"]);
    assert!(ws[0].active && !ws[1].active);
}

#[test]
fn activating_a_workspace_switches_the_desktop() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    c.activate_workspace(2);
    assert!(c.workspaces()[2].active);
    assert_eq!(ipc_request(&comp, "desktops/list", json!({}))["current"], 2);
}

#[test]
fn a_new_desktop_count_reaches_workspace_clients() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    assert_eq!(c.workspaces().len(), 4);
    ipc_request(&comp, "desktops/set-count", json!({"count": 6}));
    assert_eq!(c.workspaces().len(), 6);
}

#[test]
fn workspaces_carry_one_coordinate_and_one_group() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let coordinates: Vec<_> = c.workspaces().into_iter().map(|w| w.coordinates).collect();
    assert_eq!(coordinates, [vec![0], vec![1], vec![2], vec![3]]);
    assert_eq!(c.workspace_groups(), 1);
}

#[test]
fn a_desktop_switched_over_ipc_is_the_active_workspace() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    ipc_request(&comp, "desktops/switch", json!({"index": 3}));
    let active: Vec<_> = c.workspaces().into_iter().map(|w| w.active).collect();
    assert_eq!(active, [false, false, false, true]);
}

/// `(managers, workspaces)` the compositor keeps for workspace clients
/// (`debug/workspaces`).
fn workspace_counts(comp: &Compositor) -> (u64, u64) {
    let reply = ipc_request(comp, "debug/workspaces", json!({}));
    assert_eq!(reply["ok"], true, "debug/workspaces refused: {reply}");
    (reply["managers"].as_u64().expect("managers"), reply["workspaces"].as_u64().expect("workspaces"))
}

/// Polls `workspace_counts` until it is `want` or 2 s pass; the last value.
fn wait_workspace_counts(comp: &Compositor, want: (u64, u64)) -> (u64, u64) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let counts = workspace_counts(comp);
        if counts == want || Instant::now() >= deadline {
            return counts;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn shrinking_the_desktops_removes_workspaces_and_keeps_the_current_one_active() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    c.activate_workspace(3);
    ipc_request(&comp, "desktops/set-count", json!({"count": 2}));
    let ws = c.workspaces();
    assert_eq!(ws.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(), ["1", "2"]);
    assert!(!ws[0].active && ws[1].active);
    assert_eq!(workspace_counts(&comp), (1, 2));
}

#[test]
fn a_workspace_client_that_dies_leaves_no_workspaces_behind() {
    let comp = Compositor::start();
    let mut a = TestClient::new(&comp);
    let mut b = TestClient::new(&comp);
    assert_eq!(a.workspaces().len(), 4);
    assert_eq!(b.workspaces().len(), 4);
    assert_eq!(workspace_counts(&comp), (2, 8));
    drop(b); // socket closed with the manager and the workspaces alive, like kill -9
    assert_eq!(wait_workspace_counts(&comp, (1, 4)), (1, 4));
    a.activate_workspace(1);
    assert!(a.workspaces()[1].active);
    drop(a);
    assert_eq!(wait_workspace_counts(&comp, (0, 0)), (0, 0));
}

/// The hub table used by the hotkey tests.
fn terminal_table() -> serde_json::Value {
    json!({"hotkeys": [{"key": "Ctrl+backslash", "function": "terminal"}]})
}

#[test]
fn a_hub_hotkey_reaches_the_hub_and_not_the_client_nor_other_watchers() {
    let comp = Compositor::start();
    let mut panel = ipc_watch(&comp);
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    ipc_request(&comp, "debug/key", json!({"key": "Ctrl+backslash"}));
    assert!(hub.wait_for_hotkey("terminal", Duration::from_secs(2)));
    assert!(!panel.wait_for("hotkey", Duration::from_millis(300)), "a plain watcher gets no hotkey event");
    c.roundtrip();
    assert_eq!(c.keys_received(), 0, "neither the press nor the release of backslash reach the client");
}

#[test]
fn hotkeys_work_again_after_the_hub_reconnects() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    let (mut hub_a, _) = ipc_hub(&comp, terminal_table());
    ipc_request(&comp, "debug/key", json!({"key": "Ctrl+backslash"}));
    assert!(hub_a.wait_for_hotkey("terminal", Duration::from_secs(2)), "hub A gets the event");
    let mut panel = ipc_watch(&comp); // a plain watcher, like the panel
    drop(hub_a); // the hub crashes
    assert!(comp.wait_log("hub disconnected", Duration::from_secs(2)));
    ipc_request(&comp, "debug/key", json!({"key": "Ctrl+backslash"}));
    assert!(comp.wait_log("hotkey Ctrl+backslash: no hub connected", Duration::from_secs(2)));
    assert!(!panel.wait_for("hotkey", Duration::from_millis(300)), "the plain watcher gets no hotkey event");
    c.roundtrip();
    assert_eq!(c.keys_received(), 0, "the key is swallowed with no hub");
    let (mut hub_b, _) = ipc_hub(&comp, terminal_table());
    ipc_request(&comp, "debug/key", json!({"key": "Ctrl+backslash"}));
    assert!(hub_b.wait_for_hotkey("terminal", Duration::from_secs(2)), "hub B gets the event");
    assert_eq!(comp.log_count("hub disconnected"), 1);
}

#[test]
fn a_one_shot_hotkeys_set_replaces_the_table_without_a_hub() {
    let comp = Compositor::start();
    let mut watch = ipc_watch(&comp);
    let reply = ipc_request(&comp, "hotkeys/set", terminal_table());
    assert_eq!(reply["ok"], true, "{reply}");
    ipc_request(&comp, "debug/key", json!({"key": "Ctrl+backslash"}));
    assert!(comp.wait_log("hotkey Ctrl+backslash: no hub connected", Duration::from_secs(2)));
    assert!(!watch.wait_for("hotkey", Duration::from_millis(300)));
    assert_eq!(comp.log_count("hub disconnected"), 0, "a one-shot client was never the hub");
}

#[test]
fn a_hub_hotkey_written_with_the_shifted_symbol_matches() {
    let comp = Compositor::start();
    let (mut hub, set) = ipc_hub(&comp, json!({"hotkeys": [{"key": "Ctrl+Shift+exclam", "function": "one"}]}));
    assert_eq!(set["errors"], json!([]), "{set}");
    ipc_request(&comp, "debug/key", json!({"key": "Ctrl+Shift+1"}));
    assert!(hub.wait_for_hotkey("one", Duration::from_secs(2)));
}

#[test]
fn the_quit_binding_ends_the_compositor() {
    let mut comp = Compositor::start();
    ipc_request(&comp, "debug/key", json!({"key": "Ctrl+Alt+BackSpace"}));
    assert_eq!(comp.wait_exit(Duration::from_secs(2)), Some(0));
}

#[test]
fn an_unbound_key_still_reaches_the_client() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    ipc_request(&comp, "debug/key", json!({"key": "a"}));
    c.roundtrip();
    assert_eq!(c.keys_received(), 2); // press and release
}

#[test]
fn a_hub_hotkey_that_conflicts_with_a_built_in_is_reported_and_the_built_in_wins() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    let (mut hub, reply) = ipc_hub(&comp, json!({"hotkeys": [{"key": "Alt+space", "function": "run"}]}));
    assert_eq!(reply["errors"].as_array().map(Vec::len), Some(1), "{reply}");
    ipc_request(&comp, "debug/key", json!({"key": "Alt+space"}));
    assert!(!hub.wait_for_hotkey("run", Duration::from_millis(300)), "the window menu binding wins");
    c.roundtrip();
    assert_eq!(c.keys_received(), 0, "the window menu binding swallows the key");
}

#[test]
fn a_valid_activation_token_raises_and_focuses_a_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let _b = c.map_toplevel((400, 300)); // b has the keyboard
    let token = c.activation_token();
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()));
}

#[test]
fn activation_restores_a_window_on_another_desktop() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let id = ipc_request(&comp, "windows/list", json!({}))["windows"][0]["id"].as_u64().unwrap();
    ipc_request(&comp, "window/move-to-desktop", json!({"id": id, "desktop": 1}));
    // Strict policy: the token maker must hold the keyboard (b, mapped here, gets it).
    let b = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    let token = c.activation_token();
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(ipc_request(&comp, "desktops/list", json!({}))["current"], 1);
}

#[test]
fn an_unknown_token_changes_nothing() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    c.request_activation(&a, "not-a-token");
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()));
    assert!(comp.wait_log("refused: unknown or expired token", Duration::from_secs(2)), "an unknown token is refused with a log line");
}

#[test]
fn activating_a_layer_surface_is_not_an_error() {
    // GTK asks xdg-activation for every surface it shows, layer surfaces
    // (panel, notification popups, Run window) too: nothing happens and no
    // error line is written (no OPUSDM_DEBUG here, so only err_log lines).
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let panel = c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    let token = c.activation_token();
    c.request_activation(&panel, &token);
    c.roundtrip();
    // An unknown token is an error line: when it shows, the layer request before it was handled.
    c.request_activation(&a, "not-a-token");
    c.roundtrip();
    assert!(comp.wait_log("refused: unknown or expired token", Duration::from_secs(2)));
    assert_eq!(comp.log_count("activation of"), 1, "only the unknown token is an error line");
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()));
}

#[test]
fn activating_a_layer_surface_is_a_debug_trace() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    c.map_toplevel((400, 300));
    let panel = c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    let token = c.activation_token();
    c.request_activation(&panel, &token);
    c.roundtrip();
    assert!(comp.wait_log("ignored: a zwlr_layer_surface_v1 is not a window", Duration::from_secs(2)));
}

#[test]
fn an_activation_token_works_only_once() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    let token = c.activation_token();
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()));
    c.request_activation(&b, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()), "a used token is removed");
    assert!(comp.wait_log("refused: unknown or expired token", Duration::from_secs(2)));
}

#[test]
fn an_activation_before_the_window_maps_is_applied_when_it_maps() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let _b = c.map_toplevel((400, 300));
    let token = c.activation_token();
    let a = c.map_toplevel_activated((400, 300), &token);
    assert!(comp.wait_log("pending activation of window 2 applied", Duration::from_secs(2)));
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()));
}

#[test]
fn a_pending_activation_goes_away_with_its_window() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let b = c.map_toplevel((400, 300));
    let token = c.activation_token();
    c.activate_toplevel_destroyed_before_map(&token);
    assert!(comp.wait_log("pending activation of window 2 discarded", Duration::from_secs(2)));
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()));
}

/// `urgent` of window `id` in `windows/list`; panics when it has none.
fn urgent_of(comp: &Compositor, id: u64) -> bool {
    let reply = ipc_request(comp, "windows/list", json!({}));
    let windows = reply["windows"].as_array().expect("windows array");
    let w = windows.iter().find(|w| w["id"] == id).expect("window in the list");
    w["urgent"].as_bool().unwrap_or_else(|| panic!("no urgent: {w}"))
}

#[test]
fn a_token_without_a_serial_marks_the_window_urgent_instead_of_focusing_it() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    assert!(!urgent_of(&comp, 1), "a window starts not urgent");
    let token = c.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    c.roundtrip();
    assert!(comp.wait_log("activation of window 1 refused", Duration::from_secs(2)), "the refusal is a debug line");
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()), "no focus stealing");
    assert!(urgent_of(&comp, 1), "the refused window is urgent");
    assert!(!urgent_of(&comp, 2));
    assert_eq!(active_ids(&comp), vec![2]);
}

#[test]
fn a_token_with_the_serial_of_the_last_key_activates_and_clears_urgent() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    let refused = c.activation_token_with_serial(None);
    c.request_activation(&a, &refused);
    c.roundtrip();
    assert!(urgent_of(&comp, 1));
    ipc_request(&comp, "debug/key", json!({"key": "x"}));
    assert!(c.wait_keys(2, Duration::from_secs(2)), "b gets the key tap");
    let serial = c.last_key_serial();
    assert_ne!(serial, 0);
    let token = c.activation_token_with_serial(Some(serial));
    c.request_activation(&a, &token);
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)), "a fresh key serial activates a");
    assert!(!urgent_of(&comp, 1), "becoming active clears urgent");
    assert_eq!(active_ids(&comp), vec![1]);
}

#[test]
fn a_token_with_the_serial_of_a_click_press_is_honoured_after_the_release() {
    // GTK sends the serial of the press of the click (the panel or dock
    // launches on release): the release must not make it stale. The click
    // also focuses the window it lands on, whose keyboard enter takes a
    // newer serial than the press: the press, sent after it, still counts.
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    let (x, y) = window_geometry(&comp, 1);
    click(&comp, x + 5, y + 5); // the corner of a that b does not cover
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)), "the click focuses a");
    let press = c.last_button_serial();
    assert_ne!(press, 0, "a got the press");
    let token = c.activation_token_with_serial(Some(press));
    c.request_activation(&b, &token);
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)), "the press serial activates b");
}

#[test]
fn a_token_from_a_client_that_never_had_input_is_refused() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    let mut other = TestClient::new(&comp);
    let token = other.activation_token_with_serial(Some(c.last_key_serial().max(1)));
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()), "no focus stealing");
    assert!(urgent_of(&comp, 1));
}

#[test]
fn a_stale_serial_is_refused() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    ipc_request(&comp, "debug/key", json!({"key": "x"}));
    assert!(c.wait_keys(2, Duration::from_secs(2)));
    let old = c.last_key_serial();
    ipc_request(&comp, "debug/key", json!({"key": "x"}));
    assert!(c.wait_keys(4, Duration::from_secs(2)));
    let token = c.activation_token_with_serial(Some(old));
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()), "a serial older than the last key press is refused");
    assert!(urgent_of(&comp, 1));
}

#[test]
fn a_refused_activation_of_an_unmapped_window_is_a_debug_line_and_it_still_gets_focus() {
    // S3-R2: a new window gets focus anyway; the refused pending activation
    // is only a debug line and does not mark it urgent.
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let _b = c.map_toplevel((400, 300));
    let token = c.activation_token_with_serial(None);
    let a = c.map_toplevel_activated((400, 300), &token);
    assert!(comp.wait_log("activation of window 2 refused", Duration::from_secs(2)));
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)), "a new window gets focus");
    assert!(!urgent_of(&comp, 2));
    assert_eq!(comp.log_count("pending activation of window 2 applied"), 0);
}

/// `activation::HUB_HOTKEY_GRACE` (the compositor is a binary, its
/// constants are not visible here): `the_hub_hotkey_grace_has_the_length_the_tests_use`
/// checks it against the compositor's own log line.
const HUB_HOTKEY_GRACE: Duration = Duration::from_millis(1500);

/// Waited past `HUB_HOTKEY_GRACE` before a request that must find the grace over.
const GRACE_OVER_MARGIN: Duration = Duration::from_millis(500);

/// Presses the hub hotkey Ctrl+backslash of `hub` (`terminal_table`) and
/// waits until the hub got it, so the grace is open.
fn press_hub_hotkey(comp: &Compositor, hub: &mut common::ipc::IpcWatch) {
    ipc_request(comp, "debug/key", json!({"key": "Ctrl+backslash"}));
    assert!(hub.wait_for_hotkey("terminal", Duration::from_secs(2)), "the hub got no hotkey");
}

/// Maps windows 1 (`a`) and 2 (`b`, focused) on one client and opens a
/// second client that never gets input (it makes the tokens).
fn grace_setup(comp: &Compositor) -> (TestClient, common::TestWindow, common::TestWindow, TestClient) {
    let mut c = TestClient::new(comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    let other = TestClient::new(comp);
    (c, a, b, other)
}

#[test]
fn a_token_made_just_after_a_hub_hotkey_activates_a_window_of_another_client() {
    let comp = Compositor::start_debug();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, _b, mut other) = grace_setup(&comp);
    press_hub_hotkey(&comp, &mut hub);
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)), "the grace honours the request");
    assert!(!urgent_of(&comp, 1));
    assert_eq!(active_ids(&comp), vec![1]);
    assert!(comp.wait_log("activation of window 1 honoured by the grace of the hub hotkey Ctrl+backslash (terminal)", Duration::from_secs(2)));
}

#[test]
fn the_grace_also_activates_a_window_already_urgent_and_clears_it() {
    let comp = Compositor::start();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, _b, mut other) = grace_setup(&comp);
    let refused = other.activation_token_with_serial(None);
    c.request_activation(&a, &refused);
    c.roundtrip();
    assert!(urgent_of(&comp, 1), "refused before the hotkey");
    press_hub_hotkey(&comp, &mut hub);
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)));
    assert!(!urgent_of(&comp, 1), "becoming active clears urgent");
}

#[test]
fn a_token_made_after_the_hub_hotkey_grace_expired_marks_the_window_urgent() {
    let comp = Compositor::start();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, b, mut other) = grace_setup(&comp);
    press_hub_hotkey(&comp, &mut hub);
    std::thread::sleep(HUB_HOTKEY_GRACE + GRACE_OVER_MARGIN);
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()), "no focus change");
    assert!(urgent_of(&comp, 1));
    assert_eq!(active_ids(&comp), vec![2]);
}

#[test]
fn without_a_hub_hotkey_a_token_without_input_marks_the_window_urgent() {
    let comp = Compositor::start();
    let (_hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, b, mut other) = grace_setup(&comp);
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()));
    assert!(urgent_of(&comp, 1));
}

#[test]
fn one_hub_hotkey_grace_honours_only_the_first_request() {
    let comp = Compositor::start_debug();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, b, mut other) = grace_setup(&comp);
    press_hub_hotkey(&comp, &mut hub);
    let first = other.activation_token_with_serial(None);
    let second = other.activation_token_with_serial(None);
    c.request_activation(&a, &first);
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)), "the first request is honoured");
    c.request_activation(&b, &second);
    c.roundtrip();
    assert!(comp.wait_log("activation of window 2 refused", Duration::from_secs(2)));
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()), "the second request is refused");
    assert!(urgent_of(&comp, 2));
    assert_eq!(comp.log_count("honoured by the grace of the hub hotkey"), 1);
}

#[test]
fn the_hub_hotkey_grace_has_the_length_the_tests_use() {
    let comp = Compositor::start_debug();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    press_hub_hotkey(&comp, &mut hub);
    let line = format!("activation grace of {HUB_HOTKEY_GRACE:?} opened by the hub hotkey Ctrl+backslash (terminal)");
    assert!(comp.wait_log(&line, Duration::from_secs(2)), "no line {line:?}");
}

#[test]
fn a_request_on_a_window_not_mapped_yet_leaves_the_grace_open() {
    let comp = Compositor::start_debug();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, _b, mut other) = grace_setup(&comp);
    press_hub_hotkey(&comp, &mut hub);
    let first = other.activation_token_with_serial(None);
    c.activate_toplevel_destroyed_before_map(&first);
    assert!(comp.wait_log("not mapped yet, it gets the focus when it maps", Duration::from_secs(2)));
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)), "the grace is still open");
}

#[test]
fn a_request_on_a_layer_surface_leaves_the_grace_open() {
    let comp = Compositor::start_debug();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, _b, mut other) = grace_setup(&comp);
    let panel = c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    press_hub_hotkey(&comp, &mut hub);
    let first = other.activation_token_with_serial(None);
    c.request_activation(&panel, &first);
    c.roundtrip();
    assert!(comp.wait_log("ignored: a zwlr_layer_surface_v1 is not a window", Duration::from_secs(2)));
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)), "the grace is still open");
}

#[test]
fn a_request_on_the_active_window_leaves_the_grace_open() {
    let comp = Compositor::start_debug();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, b, mut other) = grace_setup(&comp);
    press_hub_hotkey(&comp, &mut hub);
    let first = other.activation_token_with_serial(None);
    c.request_activation(&b, &first);
    c.roundtrip();
    assert!(comp.wait_log("activation of window 2 refused (the token carries no input serial): it is already active", Duration::from_secs(2)));
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)), "the grace is still open");
}

#[test]
fn a_hub_hotkey_with_no_hub_connected_opens_no_grace() {
    let comp = Compositor::start();
    let reply = ipc_request(&comp, "hotkeys/set", terminal_table());
    assert_eq!(reply["ok"], true, "{reply}");
    let (mut c, a, b, mut other) = grace_setup(&comp);
    ipc_request(&comp, "debug/key", json!({"key": "Ctrl+backslash"}));
    assert!(comp.wait_log("hotkey Ctrl+backslash: no hub connected", Duration::from_secs(2)));
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()));
    assert!(urgent_of(&comp, 1));
}

#[test]
fn a_hub_hotkey_swallowed_by_the_switcher_opens_no_grace() {
    let comp = Compositor::start();
    let (_hub, _) = ipc_hub(&comp, json!({"hotkeys": [{"key": "Alt+backslash", "function": "terminal"}]}));
    let (mut c, a, b, mut other) = grace_setup(&comp);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    key(&comp, "backslash");
    assert!(comp.wait_log("hotkey Alt+backslash: swallowed, the window switcher is open", Duration::from_secs(2)));
    key(&comp, "Escape");
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()), "Escape cancelled the switcher");
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()));
    assert!(urgent_of(&comp, 1));
}

#[test]
fn a_token_made_in_the_grace_but_used_after_it_is_refused() {
    let comp = Compositor::start();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, b, mut other) = grace_setup(&comp);
    press_hub_hotkey(&comp, &mut hub);
    let token = other.activation_token_with_serial(None);
    std::thread::sleep(HUB_HOTKEY_GRACE + GRACE_OVER_MARGIN);
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()), "the request came after the grace");
    assert!(urgent_of(&comp, 1));
}

#[test]
fn a_window_mapped_and_focused_in_the_grace_closes_it() {
    let comp = Compositor::start_debug();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, _b, mut other) = grace_setup(&comp);
    press_hub_hotkey(&comp, &mut hub);
    let new = c.map_toplevel((400, 300)); // what the hotkey opened
    assert!(c.wait_keyboard_focus(&new, Duration::from_secs(2)));
    assert!(comp.wait_log("activation grace of the hub hotkey Ctrl+backslash (terminal) closed: window 3 mapped and took the focus", Duration::from_secs(2)));
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(new.wl_surface().clone()), "no focus stealing after the new window");
    assert!(urgent_of(&comp, 1));
}

#[test]
fn the_window_menu_binding_opens_no_activation_grace() {
    let comp = Compositor::start();
    let (_hub, _) = ipc_hub(&comp, terminal_table());
    let (mut c, a, b, mut other) = grace_setup(&comp);
    ipc_request(&comp, "debug/key", json!({"key": "Alt+space"}));
    ipc_request(&comp, "debug/key", json!({"key": "Escape"}));
    let token = other.activation_token_with_serial(None);
    c.request_activation(&a, &token);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()), "a built-in binding opens no grace");
    assert!(urgent_of(&comp, 1));
}

#[test]
fn the_window_menu_minimizes_the_focused_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    for key in ["Alt+space", "Down", "Return"] {
        ipc_request(&comp, "debug/key", json!({"key": key}));
    }
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["minimized"], true);
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn the_window_menu_closes_when_its_window_goes() {
    let mut comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    ipc_request(&comp, "debug/key", json!({"key": "Alt+space"}));
    drop(w);
    c.roundtrip();
    ipc_request(&comp, "debug/key", json!({"key": "Return"})); // no window: nothing runs
    let mut d = TestClient::new(&comp);
    let _x = d.map_toplevel((400, 300));
    ipc_request(&comp, "debug/key", json!({"key": "a"}));
    d.roundtrip();
    assert_eq!(d.keys_received(), 2); // the menu is gone, keys reach clients again
    assert!(comp.is_running());
}

#[test]
fn the_first_window_menu_item_toggles_maximize() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    for key in ["Alt+space", "Return"] {
        ipc_request(&comp, "debug/key", json!({"key": key}));
    }
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["maximized"], true);
    for key in ["Alt+space", "Return"] {
        ipc_request(&comp, "debug/key", json!({"key": key}));
    }
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["maximized"], false, "Restore");
    c.roundtrip();
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn the_window_menu_moves_the_window_to_another_desktop() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    // Maximize, Minimize, Move to desktop; Right opens it on "2" ("1", this desktop, is disabled).
    for key in ["Alt+space", "Down", "Down", "Right", "Return"] {
        ipc_request(&comp, "debug/key", json!({"key": key}));
    }
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["desktop"], 1);
    c.roundtrip();
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn escape_closes_the_window_menu_and_keys_reach_the_client_again() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    for key in ["Alt+space", "a", "Escape"] {
        ipc_request(&comp, "debug/key", json!({"key": key}));
    }
    c.roundtrip();
    assert_eq!(c.keys_received(), 0, "keys go to the open menu, never to the client");
    ipc_request(&comp, "debug/key", json!({"key": "a"}));
    c.roundtrip();
    assert_eq!(c.keys_received(), 2);
    let list = ipc_request(&comp, "windows/list", json!({}));
    assert_eq!(list["windows"][0]["minimized"], false, "Escape runs no action: {list}");
    assert_eq!(list["windows"][0]["maximized"], false, "Escape runs no action: {list}");
}

#[test]
fn an_exclusive_layer_mapped_over_the_window_menu_closes_it() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    ipc_request(&comp, "debug/key", json!({"key": "Alt+space"}));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    assert!(comp.wait_log("window menu closed: an exclusive keyboard layer mapped", Duration::from_secs(2)));
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
    ipc_request(&comp, "debug/key", json!({"key": "Return"}));
    c.roundtrip();
    assert_eq!(c.keys_received(), 2, "the layer gets the keys, the menu is closed");
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["maximized"], false);
}

#[test]
fn the_window_menu_needs_a_focused_window() {
    let comp = Compositor::start_debug();
    ipc_request(&comp, "debug/key", json!({"key": "Alt+space"}));
    assert!(comp.wait_log("window menu: no focused window", Duration::from_secs(2)));
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    ipc_request(&comp, "debug/key", json!({"key": "a"}));
    c.roundtrip();
    assert_eq!(c.keys_received(), 2, "no menu was left open");
}

#[test]
fn the_window_menu_ends_an_open_client_menu_first() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let menu = c.map_popup_with_grab(&w, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    assert!(!c.popup_done(&menu), "the client menu must be open first");
    ipc_request(&comp, "debug/key", json!({"key": "Alt+space"}));
    c.roundtrip();
    assert!(c.popup_done(&menu), "the client menu is dismissed");
    for key in ["Down", "Return"] {
        ipc_request(&comp, "debug/key", json!({"key": key}));
    }
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["minimized"], true);
    c.roundtrip();
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn the_window_menu_closes_when_its_client_dies() {
    let mut comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    ipc_request(&comp, "debug/key", json!({"key": "Alt+space"}));
    assert!(comp.wait_log("window menu opened on window 1", Duration::from_secs(2)));
    std::mem::forget(w); // no xdg_toplevel.destroy queued: the client death destroys it
    drop(c); // socket closed with the window alive, like kill -9
    assert!(comp.wait_log("window menu closed: its window was destroyed", Duration::from_secs(2)));
    ipc_request(&comp, "debug/key", json!({"key": "Return"}));
    assert_eq!(comp.log_count("window menu: ToggleMaximize"), 0, "no action on a dead window");
    let mut d = TestClient::new(&comp);
    let x = d.map_toplevel((400, 300));
    assert!(d.wait_keyboard_focus(&x, Duration::from_secs(2)));
    ipc_request(&comp, "debug/key", json!({"key": "a"}));
    d.roundtrip();
    assert_eq!(d.keys_received(), 2);
    assert!(comp.is_running());
}

#[test]
fn a_hub_hotkey_is_swallowed_and_logged_while_the_window_menu_is_open() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    ipc_request(&comp, "debug/key", json!({"key": "Alt+space"}));
    ipc_request(&comp, "debug/key", json!({"key": "Ctrl+backslash"}));
    assert!(comp.wait_log("hotkey Ctrl+backslash: swallowed, the window menu is open", Duration::from_secs(2)));
    assert!(!hub.wait_for_hotkey("terminal", Duration::from_millis(300)), "the hub gets no event");
    ipc_request(&comp, "debug/key", json!({"key": "Return"}));
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["maximized"], true, "the menu stayed open");
    c.roundtrip();
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn a_second_window_menu_key_closes_the_menu() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    ipc_request(&comp, "debug/key", json!({"key": "Alt+space"}));
    ipc_request(&comp, "debug/key", json!({"key": "Alt+space"}));
    assert!(comp.wait_log("window menu closed: the window menu key was pressed again", Duration::from_secs(2)));
    c.roundtrip();
    assert_eq!(c.keys_received(), 0, "both Alt+Space presses are swallowed");
    ipc_request(&comp, "debug/key", json!({"key": "Return"}));
    c.roundtrip();
    assert_eq!(c.keys_received(), 2, "the menu is closed, Return reaches the client");
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["maximized"], false);
}

/// `(id, activated)` of every window in `windows/list`, in stacking order.
fn activated_ids(comp: &Compositor) -> Vec<(u64, bool)> {
    let reply = ipc_request(comp, "windows/list", json!({}));
    let windows = reply["windows"].as_array().cloned().unwrap_or_default();
    windows.iter().map(|w| (w["id"].as_u64().unwrap_or(0), w["activated"].as_bool().unwrap_or(false))).collect()
}

/// Ids of the windows `windows/list` reports activated.
fn active_ids(comp: &Compositor) -> Vec<u64> {
    activated_ids(comp).into_iter().filter(|(_, a)| *a).map(|(id, _)| id).collect()
}

/// Titles of the foreign toplevels with the `activated` state (2).
fn foreign_active_titles(c: &mut TestClient) -> Vec<String> {
    c.toplevels().into_iter().filter(|t| t.states.contains(&2)).map(|t| t.title).collect()
}

/// Clicks at `(x, y)` through `debug/click`.
fn click(comp: &Compositor, x: i64, y: i64) {
    let reply = ipc_request(comp, "debug/click", json!({"x": x, "y": y}));
    assert_eq!(reply["ok"], true, "debug/click refused: {reply}");
}

/// Top-left corner of window `id` from `windows/list`.
fn window_geometry(comp: &Compositor, id: u64) -> (i64, i64) {
    let reply = ipc_request(comp, "windows/list", json!({}));
    let windows = reply["windows"].as_array().expect("windows array");
    let w = windows.iter().find(|w| w["id"] == id).expect("window in the list");
    (w["geometry"]["x"].as_i64().expect("x"), w["geometry"]["y"].as_i64().expect("y"))
}

/// A panel like the OpusDM bar: TOP layer across the top, 40 px tall,
/// exclusive zone 40, keyboard on demand.
fn map_panel(c: &mut TestClient) -> common::TestLayer {
    c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 40), 40, KeyboardInteractivity::OnDemand)
}

/// Maps a toplevel titled `title`.
fn map_titled(c: &mut TestClient, title: &str) -> common::TestWindow {
    let w = c.map_toplevel((400, 300));
    w.xdg().set_title(title.into());
    w.wl_surface().commit();
    c.roundtrip();
    w
}

#[test]
fn the_first_click_after_a_menu_closed_goes_where_the_pointer_is() {
    // The tasklist menu case: a menu of the panel holds a popup grab, an
    // item is clicked, the client destroys the menu; the next pointer
    // motion (one event, as xdotool sends) and click land elsewhere. The
    // ended grab must not eat that motion: the click is hit-tested where
    // the pointer now is.
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = map_panel(&mut c);
    let a = c.map_toplevel((200, 150));
    click(&comp, 960, 20);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(panel.wl_surface().clone()), "the panel has the keyboard for its menu");
    let menu = c.map_popup_grabbed(&panel, Rect { x: 1000, y: 10, w: 1, h: 1 }, (200, 200));
    click(&comp, 1050, 100);
    c.roundtrip();
    c.destroy_popup(menu);
    // As a user does: wait until the compositor's housekeeping has cleaned
    // the dead menu up (the grab has ended then). A frame callback asked now
    // is flushed by the housekeeping of its tick, after that cleanup.
    assert!(c.wait_frame(&a, Duration::from_secs(2)), "no housekeeping tick after the menu went");
    // Window A is at the cascade origin, far from the menu.
    let before = c.pointer_presses().len();
    click(&comp, 50, 100);
    c.roundtrip();
    let presses = c.pointer_presses();
    assert_eq!(presses.len(), before + 1, "one press reached the client");
    let (surface, x, y) = &presses[before];
    assert_eq!(surface, a.wl_surface(), "the click after the menu reaches the window under the pointer");
    let geometry = window_geometry(&comp, 1);
    assert_eq!((*x, *y), (50.0 - geometry.0 as f64, 100.0 - geometry.1 as f64), "at the pointer's position, not where the menu was");
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()), "and gives it the keyboard");
}

#[test]
fn a_click_on_an_on_demand_layer_keeps_the_window_active() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = map_panel(&mut c);
    let _a = map_titled(&mut c, "A");
    assert_eq!(active_ids(&comp), vec![1]);
    click(&comp, 960, 20);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(panel.wl_surface().clone()), "the panel takes the keyboard");
    assert_eq!(active_ids(&comp), vec![1], "windows/list: A stays activated");
    assert_eq!(foreign_active_titles(&mut c), vec!["A".to_string()], "foreign toplevel: A stays activated");
}

#[test]
fn an_exclusive_layer_keeps_the_window_active() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = map_titled(&mut c, "A");
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()), "the exclusive layer takes the keyboard");
    assert_eq!(active_ids(&comp), vec![1], "windows/list: A stays activated");
    assert_eq!(foreign_active_titles(&mut c), vec!["A".to_string()], "foreign toplevel: A stays activated");
    // A window mapped under the exclusive layer does not take the active state.
    let _b = map_titled(&mut c, "B");
    assert_eq!(active_ids(&comp), vec![1], "B mapped under the exclusive layer is not activated");
    c.destroy_layer(run);
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![2], "the keyboard goes to the topmost window, which becomes active");
}

#[test]
fn a_minimized_active_window_is_no_longer_active_and_the_next_one_is() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = map_titled(&mut c, "A");
    let _b = map_titled(&mut c, "B");
    assert_eq!(active_ids(&comp), vec![2]);
    let reply = ipc_request(&comp, "window/minimize", json!({"id": 2, "state": true}));
    assert_eq!(reply["ok"], true, "{reply}");
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![1], "B minimized: A, which gets the keyboard, is the active one");
    assert_eq!(foreign_active_titles(&mut c), vec!["A".to_string()]);
}

#[test]
fn a_window_minimized_while_the_panel_has_the_keyboard_is_no_longer_active() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = map_panel(&mut c);
    let _a = map_titled(&mut c, "A");
    let _b = map_titled(&mut c, "B");
    click(&comp, 960, 20);
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![2], "B stays active after the panel click");
    let reply = ipc_request(&comp, "window/minimize", json!({"id": 2, "state": true}));
    assert_eq!(reply["ok"], true, "{reply}");
    c.roundtrip();
    assert!(!active_ids(&comp).contains(&2), "minimized B is no longer active");
    assert!(!foreign_active_titles(&mut c).contains(&"B".to_string()));
    // The existing focus logic leaves the keyboard on the panel, so no window takes over.
    assert_eq!(c.keyboard_focus(), Some(panel.wl_surface().clone()));
    let reply = ipc_request(&comp, "window/activate", json!({"id": 2}));
    assert_eq!(reply["ok"], true, "{reply}");
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![2], "restored B is the only active window");
}

#[test]
fn focusing_another_window_after_a_panel_click_makes_only_it_active() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _panel = map_panel(&mut c);
    let a = map_titled(&mut c, "A");
    let _b = map_titled(&mut c, "B");
    click(&comp, 960, 20);
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![2]);
    // Click on a part of A that B does not cover (B is cascaded below right of A).
    let reply = ipc_request(&comp, "windows/list", json!({}));
    let ga = reply["windows"].as_array().unwrap().iter().find(|w| w["id"] == 1).unwrap()["geometry"].clone();
    click(&comp, ga["x"].as_i64().unwrap() + 5, ga["y"].as_i64().unwrap() + 5);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()));
    assert_eq!(active_ids(&comp), vec![1], "only A is active");
    assert_eq!(foreign_active_titles(&mut c), vec!["A".to_string()]);
}

/// Switches to desktop `index` through the IPC and waits for the client.
fn switch_to(comp: &Compositor, c: &mut TestClient, index: u32) {
    let reply = ipc_request(comp, "desktops/switch", json!({"index": index}));
    assert_eq!(reply["ok"], true, "desktops/switch refused: {reply}");
    c.roundtrip();
}

#[test]
fn the_active_window_destroyed_while_the_panel_has_the_keyboard_leaves_no_active_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = map_panel(&mut c);
    let _a = map_titled(&mut c, "A");
    let mut other = TestClient::new(&comp);
    let b = other.map_toplevel((400, 300));
    assert_eq!(active_ids(&comp), vec![2]);
    click(&comp, 960, 20);
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![2], "B stays active after the panel click");
    drop(b);
    drop(other); // the client of the active window dies
    let deadline = Instant::now() + Duration::from_secs(2);
    while activated_ids(&comp).len() != 1 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    c.roundtrip();
    assert_eq!(activated_ids(&comp), vec![(1, false)], "B is gone and A was not focused: no active window");
    assert!(foreign_active_titles(&mut c).is_empty());
    assert_eq!(c.keyboard_focus(), Some(panel.wl_surface().clone()), "the panel keeps the keyboard");
}

#[test]
fn a_desktop_switch_away_and_back_gives_the_top_window_the_keyboard() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _panel = map_panel(&mut c);
    let _a = map_titled(&mut c, "A");
    let b = map_titled(&mut c, "B");
    click(&comp, 960, 20);
    c.roundtrip();
    switch_to(&comp, &mut c, 1);
    assert!(active_ids(&comp).is_empty(), "nothing is shown on desktop 2");
    switch_to(&comp, &mut c, 0);
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()), "back on desktop 1, the top window has the keyboard");
    assert_eq!(active_ids(&comp), vec![2]);
    assert_eq!(foreign_active_titles(&mut c), vec!["B".to_string()]);
}

#[test]
fn a_desktop_switch_activates_the_top_window_of_the_new_desktop() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _panel = map_panel(&mut c);
    let _a = map_titled(&mut c, "A");
    let b = map_titled(&mut c, "B");
    let reply = ipc_request(&comp, "window/move-to-desktop", json!({"id": 2, "desktop": 1}));
    assert_eq!(reply["ok"], true, "{reply}");
    click(&comp, 960, 20);
    c.roundtrip();
    switch_to(&comp, &mut c, 1);
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()));
    assert_eq!(active_ids(&comp), vec![2]);
}

#[test]
fn a_desktop_switch_under_an_exclusive_layer_only_changes_the_active_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = map_titled(&mut c, "A");
    let _b = map_titled(&mut c, "B");
    let reply = ipc_request(&comp, "window/move-to-desktop", json!({"id": 2, "desktop": 1}));
    assert_eq!(reply["ok"], true, "{reply}");
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    switch_to(&comp, &mut c, 1);
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()), "the exclusive layer keeps the keyboard");
    assert_eq!(active_ids(&comp), vec![2], "B, the top window of desktop 2, is the active window");
    assert_eq!(foreign_active_titles(&mut c), vec!["B".to_string()]);
}

#[test]
fn a_switch_to_the_current_desktop_changes_nothing() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = map_panel(&mut c);
    let _a = map_titled(&mut c, "A");
    let _b = map_titled(&mut c, "B");
    click(&comp, 960, 20);
    c.roundtrip();
    switch_to(&comp, &mut c, 0);
    assert_eq!(c.keyboard_focus(), Some(panel.wl_surface().clone()), "the panel keeps the keyboard");
    assert_eq!(active_ids(&comp), vec![2]);
}

#[test]
fn a_window_mapped_while_another_window_has_a_menu_open_gets_the_keyboard() {
    let comp = Compositor::start();
    let mut ca = TestClient::new(&comp);
    let a = ca.map_toplevel((400, 300));
    let menu = ca.map_popup_with_grab(&a, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    assert_eq!(ca.keyboard_focus(), Some(menu.wl_surface().clone()), "the menu of A has the keyboard");
    let mut cb = TestClient::new(&comp);
    let b = cb.map_toplevel((400, 300));
    assert!(cb.wait_keyboard_focus(&b, Duration::from_secs(2)), "the new window B must get the keyboard");
    ca.roundtrip();
    assert!(ca.popup_done(&menu), "the menu of A is dismissed");
    ipc_request(&comp, "debug/key", json!({"key": "a"}));
    assert!(cb.wait_keys(2, Duration::from_secs(2)), "the keys go to B");
    ca.roundtrip();
    assert_eq!(ca.keys_received(), 0, "A and its menu get no key");
    assert_eq!(active_ids(&comp), vec![2], "B is the active window");
}

#[test]
fn an_activation_while_another_window_has_a_menu_open_moves_the_keyboard() {
    let comp = Compositor::start();
    let mut cb = TestClient::new(&comp);
    let b = cb.map_toplevel((400, 300));
    let mut ca = TestClient::new(&comp);
    let a = ca.map_toplevel((400, 300));
    let menu = ca.map_popup_with_grab(&a, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    assert_eq!(ca.keyboard_focus(), Some(menu.wl_surface().clone()), "the menu of A has the keyboard");
    // Strict policy: the token comes from the client holding the keyboard
    // (A, through its menu), handed to B as a launcher would.
    let token = ca.activation_token();
    cb.roundtrip(); // B reads its keyboard leave, so the wait below sees the new enter
    assert_eq!(cb.keyboard_focus(), None);
    cb.request_activation(&b, &token);
    assert!(cb.wait_keyboard_focus(&b, Duration::from_secs(2)), "the activated window B must get the keyboard");
    ca.roundtrip();
    assert!(ca.popup_done(&menu), "the menu of A is dismissed");
    ipc_request(&comp, "debug/key", json!({"key": "a"}));
    assert!(cb.wait_keys(2, Duration::from_secs(2)), "the keys go to B");
    ca.roundtrip();
    assert_eq!(ca.keys_received(), 0, "A and its menu get no key");
    assert_eq!(active_ids(&comp), vec![1], "B is the active window");
}

#[test]
fn activating_the_window_that_owns_the_open_menu_keeps_the_menu() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = map_titled(&mut c, "A");
    let b = map_titled(&mut c, "B");
    let menu = c.map_popup_with_grab(&b, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    let reply = ipc_request(&comp, "window/activate", json!({"id": 2}));
    assert_eq!(reply["ok"], true, "{reply}");
    c.roundtrip();
    assert!(!c.popup_done(&menu), "the window's own menu stays open");
    assert_eq!(c.keyboard_focus(), Some(menu.wl_surface().clone()), "the menu keeps the keyboard");
    assert_eq!(active_ids(&comp), vec![2]);
}

#[test]
fn activating_a_window_under_an_exclusive_layer_makes_it_active() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = map_titled(&mut c, "A");
    let _b = map_titled(&mut c, "B");
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![2]);
    let reply = ipc_request(&comp, "window/activate", json!({"id": 1}));
    assert_eq!(reply["ok"], true, "{reply}");
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()), "the exclusive layer keeps the keyboard");
    assert_eq!(active_ids(&comp), vec![1], "A, activated from the tasklist, is the active window");
    assert_eq!(foreign_active_titles(&mut c), vec!["A".to_string()]);
}

/// Sends the key `combo` through `debug/key` (a tap) and checks the reply.
fn key(comp: &Compositor, combo: &str) {
    let reply = ipc_request(comp, "debug/key", json!({"key": combo}));
    assert_eq!(reply["ok"], true, "debug/key {combo} refused: {reply}");
}

/// The window ids of `windows/list`, in stack order (bottom first).
fn stack_ids(comp: &Compositor) -> Vec<u64> {
    let reply = ipc_request(comp, "windows/list", json!({}));
    reply["windows"].as_array().expect("windows").iter().map(|w| w["id"].as_u64().expect("id")).collect()
}

/// The `minimized` flag of every window of `windows/list`, in stack order.
fn minimized_flags(comp: &Compositor) -> Vec<bool> {
    let reply = ipc_request(comp, "windows/list", json!({}));
    reply["windows"].as_array().expect("windows").iter().map(|w| w["minimized"].as_bool().expect("minimized")).collect()
}

/// The current desktop from `desktops/list`.
fn current_desktop(comp: &Compositor) -> u64 {
    ipc_request(comp, "desktops/list", json!({}))["current"].as_u64().expect("current")
}

#[test]
fn alt_f4_closes_the_active_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    key(&comp, "Alt+F4");
    assert!(c.wait_close_request(&w, Duration::from_secs(2)), "xdg_toplevel.close reaches the active window");
    assert_eq!(c.keys_received(), 0, "the close binding swallows F4");
}

#[test]
fn ctrl_alt_left_on_the_first_desktop_wraps_to_the_last() {
    let comp = Compositor::start();
    key(&comp, "Ctrl+Alt+Left");
    assert_eq!(current_desktop(&comp), 3);
    key(&comp, "Ctrl+Alt+Right");
    assert_eq!(current_desktop(&comp), 0);
}

#[test]
fn super_f2_shows_the_second_desktop() {
    let comp = Compositor::start();
    key(&comp, "Super+F2");
    assert_eq!(current_desktop(&comp), 1);
}

#[test]
fn shift_alt_right_sends_the_active_window_to_the_next_desktop_and_follows_it() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    key(&comp, "Shift+Alt+Right");
    c.roundtrip();
    assert_eq!(current_desktop(&comp), 1);
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["desktop"], 1);
    assert_eq!(active_ids(&comp), vec![1]);
    assert_eq!(c.keyboard_focus(), Some(w.wl_surface().clone()));
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn alt_escape_lowers_the_active_window_and_the_next_one_gets_the_keyboard() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let b = map_titled(&mut c, "B");
    let a = map_titled(&mut c, "A"); // A over B, A has the keyboard
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)));
    assert_eq!(stack_ids(&comp), vec![1, 2]);
    key(&comp, "Alt+Escape");
    c.roundtrip();
    assert_eq!(stack_ids(&comp), vec![2, 1], "A is at the bottom");
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()));
    assert_eq!(active_ids(&comp), vec![1]);
}

#[test]
fn super_d_twice_minimizes_every_window_then_restores_them() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    key(&comp, "Super+d");
    assert_eq!(minimized_flags(&comp), vec![true, true]);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), None, "no window keeps the keyboard");
    key(&comp, "Super+d");
    assert_eq!(minimized_flags(&comp), vec![false, false]);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()), "the top window gets the keyboard back");
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn super_d_then_alt_f4_under_an_exclusive_layer_closes_no_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
    key(&comp, "Super+d");
    assert_eq!(minimized_flags(&comp), vec![true, true]);
    assert!(active_ids(&comp).is_empty(), "every hide forgets the active window");
    key(&comp, "Alt+F4");
    assert!(!c.wait_close_request(&b, Duration::from_millis(300)), "no close for the hidden B");
    assert!(!c.wait_close_request(&a, Duration::from_millis(300)), "no close for the hidden A");
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()), "the exclusive layer keeps the keyboard");
}

#[test]
fn alt_f4_closes_the_layer_no_longer_exclusive_and_not_the_window_below() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let layer = map_drop_down(&mut c);
    key(&comp, "Alt+F4");
    assert!(!c.wait_close_request(&w, Duration::from_millis(300)), "the window below is not closed");
    assert!(c.layer_closed(&layer), "the layer with the keyboard is asked to close");
    // The user goes to the window: it is the one closed again.
    let (x, y) = window_geometry(&comp, 1);
    click(&comp, x + 200, y + 200);
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    key(&comp, "Alt+F4");
    assert!(c.wait_close_request(&w, Duration::from_secs(2)));
}

#[test]
fn alt_f4_with_the_menu_of_a_layer_no_longer_exclusive_open_does_not_close_the_window_below() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let layer = map_drop_down(&mut c);
    // The menu needs the serial of an input event.
    click(&comp, 300, 40);
    c.roundtrip();
    let menu = c.map_popup_grabbed(&layer, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    assert_eq!(c.keyboard_focus(), Some(menu.wl_surface().clone()), "the menu has the keyboard");
    key(&comp, "Alt+F4");
    assert!(!c.wait_close_request(&w, Duration::from_millis(300)), "the window below is not closed");
    assert!(c.layer_closed(&layer), "the owner of the menu is asked to close");
}

#[test]
fn a_layer_mapped_again_as_on_demand_does_not_count_as_having_been_exclusive() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let layer = map_drop_down(&mut c);
    c.hide_layer(&layer);
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    assert!(c.show_layer_again(&layer));
    assert_eq!(c.keyboard_focus(), Some(w.wl_surface().clone()), "on demand, it takes no keyboard at the map");
    click(&comp, 300, 40);
    assert!(c.wait_keyboard_focus(&layer, Duration::from_secs(2)));
    key(&comp, "Alt+F4");
    assert!(c.wait_close_request(&w, Duration::from_secs(2)), "as with a panel, the active window is closed");
    assert!(!c.layer_closed(&layer));
}

#[test]
fn alt_f4_with_the_keyboard_on_a_panel_closes_the_active_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = map_panel(&mut c);
    let w = c.map_toplevel((400, 300));
    click(&comp, 960, 20);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(panel.wl_surface().clone()));
    key(&comp, "Alt+F4");
    assert!(c.wait_close_request(&w, Duration::from_secs(2)));
    assert!(!c.layer_closed(&panel));
}

#[test]
fn a_window_mapped_while_the_desktop_is_shown_ends_show_desktop_without_restoring() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = c.map_toplevel((400, 300));
    key(&comp, "Super+d");
    assert_eq!(minimized_flags(&comp), vec![true]);
    let _b = c.map_toplevel((400, 300));
    assert_eq!(minimized_flags(&comp), vec![true, false], "the earlier window stays minimized");
    key(&comp, "Super+d");
    assert_eq!(minimized_flags(&comp), vec![true, true], "a new show desktop hides B and does not restore A");
}

#[test]
fn super_shift_left_focuses_the_window_on_the_left() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let b = c.map_toplevel((400, 300)); // cascaded right and down of A
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    key(&comp, "Super+Shift+Left");
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()));
    key(&comp, "Super+Shift+Left");
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(a.wl_surface().clone()), "nothing on the left of A: focus unchanged");
}

#[test]
fn a_built_in_key_with_no_active_window_does_nothing() {
    let mut comp = Compositor::start_debug();
    key(&comp, "Alt+F4");
    assert!(comp.wait_log("close: no active window", Duration::from_secs(2)));
    assert!(comp.is_running());
}

#[test]
fn debug_key_press_and_release_hold_a_modifier_across_calls() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    let press = ipc_request(&comp, "debug/key", json!({"key": "Control_L", "state": "press"}));
    assert_eq!(press["ok"], true, "{press}");
    key(&comp, "Alt+Left"); // Ctrl still held: Ctrl+Alt+Left
    let release = ipc_request(&comp, "debug/key", json!({"key": "Control_L", "state": "release"}));
    assert_eq!(release["ok"], true, "{release}");
    assert_eq!(current_desktop(&comp), 3, "the held Ctrl made Ctrl+Alt+Left");
    let bad = ipc_request(&comp, "debug/key", json!({"key": "a", "state": "hold"}));
    assert!(bad["error"].is_string(), "{bad}");
}

/// Holds (`"press"`) or lets go of (`"release"`) the key `name` through `debug/key`.
fn key_state(comp: &Compositor, name: &str, state: &str) {
    let reply = ipc_request(comp, "debug/key", json!({"key": name, "state": state}));
    assert_eq!(reply["ok"], true, "debug/key {name} {state} refused: {reply}");
}

/// Maps the windows A, B and C (ids 1, 2, 3, titled), C on top and active.
fn three_windows(c: &mut TestClient) -> Vec<common::TestWindow> {
    let windows: Vec<common::TestWindow> = ["A", "B", "C"].iter().map(|t| map_titled(c, t)).collect();
    assert!(c.wait_keyboard_focus(&windows[2], Duration::from_secs(2)));
    windows
}

#[test]
fn alt_tab_released_activates_the_previous_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = three_windows(&mut c);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    assert_eq!(active_ids(&comp), vec![3], "nothing changes while Alt is held");
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![2], "B, the window focused before C");
    assert_eq!(c.keyboard_focus(), Some(w[1].wl_surface().clone()));
    assert_eq!(stack_ids(&comp).last(), Some(&2), "B is raised");
    assert_eq!(c.keys_received(), 0, "Tab never reaches a client");
}

#[test]
fn alt_tab_twice_goes_two_windows_back_in_focus_order() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = three_windows(&mut c);
    key(&comp, "Alt+Tab"); // C -> B, focus order now B, C, A
    assert_eq!(active_ids(&comp), vec![2]);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    key(&comp, "Tab");
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![1], "A");
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn alt_shift_tab_goes_the_other_way() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = three_windows(&mut c);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Shift+Tab");
    assert_eq!(active_ids(&comp), vec![3], "Shift released, Alt still held: still open");
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![1], "backwards from C: the least recent window, A");
    // Opened with Alt+Tab, Shift+Tab steps back: C -> B -> C.
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    key(&comp, "Shift+Tab");
    key(&comp, "Shift+Tab");
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![2], "focus order A, C, B: Tab C, Shift+Tab A, Shift+Tab B");
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn escape_closes_the_switcher_with_no_change() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = three_windows(&mut c);
    let stack = stack_ids(&comp);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    key(&comp, "Escape");
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![3]);
    assert_eq!(stack_ids(&comp), stack);
    assert_eq!(c.keyboard_focus(), Some(w[2].wl_surface().clone()));
    assert_eq!(c.keys_received(), 0, "Escape is swallowed too, Alt+Escape (lower) does not run");
    key(&comp, "a");
    c.roundtrip();
    assert_eq!(c.keys_received(), 2, "the switcher is closed, keys reach the client again");
}

#[test]
fn the_selected_window_destroyed_while_the_switcher_is_open_selects_the_next_one() {
    let mut comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let mut w = three_windows(&mut c);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab"); // B selected
    drop(w.remove(1));
    c.roundtrip();
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert!(comp.is_running());
    assert_eq!(active_ids(&comp), vec![1], "A, the entry after B");
    assert_eq!(c.keyboard_focus(), Some(w[0].wl_surface().clone()));
    assert_eq!(c.modifiers_depressed(), 0, "A gets the keyboard with no modifier stuck");
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn other_keys_are_swallowed_while_the_switcher_is_open() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let _w = three_windows(&mut c);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    key(&comp, "a");
    key(&comp, "F4"); // Alt+F4 (close) does not run either
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert!(comp.wait_log("window switcher: key a swallowed", Duration::from_secs(2)));
    assert_eq!(active_ids(&comp), vec![2]);
    assert_eq!(stack_ids(&comp).len(), 3, "no window was closed");
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn ctrl_alt_tab_switches_to_a_window_of_another_desktop() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = map_titled(&mut c, "A");
    key(&comp, "Ctrl+Alt+Right");
    let b = map_titled(&mut c, "B");
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    key(&comp, "Alt+Tab");
    assert_eq!(active_ids(&comp), vec![2], "A is on another desktop: Alt+Tab has only B");
    assert_eq!(current_desktop(&comp), 1);
    key(&comp, "Ctrl+Alt+Tab");
    assert_eq!(current_desktop(&comp), 0, "the desktop of A is shown");
    assert_eq!(active_ids(&comp), vec![1]);
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn an_exclusive_layer_mapped_over_the_switcher_closes_it() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let _w = three_windows(&mut c);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    let run = c.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    c.roundtrip();
    assert!(comp.wait_log("window switcher closed: an exclusive keyboard layer holds the keyboard", Duration::from_secs(2)));
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![3], "no window was activated");
    assert_eq!(c.keyboard_focus(), Some(run.wl_surface().clone()));
    assert_eq!(c.modifiers_depressed(), 0, "the layer sees Alt released");
}

#[test]
fn alt_held_tab_tapped_twice_activates_the_third_window_in_focus_order() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = three_windows(&mut c);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    key(&comp, "Tab");
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![1], "focus order C, B, A: two steps from C is A");
    assert_eq!(c.keyboard_focus(), Some(w[0].wl_surface().clone()));
    assert_eq!(c.modifiers_depressed(), 0);
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn the_quit_binding_still_ends_the_compositor_while_the_switcher_is_open() {
    let mut comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = three_windows(&mut c);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    key(&comp, "Ctrl+BackSpace"); // Alt still held: Ctrl+Alt+BackSpace
    assert_eq!(comp.wait_exit(Duration::from_secs(2)), Some(0));
}

#[test]
fn a_hub_hotkey_is_swallowed_and_logged_while_the_switcher_is_open() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let _w = three_windows(&mut c);
    let reply = ipc_request(&comp, "hotkeys/set", json!({"hotkeys": [{"key": "Alt+t", "function": "terminal"}]}));
    assert_eq!(reply["ok"], true, "{reply}");
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    key(&comp, "t");
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert!(comp.wait_log("hotkey Alt+t: swallowed, the window switcher is open (terminal not run)", Duration::from_secs(2)));
    assert_eq!(active_ids(&comp), vec![2]);
    assert_eq!(c.keys_received(), 0);
}

/// Moves the pointer to `(x, y)` through `debug/pointer`.
fn pointer_to(comp: &Compositor, x: i64, y: i64) {
    let reply = ipc_request(comp, "debug/pointer", json!({"x": x, "y": y}));
    assert_eq!(reply["ok"], true, "debug/pointer refused: {reply}");
}

/// Presses or releases the pointer button `button` through `debug/button`.
fn button(comp: &Compositor, button: &str, state: &str) {
    let reply = ipc_request(comp, "debug/button", json!({"button": button, "state": state}));
    assert_eq!(reply["ok"], true, "debug/button {button} {state} refused: {reply}");
}

/// Alt + left drag from `from` to `to`: pointer at `from`, Alt held, left
/// button pressed, the pointer moved half way then to `to`, released.
fn alt_drag(comp: &Compositor, from: (i64, i64), to: (i64, i64)) {
    pointer_to(comp, from.0, from.1);
    key_state(comp, "Alt_L", "press");
    button(comp, "left", "press");
    pointer_to(comp, (from.0 + to.0) / 2, (from.1 + to.1) / 2);
    pointer_to(comp, to.0, to.1);
    button(comp, "left", "release");
    key_state(comp, "Alt_L", "release");
}

/// `(x, y, width, height)` and `maximized` of window `id` from `windows/list`.
fn window_rect(comp: &Compositor, id: u64) -> ((i64, i64, i64, i64), bool) {
    let reply = ipc_request(comp, "windows/list", json!({}));
    let windows = reply["windows"].as_array().expect("windows array");
    let w = windows.iter().find(|w| w["id"] == id).expect("window in the list");
    let g = &w["geometry"];
    let rect = (g["x"].as_i64().expect("x"), g["y"].as_i64().expect("y"), g["width"].as_i64().expect("w"), g["height"].as_i64().expect("h"));
    (rect, w["maximized"].as_bool().expect("maximized"))
}

#[test]
fn an_alt_drag_to_the_left_edge_snaps_the_window_to_the_left_half() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    alt_drag(&comp, (200, 150), (2, 500));
    assert!(c.wait_configure(&w, (960, 1080), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 0, 960, 1080), false));
    assert_eq!(c.keys_received(), 0, "Alt never reaches the client");
}

#[test]
fn an_alt_drag_to_the_right_edge_snaps_the_window_to_the_right_half() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    alt_drag(&comp, (200, 150), (1917, 500));
    assert!(c.wait_configure(&w, (960, 1080), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((960, 0, 960, 1080), false));
}

#[test]
fn an_alt_drag_to_the_top_edge_maximizes_the_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    alt_drag(&comp, (200, 150), (900, 3));
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 0, 1920, 1080), true));
}

#[test]
fn a_snapped_window_dragged_away_gets_its_size_back() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    alt_drag(&comp, (200, 150), (2, 500));
    assert!(c.wait_configure(&w, (960, 1080), Duration::from_secs(2)));
    c.roundtrip();
    alt_drag(&comp, (480, 540), (900, 600));
    assert!(c.wait_configure(&w, (400, 300), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    let ((_, _, width, height), maximized) = window_rect(&comp, 1);
    assert_eq!((width, height, maximized), (400, 300, false));
}

#[test]
fn a_maximized_window_dragged_to_the_top_keeps_its_first_size_to_restore() {
    // Dragging a snapped (left half) window straight to the top edge: the
    // size restored after unmaximize is the size before the first snap.
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    alt_drag(&comp, (200, 150), (2, 500));
    assert!(c.wait_configure(&w, (960, 1080), Duration::from_secs(2)));
    c.roundtrip();
    alt_drag(&comp, (480, 540), (900, 3));
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    w.xdg().unset_maximized();
    assert!(c.wait_configure(&w, (400, 300), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
}

#[test]
fn with_snapping_off_an_alt_drag_to_the_edge_only_moves_the_window() {
    let comp = Compositor::start_with_config(&[("desktop.json", r#"{"snap_enabled": false}"#)]);
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    alt_drag(&comp, (200, 150), (2, 500));
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (400, 300), "no snap configure");
    let ((x, y, width, height), maximized) = window_rect(&comp, 1);
    assert_eq!((x, y, width, height, maximized), (-198, 350, 400, 300, false), "moved with the pointer, not snapped");
}

#[test]
fn debug_pointer_and_debug_button_reach_the_client_through_the_real_pointer_path() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    pointer_to(&comp, 100, 50);
    button(&comp, "left", "press");
    button(&comp, "left", "release");
    c.roundtrip();
    let presses = c.pointer_presses();
    assert_eq!(presses.len(), 1, "{presses:?}");
    assert_eq!(presses[0].0, w.wl_surface().clone());
    assert_eq!((presses[0].1.round() as i64, presses[0].2.round() as i64), (100, 50));
    for bad in [json!({"button": "left"}), json!({"button": "side", "state": "press"}), json!({"button": "left", "state": "down"})] {
        assert!(ipc_request(&comp, "debug/button", bad.clone())["error"].is_string(), "{bad}");
    }
    assert!(ipc_request(&comp, "debug/pointer", json!({"x": "a", "y": 1}))["error"].is_string());
}

/// Alt + left click at `at` with a pointer jitter of `jitter` px (under the
/// drag threshold) between the press and the release.
fn alt_click(comp: &Compositor, at: (i64, i64), jitter: i64) {
    pointer_to(comp, at.0, at.1);
    key_state(comp, "Alt_L", "press");
    button(comp, "left", "press");
    pointer_to(comp, at.0 + jitter, at.1 + jitter);
    button(comp, "left", "release");
    key_state(comp, "Alt_L", "release");
}

/// Maps a 400x300 window and snaps it to the left half (960x1080).
fn snapped_left(c: &mut TestClient, comp: &Compositor) -> common::TestWindow {
    let w = c.map_toplevel((400, 300));
    alt_drag(comp, (200, 150), (2, 500));
    assert!(c.wait_configure(&w, (960, 1080), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    w
}

#[test]
fn an_alt_click_on_a_snapped_window_keeps_it_snapped() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = snapped_left(&mut c, &comp);
    alt_click(&comp, (480, 540), 0);
    alt_click(&comp, (480, 540), 5);
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (960, 1080), "no restore configure");
    assert_eq!(window_rect(&comp, 1), ((0, 0, 960, 1080), false));
}

#[test]
fn an_alt_click_on_a_maximized_window_keeps_it_maximized() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    w.xdg().set_maximized();
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)));
    c.roundtrip();
    alt_click(&comp, (900, 500), 0);
    alt_click(&comp, (900, 500), -7);
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (1920, 1080), "no restore configure");
    assert_eq!(window_rect(&comp, 1), ((0, 0, 1920, 1080), true));
}

#[test]
fn an_alt_drag_past_the_threshold_restores_a_maximized_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    w.xdg().set_maximized();
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)));
    c.roundtrip();
    alt_drag(&comp, (960, 540), (1000, 560));
    assert!(c.wait_configure(&w, (400, 300), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    // The pointer kept its relative place: 960 - 960 * 400 / 1920 = 760, 540 - 540 * 300 / 1080 = 390, then +40, +20.
    assert_eq!(window_rect(&comp, 1), ((800, 410, 400, 300), false));
}

#[test]
fn a_snapped_window_follows_a_usable_area_change() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = snapped_left(&mut c, &comp);
    let _panel = map_panel(&mut c);
    assert!(c.wait_configure(&w, (960, 1040), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 40, 960, 1040), false));
}

#[test]
fn set_geometry_ends_the_snapped_state() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = snapped_left(&mut c, &comp);
    let reply = ipc_request(&comp, "window/set-geometry", json!({"id": 1, "x": 100, "y": 100, "width": 500, "height": 400}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(c.wait_configure(&w, (500, 400), Duration::from_secs(2)));
    c.roundtrip();
    let _panel = map_panel(&mut c);
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (500, 400), "not re-fitted to the half");
    assert_eq!(window_rect(&comp, 1), ((100, 100, 500, 400), false));
}

// Server side decorations (xdg-decoration) and the frame geometry.

/// Border width of the default decoration theme (OpusDMTheme).
const BORDER: i32 = 4;

/// Height of the title bar of a decorated window.
const TITLE: i32 = 24;

/// Maps a 400x300 toplevel that asks for server side decorations.
fn map_decorated(c: &mut TestClient) -> common::TestWindow {
    c.map_toplevel_decorated((400, 300), WindowDecorations::RequestServer)
}

#[test]
fn a_client_asking_server_side_gets_server_side() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = map_decorated(&mut c);
    c.roundtrip();
    assert!(c.server_side(&w), "the configure had the server side mode");
}

#[test]
fn a_client_asking_client_side_or_no_mode_stays_client_side() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    for decorations in [WindowDecorations::RequestClient, WindowDecorations::ServerDefault, WindowDecorations::None] {
        let w = c.map_toplevel_decorated((400, 300), decorations);
        c.roundtrip();
        assert!(!c.server_side(&w), "{decorations:?} stays client side");
    }
}

#[test]
fn a_decorated_window_cascades_by_its_frame() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = map_decorated(&mut c);
    c.roundtrip();
    assert_eq!(c.last_configure(&w), (400, 300), "the client keeps its size");
    let frame = (0, 0, i64::from(400 + 2 * BORDER), i64::from(300 + TITLE + 2 * BORDER));
    assert_eq!(window_rect(&comp, 1), (frame, false), "windows/list shows the frame at the cascade origin");
}

#[test]
fn a_maximized_decorated_window_fills_the_usable_area_with_its_frame() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _panel = map_panel(&mut c);
    let w = map_decorated(&mut c);
    w.xdg().set_maximized();
    let inner = (1920 - 2 * BORDER, 1040 - TITLE - 2 * BORDER);
    assert!(c.wait_configure(&w, inner, Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 40, 1920, 1040), true), "the frame is the usable area");
    w.xdg().unset_maximized();
    assert!(c.wait_configure(&w, (400, 300), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
}

#[test]
fn a_fullscreen_decorated_window_covers_the_output_without_a_frame() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _panel = map_panel(&mut c);
    let w = map_decorated(&mut c);
    w.xdg().set_fullscreen(None);
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    let ((x, y, width, height), _) = window_rect(&comp, 1);
    assert_eq!((x, y, width, height), (0, 0, 1920, 1080));
}

#[test]
fn snap_and_set_geometry_give_a_decorated_client_the_area_minus_the_frame() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = map_decorated(&mut c);
    alt_drag(&comp, (200, 150), (2, 500));
    let half = (960 - 2 * BORDER, 1080 - TITLE - 2 * BORDER);
    assert!(c.wait_configure(&w, half, Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 0, 960, 1080), false), "the frame is the left half");
    let reply = ipc_request(&comp, "window/set-geometry", json!({"id": 1, "x": 100, "y": 100, "width": 500, "height": 400}));
    assert_eq!(reply["ok"], true, "{reply}");
    let inner = (500 - 2 * BORDER, 400 - TITLE - 2 * BORDER);
    assert!(c.wait_configure(&w, inner, Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((100, 100, 500, 400), false), "set-geometry sets the frame");
    let reply = ipc_request(&comp, "window/set-geometry", json!({"id": 1, "x": 0, "y": 0, "width": 8, "height": 32}));
    assert!(reply["error"].is_string(), "a geometry with no room for the client is refused: {reply}");
}

#[test]
fn a_client_side_window_keeps_the_stage_1_sizes_and_positions() {
    // GTK4 apps (the Lister) ask for client side decorations: nothing changes for them.
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _panel = map_panel(&mut c);
    let w = c.map_toplevel_decorated((400, 300), WindowDecorations::RequestClient);
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 40, 400, 300), false), "stage 1 cascade position and size");
    w.xdg().set_maximized();
    assert!(c.wait_configure(&w, (1920, 1040), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 40, 1920, 1040), true));
    let reply = ipc_request(&comp, "window/set-geometry", json!({"id": 1, "x": 100, "y": 100, "width": 500, "height": 400}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(c.wait_configure(&w, (500, 400), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((100, 100, 500, 400), false));
}

#[test]
fn a_maximized_window_that_turns_server_side_fits_its_frame_in_the_area() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel_decorated((400, 300), WindowDecorations::RequestClient);
    w.xdg().set_maximized();
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    w.request_server_side(true);
    let inner = (1920 - 2 * BORDER, 1080 - TITLE - 2 * BORDER);
    assert!(c.wait_configure(&w, inner, Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    assert!(c.server_side(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 0, 1920, 1080), true));
    w.request_server_side(false);
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    assert!(!c.server_side(&w));
}

#[test]
fn a_maximized_decorated_window_dragged_away_keeps_the_pointer_on_its_frame() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = map_decorated(&mut c);
    w.xdg().set_maximized();
    assert!(c.wait_configure(&w, (1920 - 2 * BORDER, 1080 - TITLE - 2 * BORDER), Duration::from_secs(2)));
    c.roundtrip();
    alt_drag(&comp, (960, 540), (1000, 560));
    assert!(c.wait_configure(&w, (400, 300), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    // The frame is 408x332: 960 - 960 * 408 / 1920 = 756, 540 - 540 * 332 / 1080 = 374, then +40, +20.
    assert_eq!(window_rect(&comp, 1), ((796, 394, 408, 332), false));
}

// Server side decorations: the pointer on the frame (title bar buttons,
// title, borders). A decorated 400x300 window cascades with its frame at
// (0, 0), 408x332: the title bar is (4, 4) 400x24, the buttons of the
// default layout "close,iconify,max:" are 16x16 at x 8, 26 and 44, y 8.

/// A point on the close button of a decorated window with its frame at (0, 0).
const CLOSE_AT: (i64, i64) = (16, 16);

/// A point on the iconify button.
const ICONIFY_AT: (i64, i64) = (34, 16);

/// A point on the maximize button.
const MAXIMIZE_AT: (i64, i64) = (52, 16);

/// A point on the title, right of the buttons.
const TITLE_AT: (i64, i64) = (250, 16);

/// Presses and releases `name` at `at`.
fn click_at(comp: &Compositor, at: (i64, i64), name: &str) {
    pointer_to(comp, at.0, at.1);
    button(comp, name, "press");
    button(comp, name, "release");
}

/// Maps a decorated 400x300 window and waits until it has the keyboard.
fn decorated_focused(c: &mut TestClient) -> common::TestWindow {
    let w = map_decorated(c);
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    c.roundtrip();
    w
}

#[test]
fn a_click_on_the_close_button_asks_the_client_to_close() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = decorated_focused(&mut c);
    click_at(&comp, CLOSE_AT, "left");
    assert!(c.wait_close_request(&w, Duration::from_secs(2)), "xdg_toplevel.close after the click");
    assert!(c.pointer_presses().is_empty(), "the client never sees a click on its frame");
}

#[test]
fn a_press_on_the_close_button_released_elsewhere_does_nothing() {
    let mut comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = decorated_focused(&mut c);
    pointer_to(&comp, CLOSE_AT.0, CLOSE_AT.1);
    button(&comp, "left", "press");
    pointer_to(&comp, TITLE_AT.0, TITLE_AT.1);
    button(&comp, "left", "release");
    assert!(!c.wait_close_request(&w, Duration::from_millis(300)), "no close: released off the button");
    assert!(comp.is_running());
}

#[test]
fn the_iconify_and_maximize_buttons_minimize_and_toggle_maximize() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = decorated_focused(&mut c);
    click_at(&comp, MAXIMIZE_AT, "left");
    assert!(c.wait_configure(&w, (1920 - 2 * BORDER, 1080 - TITLE - 2 * BORDER), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 0, 1920, 1080), true));
    // Maximized, the frame is still at (0, 0): the same button restores.
    click_at(&comp, MAXIMIZE_AT, "left");
    assert!(c.wait_configure(&w, (400, 300), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert!(!window_rect(&comp, 1).1, "restored");
    let ((x, y, _, _), _) = window_rect(&comp, 1);
    click_at(&comp, (x + ICONIFY_AT.0, y + ICONIFY_AT.1), "left");
    assert_eq!(minimized_flags(&comp), vec![true]);
}

#[test]
fn a_double_click_on_the_title_toggles_maximize_and_a_single_click_does_not() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = decorated_focused(&mut c);
    click_at(&comp, TITLE_AT, "left");
    click_at(&comp, TITLE_AT, "left");
    assert!(c.wait_configure(&w, (1920 - 2 * BORDER, 1080 - TITLE - 2 * BORDER), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 0, 1920, 1080), true), "maximized in windows/list");
    // A single click (no drag) on the title of the maximized window leaves it maximized.
    std::thread::sleep(Duration::from_millis(600));
    click_at(&comp, TITLE_AT, "left");
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 0, 1920, 1080), true), "still maximized after a single click");
    assert!(c.pointer_presses().is_empty());
}

#[test]
fn a_right_press_on_the_title_opens_the_window_menu() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = decorated_focused(&mut c);
    click_at(&comp, TITLE_AT, "right");
    for name in ["Down", "Return"] {
        key(&comp, name);
    }
    assert_eq!(minimized_flags(&comp), vec![true], "Down, Return chose Minimize");
    c.roundtrip();
    assert_eq!(c.keys_received(), 0, "the menu took the keys");
}

#[test]
fn a_right_press_on_a_border_opens_the_window_menu_at_the_pointer() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let _w = decorated_focused(&mut c);
    click_at(&comp, (300, 330), "right");
    assert!(comp.wait_log("window menu opened on window 1 at (300, 330)", Duration::from_secs(2)));
}

#[test]
fn a_middle_press_on_the_title_lowers_the_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = map_decorated(&mut c);
    let b = map_decorated(&mut c);
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    assert_eq!(stack_ids(&comp), vec![1, 2]);
    // B's frame cascades at (30, 30): its title is at y 34..58.
    click_at(&comp, (300, 45), "middle");
    assert_eq!(stack_ids(&comp), vec![2, 1], "B lowered");
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)), "the new top window has the keyboard");
    assert!(c.pointer_presses().is_empty(), "A under B's title saw no click");
}

#[test]
fn a_click_on_the_title_of_an_inactive_window_raises_and_focuses_it() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = map_decorated(&mut c);
    let b = map_decorated(&mut c);
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    // A's title above B's frame (B starts at y 30).
    click_at(&comp, (100, 16), "left");
    assert!(c.wait_keyboard_focus(&a, Duration::from_secs(2)));
    assert_eq!(stack_ids(&comp), vec![2, 1], "A raised");
    assert!(c.pointer_presses().is_empty());
}

#[test]
fn a_left_drag_on_the_title_moves_the_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = decorated_focused(&mut c);
    pointer_to(&comp, TITLE_AT.0, TITLE_AT.1);
    button(&comp, "left", "press");
    pointer_to(&comp, TITLE_AT.0 + 50, TITLE_AT.1 + 50);
    pointer_to(&comp, TITLE_AT.0 + 100, TITLE_AT.1 + 100);
    button(&comp, "left", "release");
    assert_eq!(window_rect(&comp, 1), ((100, 100, 408, 332), false));
    assert!(c.pointer_presses().is_empty());
}

#[test]
fn a_title_drag_does_not_count_toward_a_double_click() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = decorated_focused(&mut c);
    pointer_to(&comp, TITLE_AT.0, TITLE_AT.1);
    button(&comp, "left", "press");
    pointer_to(&comp, TITLE_AT.0 + 20, TITLE_AT.1 + 20);
    button(&comp, "left", "release");
    assert_eq!(window_rect(&comp, 1), ((20, 20, 408, 332), false), "dragged by 20 px");
    // Grabbed again at once (well within DOUBLE_CLICK_MS) to adjust it.
    click_at(&comp, (TITLE_AT.0 + 20, TITLE_AT.1 + 20), "left");
    let maximized = (1920 - 2 * BORDER, 1080 - TITLE - 2 * BORDER);
    assert!(!c.wait_configure(&w, maximized, Duration::from_millis(300)), "a drag then a press is no double click");
    assert_eq!(window_rect(&comp, 1), ((20, 20, 408, 332), false));
}

#[test]
fn a_press_elsewhere_between_two_title_clicks_is_no_double_click() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = decorated_focused(&mut c);
    let maximized = (1920 - 2 * BORDER, 1080 - TITLE - 2 * BORDER);
    click_at(&comp, TITLE_AT, "left");
    click_at(&comp, (104, 78), "left"); // the client area of the same window
    click_at(&comp, TITLE_AT, "left");
    assert!(!c.wait_configure(&w, maximized, Duration::from_millis(300)), "a client click in between: no double click");
    assert!(!window_rect(&comp, 1).1);
    // A right press on the title (the window menu, closed with Escape) in between does not count either.
    std::thread::sleep(Duration::from_millis(600));
    click_at(&comp, TITLE_AT, "left");
    click_at(&comp, TITLE_AT, "right");
    key(&comp, "Escape");
    click_at(&comp, TITLE_AT, "left");
    assert!(!c.wait_configure(&w, maximized, Duration::from_millis(300)), "a right press in between: no double click");
    assert!(!window_rect(&comp, 1).1);
}

#[test]
fn a_title_button_held_while_the_window_menu_opens_is_disarmed() {
    let mut comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let w = decorated_focused(&mut c);
    // Left held on Close, the menu opened by a right press on the title.
    pointer_to(&comp, CLOSE_AT.0, CLOSE_AT.1);
    button(&comp, "left", "press");
    pointer_to(&comp, TITLE_AT.0, TITLE_AT.1);
    click_at(&comp, TITLE_AT, "right");
    pointer_to(&comp, CLOSE_AT.0, CLOSE_AT.1);
    button(&comp, "left", "release");
    assert!(!c.wait_close_request(&w, Duration::from_millis(300)), "no close while the menu is open (right press)");
    assert!(comp.wait_log("disarmed", Duration::from_secs(2)));
    key(&comp, "Escape");
    // Left held on Close, the menu opened by Alt+space.
    button(&comp, "left", "press");
    assert!(comp.wait_log("title button Close of window 1 pressed", Duration::from_secs(2)));
    key(&comp, "Alt+space");
    button(&comp, "left", "release");
    assert!(!c.wait_close_request(&w, Duration::from_millis(300)), "no close while the menu is open (Alt+space)");
    assert_eq!(comp.log_count("disarmed"), 2, "the Alt+space menu disarmed the held Close too");
    key(&comp, "Escape");
    assert!(comp.is_running());
}

#[test]
fn a_title_button_held_while_the_switcher_opens_is_disarmed() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let a = map_decorated(&mut c);
    let b = map_decorated(&mut c);
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    // B's frame cascades at (30, 30): its close button is at (46, 46).
    pointer_to(&comp, 30 + CLOSE_AT.0, 30 + CLOSE_AT.1);
    button(&comp, "left", "press");
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    button(&comp, "left", "release");
    assert!(!c.wait_close_request(&b, Duration::from_millis(300)), "no close while the switcher is open");
    key_state(&comp, "Alt_L", "release");
    assert!(!c.wait_close_request(&a, Duration::from_millis(300)));
}

#[test]
fn a_left_drag_on_the_right_border_resizes_the_window() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = decorated_focused(&mut c);
    pointer_to(&comp, 406, 150);
    button(&comp, "left", "press");
    pointer_to(&comp, 456, 150);
    pointer_to(&comp, 506, 150);
    button(&comp, "left", "release");
    assert!(c.wait_configure(&w, (500, 300), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    assert!(c.pointer_presses().is_empty());
}

#[test]
fn a_click_in_the_client_area_still_reaches_the_client() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = decorated_focused(&mut c);
    click_at(&comp, (104, 78), "left");
    c.roundtrip();
    let presses = c.pointer_presses();
    assert_eq!(presses.len(), 1, "{presses:?}");
    assert_eq!(presses[0].0, w.wl_surface().clone());
    assert_eq!((presses[0].1.round() as i64, presses[0].2.round() as i64), (100, 50), "surface local");
}

#[test]
fn the_title_layout_of_a_reload_moves_the_buttons() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = decorated_focused(&mut c);
    comp.write_config("compositor.json", r#"{"title_layout": ":close"}"#);
    let reply = ipc_request(&comp, "reload", json!({}));
    assert_eq!(reply["errors"], json!([]), "{reply}");
    click_at(&comp, CLOSE_AT, "left");
    assert!(!c.wait_close_request(&w, Duration::from_millis(300)), "no button on the left any more");
    // The bar ends at x 404: close is 16 px wide, 4 px before the end.
    click_at(&comp, (392, 16), "left");
    assert!(c.wait_close_request(&w, Duration::from_secs(2)), "close on the right");
    comp.write_config("compositor.json", r#"{"title_layout": "close,shade:"}"#);
    let reply = ipc_request(&comp, "reload", json!({}));
    let errors = reply["errors"].as_array().expect("errors");
    assert!(errors.iter().any(|e| e.as_str().is_some_and(|e| e.contains("shade"))), "{reply}");
}

#[test]
fn a_window_that_turns_server_side_under_a_panel_keeps_its_title_in_the_area() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _panel = map_panel(&mut c);
    let w = c.map_toplevel_decorated((400, 300), WindowDecorations::RequestClient);
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 40, 400, 300), false));
    w.request_server_side(true);
    c.roundtrip();
    assert!(c.server_side(&w));
    let ((x, y, width, height), _) = window_rect(&comp, 1);
    assert_eq!((x, y, width, height), (-BORDER as i64, 40, 408, 332), "the frame top is the top of the usable area");
}

/// Pixel the headless backend fills every capture with (B, G, R, X), as
/// `HEADLESS_CAPTURE_PIXEL` of the binary.
const HEADLESS_CAPTURE_PIXEL: [u8; 4] = [0x20, 0x20, 0x20, 0xff];

/// `wl_shm` format code of Xrgb8888.
const XRGB8888: u32 = 1;

#[test]
fn a_screencopy_client_captures_the_whole_output() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    assert_eq!(c.screencopy_version(), 3);
    let (events, pixels) = c.capture(None);
    assert_eq!(events.buffer, Some((XRGB8888, 1920, 1080, 7680)), "{events:?}");
    assert!(events.buffer_done && !events.linux_dmabuf, "{events:?}");
    assert!(events.ready && !events.failed, "{events:?}");
    assert_eq!(events.flags, Some(0), "{events:?}");
    let pixels = pixels.expect("pixels on ready");
    assert_eq!(pixels.len(), 1920 * 1080 * 4);
    assert_eq!(pixels[..4], HEADLESS_CAPTURE_PIXEL);
    assert_eq!(pixels[pixels.len() - 4..], HEADLESS_CAPTURE_PIXEL, "the last pixel is written too");
}

#[test]
fn a_screencopy_with_damage_reports_the_whole_buffer() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let mut capture = c.capture_frame(None);
    let pixels = c.capture_copy(&mut capture, (1920, 1080), wayland_client::protocol::wl_shm::Format::Xrgb8888, true);
    let events = c.capture_events(&capture);
    assert!(pixels.is_some(), "{events:?}");
    assert_eq!(events.damage, Some((0, 0, 1920, 1080)), "{events:?}");
}

#[test]
fn a_screencopy_region_gives_a_buffer_of_the_region() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let (events, pixels) = c.capture(Some(Rect { x: 10, y: 10, w: 100, h: 50 }));
    assert_eq!(events.buffer, Some((XRGB8888, 100, 50, 400)), "{events:?}");
    assert!(events.ready, "{events:?}");
    let pixels = pixels.expect("pixels on ready");
    assert_eq!(pixels.len(), 100 * 50 * 4);
    assert_eq!(pixels[..4], HEADLESS_CAPTURE_PIXEL);
    // A region across the bottom right corner is clipped to the output.
    let (events, _) = c.capture(Some(Rect { x: 1900, y: 1060, w: 100, h: 50 }));
    assert_eq!(events.buffer, Some((XRGB8888, 20, 20, 80)), "{events:?}");
    assert!(events.ready, "{events:?}");
    // A region outside the output is empty: failed.
    let (events, pixels) = c.capture(Some(Rect { x: 2000, y: 2000, w: 10, h: 10 }));
    assert!(events.failed && pixels.is_none(), "{events:?}");
}

#[test]
fn a_screencopy_with_a_wrong_buffer_fails_and_the_next_capture_works() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let mut capture = c.capture_frame(None);
    assert!(c.capture_copy(&mut capture, (100, 100), Format::Xrgb8888, false).is_none());
    assert!(c.capture_events(&capture).failed);
    c.capture_destroy(capture);
    let mut capture = c.capture_frame(None);
    assert!(c.capture_copy(&mut capture, (1920, 1080), Format::Argb8888, false).is_none(), "wrong format");
    assert!(c.capture_events(&capture).failed);
    c.capture_destroy(capture);
    let (events, pixels) = c.capture(None);
    assert!(events.ready, "{events:?}");
    assert_eq!(pixels.expect("pixels")[..4], HEADLESS_CAPTURE_PIXEL);
    c.roundtrip(); // the client is still connected: no protocol error
}

#[test]
fn a_screencopy_client_that_dies_after_copy_leaves_the_compositor_running() {
    use wayland_client::protocol::wl_shm::Format;
    let mut comp = Compositor::start();
    let mut a = TestClient::new(&comp);
    let mut capture = a.capture_frame(None);
    a.capture_send_copy(&mut capture, (1920, 1080), Format::Xrgb8888, false);
    drop(capture);
    drop(a); // socket closed with the frame pending
    let mut b = TestClient::new(&comp);
    // A frame destroyed right after copy is dropped from the queue too.
    let mut capture = b.capture_frame(None);
    b.capture_send_copy(&mut capture, (1920, 1080), Format::Xrgb8888, false);
    b.capture_destroy(capture);
    let (events, pixels) = b.capture(None);
    assert!(events.ready, "{events:?}");
    assert_eq!(pixels.expect("pixels")[..4], HEADLESS_CAPTURE_PIXEL);
    assert!(comp.is_running());
}

/// IPC `debug/screencopy`: sets the hold of the capture servicing when
/// `hold` is given; returns the copies waiting in the queue.
fn screencopy_pending(comp: &Compositor, hold: Option<bool>) -> u64 {
    let data = match hold {
        Some(h) => json!({"hold": h}),
        None => json!({}),
    };
    let reply = ipc_request(comp, "debug/screencopy", data);
    assert_eq!(reply["ok"], true, "debug/screencopy refused: {reply}");
    reply["pending"].as_u64().expect("pending")
}

/// Polls `screencopy_pending` until it is `want` or 2 s pass; the last value.
fn wait_screencopy_pending(comp: &Compositor, want: u64) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let pending = screencopy_pending(comp, None);
        if pending == want || Instant::now() >= deadline { return pending; }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_screencopy_whose_buffer_is_destroyed_before_the_copy_fails_with_a_log_line() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    assert_eq!(screencopy_pending(&comp, Some(true)), 0);
    let mut capture = c.capture_frame(None);
    c.capture_send_copy(&mut capture, (1920, 1080), Format::Xrgb8888, false);
    c.roundtrip();
    assert_eq!(screencopy_pending(&comp, None), 1, "the copy waits in the held queue");
    c.capture_drop_buffer(&mut capture);
    c.roundtrip();
    assert_eq!(screencopy_pending(&comp, Some(false)), 1);
    let events = c.capture_wait(&capture);
    assert!(events.failed && !events.ready, "{events:?}");
    assert!(comp.wait_log("its buffer was destroyed before the copy", Duration::from_secs(2)), "err_log line expected");
    assert_eq!(wait_screencopy_pending(&comp, 0), 0);
    c.capture_destroy(capture);
    let (events, pixels) = c.capture(None);
    assert!(events.ready, "{events:?}");
    assert_eq!(pixels.expect("pixels")[..4], HEADLESS_CAPTURE_PIXEL);
}

#[test]
fn a_screencopy_client_that_never_copies_and_disconnects_leaves_the_next_capture_working() {
    let mut comp = Compositor::start();
    let mut a = TestClient::new(&comp);
    let capture = a.capture_frame(None);
    assert!(a.capture_events(&capture).buffer_done);
    drop(capture);
    drop(a); // never called copy, socket closed with the frame alive
    assert_eq!(wait_screencopy_pending(&comp, 0), 0);
    let mut b = TestClient::new(&comp);
    let (events, pixels) = b.capture(None);
    assert!(events.ready, "{events:?}");
    assert_eq!(pixels.expect("pixels")[..4], HEADLESS_CAPTURE_PIXEL);
    assert!(comp.is_running());
}

#[test]
fn a_pending_screencopy_leaves_the_queue_when_its_frame_or_client_goes() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start();
    assert_eq!(screencopy_pending(&comp, Some(true)), 0);
    // Client death with a copy queued.
    let mut a = TestClient::new(&comp);
    let mut capture = a.capture_frame(None);
    a.capture_send_copy(&mut capture, (1920, 1080), Format::Xrgb8888, false);
    a.roundtrip();
    assert_eq!(screencopy_pending(&comp, None), 1);
    drop(capture);
    drop(a);
    assert_eq!(wait_screencopy_pending(&comp, 0), 0, "a dead client's frame leaves the queue");
    // Frame destroyed with a copy queued, client alive.
    let mut b = TestClient::new(&comp);
    let mut capture = b.capture_frame(None);
    b.capture_send_copy(&mut capture, (1920, 1080), Format::Xrgb8888, false);
    b.roundtrip();
    assert_eq!(screencopy_pending(&comp, None), 1);
    b.capture_destroy(capture);
    b.roundtrip();
    assert_eq!(screencopy_pending(&comp, None), 0, "a destroyed frame leaves the queue");
    assert_eq!(screencopy_pending(&comp, Some(false)), 0);
    let (events, _) = b.capture(None);
    assert!(events.ready, "{events:?}");
}

#[test]
fn a_screencopy_during_a_paused_session_is_answered_after_the_resume() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    session(&comp, false);
    let mut capture = c.capture_frame(None);
    c.capture_send_copy(&mut capture, (1920, 1080), Format::Xrgb8888, false);
    // Neither ready nor failed while the session is paused: the copy is held.
    let until = Instant::now() + Duration::from_millis(300);
    while Instant::now() < until {
        c.roundtrip();
        let events = c.capture_events(&capture);
        assert!(!events.ready && !events.failed, "answered while paused: {events:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(screencopy_pending(&comp, None), 1, "the copy waits in the queue while paused");
    let resumed = Instant::now();
    session(&comp, true);
    let events = c.capture_wait(&capture);
    assert!(events.ready && !events.failed, "{events:?}");
    assert!(resumed.elapsed() < Duration::from_secs(2), "ready {:?} after the resume", resumed.elapsed());
    assert_eq!(screencopy_pending(&comp, None), 0);
    c.capture_destroy(capture);
    let (events, pixels) = c.capture(None);
    assert!(events.ready, "{events:?}");
    assert_eq!(pixels.expect("pixels")[..4], HEADLESS_CAPTURE_PIXEL);
    assert!(comp.wait_log("captures paused: 0 held", Duration::from_secs(2)), "pause log line expected");
    assert!(comp.wait_log("captures resumed: 1 held", Duration::from_secs(2)), "resume log line expected");
}

#[test]
fn a_screencopy_client_that_dies_during_a_paused_session_leaves_the_queue() {
    use wayland_client::protocol::wl_shm::Format;
    let mut comp = Compositor::start();
    session(&comp, false);
    let mut a = TestClient::new(&comp);
    let mut capture = a.capture_frame(None);
    a.capture_send_copy(&mut capture, (1920, 1080), Format::Xrgb8888, false);
    a.roundtrip();
    assert_eq!(screencopy_pending(&comp, None), 1, "the copy is held while paused");
    drop(capture);
    drop(a);
    assert_eq!(wait_screencopy_pending(&comp, 0), 0, "a dead client's held frame leaves the queue");
    session(&comp, true);
    let mut b = TestClient::new(&comp);
    let (events, _) = b.capture(None);
    assert!(events.ready, "{events:?}");
    assert!(comp.is_running());
}

/// Mime type of the clipboard, primary selection and drag and drop tests.
const TEXT_MIME: &str = "text/plain;charset=utf-8";

/// Text of the clipboard, primary selection and drag and drop tests.
const TEXT: &str = "hello stage3";

/// How long a selection or drag and drop test waits for each step.
const SELECTION_TIMEOUT: Duration = Duration::from_secs(2);

/// Moves window `id` to `(x, y)` with the size 400x300 (`window/set-geometry`).
fn place_400x300(comp: &Compositor, id: u64, x: i64, y: i64) {
    let reply = ipc_request(comp, "window/set-geometry", json!({"id": id, "x": x, "y": y, "width": 400, "height": 300}));
    assert_eq!(reply["ok"], true, "{reply}");
}

#[test]
fn the_clipboard_goes_to_the_client_that_takes_the_keyboard() {
    let comp = Compositor::start();
    let mut a = TestClient::new(&comp);
    let wa = a.map_toplevel((400, 300));
    assert!(a.wait_keyboard_focus(&wa, SELECTION_TIMEOUT));
    let mut b = TestClient::new(&comp);
    a.set_clipboard(TEXT_MIME, TEXT);
    b.roundtrip();
    assert_eq!(b.clipboard_events(), 0, "a client without the keyboard gets no selection");
    let wb = b.map_toplevel((400, 300));
    assert!(b.wait_keyboard_focus(&wb, SELECTION_TIMEOUT));
    assert!(b.wait_clipboard_offer(TEXT_MIME, SELECTION_TIMEOUT), "the focused client gets the clipboard offer");
    let fd = b.receive_clipboard(TEXT_MIME);
    a.roundtrip(); // the source client writes into the pipe, the compositor never reads it
    assert_eq!(common::read_pipe(fd, SELECTION_TIMEOUT), Ok(TEXT.as_bytes().to_vec()));
}

#[test]
fn the_viewporter_global_is_advertised() {
    let comp = Compositor::start();
    let a = TestClient::new(&comp);
    assert!(a.has_global("wp_viewporter"), "wp_viewporter is advertised");
}

#[test]
fn a_surface_gets_the_preferred_scale_of_its_output() {
    let comp = Compositor::start();
    let mut a = TestClient::new(&comp);
    assert!(a.has_global("wp_fractional_scale_manager_v1"), "wp_fractional_scale_manager_v1 is advertised");
    let wa = a.map_toplevel((400, 300));
    assert_eq!(a.preferred_scale(&wa), Some(120), "scale 1 is 120 / 120");
}

#[test]
fn the_primary_selection_goes_to_the_client_that_takes_the_keyboard() {
    let comp = Compositor::start();
    let mut a = TestClient::new(&comp);
    assert!(a.has_primary_selection(), "zwp_primary_selection_device_manager_v1 is advertised");
    let wa = a.map_toplevel((400, 300));
    assert!(a.wait_keyboard_focus(&wa, SELECTION_TIMEOUT));
    let mut b = TestClient::new(&comp);
    a.set_primary(TEXT_MIME, TEXT);
    b.roundtrip();
    assert_eq!(b.primary_events(), 0, "a client without the keyboard gets no primary selection");
    let wb = b.map_toplevel((400, 300));
    assert!(b.wait_keyboard_focus(&wb, SELECTION_TIMEOUT));
    assert!(b.wait_primary_offer(TEXT_MIME, SELECTION_TIMEOUT), "the focused client gets the primary offer");
    let fd = b.receive_primary(TEXT_MIME);
    a.roundtrip();
    assert_eq!(common::read_pipe(fd, SELECTION_TIMEOUT), Ok(TEXT.as_bytes().to_vec()));
}

#[test]
fn a_keyboard_layer_gets_the_clipboard_offer() {
    let comp = Compositor::start();
    let mut a = TestClient::new(&comp);
    let wa = a.map_toplevel((400, 300));
    assert!(a.wait_keyboard_focus(&wa, SELECTION_TIMEOUT));
    a.set_clipboard(TEXT_MIME, TEXT);
    let mut run = TestClient::new(&comp);
    let layer = run.map_layer(Layer::Overlay, Anchor::empty(), (600, 80), 0, KeyboardInteractivity::Exclusive);
    assert!(run.wait_keyboard_focus(&layer, SELECTION_TIMEOUT));
    assert!(run.wait_clipboard_offer(TEXT_MIME, SELECTION_TIMEOUT), "a layer with the keyboard gets the clipboard offer");
}

#[test]
fn a_dead_clipboard_source_leaves_no_offer_that_hangs() {
    let comp = Compositor::start();
    let mut b = TestClient::new(&comp);
    let _wb = b.map_toplevel((400, 300));
    let mut a = TestClient::new(&comp);
    let wa = a.map_toplevel((400, 300));
    assert!(a.wait_keyboard_focus(&wa, SELECTION_TIMEOUT));
    a.set_clipboard(TEXT_MIME, TEXT);
    let wb2 = b.map_toplevel((400, 300)); // B takes the keyboard and the offer
    assert!(b.wait_keyboard_focus(&wb2, SELECTION_TIMEOUT));
    assert!(b.wait_clipboard_offer(TEXT_MIME, SELECTION_TIMEOUT));
    drop(wa);
    drop(a); // killed with its source still set
    let fd = b.receive_clipboard(TEXT_MIME);
    assert_eq!(common::read_pipe(fd, SELECTION_TIMEOUT), Ok(Vec::new()), "a stale offer reads end of file at once");
    // Focus away to another client and back: B sees the clipboard cleared.
    let mut c = TestClient::new(&comp);
    let wc = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&wc, SELECTION_TIMEOUT));
    let before = b.clipboard_events();
    drop(wc);
    drop(c);
    assert!(b.wait_keyboard_focus(&wb2, SELECTION_TIMEOUT));
    assert!(b.wait_clipboard_cleared(before, SELECTION_TIMEOUT), "no stale clipboard offer after the source died");
}

#[test]
fn a_dead_primary_source_leaves_no_offer_that_hangs() {
    let comp = Compositor::start();
    let mut b = TestClient::new(&comp);
    assert!(b.has_primary_selection());
    let _wb = b.map_toplevel((400, 300));
    let mut a = TestClient::new(&comp);
    let wa = a.map_toplevel((400, 300));
    assert!(a.wait_keyboard_focus(&wa, SELECTION_TIMEOUT));
    a.set_primary(TEXT_MIME, TEXT);
    let wb2 = b.map_toplevel((400, 300));
    assert!(b.wait_keyboard_focus(&wb2, SELECTION_TIMEOUT));
    assert!(b.wait_primary_offer(TEXT_MIME, SELECTION_TIMEOUT));
    drop(wa);
    drop(a);
    let fd = b.receive_primary(TEXT_MIME);
    assert_eq!(common::read_pipe(fd, SELECTION_TIMEOUT), Ok(Vec::new()), "a stale offer reads end of file at once");
}

/// Two clients with a 400x300 window each, A at (0, 0) and B at (800, 0);
/// the left button pressed on A (its client got the press and its serial).
fn drag_setup(comp: &Compositor) -> (TestClient, common::TestWindow, TestClient, common::TestWindow) {
    let mut a = TestClient::new(comp);
    let wa = a.map_toplevel((400, 300));
    let mut b = TestClient::new(comp);
    let wb = b.map_toplevel((400, 300));
    place_400x300(comp, 1, 0, 0);
    place_400x300(comp, 2, 800, 0);
    a.roundtrip();
    b.roundtrip();
    pointer_to(comp, 200, 150);
    button(comp, "left", "press");
    a.roundtrip();
    assert_eq!(a.pointer_presses().len(), 1, "the press reaches the source client");
    (a, wa, b, wb)
}

#[test]
fn a_drag_from_one_client_drops_its_data_on_another() {
    let comp = Compositor::start();
    let (mut a, wa, mut b, _wb) = drag_setup(&comp);
    let icon = a.start_drag(&wa, TEXT_MIME, TEXT);
    pointer_to(&comp, 1000, 150);
    assert!(b.wait_dnd_event("enter", SELECTION_TIMEOUT), "the target gets enter: {:?}", b.dnd_events());
    b.dnd_accept(TEXT_MIME);
    assert!(a.wait_frame(&icon, SELECTION_TIMEOUT), "the drag icon gets frame callbacks while it is shown");
    button(&comp, "left", "release");
    assert!(b.wait_dnd_event("drop", SELECTION_TIMEOUT), "the target gets drop: {:?}", b.dnd_events());
    let fd = b.receive_dnd(TEXT_MIME);
    a.roundtrip();
    assert_eq!(common::read_pipe(fd, SELECTION_TIMEOUT), Ok(TEXT.as_bytes().to_vec()));
    b.dnd_finish();
    assert!(a.wait_source_event("dnd_finished", SELECTION_TIMEOUT), "{:?}", a.source_events());
    assert!(!a.source_events().contains(&"cancelled"));
}

#[test]
fn a_drag_whose_source_client_dies_sends_leave_to_the_target() {
    // Smithay 0.7.0 limit, accepted: the killed client's origin surface is
    // dead, so the next pointer event (the motion of `cancel_dead_drag` in
    // `refresh`) makes `PointerInner::with_grab` discard the grab through
    // `DnDGrab::drop`, which sends `drop` to a target that accepted, then
    // `leave`. The receive reads end of file at once (the compositor never
    // holds or reads the pipe).
    let mut comp = Compositor::start();
    let (mut a, wa, mut b, wb) = drag_setup(&comp);
    let icon = a.start_drag(&wa, TEXT_MIME, TEXT);
    pointer_to(&comp, 1000, 150);
    assert!(b.wait_dnd_event("enter", SELECTION_TIMEOUT), "{:?}", b.dnd_events());
    b.dnd_accept(TEXT_MIME);
    drop(icon);
    drop(wa);
    drop(a); // killed mid-drag, the button still held
    assert!(b.wait_dnd_event("leave", SELECTION_TIMEOUT), "the target gets leave: {:?}", b.dnd_events());
    b.roundtrip();
    let events = b.dnd_events();
    assert!(events.ends_with(&["drop", "leave"]), "the drag ends with drop then leave, leave last: {events:?}");
    assert_eq!(events.iter().filter(|e| **e == "drop").count(), 1, "{events:?}");
    assert!(comp.is_running());
    let fd = b.receive_dnd(TEXT_MIME);
    assert_eq!(common::read_pipe(fd, SELECTION_TIMEOUT), Ok(Vec::new()), "the dead source's offer reads end of file at once");
    button(&comp, "left", "release");
    b.roundtrip();
    // The pointer is free again: a click on B reaches B.
    pointer_to(&comp, 1000, 160);
    button(&comp, "left", "press");
    button(&comp, "left", "release");
    b.roundtrip();
    assert!(b.pointer_presses().iter().any(|p| &p.0 == wb.wl_surface()), "the click after the drag reaches B");
    assert!(comp_alive(&comp));
}

#[test]
fn a_drag_whose_source_client_dies_before_an_accept_gets_no_drop() {
    let mut comp = Compositor::start();
    let (mut a, wa, mut b, _wb) = drag_setup(&comp);
    let icon = a.start_drag(&wa, TEXT_MIME, TEXT);
    pointer_to(&comp, 1000, 150);
    assert!(b.wait_dnd_event("enter", SELECTION_TIMEOUT), "{:?}", b.dnd_events());
    drop(icon);
    drop(wa);
    drop(a);
    assert!(b.wait_dnd_event("leave", SELECTION_TIMEOUT), "the target gets leave: {:?}", b.dnd_events());
    button(&comp, "left", "release");
    b.roundtrip();
    assert!(!b.dnd_events().contains(&"drop"), "{:?}", b.dnd_events());
    assert!(comp.is_running());
}

#[test]
fn a_drag_whose_source_is_destroyed_is_cancelled_without_a_drop() {
    let comp = Compositor::start();
    let (mut a, wa, mut b, wb) = drag_setup(&comp);
    let _icon = a.start_drag(&wa, TEXT_MIME, TEXT);
    pointer_to(&comp, 1000, 150);
    assert!(b.wait_dnd_event("enter", SELECTION_TIMEOUT), "{:?}", b.dnd_events());
    b.dnd_accept(TEXT_MIME);
    a.destroy_data_sources(); // the client and its window stay
    assert!(b.wait_dnd_event("leave", SELECTION_TIMEOUT), "the target gets leave: {:?}", b.dnd_events());
    button(&comp, "left", "release");
    b.roundtrip();
    assert!(!b.dnd_events().contains(&"drop"), "a cancelled drag drops nothing: {:?}", b.dnd_events());
    pointer_to(&comp, 1000, 160);
    button(&comp, "left", "press");
    button(&comp, "left", "release");
    b.roundtrip();
    assert!(b.pointer_presses().iter().any(|p| &p.0 == wb.wl_surface()), "the click after the drag reaches B");
}

#[test]
fn a_drag_whose_origin_window_closes_ends_at_the_next_pointer_motion() {
    // Smithay 0.7 ends a pointer grab whose origin surface is dead on the
    // next pointer event; with no accept, the live source gets cancelled.
    let comp = Compositor::start();
    let (mut a, wa, mut b, _wb) = drag_setup(&comp);
    let _icon = a.start_drag(&wa, TEXT_MIME, TEXT);
    pointer_to(&comp, 1000, 150);
    assert!(b.wait_dnd_event("enter", SELECTION_TIMEOUT), "{:?}", b.dnd_events());
    drop(wa); // the origin window closes, its client stays
    a.roundtrip();
    pointer_to(&comp, 1010, 150);
    assert!(b.wait_dnd_event("leave", SELECTION_TIMEOUT), "the target gets leave: {:?}", b.dnd_events());
    assert!(a.wait_source_event("cancelled", SELECTION_TIMEOUT), "the live source gets cancelled: {:?}", a.source_events());
    button(&comp, "left", "release");
    b.roundtrip();
    assert!(!b.dnd_events().contains(&"drop"));
}

/// Pauses (`false`) or resumes (`true`) the session through `debug/session`,
/// the same handler the DRM backend runs on a VT switch.
fn session(comp: &Compositor, active: bool) {
    let reply = ipc_request(comp, "debug/session", json!({"active": active}));
    assert_eq!(reply["ok"], true, "debug/session {active} refused: {reply}");
}

#[test]
fn a_session_pause_releases_every_held_key_to_the_client() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    key_state(&comp, "Ctrl+Alt+a", "press");
    assert!(c.wait_keys(1, Duration::from_secs(2)), "the press of a reaches the client");
    assert_eq!(c.held_keys().len(), 3, "Ctrl, Alt and a are held: {:?}", c.held_keys());
    session(&comp, false);
    c.roundtrip();
    assert_eq!(c.held_keys(), Vec::<u32>::new(), "the pause released Ctrl, Alt and a");
    assert_eq!(c.keys_received(), 2, "press and release of a");
    assert_eq!(c.modifiers_depressed(), 0, "no modifier stays held for the client");
    session(&comp, true);
    key(&comp, "b");
    c.roundtrip();
    assert_eq!(c.keys_received(), 4, "after the resume a new key reaches the client");
    assert!(c.held_keys().is_empty());
}

#[test]
fn a_session_pause_closes_the_switcher_without_activating_a_window() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let _w = three_windows(&mut c);
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    session(&comp, false);
    assert!(comp.wait_log("window switcher closed: the session was paused", Duration::from_secs(2)));
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![3], "the release of Alt by the pause activates nothing");
    session(&comp, true);
    key_state(&comp, "Alt_L", "release"); // a stale release after the resume: harmless
    assert_eq!(active_ids(&comp), vec![3]);
    assert!(comp.wait_log("session resumed", Duration::from_secs(2)));
}

#[test]
fn ctrl_alt_f2_switches_vt_with_the_window_menu_open_and_the_menu_still_works() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    key(&comp, "Alt+space");
    key(&comp, "Ctrl+Alt+F2");
    assert!(comp.wait_log("VT switch to 2", Duration::from_secs(2)));
    for k in ["Down", "Return"] {
        key(&comp, k);
    }
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["minimized"], true, "the menu still runs Minimize");
    c.roundtrip();
    assert_eq!(c.keys_received(), 0, "neither F2 nor the menu keys reach the client");
}

#[test]
fn ctrl_alt_f_keys_are_not_taken_by_a_hub_hotkey() {
    let comp = Compositor::start_debug();
    let (mut hub, _) = ipc_hub(&comp, json!({"hotkeys": [{"key": "Ctrl+Alt+F3", "function": "terminal"}]}));
    key(&comp, "Ctrl+Alt+F3");
    assert!(comp.wait_log("VT switch to 3", Duration::from_secs(2)));
    assert!(!hub.wait_for_hotkey("terminal", Duration::from_millis(300)), "the VT switch wins over the hub");
}

#[test]
fn debug_session_is_refused_without_a_boolean() {
    let comp = Compositor::start();
    let reply = ipc_request(&comp, "debug/session", json!({"active": "no"}));
    assert!(reply["error"].is_string(), "{reply}");
}

/// Linux input code of the left button (`BTN_LEFT`), as the client sees it.
const BTN_LEFT_CODE: u32 = 0x110;

#[test]
fn a_session_pause_releases_a_held_button_to_the_client() {
    let mut comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    pointer_to(&comp, 200, 150);
    button(&comp, "left", "press");
    c.roundtrip();
    assert_eq!(c.held_buttons(), vec![BTN_LEFT_CODE], "the client got the press");
    session(&comp, false);
    c.roundtrip();
    assert!(c.held_buttons().is_empty(), "the pause released the left button");
    session(&comp, true);
    button(&comp, "left", "release"); // the stale release after the resume: harmless
    assert!(comp.is_running());
}

#[test]
fn a_session_pause_ends_a_popup_grab_with_popup_done() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    let menu = c.map_popup_grabbed(&w, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    c.roundtrip();
    assert!(!c.popup_done(&menu), "the menu is open before the pause");
    session(&comp, false);
    c.roundtrip();
    assert!(c.popup_done(&menu), "the pause dismissed the grabbed menu");
    assert_eq!(c.keyboard_focus(), Some(w.wl_surface().clone()), "the keyboard is back on the window");
}

#[test]
fn a_session_pause_ends_an_alt_move_grab() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    let (before, _) = window_rect(&comp, 1);
    pointer_to(&comp, before.0 + 200, before.1 + 150);
    key_state(&comp, "Alt_L", "press");
    button(&comp, "left", "press");
    pointer_to(&comp, before.0 + 260, before.1 + 190);
    let (moved, _) = window_rect(&comp, 1);
    assert_ne!((moved.0, moved.1), (before.0, before.1), "the Alt drag moves the window");
    session(&comp, false);
    session(&comp, true);
    pointer_to(&comp, before.0 + 500, before.1 + 400);
    let (after, _) = window_rect(&comp, 1);
    assert_eq!((after.0, after.1), (moved.0, moved.1), "the grab ended with the pause: the window no longer follows the pointer");
    c.roundtrip();
    assert!(c.held_buttons().is_empty(), "the client never saw the grab's button");
    assert_eq!(c.keys_received(), 0);
}

#[test]
fn a_session_pause_closes_the_window_menu() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    key(&comp, "Alt+space");
    session(&comp, false);
    assert!(comp.wait_log("window menu closed: the session was paused", Duration::from_secs(2)));
    session(&comp, true);
    key(&comp, "Return");
    c.roundtrip();
    assert_eq!(c.keys_received(), 2, "Return reaches the client: no menu took it");
    assert_eq!(ipc_request(&comp, "windows/list", json!({}))["windows"][0]["maximized"], false, "the menu ran nothing");
}

/// Two headless outputs side by side: 1920x1080 at the origin, 1280x1024 on its right.
const TWO_OUTPUTS: &str = "1920x1080+0+0,1280x1024+1920+0";

/// The reply of `debug/outputs` with `data` (refusals included).
fn debug_outputs(comp: &Compositor, data: serde_json::Value) -> serde_json::Value {
    ipc_request(comp, "debug/outputs", data)
}

/// `(x, y, width, height)` of the JSON rect `r`.
fn json_rect(r: &serde_json::Value) -> (i64, i64, i64, i64) {
    (r["x"].as_i64().expect("x"), r["y"].as_i64().expect("y"), r["width"].as_i64().expect("width"), r["height"].as_i64().expect("height"))
}

/// The output `name` of `debug/outputs`.
fn output_entry(comp: &Compositor, name: &str) -> serde_json::Value {
    let reply = debug_outputs(comp, json!({}));
    assert_eq!(reply["ok"], true, "{reply}");
    let outputs = reply["outputs"].as_array().expect("outputs array");
    outputs.iter().find(|o| o["name"] == name).cloned().unwrap_or_else(|| panic!("no output {name} in {reply}"))
}

/// The usable area of the output `name`.
fn usable_of(comp: &Compositor, name: &str) -> (i64, i64, i64, i64) {
    json_rect(&output_entry(comp, name)["usable"])
}

/// True when `rect` lies fully inside `area`.
fn inside(rect: (i64, i64, i64, i64), area: (i64, i64, i64, i64)) -> bool {
    rect.0 >= area.0 && rect.1 >= area.1 && rect.0 + rect.2 <= area.0 + area.2 && rect.1 + rect.3 <= area.1 + area.3
}

/// The whole first and second output of `TWO_OUTPUTS`.
const FIRST: (i64, i64, i64, i64) = (0, 0, 1920, 1080);
const SECOND: (i64, i64, i64, i64) = (1920, 0, 1280, 1024);

/// Maps a 400x300 window with the pointer on the second output, so it cascades there.
fn window_on_second(c: &mut TestClient, comp: &Compositor) -> common::TestWindow {
    pointer_to(comp, 2500, 500);
    let w = c.map_toplevel((400, 300));
    c.roundtrip();
    w
}

#[test]
fn two_outputs_are_side_by_side_and_the_first_is_primary() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let first = output_entry(&comp, "HEADLESS-1");
    let second = output_entry(&comp, "HEADLESS-2");
    assert_eq!((json_rect(&first["rect"]), first["primary"].as_bool()), (FIRST, Some(true)));
    assert_eq!((json_rect(&second["rect"]), second["primary"].as_bool()), (SECOND, Some(false)));
}

#[test]
fn a_window_maximized_on_the_second_output_fills_its_usable_area() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let panel = c.map_layer_on_output("HEADLESS-2", Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30);
    assert_eq!(c.layer_configure(&panel), (1280, 30));
    c.map_layer_on_output("HEADLESS-1", Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 40), 40);
    let w = window_on_second(&mut c, &comp);
    let (rect, _) = window_rect(&comp, 1);
    assert!(inside(rect, SECOND), "cascaded on the output under the pointer: {rect:?}");
    w.xdg().set_maximized();
    assert!(c.wait_configure(&w, (1280, 994), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((1920, 30, 1280, 994), true));
}

#[test]
fn a_panel_bound_to_the_first_output_reduces_only_its_usable_area() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let panel = c.map_layer_on_output("HEADLESS-1", Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30);
    assert_eq!(c.layer_configure(&panel), (1920, 30));
    assert_eq!(usable_of(&comp, "HEADLESS-1"), (0, 30, 1920, 1050));
    assert_eq!(usable_of(&comp, "HEADLESS-2"), SECOND);
}

#[test]
fn a_layer_with_no_output_goes_on_the_output_under_the_pointer() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    pointer_to(&comp, 2500, 500);
    let panel = c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    assert_eq!(c.layer_configure(&panel), (1280, 30));
    assert_eq!(usable_of(&comp, "HEADLESS-2"), (1920, 30, 1280, 994));
    assert_eq!(usable_of(&comp, "HEADLESS-1"), FIRST);
}

#[test]
fn a_snap_left_on_the_second_output_takes_its_left_half() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let w = window_on_second(&mut c, &comp);
    let ((x, y, _, _), _) = window_rect(&comp, 1);
    alt_drag(&comp, (x + 50, y + 50), (1922, 500));
    assert!(c.wait_configure(&w, (640, 1024), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((1920, 0, 640, 1024), false));
}

#[test]
fn a_drag_to_the_top_of_the_second_output_maximizes_the_window_there() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    alt_drag(&comp, (200, 150), (2500, 2));
    assert!(c.wait_configure(&w, (1280, 1024), Duration::from_secs(2)), "configure {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((1920, 0, 1280, 1024), true));
}

#[test]
fn removing_an_output_moves_its_windows_inside_a_remaining_output_and_closes_its_layers() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let panel = c.map_layer_on_output("HEADLESS-2", Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30);
    pointer_to(&comp, 100, 100);
    let _a = c.map_toplevel((400, 300));
    let max = window_on_second(&mut c, &comp);
    max.xdg().set_maximized();
    assert!(c.wait_configure(&max, (1280, 994), Duration::from_secs(2)));
    let b = window_on_second(&mut c, &comp);
    c.roundtrip();
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    assert_eq!(active_ids(&comp), vec![3]);
    let reply = debug_outputs(&comp, json!({"remove": "HEADLESS-2"}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["outputs"].as_array().map(Vec::len), Some(1), "{reply}");
    assert!(c.wait_configure(&max, (1920, 1080), Duration::from_secs(2)), "maximized again on the first output: {:?}", c.last_configure(&max));
    c.roundtrip();
    assert!(c.layer_closed(&panel), "the layer of the removed output gets closed");
    assert_eq!(window_rect(&comp, 2), (FIRST, true));
    let (rect, maximized) = window_rect(&comp, 3);
    assert!(inside(rect, FIRST) && !maximized, "fully inside the first output: {rect:?}");
    assert_eq!(rect.2, 400);
    assert_eq!(active_ids(&comp), vec![3], "the active window stays");
    assert_eq!(c.keyboard_focus(), Some(b.wl_surface().clone()));
    let pointer = &reply["pointer"];
    let p = (pointer["x"].as_f64().expect("x"), pointer["y"].as_f64().expect("y"));
    assert!(p.0 >= 0.0 && p.0 < 1920.0 && p.1 >= 0.0 && p.1 < 1080.0, "pointer moved onto the first output: {p:?}");
}

#[test]
fn removing_the_primary_output_makes_the_next_one_primary() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    pointer_to(&comp, 100, 100);
    let w = c.map_toplevel((400, 300));
    w.xdg().set_fullscreen(None);
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)));
    let reply = debug_outputs(&comp, json!({"remove": "HEADLESS-1"}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(c.wait_configure(&w, (1280, 1024), Duration::from_secs(2)), "fullscreen on the new output: {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(output_entry(&comp, "HEADLESS-2")["primary"], true);
    let ((x, y, _, _), _) = window_rect(&comp, 1);
    assert_eq!((x, y), (1920, 0));
}

#[test]
fn snapped_and_fullscreen_windows_of_a_removed_output_are_fitted_to_the_new_one() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let snapped = window_on_second(&mut c, &comp);
    let ((x, y, _, _), _) = window_rect(&comp, 1);
    alt_drag(&comp, (x + 50, y + 50), (1922, 500));
    assert!(c.wait_configure(&snapped, (640, 1024), Duration::from_secs(2)));
    let full = window_on_second(&mut c, &comp);
    full.xdg().set_fullscreen(None);
    assert!(c.wait_configure(&full, (1280, 1024), Duration::from_secs(2)), "fullscreen on its output: {:?}", c.last_configure(&full));
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    assert!(c.wait_configure(&full, (1920, 1080), Duration::from_secs(2)), "configure {:?}", c.last_configure(&full));
    assert!(c.wait_configure(&snapped, (960, 1080), Duration::from_secs(2)), "configure {:?}", c.last_configure(&snapped));
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1), ((0, 0, 960, 1080), false));
    assert_eq!(window_rect(&comp, 2).0, FIRST);
}

#[test]
fn a_move_grab_ends_when_an_output_is_removed() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let _w = window_on_second(&mut c, &comp);
    let ((x, y, _, _), _) = window_rect(&comp, 1);
    pointer_to(&comp, x + 50, y + 50);
    key_state(&comp, "Alt_L", "press");
    button(&comp, "left", "press");
    pointer_to(&comp, x + 120, y + 120);
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    let (after_remove, _) = window_rect(&comp, 1);
    assert!(inside(after_remove, FIRST), "{after_remove:?}");
    pointer_to(&comp, 300, 700);
    button(&comp, "left", "release");
    key_state(&comp, "Alt_L", "release");
    assert_eq!(window_rect(&comp, 1).0, after_remove, "the grab ended: the window does not follow the pointer");
}

#[test]
fn a_window_menu_on_a_removed_output_closes() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let w = window_on_second(&mut c, &comp);
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    key(&comp, "Alt+space");
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    assert!(comp.wait_log("window menu closed: its output was removed", Duration::from_secs(2)));
    key(&comp, "a");
    c.roundtrip();
    assert_eq!(c.keys_received(), 2, "the menu is gone, keys reach the window again");
}

#[test]
fn the_last_output_cannot_be_removed_and_bad_outputs_are_refused() {
    let comp = Compositor::start_debug();
    assert!(debug_outputs(&comp, json!({"remove": "HEADLESS-1"}))["error"].as_str().is_some_and(|e| e.contains("last output")));
    assert!(debug_outputs(&comp, json!({"remove": "NOPE-1"}))["error"].is_string());
    let overlap = json!({"add": {"name": "HEADLESS-2", "width": 800, "height": 600, "x": 100, "y": 0}});
    assert!(debug_outputs(&comp, overlap)["error"].is_string(), "overlapping output");
    let same = json!({"add": {"name": "HEADLESS-1", "width": 800, "height": 600, "x": 1920, "y": 0}});
    assert!(debug_outputs(&comp, same)["error"].is_string(), "name taken");
    let empty = json!({"add": {"name": "HEADLESS-2", "width": 0, "height": 600, "x": 1920, "y": 0}});
    assert!(debug_outputs(&comp, empty)["error"].is_string(), "no size");
    let reply = debug_outputs(&comp, json!({}));
    assert_eq!(reply["outputs"].as_array().map(Vec::len), Some(1), "{reply}");
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_frame(&w, Duration::from_secs(2)), "still drawing after the refusals");
}

#[test]
fn an_added_output_takes_layers_and_windows_and_the_workspace_group() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    assert_eq!(c.workspace_group_outputs(), 1);
    let add = json!({"add": {"name": "HEADLESS-2", "width": 1280, "height": 1024, "x": 1920, "y": 0}});
    let reply = debug_outputs(&comp, add);
    assert_eq!(reply["ok"], true, "{reply}");
    c.roundtrip();
    assert_eq!(c.workspace_group_outputs(), 2, "desktops span every output");
    let panel = c.map_layer_on_output("HEADLESS-2", Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30);
    assert_eq!(c.layer_configure(&panel), (1280, 30));
    let _w = window_on_second(&mut c, &comp);
    let (rect, _) = window_rect(&comp, 1);
    assert!(inside(rect, (1920, 30, 1280, 994)), "{rect:?}");
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    assert_eq!(c.workspace_group_outputs(), 1);
}

#[test]
fn a_foreign_toplevel_enters_every_output_its_window_touches() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let _w = window_on_second(&mut c, &comp);
    assert_eq!(c.toplevels().first().map(|t| t.outputs), Some(1));
    let reply = ipc_request(&comp, "window/set-geometry", json!({"id": 1, "x": 1800, "y": 100, "width": 400, "height": 300}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(c.toplevels().first().map(|t| t.outputs), Some(2), "on both outputs");
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    assert_eq!(c.toplevels().first().map(|t| t.outputs), Some(1), "left the removed output");
}

#[test]
fn a_client_menu_on_a_removed_output_is_dismissed() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let w = window_on_second(&mut c, &comp);
    let menu = c.map_popup_with_grab(&w, Rect { x: 10, y: 10, w: 1, h: 1 }, (200, 150));
    assert_eq!(c.keyboard_focus(), Some(menu.wl_surface().clone()));
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    c.roundtrip();
    assert!(c.popup_done(&menu), "the popup grab ends with the output");
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)), "the keyboard goes back to the window");
}

#[test]
fn the_switcher_stays_usable_when_an_output_is_removed() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    pointer_to(&comp, 2500, 500);
    let _a = map_titled(&mut c, "A");
    let b = map_titled(&mut c, "B");
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_eq!(active_ids(&comp), vec![1], "the switcher still switches after the removal");
    for id in [1, 2] {
        assert!(inside(window_rect(&comp, id).0, FIRST));
    }
}

#[test]
fn a_hidden_window_of_a_removed_output_shows_again_on_a_remaining_output() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let _w = window_on_second(&mut c, &comp);
    let reply = ipc_request(&comp, "window/move-to-desktop", json!({"id": 1, "desktop": 1}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    assert!(inside(window_rect(&comp, 1).0, FIRST), "where it will show: {:?}", window_rect(&comp, 1));
    assert_eq!(ipc_request(&comp, "desktops/switch", json!({"index": 1}))["ok"], true);
    c.roundtrip();
    assert!(inside(window_rect(&comp, 1).0, FIRST), "shown on the first output: {:?}", window_rect(&comp, 1));
}

#[test]
fn a_window_reaching_into_a_removed_output_is_moved_fully_inside_its_own_output() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    pointer_to(&comp, 100, 100);
    let _w = c.map_toplevel((400, 300));
    let reply = ipc_request(&comp, "window/set-geometry", json!({"id": 1, "x": 1700, "y": 100, "width": 400, "height": 300}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    assert_eq!(window_rect(&comp, 1).0, (1520, 100, 400, 300), "nothing left on the removed area");
}

#[test]
fn a_rehomed_window_does_not_go_under_the_panel_of_the_new_output() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    c.map_layer_on_output("HEADLESS-1", Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30);
    let _w = window_on_second(&mut c, &comp);
    let reply = ipc_request(&comp, "window/set-geometry", json!({"id": 1, "x": 2000, "y": 0, "width": 400, "height": 300}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    let (rect, _) = window_rect(&comp, 1);
    assert!(inside(rect, (0, 30, 1920, 1050)), "inside the usable area of the first output: {rect:?}");
}

#[test]
fn the_switcher_stays_on_the_output_it_opened_on() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    pointer_to(&comp, 2500, 500);
    let _a = map_titled(&mut c, "A");
    let b = map_titled(&mut c, "B");
    assert!(c.wait_keyboard_focus(&b, Duration::from_secs(2)));
    key_state(&comp, "Alt_L", "press");
    key(&comp, "Tab");
    assert_eq!(debug_outputs(&comp, json!({}))["switcher"], "HEADLESS-2");
    pointer_to(&comp, 100, 100);
    assert_eq!(debug_outputs(&comp, json!({}))["switcher"], "HEADLESS-2", "it does not follow the pointer");
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["switcher"], "HEADLESS-1", "moved with the removal");
    key_state(&comp, "Alt_L", "release");
    assert!(debug_outputs(&comp, json!({}))["switcher"].is_null());
}

#[test]
fn a_commit_of_a_layer_closed_with_its_output_is_logged() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let panel = c.map_layer_on_output("HEADLESS-2", Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30);
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    c.roundtrip();
    assert!(c.layer_closed(&panel));
    panel.wl_surface().commit();
    c.roundtrip();
    assert!(comp.wait_log("in no layer map (closed with its output), ignored", Duration::from_secs(2)));
}

/// A `screens.json` profile for the two headless outputs of `TWO_OUTPUTS`
/// (EDID ids are the output names: headless outputs have no EDID) with the
/// order swapped: HEADLESS-2 on the left, HEADLESS-1 (primary) on its right.
const SWAPPED_SCREENS: &str = r#"{"profiles": [{"key": ["HEADLESS-1", "HEADLESS-2"], "layout": {"monitors": [
    {"name": "HEADLESS-2", "edid_id": "HEADLESS-2", "enabled": true, "mode": [1280, 1024], "rate": null, "pos": [0, 0], "rotation": "normal", "scale": 1.0, "primary": false},
    {"name": "HEADLESS-1", "edid_id": "HEADLESS-1", "enabled": true, "mode": [1920, 1080], "rate": null, "pos": [1280, 0], "rotation": "normal", "scale": 1.0, "primary": true}
]}}]}"#;

/// The layout config of the monitor `name` in the `outputs/list` reply.
fn layout_config(comp: &Compositor, name: &str) -> serde_json::Value {
    let reply = ipc_request(comp, "outputs/list", json!({}));
    assert_eq!(reply["ok"], true, "{reply}");
    let monitors = reply["layout"]["monitors"].as_array().unwrap_or_else(|| panic!("no layout in {reply}"));
    monitors.iter().find(|m| m["name"] == name).cloned().unwrap_or_else(|| panic!("no {name} in {reply}"))
}

/// The `outputs/list` layout with the config of `name` changed by `edit`.
fn edited_layout(comp: &Compositor, name: &str, edit: impl Fn(&mut serde_json::Value)) -> serde_json::Value {
    let mut layout = ipc_request(comp, "outputs/list", json!({}))["layout"].clone();
    let monitors = layout["monitors"].as_array_mut().expect("layout monitors");
    let config = monitors.iter_mut().find(|m| m["name"] == name).unwrap_or_else(|| panic!("no {name}"));
    edit(config);
    layout
}

#[test]
fn reload_applies_a_saved_profile_with_the_outputs_swapped() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    pointer_to(&comp, 100, 100);
    let _w = c.map_toplevel((400, 300));
    let (before, _) = window_rect(&comp, 1);
    comp.write_config("screens.json", SWAPPED_SCREENS);
    let reply = ipc_request(&comp, "reload", json!({}));
    assert_eq!(reply["errors"], json!([]), "{reply}");
    assert_eq!(layout_config(&comp, "HEADLESS-2")["pos"], json!([0, 0]));
    assert_eq!(layout_config(&comp, "HEADLESS-1")["pos"], json!([1280, 0]));
    assert_eq!(json_rect(&output_entry(&comp, "HEADLESS-2")["rect"]), (0, 0, 1280, 1024));
    let first = output_entry(&comp, "HEADLESS-1");
    assert_eq!((json_rect(&first["rect"]), first["primary"].as_bool()), ((1280, 0, 1920, 1080), Some(true)));
    let (after, _) = window_rect(&comp, 1);
    assert_eq!((after.0, after.1), (before.0 + 1280, before.1), "the window moved with its output");
}

#[test]
fn outputs_apply_with_the_second_output_off_rehomes_its_windows() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    let _w = window_on_second(&mut c, &comp);
    let off = edited_layout(&comp, "HEADLESS-2", |m| m["enabled"] = json!(false));
    let reply = ipc_request(&comp, "outputs/apply", json!({"layout": off}));
    assert_eq!(reply["errors"], json!([]), "{reply}");
    assert_eq!(debug_outputs(&comp, json!({}))["outputs"].as_array().map(Vec::len), Some(1));
    assert!(inside(window_rect(&comp, 1).0, FIRST), "rehomed: {:?}", window_rect(&comp, 1));
    assert_eq!(layout_config(&comp, "HEADLESS-2")["enabled"], false);
    let on = edited_layout(&comp, "HEADLESS-2", |m| m["enabled"] = json!(true));
    assert_eq!(ipc_request(&comp, "outputs/apply", json!({"layout": on}))["errors"], json!([]));
    assert_eq!(json_rect(&output_entry(&comp, "HEADLESS-2")["rect"]), SECOND, "turned on again");
}

#[test]
fn a_bad_layout_returns_errors_and_keeps_an_output_on() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut layout = ipc_request(&comp, "outputs/list", json!({}))["layout"].clone();
    for m in layout["monitors"].as_array_mut().expect("monitors") {
        m["enabled"] = json!(false);
        m["mode"] = json!([800, 600]);
        m["scale"] = json!(2.0);
    }
    let reply = ipc_request(&comp, "outputs/apply", json!({"layout": layout}));
    assert_eq!(reply["ok"], true, "{reply}");
    let errors = reply["errors"].as_array().expect("errors");
    assert!(errors.len() >= 2, "{reply}");
    let outputs = debug_outputs(&comp, json!({}))["outputs"].as_array().cloned().expect("outputs");
    assert_eq!(outputs.len(), 1, "{outputs:?}");
    assert_eq!(json_rect(&outputs[0]["rect"]), FIRST, "the first monitor on, at its own mode");
    assert!(comp.wait_log("outputs/apply:", Duration::from_secs(2)), "the problems are logged");
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_frame(&w, Duration::from_secs(2)), "still drawing");
}

#[test]
fn an_output_at_scale_one_and_a_half_has_a_smaller_logical_size_and_clients_are_told() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert_eq!(c.preferred_scale(&w), Some(120));
    let scaled = edited_layout(&comp, "HEADLESS-1", |m| m["scale"] = json!(1.0 / 1.5));
    let reply = ipc_request(&comp, "outputs/apply", json!({"layout": scaled}));
    assert_eq!(reply["errors"], json!([]), "{reply}");
    let outputs = debug_outputs(&comp, json!({}))["outputs"].as_array().cloned().expect("outputs");
    assert_eq!(json_rect(&outputs[0]["rect"]), (0, 0, 1280, 720), "1920x1080 at 1.5 is 1280x720 logical: {outputs:?}");
    c.roundtrip();
    assert_eq!(c.preferred_scale(&w), Some(180), "the window is told 1.5 (180 / 120)");
    assert_eq!(layout_config(&comp, "HEADLESS-1")["mode"], json!([1920, 1080]), "the mode is unchanged");
}

#[test]
fn a_scale_outside_one_to_four_is_refused_and_scale_one_is_used() {
    let comp = Compositor::start();
    for bad in [2.0, 0.2] {
        let layout = edited_layout(&comp, "HEADLESS-1", |m| m["scale"] = json!(bad));
        let reply = ipc_request(&comp, "outputs/apply", json!({"layout": layout}));
        assert!(reply["errors"].as_array().is_some_and(|e| e.len() == 1), "{reply}");
        assert_eq!(layout_config(&comp, "HEADLESS-1")["scale"], json!(1.0));
    }
}

#[test]
fn outputs_apply_with_a_gap_between_the_outputs_lays_them_out_left_to_right() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let gap = edited_layout(&comp, "HEADLESS-2", |m| m["pos"] = json!([3000, 0]));
    let reply = ipc_request(&comp, "outputs/apply", json!({"layout": gap}));
    let errors = reply["errors"].as_array().cloned().unwrap_or_default();
    assert_eq!(errors.len(), 1, "{reply}");
    assert!(errors[0].as_str().is_some_and(|e| e.contains("do not touch")), "{reply}");
    assert_eq!(json_rect(&output_entry(&comp, "HEADLESS-2")["rect"]), SECOND, "next to HEADLESS-1, reachable");
    assert_eq!(layout_config(&comp, "HEADLESS-2")["pos"], json!([1920, 0]));
}

#[test]
fn a_malformed_layout_is_refused_and_nothing_changes() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let reply = ipc_request(&comp, "outputs/apply", json!({"layout": {"monitors": "nope"}}));
    assert!(reply["error"].is_string(), "{reply}");
    assert_eq!(debug_outputs(&comp, json!({}))["outputs"].as_array().map(Vec::len), Some(2));
}

#[test]
fn a_fullscreen_window_under_another_window_is_hit_on_its_own_output() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    c.map_layer_on_output("HEADLESS-2", Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30);
    let full = window_on_second(&mut c, &comp);
    full.xdg().set_fullscreen(None);
    assert!(c.wait_configure(&full, (1280, 1024), Duration::from_secs(2)));
    c.roundtrip();
    pointer_to(&comp, 100, 100);
    let _top = c.map_toplevel((400, 300));
    c.roundtrip();
    assert_eq!(ipc_request(&comp, "debug/click", json!({"x": 2500, "y": 10}))["ok"], true);
    c.roundtrip();
    let presses = c.pointer_presses();
    let last = presses.last().expect("a press");
    assert_eq!(&last.0, full.wl_surface(), "the fullscreen window is drawn above the panel there, so it gets the click");
}

#[test]
fn a_maximized_window_whose_restore_reaches_into_a_removed_output_comes_back_inside() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = TestClient::new(&comp);
    pointer_to(&comp, 100, 100);
    let w = c.map_toplevel((400, 300));
    let reply = ipc_request(&comp, "window/set-geometry", json!({"id": 1, "x": 1700, "y": 100, "width": 400, "height": 300}));
    assert_eq!(reply["ok"], true, "{reply}");
    w.xdg().set_maximized();
    assert!(c.wait_configure(&w, (1920, 1080), Duration::from_secs(2)), "maximized on the first output: {:?}", c.last_configure(&w));
    c.roundtrip();
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    w.xdg().unset_maximized();
    assert!(c.wait_configure(&w, (400, 300), Duration::from_secs(2)), "{:?}", c.last_configure(&w));
    c.roundtrip();
    let (rect, maximized) = window_rect(&comp, 1);
    assert!(!maximized && inside(rect, FIRST), "restored inside the remaining output: {rect:?}");
}

// XWayland: X11 windows in the same window table as the xdg ones.

/// How long the XWayland tests wait for an X11 window to show, move or go.
const X11_TIMEOUT: Duration = Duration::from_secs(5);

/// A plain X11 window spec: `title`, 400x300, with `WM_DELETE_WINDOW`.
fn x11_spec(title: &str) -> common::X11WindowSpec<'_> {
    common::X11WindowSpec { size: (400, 300), position: (0, 0), title, delete_window: true, override_redirect: false }
}

/// Waits at most `X11_TIMEOUT` for the window titled `title` in
/// `windows/list` and returns its entry.
fn wait_listed(comp: &Compositor, title: &str) -> serde_json::Value {
    let deadline = Instant::now() + X11_TIMEOUT;
    loop {
        let reply = ipc_request(comp, "windows/list", json!({}));
        let found = reply["windows"].as_array().and_then(|ws| ws.iter().find(|w| w["title"] == title).cloned());
        if let Some(window) = found { return window; }
        assert!(Instant::now() < deadline, "window {title:?} not listed: {reply}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Number of windows `windows/list` shows.
fn listed_count(comp: &Compositor) -> usize {
    ipc_request(comp, "windows/list", json!({}))["windows"].as_array().map_or(0, Vec::len)
}

/// `(x, y, w, h)` of the `geometry` of a `windows/list` entry.
fn geometry_of(window: &serde_json::Value) -> (i64, i64, i64, i64) {
    let g = &window["geometry"];
    (g["x"].as_i64().expect("x"), g["y"].as_i64().expect("y"), g["width"].as_i64().expect("w"), g["height"].as_i64().expect("h"))
}

#[test]
fn an_x11_window_is_listed_with_its_title_and_gets_the_keyboard() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("x11 window"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT), "the X11 window got no FocusIn");
    let listed = wait_listed(&comp, "x11 window");
    assert_eq!(listed["activated"], true, "{listed}");
    assert_eq!(x.input_focus(), win);
    let (_, _, w, h) = x.root_geometry(win);
    assert_eq!((w, h), (400, 300));
    let (_, _, fw, fh) = geometry_of(&listed);
    assert!(fw >= 400 && fh > 300, "the frame is around the client: {listed}");
}

#[test]
fn the_startup_command_gets_the_xwayland_display() {
    let comp = Compositor::start_xwayland_with(&["--startup", "echo \"DISPLAY=$DISPLAY\" > \"$HOME/display.txt\""]);
    let display = comp.x11_display();
    let path = comp.runtime_path("display.txt");
    let deadline = Instant::now() + X11_TIMEOUT;
    while !path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let text = std::fs::read_to_string(&path).expect("the startup command wrote its DISPLAY");
    assert_eq!(text.trim(), format!("DISPLAY={display}"));
}

#[test]
fn an_override_redirect_window_does_not_take_the_focus() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("main"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let spec = common::X11WindowSpec { size: (100, 80), position: (50, 60), title: "menu", delete_window: false, override_redirect: true };
    let menu = x.create_window(spec);
    assert!(comp.wait_log("override-redirect window", X11_TIMEOUT), "the override-redirect window was not shown");
    let focus_in = x.wait_event(Duration::from_millis(500), |e| match e {
        x11rb::protocol::Event::FocusIn(f) if f.event == menu => Some(()),
        _ => None,
    });
    assert!(matches!(focus_in, Ok(None)), "the menu got the focus: {focus_in:?}");
    assert_eq!(x.input_focus(), win);
    assert_eq!(listed_count(&comp), 1, "an override-redirect window is not listed");
    assert_eq!(x.root_geometry(menu), (50, 60, 100, 80), "placed where it asked");
}

#[test]
fn window_close_sends_wm_delete_window_to_an_x11_window() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let _win = x.create_window(x11_spec("closable"));
    let listed = wait_listed(&comp, "closable");
    let reply = ipc_request(&comp, "window/close", json!({"id": listed["id"]}));
    assert_eq!(reply["ok"], true, "{reply}");
    let delete = x.wm_delete_window;
    let got = x.wait_event(X11_TIMEOUT, |e| match e {
        x11rb::protocol::Event::ClientMessage(m) if m.data.as_data32()[0] == delete => Some(()),
        _ => None,
    });
    assert!(matches!(got, Ok(Some(()))), "no WM_DELETE_WINDOW: {got:?}");
}

#[test]
fn window_close_kills_an_x11_client_without_wm_delete_window() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let _win = x.create_window(common::X11WindowSpec { delete_window: false, ..x11_spec("unclosable") });
    let listed = wait_listed(&comp, "unclosable");
    let reply = ipc_request(&comp, "window/close", json!({"id": listed["id"]}));
    assert_eq!(reply["ok"], true, "{reply}");
    let got = x.wait_event(X11_TIMEOUT, |_| None::<()>);
    assert!(got.is_err(), "the client was not killed: {got:?}");
    let deadline = Instant::now() + X11_TIMEOUT;
    while listed_count(&comp) != 0 {
        assert!(Instant::now() < deadline, "the killed window is still listed");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_alt_drag_moves_an_x11_window() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("movable"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let listed = wait_listed(&comp, "movable");
    let (fx, fy, fw, fh) = geometry_of(&listed);
    let (cx, cy, _, _) = x.root_geometry(win);
    alt_drag(&comp, (i64::from(cx) + 100, i64::from(cy) + 100), (i64::from(cx) + 300, i64::from(cy) + 200));
    let moved = wait_listed(&comp, "movable");
    assert_eq!(geometry_of(&moved), (fx + 200, fy + 100, fw, fh), "{moved}");
    let (geo, ok) = x.wait_geometry(win, X11_TIMEOUT, |g| (g.0, g.1) == (cx + 200, cy + 100));
    assert!(ok, "the X11 window is at {geo:?}, not moved by (200, 100) from ({cx}, {cy})");
}

#[test]
fn an_alt_right_drag_resizes_an_x11_window() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("resizable"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let _ = wait_listed(&comp, "resizable");
    let (cx, cy, _, _) = x.root_geometry(win);
    // Bottom right quadrant: the right and bottom edges follow the pointer.
    let from = (i64::from(cx) + 300, i64::from(cy) + 200);
    pointer_to(&comp, from.0, from.1);
    key_state(&comp, "Alt_L", "press");
    button(&comp, "right", "press");
    pointer_to(&comp, from.0 + 50, from.1 + 30);
    pointer_to(&comp, from.0 + 100, from.1 + 60);
    button(&comp, "right", "release");
    key_state(&comp, "Alt_L", "release");
    let (geo, ok) = x.wait_geometry(win, X11_TIMEOUT, |g| g == (cx, cy, 500, 360));
    assert!(ok, "the X11 window is {geo:?}, not ({cx}, {cy}, 500, 360)");
}

#[test]
fn a_double_click_on_the_title_maximizes_an_x11_window() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("maximizable"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let listed = wait_listed(&comp, "maximizable");
    let (fx, fy, _, _) = geometry_of(&listed);
    let (_, cy, _, _) = x.root_geometry(win);
    // The middle of the title bar: between the frame top and the client.
    let title = (fx + 60, (fy + i64::from(cy)) / 2);
    for _ in 0..2 {
        let reply = ipc_request(&comp, "debug/click", json!({"x": title.0, "y": title.1}));
        assert_eq!(reply["ok"], true, "{reply}");
    }
    let deadline = Instant::now() + X11_TIMEOUT;
    loop {
        let w = wait_listed(&comp, "maximizable");
        if w["maximized"] == true {
            assert_eq!(geometry_of(&w), (0, 0, 1920, 1080), "{w}");
            break;
        }
        assert!(Instant::now() < deadline, "not maximized: {w}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let (geo, ok) = x.wait_geometry(win, X11_TIMEOUT, |g| g.2 > 1800 && g.3 > 1000);
    assert!(ok, "the X11 window is {geo:?}, not maximized");
}

#[test]
fn minimizing_the_last_x11_window_clears_the_x_input_focus() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("minimizable"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let listed = wait_listed(&comp, "minimizable");
    let reply = ipc_request(&comp, "window/minimize", json!({"id": listed["id"], "state": true}));
    assert_eq!(reply["ok"], true, "{reply}");
    let deadline = Instant::now() + X11_TIMEOUT;
    while x.input_focus() != x11rb::NONE {
        assert!(Instant::now() < deadline, "the X focus stayed on {:#x} after the minimize", x.input_focus());
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_maximized_x11_window_follows_a_new_exclusive_zone() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("refilled"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let listed = wait_listed(&comp, "refilled");
    let (fx, fy, _, _) = geometry_of(&listed);
    let (_, cy, _, _) = x.root_geometry(win);
    let title = (fx + 60, (fy + i64::from(cy)) / 2);
    for _ in 0..2 {
        let reply = ipc_request(&comp, "debug/click", json!({"x": title.0, "y": title.1}));
        assert_eq!(reply["ok"], true, "{reply}");
    }
    let (geo, ok) = x.wait_geometry(win, X11_TIMEOUT, |g| g.2 > 1800 && g.3 > 1000);
    assert!(ok, "not maximized: {geo:?}");
    let (_, top_before, _, h_before) = geo;
    let mut c = TestClient::new(&comp);
    c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    let (geo, ok) = x.wait_geometry(win, X11_TIMEOUT, |g| g.1 == top_before + 30 && g.3 == h_before - 30);
    assert!(ok, "the maximized X11 window did not leave room for the zone: {geo:?} (before y {top_before}, h {h_before})");
    let w = wait_listed(&comp, "refilled");
    assert_eq!(geometry_of(&w), (0, 30, 1920, 1050), "{w}");
    assert_eq!(comp.log_count("not found, not reconfigured"), 0, "refill logged an error");
}

// Task 9: X11 windows as first-class windows.

/// The atom `name` of the X server of `x`.
fn x11_atom(x: &common::X11Client, name: &str) -> u32 {
    use x11rb::protocol::xproto::ConnectionExt as _;
    x.conn.intern_atom(false, name.as_bytes()).expect("intern atom").reply().expect("atom reply").atom
}

/// Creates a window of `spec` as `X11Client::create_window` does, but lets
/// `before_map` set its properties before it is mapped (the window manager
/// reads them at the map request).
fn x11_window_with(x: &common::X11Client, spec: common::X11WindowSpec<'_>, before_map: impl FnOnce(u32)) -> u32 {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass};
    use x11rb::wrapper::ConnectionExt as _;
    let screen = &x.conn.setup().roots[0];
    let win = x.conn.generate_id().expect("window id");
    let aux = CreateWindowAux::new()
        .background_pixel(screen.white_pixel)
        .event_mask(EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE);
    x.conn
        .create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            x.root,
            spec.position.0,
            spec.position.1,
            spec.size.0,
            spec.size.1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &aux,
        )
        .expect("create window");
    x.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, spec.title.as_bytes()).expect("WM_NAME");
    if spec.delete_window {
        x.conn.change_property32(PropMode::REPLACE, win, x.wm_protocols, AtomEnum::ATOM, &[x.wm_delete_window]).expect("WM_PROTOCOLS");
    }
    before_map(win);
    x.conn.map_window(win).expect("map window");
    x.conn.flush().expect("flush");
    win
}

/// Sets the 32 bit property `name` of type `type_` on `win`.
fn x11_set_prop32(x: &common::X11Client, win: u32, name: &str, type_: u32, values: &[u32]) {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::PropMode;
    use x11rb::wrapper::ConnectionExt as _;
    let atom = x11_atom(x, name);
    x.conn.change_property32(PropMode::REPLACE, win, atom, type_, values).expect("change property");
    x.conn.flush().expect("flush");
}

/// The atoms of the `_NET_WM_STATE` of `win`.
fn x11_net_wm_state(x: &common::X11Client, win: u32) -> Vec<u32> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    let atom = x11_atom(x, "_NET_WM_STATE");
    let reply = x.conn.get_property(false, win, atom, AtomEnum::ATOM, 0, 64).expect("get property").reply().expect("property reply");
    reply.value32().map(|v| v.collect()).unwrap_or_default()
}

/// Sends the EWMH client message `type_name` about `win` to the root
/// window, as a client asks its window manager.
fn x11_root_message(x: &common::X11Client, win: u32, type_name: &str, data: [u32; 5]) {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask};
    let atom = x11_atom(x, type_name);
    let event = ClientMessageEvent::new(32, win, atom, data);
    x.conn.send_event(false, x.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, event).expect("send event");
    x.conn.flush().expect("flush");
}

/// Waits at most `X11_TIMEOUT` until the `windows/list` entry titled
/// `title` satisfies `ok`; returns the last entry seen and whether it did.
fn wait_listed_until(comp: &Compositor, title: &str, ok: impl Fn(&serde_json::Value) -> bool) -> (serde_json::Value, bool) {
    let deadline = Instant::now() + X11_TIMEOUT;
    loop {
        let w = wait_listed(comp, title);
        if ok(&w) { return (w, true); }
        if Instant::now() >= deadline { return (w, false); }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_x11_window_is_listed_with_its_class_pid_and_desktop_and_killed_by_that_pid() {
    use x11rb::protocol::xproto::{AtomEnum, PropMode};
    use x11rb::wrapper::ConnectionExt as _;
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let mut owner = std::process::Command::new("sleep").arg("30").spawn().expect("spawn sleep");
    let pid = owner.id();
    let win = x11_window_with(&x, x11_spec("classy"), |win| {
        x.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"classy-instance\0ClassyApp\0").expect("WM_CLASS");
        x11_set_prop32(&x, win, "_NET_WM_PID", AtomEnum::CARDINAL.into(), &[pid]);
    });
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let listed = wait_listed(&comp, "classy");
    assert_eq!(listed["app_id"], "ClassyApp", "{listed}");
    assert_eq!(listed["pid"], pid, "{listed}");
    assert_eq!(listed["desktop"], 0, "{listed}");
    let reply = ipc_request(&comp, "window/kill", json!({"id": listed["id"]}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["pid"], pid, "{reply}");
    let deadline = Instant::now() + X11_TIMEOUT;
    while owner.try_wait().expect("try_wait").is_none() {
        assert!(Instant::now() < deadline, "the process of _NET_WM_PID {pid} was not killed");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn window_move_to_desktop_hides_an_x11_window() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("travelling"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let listed = wait_listed(&comp, "travelling");
    let hidden = x11_atom(&x, "_NET_WM_STATE_HIDDEN");
    assert!(!x11_net_wm_state(&x, win).contains(&hidden), "hidden before the move");
    let reply = ipc_request(&comp, "window/move-to-desktop", json!({"id": listed["id"], "desktop": 1}));
    assert_eq!(reply["ok"], true, "{reply}");
    let (w, ok) = wait_listed_until(&comp, "travelling", |w| w["desktop"] == 1 && w["activated"] == false);
    assert!(ok, "not on desktop 1 and inactive: {w}");
    let deadline = Instant::now() + X11_TIMEOUT;
    while x.input_focus() == win || !x11_net_wm_state(&x, win).contains(&hidden) {
        assert!(Instant::now() < deadline, "the X11 window kept the focus or is not _NET_WM_STATE_HIDDEN: focus {:#x}", x.input_focus());
        std::thread::sleep(Duration::from_millis(20));
    }
    let reply = ipc_request(&comp, "desktops/switch", json!({"index": 1}));
    assert_eq!(reply["ok"], true, "{reply}");
    let deadline = Instant::now() + X11_TIMEOUT;
    while x.input_focus() != win || x11_net_wm_state(&x, win).contains(&hidden) {
        assert!(Instant::now() < deadline, "shown again on desktop 1 without the focus or still hidden: focus {:#x}", x.input_focus());
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_net_wm_state_fullscreen_request_covers_the_output_with_no_frame() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("fullscreen"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let before = x.root_geometry(win);
    let fullscreen = x11_atom(&x, "_NET_WM_STATE_FULLSCREEN");
    x11_root_message(&x, win, "_NET_WM_STATE", [1, fullscreen, 0, 1, 0]);
    let (geo, ok) = x.wait_geometry(win, X11_TIMEOUT, |g| g == (0, 0, 1920, 1080));
    assert!(ok, "the X11 window is {geo:?}, not the whole output");
    let (w, ok) = wait_listed_until(&comp, "fullscreen", |w| w["fullscreen"] == true);
    assert!(ok, "not fullscreen: {w}");
    assert_eq!(geometry_of(&w), (0, 0, 1920, 1080), "no frame around a fullscreen window: {w}");
    assert!(x11_net_wm_state(&x, win).contains(&fullscreen), "_NET_WM_STATE has no FULLSCREEN");
    x11_root_message(&x, win, "_NET_WM_STATE", [0, fullscreen, 0, 1, 0]);
    let (geo, ok) = x.wait_geometry(win, X11_TIMEOUT, |g| g == before);
    assert!(ok, "the X11 window is {geo:?} after leaving fullscreen, not {before:?}");
}

#[test]
fn a_net_active_window_from_a_background_x11_client_marks_it_urgent() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("background"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, X11_TIMEOUT), "the Wayland window got no keyboard");
    let reply = ipc_request(&comp, "windows/list", json!({}));
    let wayland = reply["windows"].as_array().and_then(|ws| ws.iter().find(|e| e["title"] != "background").cloned()).expect("the Wayland window");
    let (gx, gy, gw, gh) = geometry_of(&wayland);
    pointer_to(&comp, gx + gw / 2, gy + gh / 2);
    x11_root_message(&x, win, "_NET_ACTIVE_WINDOW", [1, x11rb::CURRENT_TIME, 0, 0, 0]);
    let (listed, ok) = wait_listed_until(&comp, "background", |e| e["urgent"] == true);
    assert!(ok, "the background X11 window was not marked urgent: {listed}");
    assert_eq!(listed["activated"], false, "{listed}");
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(w.wl_surface().clone()), "the Wayland window lost the keyboard");
    assert_ne!(x.input_focus(), win, "the X focus moved to the background window");
}

#[test]
fn a_net_active_window_from_the_focused_x11_client_activates_its_window() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let first = x.create_window(x11_spec("first"));
    assert!(x.wait_focus_in(first, X11_TIMEOUT));
    let second = x.create_window(x11_spec("second"));
    assert!(x.wait_focus_in(second, X11_TIMEOUT));
    x11_root_message(&x, first, "_NET_ACTIVE_WINDOW", [1, x11rb::CURRENT_TIME, second, 0, 0]);
    let (listed, ok) = wait_listed_until(&comp, "first", |e| e["activated"] == true);
    assert!(ok, "the window of the focused client was not activated: {listed}");
    assert_eq!(listed["urgent"], false, "{listed}");
    let deadline = Instant::now() + X11_TIMEOUT;
    while x.input_focus() != first {
        assert!(Instant::now() < deadline, "the X focus is on {:#x}, not {first:#x}", x.input_focus());
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_desktop_hotkey_opens_no_grace_for_a_background_x11_window() {
    let comp = Compositor::start_xwayland();
    let (mut hub, _) = ipc_hub(&comp, json!({"hotkeys": [{"key": "Alt+2", "function": "builtin-desktop-next"}]}));
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("background"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, X11_TIMEOUT), "the Wayland window got no keyboard");
    let reply = ipc_request(&comp, "windows/list", json!({}));
    let wayland = reply["windows"].as_array().and_then(|ws| ws.iter().find(|e| e["title"] != "background").cloned()).expect("the Wayland window");
    let (gx, gy, gw, gh) = geometry_of(&wayland);
    pointer_to(&comp, gx + gw / 2, gy + gh / 2);
    ipc_request(&comp, "debug/key", json!({"key": "Alt+2"}));
    assert!(hub.wait_for_hotkey("builtin-desktop-next", Duration::from_secs(2)), "the hub got no hotkey");
    assert!(comp.wait_log("no activation grace: builtin-desktop-next raises no window", Duration::from_secs(2)));
    x11_root_message(&x, win, "_NET_ACTIVE_WINDOW", [1, x11rb::CURRENT_TIME, 0, 0, 0]);
    let (listed, ok) = wait_listed_until(&comp, "background", |e| e["urgent"] == true);
    assert!(ok, "the background X11 window was not marked urgent: {listed}");
    assert_eq!(listed["activated"], false, "{listed}");
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(w.wl_surface().clone()), "the Wayland window lost the keyboard");
    assert_eq!(ipc_request(&comp, "desktops/list", json!({}))["current"], 0, "no desktop switch");
}

#[test]
fn a_net_active_window_just_after_a_hub_hotkey_activates_the_background_x11_window() {
    let comp = Compositor::start_xwayland();
    let (mut hub, _) = ipc_hub(&comp, terminal_table());
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("background"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, X11_TIMEOUT), "the Wayland window got no keyboard");
    let reply = ipc_request(&comp, "windows/list", json!({}));
    let wayland = reply["windows"].as_array().and_then(|ws| ws.iter().find(|e| e["title"] != "background").cloned()).expect("the Wayland window");
    let (gx, gy, gw, gh) = geometry_of(&wayland);
    pointer_to(&comp, gx + gw / 2, gy + gh / 2);
    press_hub_hotkey(&comp, &mut hub);
    x11_root_message(&x, win, "_NET_ACTIVE_WINDOW", [1, x11rb::CURRENT_TIME, 0, 0, 0]);
    let (listed, ok) = wait_listed_until(&comp, "background", |e| e["activated"] == true);
    assert!(ok, "the grace did not honour the X11 request: {listed}");
    assert_eq!(listed["urgent"], false, "{listed}");
    let deadline = Instant::now() + X11_TIMEOUT;
    while x.input_focus() != win {
        assert!(Instant::now() < deadline, "the X focus is on {:#x}, not {win:#x}", x.input_focus());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(comp.wait_log("honoured by the grace of the hub hotkey Ctrl+backslash (terminal)", Duration::from_secs(2)));
}

/// Asks for the selection `selection` (`CLIPBOARD` or `PRIMARY`) as
/// `UTF8_STRING` into a property of `win` (`XConvertSelection`) and returns
/// its text; `wayland` is dispatched meanwhile, so its source can write it.
fn x11_read_selection(x: &common::X11Client, wayland: &mut TestClient, win: u32, selection: &str) -> Result<String, String> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    let (sel, utf8, prop) = (x11_atom(x, selection), x11_atom(x, "UTF8_STRING"), x11_atom(x, "ODM_TEST_SELECTION"));
    x.conn.convert_selection(win, sel, utf8, prop, x11rb::CURRENT_TIME).expect("convert selection");
    x.conn.flush().expect("flush");
    let deadline = Instant::now() + X11_TIMEOUT;
    loop {
        wayland.roundtrip();
        let notify = x.wait_event(Duration::from_millis(20), |e| match e {
            x11rb::protocol::Event::SelectionNotify(n) if n.requestor == win && n.selection == sel => Some(n.property),
            _ => None,
        });
        match notify {
            Ok(Some(p)) if p == x11rb::NONE => return Err(format!("{selection} conversion refused")),
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => continue,
            Ok(None) => return Err(format!("no SelectionNotify for {selection}")),
            Err(e) => return Err(format!("X connection: {e}")),
        }
    }
    let reply = x.conn.get_property(true, win, prop, AtomEnum::ANY, 0, 1 << 16).expect("get property").reply().expect("property reply");
    String::from_utf8(reply.value).map_err(|e| format!("not UTF-8: {e}"))
}

#[test]
fn the_wayland_clipboard_and_primary_selection_are_readable_from_x11() {
    let comp = Compositor::start_xwayland();
    let display = comp.x11_display();
    let mut a = TestClient::new(&comp);
    let w = a.map_toplevel((400, 300));
    assert!(a.wait_keyboard_focus(&w, X11_TIMEOUT));
    a.set_clipboard("text/plain;charset=utf-8", "copied in wayland");
    assert!(a.has_primary_selection(), "no primary selection manager");
    a.set_primary("text/plain;charset=utf-8", "selected in wayland");
    let x = common::X11Client::connect(&display);
    let win = x.create_window(x11_spec("reader"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    assert_eq!(x11_read_selection(&x, &mut a, win, "CLIPBOARD").as_deref(), Ok("copied in wayland"));
    assert_eq!(x11_read_selection(&x, &mut a, win, "PRIMARY").as_deref(), Ok("selected in wayland"));
}

#[test]
fn an_x11_client_without_the_keyboard_cannot_read_the_wayland_clipboard() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("snooper"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let mut a = TestClient::new(&comp);
    let w = a.map_toplevel((400, 300));
    assert!(a.wait_keyboard_focus(&w, X11_TIMEOUT));
    a.set_clipboard("text/plain;charset=utf-8", "secret");
    let read = x11_read_selection(&x, &mut a, win, "CLIPBOARD");
    assert!(read.as_deref().is_err_and(|e| e.contains("refused")), "a background X client read the clipboard: {read:?}");
}

/// Makes `win` of `x` the owner of `selection` with the text `text` (as
/// `UTF8_STRING`) and answers the selection requests (`TARGETS` and the
/// text) on a thread for `X11_TIMEOUT`; the thread returns the number of
/// text requests it answered.
fn x11_serve_selection(x: common::X11Client, win: u32, selection: &'static str, text: &'static str) -> std::thread::JoinHandle<u32> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, EventMask, PropMode, SelectionNotifyEvent, SELECTION_NOTIFY_EVENT};
    use x11rb::wrapper::ConnectionExt as _;
    let (sel, utf8, targets) = (x11_atom(&x, selection), x11_atom(&x, "UTF8_STRING"), x11_atom(&x, "TARGETS"));
    x.conn.set_selection_owner(win, sel, x11rb::CURRENT_TIME).expect("set selection owner");
    x.conn.flush().expect("flush");
    std::thread::spawn(move || {
        let mut served = 0;
        let deadline = Instant::now() + X11_TIMEOUT;
        while Instant::now() < deadline {
            let request = x.wait_event(Duration::from_millis(20), |e| match e {
                x11rb::protocol::Event::SelectionRequest(r) if r.selection == sel => Some(*r),
                _ => None,
            });
            let Ok(Some(r)) = request else { continue };
            let property = if r.target == targets {
                x.conn.change_property32(PropMode::REPLACE, r.requestor, r.property, AtomEnum::ATOM, &[targets, utf8]).expect("TARGETS");
                r.property
            } else if r.target == utf8 {
                x.conn.change_property8(PropMode::REPLACE, r.requestor, r.property, utf8, text.as_bytes()).expect("text");
                served += 1;
                r.property
            } else {
                x11rb::NONE
            };
            let notify = SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: r.time,
                requestor: r.requestor,
                selection: r.selection,
                target: r.target,
                property,
            };
            x.conn.send_event(false, r.requestor, EventMask::NO_EVENT, notify).expect("SelectionNotify");
            x.conn.flush().expect("flush");
        }
        served
    })
}

#[test]
fn the_x11_clipboard_is_readable_from_wayland() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("owner"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let server = x11_serve_selection(x, win, "CLIPBOARD", "copied in x11");
    let mut b = TestClient::new(&comp);
    let w = b.map_toplevel((400, 300));
    assert!(b.wait_keyboard_focus(&w, X11_TIMEOUT));
    let mime = "text/plain;charset=utf-8";
    assert!(b.wait_clipboard_offer(mime, X11_TIMEOUT), "no clipboard offer from the X11 selection");
    let fd = b.receive_clipboard(mime);
    let text = common::read_pipe(fd, X11_TIMEOUT).expect("read the X11 clipboard");
    assert_eq!(String::from_utf8_lossy(&text), "copied in x11");
    assert!(server.join().expect("selection server") >= 1, "the X11 owner was never asked for the text");
}

#[test]
fn an_x11_window_with_motif_no_decorations_has_no_frame() {
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x11_window_with(&x, x11_spec("bare"), |win| {
        let motif = x11_atom(&x, "_MOTIF_WM_HINTS");
        // flags = MWM_HINTS_DECORATIONS, decorations = 0.
        x11_set_prop32(&x, win, "_MOTIF_WM_HINTS", motif, &[2, 0, 0, 0, 0]);
    });
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let listed = wait_listed(&comp, "bare");
    let (cx, cy, cw, ch) = x.root_geometry(win);
    assert_eq!(geometry_of(&listed), (i64::from(cx), i64::from(cy), i64::from(cw), i64::from(ch)), "the frame is the client: {listed}");
}

#[test]
fn an_x11_transient_is_centred_on_its_parent_and_kept_above_it() {
    use x11rb::protocol::xproto::AtomEnum;
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let parent = x.create_window(common::X11WindowSpec { size: (800, 600), ..x11_spec("parent") });
    assert!(x.wait_focus_in(parent, X11_TIMEOUT));
    let parent_entry = wait_listed(&comp, "parent");
    let dialog = x11_window_with(&x, common::X11WindowSpec { size: (200, 100), ..x11_spec("dialog") }, |win| {
        x11_set_prop32(&x, win, "WM_TRANSIENT_FOR", AtomEnum::WINDOW.into(), &[parent]);
    });
    assert!(x.wait_focus_in(dialog, X11_TIMEOUT));
    let dialog_entry = wait_listed(&comp, "dialog");
    let centre = |g: (i64, i64, i64, i64)| (g.0 + g.2 / 2, g.1 + g.3 / 2);
    let (pc, dc) = (centre(geometry_of(&parent_entry)), centre(geometry_of(&dialog_entry)));
    assert!((pc.0 - dc.0).abs() <= 1 && (pc.1 - dc.1).abs() <= 1, "the dialog centre {dc:?} is not the parent centre {pc:?}");
    let reply = ipc_request(&comp, "window/activate", json!({"id": parent_entry["id"]}));
    assert_eq!(reply["ok"], true, "{reply}");
    let (p, ok) = wait_listed_until(&comp, "parent", |e| e["activated"] == true);
    assert!(ok, "the parent was not activated: {p}");
    let reply = ipc_request(&comp, "windows/list", json!({}));
    let titles: Vec<&str> = reply["windows"].as_array().expect("windows").iter().filter_map(|w| w["title"].as_str()).collect();
    assert_eq!(titles, ["parent", "dialog"], "the dialog is not kept above its parent (bottom to top)");
}

/// An ext-idle-notify / idle-inhibit client on the connection of a
/// `TestClient` (through one of its proxies), with its own event queue: an
/// inhibitor must name a surface of its own client.
mod idle_client {
    use std::os::fd::{AsFd, AsRawFd};
    use std::time::{Duration, Instant};

    use wayland_client::{
        delegate_noop,
        globals::{registry_queue_init, GlobalListContents},
        protocol::{wl_compositor::WlCompositor, wl_registry, wl_seat::WlSeat, wl_surface::WlSurface},
        Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    };
    use wayland_protocols::ext::idle_notify::v1::client::{
        ext_idle_notification_v1::{self, ExtIdleNotificationV1},
        ext_idle_notifier_v1::ExtIdleNotifierV1,
    };
    use wayland_protocols::wp::idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    };

    /// Poll step while waiting for an event.
    const POLL_STEP_MS: i32 = 10;

    /// The idle events received, in order, with the time they were read.
    #[derive(Default)]
    pub struct IdleApp {
        pub events: Vec<(&'static str, Instant)>,
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for IdleApp {
        /// Globals are bound once at startup: later ones are ignored.
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<ExtIdleNotificationV1, ()> for IdleApp {
        /// Records `idled` and `resumed`.
        fn event(app: &mut Self, _: &ExtIdleNotificationV1, event: ext_idle_notification_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            let name = match event {
                ext_idle_notification_v1::Event::Idled => "idled",
                ext_idle_notification_v1::Event::Resumed => "resumed",
                _ => "unknown",
            };
            app.events.push((name, Instant::now()));
        }
    }

    delegate_noop!(IdleApp: ignore WlSeat);
    delegate_noop!(IdleApp: ignore WlSurface);
    delegate_noop!(IdleApp: WlCompositor);
    delegate_noop!(IdleApp: ExtIdleNotifierV1);
    delegate_noop!(IdleApp: ZwpIdleInhibitManagerV1);
    delegate_noop!(IdleApp: ZwpIdleInhibitorV1);

    /// The idle client: its queue, the globals it bound and its events.
    pub struct IdleClient {
        conn: Connection,
        queue: EventQueue<IdleApp>,
        qh: QueueHandle<IdleApp>,
        pub app: IdleApp,
        seat: WlSeat,
        notifier: ExtIdleNotifierV1,
        inhibit: ZwpIdleInhibitManagerV1,
        compositor: WlCompositor,
    }

    impl IdleClient {
        /// Binds the seat, the idle notifier and the inhibit manager on the
        /// connection `proxy` belongs to.
        pub fn on(proxy: &impl Proxy) -> IdleClient {
            let backend = proxy.backend().upgrade().expect("the connection of the proxy is alive");
            let conn = Connection::from_backend(backend);
            let (globals, queue) = registry_queue_init::<IdleApp>(&conn).expect("registry");
            let qh = queue.handle();
            let seat = globals.bind::<WlSeat, _, _>(&qh, 1..=1, ()).expect("wl_seat");
            let notifier = globals.bind::<ExtIdleNotifierV1, _, _>(&qh, 1..=2, ()).expect("ext_idle_notifier_v1");
            let inhibit = globals.bind::<ZwpIdleInhibitManagerV1, _, _>(&qh, 1..=1, ()).expect("zwp_idle_inhibit_manager_v1");
            let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=4, ()).expect("wl_compositor");
            IdleClient { conn, queue, qh, app: IdleApp::default(), seat, notifier, inhibit, compositor }
        }

        /// Asks an idle notification of `timeout_ms` (inhibitors count).
        pub fn notification(&mut self, timeout_ms: u32) -> ExtIdleNotificationV1 {
            let n = self.notifier.get_idle_notification(timeout_ms, &self.seat, &self.qh, ());
            self.queue.flush().expect("flush");
            n
        }

        /// Asks an inhibitor on `surface`.
        pub fn inhibit(&mut self, surface: &WlSurface) -> ZwpIdleInhibitorV1 {
            let i = self.inhibit.create_inhibitor(surface, &self.qh, ());
            self.queue.roundtrip(&mut self.app).expect("roundtrip");
            i
        }

        /// A new surface with no role and no buffer.
        pub fn bare_surface(&mut self) -> WlSurface {
            let surface = self.compositor.create_surface(&self.qh, ());
            self.queue.roundtrip(&mut self.app).expect("roundtrip");
            surface
        }

        /// Destroys `surface`.
        pub fn destroy_surface(&mut self, surface: WlSurface) {
            surface.destroy();
            self.queue.roundtrip(&mut self.app).expect("roundtrip");
        }

        /// Destroys `inhibitor`.
        pub fn uninhibit(&mut self, inhibitor: ZwpIdleInhibitorV1) {
            inhibitor.destroy();
            self.queue.roundtrip(&mut self.app).expect("roundtrip");
        }

        /// Reads events for `wait` (no early stop).
        pub fn pump(&mut self, wait: Duration) {
            let end = Instant::now() + wait;
            while Instant::now() < end {
                self._read_once();
            }
        }

        /// Waits up to `timeout` for the event `name` after the first
        /// `skip` events; its time, `None` on timeout.
        pub fn wait_event(&mut self, name: &str, skip: usize, timeout: Duration) -> Option<Instant> {
            let end = Instant::now() + timeout;
            loop {
                if let Some((_, at)) = self.app.events.iter().skip(skip).find(|(n, _)| *n == name) {
                    return Some(*at);
                }
                if Instant::now() >= end { return None; }
                self._read_once();
            }
        }

        /// Dispatches what is queued, then reads the socket for at most one poll step.
        fn _read_once(&mut self) {
            self.queue.flush().expect("flush");
            self.queue.dispatch_pending(&mut self.app).expect("dispatch");
            let Some(guard) = self.queue.prepare_read() else { return };
            let mut fd = libc::pollfd { fd: self.conn.as_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd for the duration of the call.
            let ready = unsafe { libc::poll(&mut fd, 1, POLL_STEP_MS) };
            if ready > 0 {
                let _ = guard.read();
            }
            self.queue.dispatch_pending(&mut self.app).expect("dispatch");
        }
    }
}

/// Idle timeout of the idle tests.
const IDLE_TIMEOUT_MS: u32 = 200;

#[test]
fn an_idle_notification_idles_without_input_and_resumes_on_a_key() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut idle = idle_client::IdleClient::on(w.wl_surface());
    let asked = Instant::now();
    let _n = idle.notification(IDLE_TIMEOUT_MS);
    let idled = idle.wait_event("idled", 0, Duration::from_secs(5)).expect("no idled without input");
    let after = idled.duration_since(asked);
    assert!(after >= Duration::from_millis(u64::from(IDLE_TIMEOUT_MS)), "idled too early: {after:?}");
    assert!(after < Duration::from_secs(3), "idled too late: {after:?}");
    assert!(idle.app.events.iter().all(|(n, _)| *n == "idled"), "only idled so far: {:?}", idle.app.events.len());
    let reply = ipc_request(&comp, "debug/key", json!({"keycode": 38}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(idle.wait_event("resumed", 1, Duration::from_secs(3)).is_some(), "no resumed after a key");
    // The timer starts again: a second idled after the key.
    assert!(idle.wait_event("idled", 2, Duration::from_secs(5)).is_some(), "no second idled after the key");
}

#[test]
fn idle_resumes_on_pointer_motion_and_buttons() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut idle = idle_client::IdleClient::on(w.wl_surface());
    let _n = idle.notification(IDLE_TIMEOUT_MS);
    assert!(idle.wait_event("idled", 0, Duration::from_secs(5)).is_some(), "no idled without input");
    let reply = ipc_request(&comp, "debug/pointer", json!({"x": 5.0, "y": 5.0}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(idle.wait_event("resumed", 1, Duration::from_secs(3)).is_some(), "no resumed after a motion");
    assert!(idle.wait_event("idled", 2, Duration::from_secs(5)).is_some(), "no idled after the motion");
    button(&comp, "left", "press");
    button(&comp, "left", "release");
    assert!(idle.wait_event("resumed", 3, Duration::from_secs(3)).is_some(), "no resumed after a button");
}

#[test]
fn an_inhibitor_on_a_shown_window_keeps_idle_away_until_the_window_is_minimized() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut idle = idle_client::IdleClient::on(w.wl_surface());
    let _inhibitor = idle.inhibit(w.wl_surface());
    let _n = idle.notification(IDLE_TIMEOUT_MS);
    idle.pump(Duration::from_millis(600));
    assert!(idle.app.events.is_empty(), "an inhibitor on a shown window must keep idled away ({} events)", idle.app.events.len());
    let minimized = Instant::now();
    w.xdg().set_minimized();
    c.roundtrip();
    let idled = idle.wait_event("idled", 0, Duration::from_secs(5)).expect("no idled once the window is minimized");
    assert!(idled.duration_since(minimized) >= Duration::from_millis(u64::from(IDLE_TIMEOUT_MS) / 2), "idled before the timeout ran again");
}

#[test]
fn a_destroyed_inhibitor_stops_counting() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut idle = idle_client::IdleClient::on(w.wl_surface());
    let inhibitor = idle.inhibit(w.wl_surface());
    let _n = idle.notification(IDLE_TIMEOUT_MS);
    idle.pump(Duration::from_millis(600));
    assert!(idle.app.events.is_empty(), "inhibited: no event expected");
    idle.uninhibit(inhibitor);
    assert!(idle.wait_event("idled", 0, Duration::from_secs(5)).is_some(), "no idled once the inhibitor is destroyed");
}

#[test]
fn an_inhibitor_destroyed_after_its_surface_is_no_error() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut idle = idle_client::IdleClient::on(w.wl_surface());
    let surface = idle.bare_surface();
    let inhibitor = idle.inhibit(&surface);
    idle.destroy_surface(surface);
    // One frame tick (16 ms) drops the entry of the dead surface
    idle.pump(Duration::from_millis(200));
    idle.uninhibit(inhibitor);
    assert!(comp.wait_log("destroyed after its surface (already dropped by the tick)", Duration::from_secs(2)), "no debug line for the legal order");
    assert_eq!(comp.log_count("destroyed but not in the table"), 0, "a legal destroy order must not be logged as an error");
}

#[test]
fn an_inhibitor_on_a_window_of_another_desktop_does_not_count() {
    let comp = Compositor::start();
    assert_eq!(ipc_request(&comp, "desktops/set-count", json!({"count": 2}))["count"], 2);
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut idle = idle_client::IdleClient::on(w.wl_surface());
    let _inhibitor = idle.inhibit(w.wl_surface());
    let _n = idle.notification(IDLE_TIMEOUT_MS);
    idle.pump(Duration::from_millis(600));
    assert!(idle.app.events.is_empty(), "inhibited: no event expected");
    let reply = ipc_request(&comp, "desktops/switch", json!({"index": 1}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(idle.wait_event("idled", 0, Duration::from_secs(5)).is_some(), "no idled once the window is on another desktop");
}

#[test]
fn an_inhibitor_on_a_mapped_layer_surface_counts_until_it_is_hidden() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = c.map_layer(Layer::Top, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 30), 30, KeyboardInteractivity::None);
    let mut idle = idle_client::IdleClient::on(panel.wl_surface());
    let _inhibitor = idle.inhibit(panel.wl_surface());
    let _n = idle.notification(IDLE_TIMEOUT_MS);
    idle.pump(Duration::from_millis(600));
    assert!(idle.app.events.is_empty(), "an inhibitor on a mapped layer surface must keep idled away");
    c.hide_layer(&panel);
    assert!(idle.wait_event("idled", 0, Duration::from_secs(5)).is_some(), "no idled once the layer surface is hidden");
}

#[test]
fn idle_keeps_its_state_across_a_session_pause_and_resumes_when_the_session_comes_back() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut idle = idle_client::IdleClient::on(w.wl_surface());
    let _n = idle.notification(IDLE_TIMEOUT_MS);
    assert!(idle.wait_event("idled", 0, Duration::from_secs(5)).is_some(), "no idled without input");
    assert_eq!(ipc_request(&comp, "debug/session", json!({"active": false}))["ok"], true);
    idle.pump(Duration::from_millis(400));
    assert_eq!(idle.app.events.len(), 1, "a paused session must not resume nor idle again");
    assert_eq!(ipc_request(&comp, "debug/session", json!({"active": true}))["ok"], true);
    assert!(idle.wait_event("resumed", 1, Duration::from_secs(3)).is_some(), "no resumed when the session comes back");
}

// ext-foreign-toplevel-list-v1: the window list of xdg-desktop-portal-wlr.

/// An `ext_foreign_toplevel_list_v1` client with its own connection and
/// event queue: every handle it got, with its events in order.
mod ext_list_client {
    use std::os::fd::{AsFd, AsRawFd};
    use std::path::Path;
    use std::time::{Duration, Instant};

    use wayland_client::{
        event_created_child,
        globals::{registry_queue_init, GlobalListContents},
        protocol::wl_registry,
        Connection, Dispatch, EventQueue, QueueHandle,
    };
    use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
        ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
        ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
    };

    /// Poll step while waiting for an event.
    const POLL_STEP_MS: i32 = 10;

    /// One handle as the client received it.
    pub struct ListEntry {
        /// The handle.
        pub handle: ExtForeignToplevelHandleV1,
        /// Last `identifier` event.
        pub identifier: String,
        /// Last `title` event.
        pub title: String,
        /// Last `app_id` event.
        pub app_id: String,
        /// `(title, app_id)` as of the last `done` (`None` before the first one).
        pub published: Option<(String, String)>,
        /// Every event of the handle, in order ("identifier", "title", "app_id", "done", "closed").
        pub events: Vec<&'static str>,
        /// True once `closed` came.
        pub closed: bool,
        /// True once the test destroyed the handle object.
        pub destroyed: bool,
    }

    /// Every handle received, in order.
    #[derive(Default)]
    pub struct ListApp {
        pub entries: Vec<ListEntry>,
    }

    impl ListApp {
        /// The handles published (one `done` came) and neither closed nor destroyed.
        pub fn open(&self) -> Vec<&ListEntry> {
            self.entries.iter().filter(|e| !e.closed && !e.destroyed && e.published.is_some()).collect()
        }

        /// The handle with `identifier`, closed or not.
        pub fn by_identifier(&self, identifier: &str) -> Option<&ListEntry> {
            self.entries.iter().find(|e| e.identifier == identifier)
        }
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ListApp {
        /// Globals are bound once at startup: later ones are ignored.
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<ExtForeignToplevelListV1, ()> for ListApp {
        /// Records every new handle; `finished` needs nothing.
        fn event(app: &mut Self, _: &ExtForeignToplevelListV1, event: ext_foreign_toplevel_list_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
                app.entries.push(ListEntry {
                    handle: toplevel,
                    identifier: String::new(),
                    title: String::new(),
                    app_id: String::new(),
                    published: None,
                    events: Vec::new(),
                    closed: false,
                    destroyed: false,
                });
            }
        }

        event_created_child!(ListApp, ExtForeignToplevelListV1, [
            ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
        ]);
    }

    impl Dispatch<ExtForeignToplevelHandleV1, ()> for ListApp {
        /// Records the events of a handle and publishes its fields on `done`.
        fn event(app: &mut Self, handle: &ExtForeignToplevelHandleV1, event: ext_foreign_toplevel_handle_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            use ext_foreign_toplevel_handle_v1::Event;
            let Some(entry) = app.entries.iter_mut().find(|e| &e.handle == handle) else { panic!("event for an unknown handle") };
            assert!(!entry.closed, "event {event:?} after closed");
            match event {
                Event::Identifier { identifier } => {
                    entry.identifier = identifier;
                    entry.events.push("identifier");
                }
                Event::Title { title } => {
                    entry.title = title;
                    entry.events.push("title");
                }
                Event::AppId { app_id } => {
                    entry.app_id = app_id;
                    entry.events.push("app_id");
                }
                Event::Done => {
                    entry.published = Some((entry.title.clone(), entry.app_id.clone()));
                    entry.events.push("done");
                }
                Event::Closed => {
                    entry.closed = true;
                    entry.events.push("closed");
                }
                _ => entry.events.push("unknown"),
            }
        }
    }

    /// The list client: its queue, the list it bound and what it received.
    pub struct ListClient {
        conn: Connection,
        queue: EventQueue<ListApp>,
        _list: ExtForeignToplevelListV1,
        pub app: ListApp,
    }

    impl ListClient {
        /// Connects to the Wayland socket `socket`, binds
        /// `ext_foreign_toplevel_list_v1` and reads the initial handles.
        pub fn new(socket: &Path) -> ListClient {
            let conn = crate::common::connect_path(socket);
            let (globals, queue) = registry_queue_init::<ListApp>(&conn).expect("registry");
            let qh = queue.handle();
            let list = globals.bind::<ExtForeignToplevelListV1, _, _>(&qh, 1..=1, ()).expect("ext_foreign_toplevel_list_v1");
            let mut client = ListClient { conn, queue, _list: list, app: ListApp::default() };
            client.roundtrip();
            client
        }

        /// Sends a sync and handles every event up to its answer.
        pub fn roundtrip(&mut self) {
            self.queue.roundtrip(&mut self.app).expect("roundtrip");
        }

        /// Waits at most `timeout` until `done` is true for what was received.
        pub fn wait_until(&mut self, timeout: Duration, done: impl Fn(&ListApp) -> bool) -> bool {
            let end = Instant::now() + timeout;
            loop {
                self._read_once();
                if done(&self.app) { return true; }
                if Instant::now() >= end { return false; }
            }
        }

        /// Destroys the handle object with `identifier` (the client is done with it).
        pub fn destroy_handle(&mut self, identifier: &str) {
            let Some(entry) = self.app.entries.iter_mut().find(|e| e.identifier == identifier) else { panic!("no handle {identifier}") };
            entry.handle.destroy();
            entry.destroyed = true;
            self.roundtrip();
        }

        /// Dispatches what is queued, then reads the socket for at most one poll step.
        fn _read_once(&mut self) {
            self.queue.flush().expect("flush");
            self.queue.dispatch_pending(&mut self.app).expect("dispatch");
            let Some(guard) = self.queue.prepare_read() else { return };
            let mut fd = libc::pollfd { fd: self.conn.as_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd for the duration of the call.
            let ready = unsafe { libc::poll(&mut fd, 1, POLL_STEP_MS) };
            if ready > 0 {
                let _ = guard.read();
            }
            self.queue.dispatch_pending(&mut self.app).expect("dispatch");
        }
    }
}

/// How long the ext-foreign-toplevel-list tests wait for an event.
const EXT_LIST_TIMEOUT: Duration = Duration::from_secs(3);

/// `(foreign_id, title, app_id)` of every `windows/list` entry, in stack order.
fn listed_foreign_ids(comp: &Compositor) -> Vec<(String, String, String)> {
    let reply = ipc_request(comp, "windows/list", json!({}));
    let windows = reply["windows"].as_array().unwrap_or_else(|| panic!("windows/list refused: {reply}"));
    windows
        .iter()
        .map(|w| {
            let text = |k: &str| w[k].as_str().unwrap_or_else(|| panic!("no string {k} in {w}")).to_string();
            (text("foreign_id"), text("title"), text("app_id"))
        })
        .collect()
}

/// `(identifier, title, app_id)` of the open handles of `list`, sorted.
fn open_handles(list: &ext_list_client::ListClient) -> Vec<(String, String, String)> {
    let mut open: Vec<(String, String, String)> = list
        .app
        .open()
        .iter()
        .filter_map(|e| e.published.clone().map(|(title, app_id)| (e.identifier.clone(), title, app_id)))
        .collect();
    open.sort();
    open
}

/// `listed_foreign_ids`, sorted.
fn sorted_foreign_ids(comp: &Compositor) -> Vec<(String, String, String)> {
    let mut listed = listed_foreign_ids(comp);
    listed.sort();
    listed
}

#[test]
fn ext_foreign_toplevel_list_has_one_handle_per_window_with_the_ipc_foreign_id() {
    let comp = Compositor::start();
    let mut early = ext_list_client::ListClient::new(&comp.socket);
    assert!(early.app.entries.is_empty(), "no window yet");
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    a.xdg().set_title("Lister".into());
    a.xdg().set_app_id("opusdm-lister".into());
    a.wl_surface().commit();
    let b = c.map_toplevel((300, 200));
    b.xdg().set_app_id("foot".into());
    b.wl_surface().commit();
    c.roundtrip();
    let listed = sorted_foreign_ids(&comp);
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert!(listed.iter().all(|(id, _, _)| !id.is_empty()), "{listed:?}");
    let late = ext_list_client::ListClient::new(&comp.socket);
    assert_eq!(open_handles(&late), listed, "a client bound after the windows mapped");
    assert!(early.wait_until(EXT_LIST_TIMEOUT, |app| app.open().len() == 2), "the early client got no handle per window");
    assert!(early.wait_until(EXT_LIST_TIMEOUT, |app| {
        let mut open: Vec<(String, String, String)> =
            app.open().iter().filter_map(|e| e.published.clone().map(|(t, a)| (e.identifier.clone(), t, a))).collect();
        open.sort();
        open == listed
    }), "a client bound before the windows mapped: {:?} vs {listed:?}", open_handles(&early));
    assert!(listed.iter().any(|(_, t, a)| t == "Lister" && a == "opusdm-lister"), "{listed:?}");
}

#[test]
fn an_ext_foreign_toplevel_title_change_sends_title_and_done_and_closing_sends_closed() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut list = ext_list_client::ListClient::new(&comp.socket);
    let open = open_handles(&list);
    assert_eq!(open.len(), 1, "{open:?}");
    let identifier = open[0].0.clone();
    let before = list.app.by_identifier(&identifier).map_or(0, |e| e.events.len());
    w.xdg().set_title("renamed".into());
    w.wl_surface().commit();
    c.roundtrip();
    let renamed = list.wait_until(EXT_LIST_TIMEOUT, |app| {
        app.by_identifier(&identifier).is_some_and(|e| e.published.as_ref().is_some_and(|(t, _)| t == "renamed"))
    });
    assert!(renamed, "no title + done for the new title");
    let events: Vec<&str> = list.app.by_identifier(&identifier).map(|e| e.events[before..].to_vec()).unwrap_or_default();
    assert_eq!(events, vec!["title", "done"], "a title change is title + done");
    assert_eq!(listed_foreign_ids(&comp)[0].0, identifier, "the identifier is stable for the life of the window");
    drop(w);
    c.roundtrip();
    let closed = list.wait_until(EXT_LIST_TIMEOUT, |app| app.by_identifier(&identifier).is_some_and(|e| e.closed));
    assert!(closed, "a destroyed window must close its handle");
    assert!(listed_foreign_ids(&comp).is_empty());
}

#[test]
fn ext_foreign_toplevel_list_shows_minimized_windows_and_windows_of_other_desktops() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _a = c.map_toplevel((400, 300));
    let _b = c.map_toplevel((400, 300));
    let mut list = ext_list_client::ListClient::new(&comp.socket);
    let before = open_handles(&list);
    assert_eq!(before.len(), 2, "{before:?}");
    let ids: Vec<u64> = ipc_request(&comp, "windows/list", json!({}))["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .map(|w| w["id"].as_u64().expect("id"))
        .collect();
    assert_eq!(ipc_request(&comp, "window/minimize", json!({"id": ids[0], "state": true}))["ok"], true);
    assert_eq!(ipc_request(&comp, "window/move-to-desktop", json!({"id": ids[1], "desktop": 2}))["ok"], true);
    list.roundtrip();
    assert_eq!(open_handles(&list), before, "hidden windows keep their handles and identifiers");
    assert!(list.app.entries.iter().all(|e| !e.closed), "no handle closed");
    assert_eq!(sorted_foreign_ids(&comp), before);
    let fresh = ext_list_client::ListClient::new(&comp.socket);
    assert_eq!(open_handles(&fresh), before, "a new client sees the hidden windows too");
}

#[test]
fn an_unmapped_xdg_window_closes_its_ext_handle_and_gets_a_new_one_when_it_maps_again() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut list = ext_list_client::ListClient::new(&comp.socket);
    let first = open_handles(&list)[0].0.clone();
    c.unmap(&w);
    assert!(list.wait_until(EXT_LIST_TIMEOUT, |app| app.by_identifier(&first).is_some_and(|e| e.closed)), "unmap must close the handle");
    assert!(listed_foreign_ids(&comp).is_empty());
    assert!(c.remap(&w));
    assert!(list.wait_until(EXT_LIST_TIMEOUT, |app| app.open().len() == 1), "the mapped window gets a handle again");
    let second = open_handles(&list)[0].0.clone();
    assert_ne!(second, first, "a closed handle is never reused");
    assert_eq!(listed_foreign_ids(&comp)[0].0, second);
}

#[test]
fn a_client_that_destroys_its_ext_handle_first_leaves_the_compositor_working() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut list = ext_list_client::ListClient::new(&comp.socket);
    let identifier = open_handles(&list)[0].0.clone();
    list.destroy_handle(&identifier);
    w.xdg().set_title("after destroy".into());
    w.wl_surface().commit();
    c.roundtrip();
    list.roundtrip();
    drop(w);
    c.roundtrip();
    list.roundtrip();
    assert!(listed_foreign_ids(&comp).is_empty());
    let _w2 = c.map_toplevel((400, 300));
    assert!(list.wait_until(EXT_LIST_TIMEOUT, |app| app.open().len() == 1), "the list still announces new windows");
    assert_eq!(open_handles(&list)[0].0, listed_foreign_ids(&comp)[0].0);
}

#[test]
fn an_x11_window_has_an_ext_handle_that_closes_on_unmap_and_is_new_when_it_maps_again() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
    use x11rb::wrapper::ConnectionExt as _;
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("x11 listed"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let listed = wait_listed(&comp, "x11 listed");
    let foreign_id = listed["foreign_id"].as_str().unwrap_or_default().to_string();
    assert!(!foreign_id.is_empty(), "{listed}");
    let mut list = ext_list_client::ListClient::new(&comp.socket);
    let open = open_handles(&list);
    assert_eq!(open.iter().map(|(id, t, _)| (id.as_str(), t.as_str())).collect::<Vec<_>>(), vec![(foreign_id.as_str(), "x11 listed")]);
    x.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, b"x11 renamed").expect("WM_NAME");
    x.conn.flush().expect("flush");
    let renamed = list.wait_until(X11_TIMEOUT, |app| {
        app.by_identifier(&foreign_id).is_some_and(|e| e.published.as_ref().is_some_and(|(t, _)| t == "x11 renamed"))
    });
    assert!(renamed, "the X11 title change reached the handle");
    x.conn.unmap_window(win).expect("unmap");
    x.conn.flush().expect("flush");
    assert!(list.wait_until(X11_TIMEOUT, |app| app.by_identifier(&foreign_id).is_some_and(|e| e.closed)), "unmap must close the handle");
    x.conn.map_window(win).expect("map");
    x.conn.flush().expect("flush");
    assert!(list.wait_until(X11_TIMEOUT, |app| app.open().len() == 1), "the X11 window mapped again gets a handle");
    let again = open_handles(&list)[0].0.clone();
    assert_ne!(again, foreign_id, "a new WindowId, a new handle");
    assert_eq!(wait_listed(&comp, "x11 renamed")["foreign_id"], again.as_str());
}

/// A raw ext-image-copy-capture client (and a wlr-screencopy one for the
/// pause carry test): binds every `wl_output` (by name), the output source
/// manager and the copy capture manager, and records every session and
/// frame event. Buffers are shm files of the test (read back with
/// `read_at`, no mapping).
mod image_capture_client {
    use std::collections::HashMap;
    use std::fs::File;
    use std::os::fd::{AsFd, AsRawFd};
    use std::os::unix::fs::FileExt;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use wayland_client::{
        backend::ObjectId,
        event_created_child,
        globals::{registry_queue_init, GlobalListContents},
        protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool},
        Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    };
    use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
        ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
        ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
    };
    use wayland_protocols::ext::image_capture_source::v1::client::{
        ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    };
    use wayland_protocols::ext::image_copy_capture::v1::client::{
        ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
        ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
        ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
    };
    use wayland_protocols_wlr::screencopy::v1::client::{
        zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
        zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
    };

    /// Poll step while waiting for an event.
    const POLL_STEP_MS: i32 = 10;

    /// Byte a buffer is filled with before the capture, so a pixel the
    /// compositor did not write is visible.
    const FILL: u8 = 0x55;

    /// What a session told the client so far.
    #[derive(Debug, Clone, Default)]
    pub struct SessionEvents {
        /// Every `buffer_size`, in order.
        pub sizes: Vec<(u32, u32)>,
        /// Every `shm_format` code, in order.
        pub shm_formats: Vec<u32>,
        /// Number of `dmabuf_device` / `dmabuf_format` events.
        pub dmabuf: u32,
        /// Number of `done` events.
        pub done: u32,
        /// True once `stopped` came.
        pub stopped: bool,
    }

    /// What a frame told the client so far.
    #[derive(Debug, Clone, Default)]
    pub struct FrameEvents {
        /// The `transform` code.
        pub transform: Option<u32>,
        /// Every `damage` box.
        pub damage: Vec<(i32, i32, i32, i32)>,
        /// A `presentation_time` came.
        pub presented: bool,
        /// A `ready` came.
        pub ready: bool,
        /// The `failed` reason code.
        pub failed: Option<u32>,
    }

    /// What a wlr-screencopy frame told the client so far.
    #[derive(Debug, Clone, Default)]
    pub struct ScreencopyEvents {
        /// The `buffer` event: width and height.
        pub buffer: Option<(u32, u32)>,
        /// `buffer_done` came.
        pub buffer_done: bool,
        /// `ready` came.
        pub ready: bool,
        /// `failed` came.
        pub failed: bool,
    }

    /// Every event received, by object id.
    #[derive(Default)]
    pub struct CaptureApp {
        /// Output name by `wl_output` id (v4 `name` event).
        names: HashMap<ObjectId, String>,
        pub sessions: HashMap<ObjectId, SessionEvents>,
        pub frames: HashMap<ObjectId, FrameEvents>,
        pub screencopies: HashMap<ObjectId, ScreencopyEvents>,
        /// Every ext-foreign-toplevel handle received: the handle, its
        /// identifier and whether `closed` came.
        pub handles: Vec<(ExtForeignToplevelHandleV1, String, bool)>,
    }

    /// A shm buffer of the test: the file, the pool and the buffer.
    pub struct ShmBuffer {
        file: File,
        _pool: wl_shm_pool::WlShmPool,
        pub buffer: wl_buffer::WlBuffer,
        stride: i32,
        height: i32,
    }

    impl ShmBuffer {
        /// The bytes of the buffer now (rows of `stride` bytes).
        pub fn bytes(&self) -> Vec<u8> {
            let mut out = vec![0u8; usize::try_from(self.stride * self.height).expect("size")];
            self.file.read_exact_at(&mut out, 0).expect("read the shm file");
            out
        }
    }

    /// A capture session and its last frame.
    pub struct Session {
        pub session: ExtImageCopyCaptureSessionV1,
        _source: ExtImageCaptureSourceV1,
    }

    /// A frame with the buffer it was given.
    pub struct Frame {
        pub frame: ExtImageCopyCaptureFrameV1,
        pub buffer: Option<ShmBuffer>,
    }

    /// The capture client.
    pub struct CaptureClient {
        conn: Connection,
        queue: EventQueue<CaptureApp>,
        qh: QueueHandle<CaptureApp>,
        outputs: Vec<wl_output::WlOutput>,
        shm: wl_shm::WlShm,
        pub sources: ExtOutputImageCaptureSourceManagerV1,
        pub manager: ExtImageCopyCaptureManagerV1,
        screencopy: ZwlrScreencopyManagerV1,
        /// The toplevel source manager (`None` when the compositor has none).
        toplevel_sources: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
        /// The ext-foreign-toplevel list, for the handles of the toplevel sources.
        _list: Option<ExtForeignToplevelListV1>,
        pub app: CaptureApp,
    }

    impl CaptureClient {
        /// Connects to `socket` and binds the outputs, `wl_shm`, both
        /// capture globals (version 1) and the screencopy manager.
        pub fn new(socket: &Path) -> CaptureClient {
            let conn = crate::common::connect_path(socket);
            let (globals, queue) = registry_queue_init::<CaptureApp>(&conn).expect("registry");
            let qh = queue.handle();
            let outputs: Vec<wl_output::WlOutput> = globals
                .contents()
                .clone_list()
                .iter()
                .filter(|g| g.interface == "wl_output")
                .map(|g| globals.registry().bind::<wl_output::WlOutput, _, _>(g.name, g.version.min(4), &qh, ()))
                .collect();
            let shm = globals.bind::<wl_shm::WlShm, _, _>(&qh, 1..=1, ()).expect("wl_shm");
            let sources = globals.bind::<ExtOutputImageCaptureSourceManagerV1, _, _>(&qh, 1..=1, ()).expect("ext_output_image_capture_source_manager_v1");
            let manager = globals.bind::<ExtImageCopyCaptureManagerV1, _, _>(&qh, 1..=1, ()).expect("ext_image_copy_capture_manager_v1");
            let screencopy = globals.bind::<ZwlrScreencopyManagerV1, _, _>(&qh, 3..=3, ()).expect("zwlr_screencopy_manager_v1");
            let toplevel_sources = globals.bind::<ExtForeignToplevelImageCaptureSourceManagerV1, _, _>(&qh, 1..=1, ()).ok();
            let list = globals.bind::<ExtForeignToplevelListV1, _, _>(&qh, 1..=1, ()).ok();
            let mut client =
                CaptureClient { conn, queue, qh, outputs, shm, sources, manager, screencopy, toplevel_sources, _list: list, app: CaptureApp::default() };
            client.roundtrip();
            client
        }

        /// Sends a sync and handles every event up to its answer.
        pub fn roundtrip(&mut self) {
            self.queue.roundtrip(&mut self.app).expect("roundtrip");
        }

        /// The bound `wl_output` named `name`.
        pub fn output(&self, name: &str) -> wl_output::WlOutput {
            let found = self.outputs.iter().find(|o| self.app.names.get(&o.id()).is_some_and(|n| n == name));
            found.cloned().unwrap_or_else(|| panic!("no wl_output named {name}: {:?}", self.app.names))
        }

        /// A session on the output `name` (`paint_cursors` or not); waits
        /// for its first `done` or `stopped`.
        pub fn session(&mut self, name: &str, paint_cursors: bool) -> Session {
            let output = self.output(name);
            let source = self.sources.create_source(&output, &self.qh, ());
            let options = if paint_cursors {
                ext_image_copy_capture_manager_v1::Options::PaintCursors
            } else {
                ext_image_copy_capture_manager_v1::Options::empty()
            };
            let session = self.manager.create_session(&source, options, &self.qh, ());
            self.app.sessions.insert(session.id(), SessionEvents::default());
            let id = session.id();
            let ok = self.wait_until(Duration::from_secs(3), |app| app.sessions.get(&id).is_some_and(|s| s.done > 0 || s.stopped));
            assert!(ok, "the session got neither done nor stopped");
            Session { session, _source: source }
        }

        /// The version of the toplevel source manager the client bound (0: none).
        pub fn toplevel_sources_version(&self) -> u32 {
            self.toplevel_sources.as_ref().map_or(0, Proxy::version)
        }

        /// A session (no options) on the toplevel whose ext-foreign-toplevel
        /// handle has `identifier` (waited for, closed or not); waits for its
        /// first `done` or `stopped`.
        pub fn toplevel_session(&mut self, identifier: &str) -> Session {
            let wanted = identifier.to_string();
            let known = self.wait_until(Duration::from_secs(3), |app| app.handles.iter().any(|(_, id, _)| *id == wanted));
            assert!(known, "no ext-foreign-toplevel handle {identifier}");
            let handle = self.app.handles.iter().find(|(_, id, _)| *id == wanted).map(|(h, _, _)| h.clone()).expect("handle");
            let manager = self.toplevel_sources.as_ref().expect("ext_foreign_toplevel_image_capture_source_manager_v1");
            let source = manager.create_source(&handle, &self.qh, ());
            let session = self.manager.create_session(&source, ext_image_copy_capture_manager_v1::Options::empty(), &self.qh, ());
            self.app.sessions.insert(session.id(), SessionEvents::default());
            let id = session.id();
            let ok = self.wait_until(Duration::from_secs(3), |app| app.sessions.get(&id).is_some_and(|s| s.done > 0 || s.stopped));
            assert!(ok, "the toplevel session got neither done nor stopped");
            Session { session, _source: source }
        }

        /// True once `closed` came on the handle with `identifier`.
        pub fn handle_closed(&self, identifier: &str) -> bool {
            self.app.handles.iter().any(|(_, id, closed)| id == identifier && *closed)
        }

        /// Waits at most `timeout` for `stopped` on `session`. True when it came.
        pub fn wait_stopped(&mut self, session: &Session, timeout: Duration) -> bool {
            let id = session.session.id();
            self.wait_until(timeout, |app| app.sessions.get(&id).is_some_and(|s| s.stopped))
        }

        /// Waits at most `timeout` until `session` got `count` `done` events.
        pub fn wait_done(&mut self, session: &Session, count: u32, timeout: Duration) -> bool {
            let id = session.session.id();
            self.wait_until(timeout, |app| app.sessions.get(&id).is_some_and(|s| s.done >= count))
        }

        /// A session on the output `name` with the raw option bits `bits`
        /// (unknown bits included), without waiting for any event.
        pub fn session_with_bits(&mut self, name: &str, bits: u32) -> Session {
            let output = self.output(name);
            let source = self.sources.create_source(&output, &self.qh, ());
            let options = ext_image_copy_capture_manager_v1::Options::from_bits_retain(bits);
            let session = self.manager.create_session(&source, options, &self.qh, ());
            self.app.sessions.insert(session.id(), SessionEvents::default());
            self.conn.flush().expect("flush");
            Session { session, _source: source }
        }

        /// True when the next roundtrip fails: the compositor ended the
        /// client with a protocol error.
        pub fn ended_by_protocol_error(&mut self) -> bool {
            let _ = self.conn.flush();
            self.queue.roundtrip(&mut self.app).is_err()
        }

        /// What `session` told the client so far.
        pub fn session_events(&self, session: &Session) -> SessionEvents {
            self.app.sessions.get(&session.session.id()).cloned().expect("known session")
        }

        /// A new frame of `session`.
        pub fn frame(&mut self, session: &Session) -> Frame {
            let frame = session.session.create_frame(&self.qh, ());
            self.app.frames.insert(frame.id(), FrameEvents::default());
            Frame { frame, buffer: None }
        }

        /// A new shm buffer of `size` and `format` (stride `width * 4`),
        /// filled with `FILL`.
        pub fn buffer(&mut self, size: (i32, i32), format: wl_shm::Format) -> ShmBuffer {
            let stride = size.0 * 4;
            let len = usize::try_from(stride * size.1).expect("size");
            let file = tempfile::tempfile().expect("shm file");
            file.write_all_at(&vec![FILL; len], 0).expect("fill the shm file");
            let pool = self.shm.create_pool(file.as_fd(), stride * size.1, &self.qh, ());
            let buffer = pool.create_buffer(0, size.0, size.1, stride, format, &self.qh, ());
            ShmBuffer { file, _pool: pool, buffer, stride, height: size.1 }
        }

        /// Attaches a new buffer of `size` and `format`, damages it whole
        /// and sends `capture`, without waiting.
        pub fn send_capture(&mut self, frame: &mut Frame, size: (i32, i32), format: wl_shm::Format) {
            let buffer = self.buffer(size, format);
            frame.frame.attach_buffer(&buffer.buffer);
            frame.frame.damage_buffer(0, 0, size.0, size.1);
            frame.frame.capture();
            frame.buffer = Some(buffer);
            self.conn.flush().expect("flush");
        }

        /// What `frame` told the client so far.
        pub fn frame_events(&self, frame: &Frame) -> FrameEvents {
            self.app.frames.get(&frame.frame.id()).cloned().expect("known frame")
        }

        /// Waits at most `timeout` for `ready` or `failed` on `frame`. True when one came.
        pub fn wait_answer(&mut self, frame: &Frame, timeout: Duration) -> bool {
            let id = frame.frame.id();
            self.wait_until(timeout, |app| app.frames.get(&id).is_some_and(|f| f.ready || f.failed.is_some()))
        }

        /// Destroys `frame` (its buffer goes with it).
        pub fn destroy_frame(&mut self, frame: Frame) {
            frame.frame.destroy();
            drop(frame.buffer);
            self.conn.flush().expect("flush");
        }

        /// A whole frame of `session` into a buffer of `size` (Xrgb8888):
        /// the events and, on `ready`, the bytes. The frame is destroyed.
        pub fn capture(&mut self, session: &Session, size: (i32, i32)) -> (FrameEvents, Option<Vec<u8>>) {
            let mut frame = self.frame(session);
            self.send_capture(&mut frame, size, wl_shm::Format::Xrgb8888);
            assert!(self.wait_answer(&frame, Duration::from_secs(3)), "the frame got neither ready nor failed");
            let events = self.frame_events(&frame);
            let bytes = events.ready.then(|| frame.buffer.as_ref().expect("buffer").bytes());
            self.destroy_frame(frame);
            (events, bytes)
        }

        /// A wlr-screencopy frame of the output `name` with `copy` sent
        /// into a buffer of the announced size, without waiting for the answer.
        pub fn screencopy_send(&mut self, name: &str) -> (ZwlrScreencopyFrameV1, ShmBuffer) {
            let output = self.output(name);
            let frame = self.screencopy.capture_output(0, &output, &self.qh, ());
            self.app.screencopies.insert(frame.id(), ScreencopyEvents::default());
            let id = frame.id();
            assert!(self.wait_until(Duration::from_secs(3), |app| app.screencopies.get(&id).is_some_and(|e| e.buffer_done || e.failed)));
            let (w, h) = self.app.screencopies.get(&id).and_then(|e| e.buffer).expect("buffer event");
            let buffer = self.buffer((w as i32, h as i32), wl_shm::Format::Xrgb8888);
            frame.copy(&buffer.buffer);
            self.conn.flush().expect("flush");
            (frame, buffer)
        }

        /// Waits at most `timeout` until `done` is true for what was received.
        pub fn wait_until(&mut self, timeout: Duration, done: impl Fn(&CaptureApp) -> bool) -> bool {
            let end = Instant::now() + timeout;
            loop {
                self._read_once();
                if done(&self.app) { return true; }
                if Instant::now() >= end { return false; }
            }
        }

        /// Dispatches what is queued, then reads the socket for at most one poll step.
        fn _read_once(&mut self) {
            self.queue.flush().expect("flush");
            self.queue.dispatch_pending(&mut self.app).expect("dispatch");
            let Some(guard) = self.queue.prepare_read() else { return };
            let mut fd = libc::pollfd { fd: self.conn.as_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd for the duration of the call.
            let ready = unsafe { libc::poll(&mut fd, 1, POLL_STEP_MS) };
            if ready > 0 {
                let _ = guard.read();
            }
            self.queue.dispatch_pending(&mut self.app).expect("dispatch");
        }
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for CaptureApp {
        /// Globals are bound once at startup: later ones are ignored.
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<wl_output::WlOutput, ()> for CaptureApp {
        /// Records the output name.
        fn event(app: &mut Self, output: &wl_output::WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let wl_output::Event::Name { name } = event {
                app.names.insert(output.id(), name);
            }
        }
    }

    impl Dispatch<wl_shm::WlShm, ()> for CaptureApp {
        /// The format list is not used.
        fn event(_: &mut Self, _: &wl_shm::WlShm, _: wl_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<wl_shm_pool::WlShmPool, ()> for CaptureApp {
        /// No events.
        fn event(_: &mut Self, _: &wl_shm_pool::WlShmPool, _: wl_shm_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<wl_buffer::WlBuffer, ()> for CaptureApp {
        /// `release` is unused by the capture protocols.
        fn event(_: &mut Self, _: &wl_buffer::WlBuffer, _: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for CaptureApp {
        /// No events.
        fn event(_: &mut Self, _: &ExtOutputImageCaptureSourceManagerV1, _: <ExtOutputImageCaptureSourceManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for CaptureApp {
        /// No events.
        fn event(
            _: &mut Self,
            _: &ExtForeignToplevelImageCaptureSourceManagerV1,
            _: <ExtForeignToplevelImageCaptureSourceManagerV1 as Proxy>::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<ExtForeignToplevelListV1, ()> for CaptureApp {
        /// Records every new handle; `finished` needs nothing.
        fn event(app: &mut Self, _: &ExtForeignToplevelListV1, event: ext_foreign_toplevel_list_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
                app.handles.push((toplevel, String::new(), false));
            }
        }

        event_created_child!(CaptureApp, ExtForeignToplevelListV1, [
            ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
        ]);
    }

    impl Dispatch<ExtForeignToplevelHandleV1, ()> for CaptureApp {
        /// Records the identifier and the `closed` of a handle.
        fn event(app: &mut Self, handle: &ExtForeignToplevelHandleV1, event: ext_foreign_toplevel_handle_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            let Some(entry) = app.handles.iter_mut().find(|(h, _, _)| h == handle) else { panic!("event for an unknown handle") };
            match event {
                ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => entry.1 = identifier,
                ext_foreign_toplevel_handle_v1::Event::Closed => entry.2 = true,
                _ => {}
            }
        }
    }

    impl Dispatch<ExtImageCaptureSourceV1, ()> for CaptureApp {
        /// No events.
        fn event(_: &mut Self, _: &ExtImageCaptureSourceV1, _: <ExtImageCaptureSourceV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for CaptureApp {
        /// No events.
        fn event(_: &mut Self, _: &ExtImageCopyCaptureManagerV1, _: ext_image_copy_capture_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for CaptureApp {
        /// Records the session events.
        fn event(app: &mut Self, session: &ExtImageCopyCaptureSessionV1, event: ext_image_copy_capture_session_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            use ext_image_copy_capture_session_v1::Event;
            let entry = app.sessions.entry(session.id()).or_default();
            match event {
                Event::BufferSize { width, height } => entry.sizes.push((width, height)),
                Event::ShmFormat { format } => entry.shm_formats.push(match format {
                    WEnum::Value(f) => f as u32,
                    WEnum::Unknown(f) => f,
                }),
                Event::DmabufDevice { .. } | Event::DmabufFormat { .. } => entry.dmabuf += 1,
                Event::Done => entry.done += 1,
                Event::Stopped => entry.stopped = true,
                _ => {}
            }
        }
    }

    impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for CaptureApp {
        /// Records the frame events; nothing may follow `ready` or `failed`.
        fn event(app: &mut Self, frame: &ExtImageCopyCaptureFrameV1, event: ext_image_copy_capture_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            use ext_image_copy_capture_frame_v1::Event;
            let entry = app.frames.entry(frame.id()).or_default();
            assert!(!entry.ready && entry.failed.is_none(), "event {event:?} after the answer");
            match event {
                Event::Transform { transform } => entry.transform = Some(match transform {
                    WEnum::Value(t) => t as u32,
                    WEnum::Unknown(t) => t,
                }),
                Event::Damage { x, y, width, height } => entry.damage.push((x, y, width, height)),
                Event::PresentationTime { .. } => entry.presented = true,
                Event::Ready => entry.ready = true,
                Event::Failed { reason } => entry.failed = Some(match reason {
                    WEnum::Value(r) => r as u32,
                    WEnum::Unknown(r) => r,
                }),
                _ => {}
            }
        }
    }

    impl Dispatch<ZwlrScreencopyManagerV1, ()> for CaptureApp {
        /// No events.
        fn event(_: &mut Self, _: &ZwlrScreencopyManagerV1, _: <ZwlrScreencopyManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<ZwlrScreencopyFrameV1, ()> for CaptureApp {
        /// Records the screencopy frame events.
        fn event(app: &mut Self, frame: &ZwlrScreencopyFrameV1, event: zwlr_screencopy_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            use zwlr_screencopy_frame_v1::Event;
            let entry = app.screencopies.entry(frame.id()).or_default();
            match event {
                Event::Buffer { width, height, .. } => entry.buffer = Some((width, height)),
                Event::BufferDone => entry.buffer_done = true,
                Event::Ready { .. } => entry.ready = true,
                Event::Failed => entry.failed = true,
                _ => {}
            }
        }
    }
}

/// `wl_shm` format code of Argb8888.
const ARGB8888: u32 = 0;

/// `failed` reason `buffer_constraints` of ext_image_copy_capture_frame_v1.
const FAILED_BUFFER_CONSTRAINTS: u32 = 1;

/// `failed` reason `stopped` of ext_image_copy_capture_frame_v1.
const FAILED_STOPPED: u32 = 2;

/// How long a capture that must not be answered is watched.
const NO_ANSWER_WINDOW: Duration = Duration::from_millis(500);

/// How long a capture that must be answered may take.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);

/// What marks the debug `ready` lines of `frame` in the compositor log
/// (`frame <interface>@<id>[`) and how many there are now. Taken before
/// the frame can be answered (frame ids are reused once destroyed).
fn ready_mark(comp: &Compositor, frame: &image_capture_client::Frame) -> (String, usize) {
    let marker = format!("frame {}[", wayland_client::Proxy::id(&frame.frame));
    let count = _ready_lines(comp, &marker).len();
    (marker, count)
}

/// The debug `ready` lines of the frame `marker` so far.
fn _ready_lines(comp: &Compositor, marker: &str) -> Vec<String> {
    comp.log_lines(marker).into_iter().filter(|l| l.contains(" ready (")).collect()
}

/// Waits for `frame` to be `ready` and checks, from the compositor's debug
/// log (a `start_debug`-like compositor), that new content answered it and
/// not the 1 s keepalive (Task 7b): a broken content gate would otherwise
/// still pass through the keepalive.
fn assert_content_ready(comp: &Compositor, c: &mut image_capture_client::CaptureClient, frame: &image_capture_client::Frame, mark: &(String, usize), why: &str) {
    assert!(c.wait_answer(frame, ANSWER_TIMEOUT), "{why}: no answer");
    assert!(c.frame_events(frame).ready, "{why}: {:?}", c.frame_events(frame));
    let (marker, before) = mark;
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    let mut lines = _ready_lines(comp, marker);
    while lines.len() <= *before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        lines = _ready_lines(comp, marker);
    }
    let line = lines.get(*before).unwrap_or_else(|| panic!("{why}: no debug ready line for {marker} (is the compositor started with debug?)"));
    assert!(!line.contains("keepalive"), "{why}: answered by the keepalive, not by new content: {line}");
}

/// A whole frame of `cast` into a buffer of `size`, which must be answered
/// by new content (`assert_content_ready`), not by the keepalive; the
/// bytes on `ready`. The frame is destroyed.
fn capture_content(comp: &Compositor, c: &mut image_capture_client::CaptureClient, cast: &image_capture_client::Session, size: (i32, i32), why: &str) -> Option<Vec<u8>> {
    use wayland_client::protocol::wl_shm::Format;
    let mut frame = c.frame(cast);
    let mark = ready_mark(comp, &frame);
    c.send_capture(&mut frame, size, Format::Xrgb8888);
    assert_content_ready(comp, c, &frame, &mark, why);
    let bytes = frame.buffer.as_ref().map(|b| b.bytes());
    c.destroy_frame(frame);
    bytes
}

#[test]
fn an_image_copy_session_announces_the_output_size_and_the_shm_formats() {
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    assert_eq!(wayland_client::Proxy::version(&c.sources), 1);
    assert_eq!(wayland_client::Proxy::version(&c.manager), 1);
    for paint_cursors in [false, true] {
        let cast = c.session("HEADLESS-1", paint_cursors);
        let events = c.session_events(&cast);
        assert_eq!(events.sizes, vec![(1920, 1080)], "{events:?}");
        let mut formats = events.shm_formats.clone();
        formats.sort_unstable();
        assert_eq!(formats, vec![ARGB8888, XRGB8888], "{events:?}");
        assert_eq!((events.done, events.dmabuf, events.stopped), (1, 0, false), "{events:?}");
    }
}

#[test]
fn an_image_copy_frame_is_ready_with_the_headless_fill() {
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    for paint_cursors in [false, true] {
        let cast = c.session("HEADLESS-1", paint_cursors);
        let (events, bytes) = c.capture(&cast, (1920, 1080));
        assert!(events.ready && events.failed.is_none(), "{events:?}");
        assert_eq!(events.transform, Some(0), "transform normal: {events:?}");
        assert_eq!(events.damage, vec![(0, 0, 1920, 1080)], "{events:?}");
        assert!(events.presented, "{events:?}");
        let bytes = bytes.expect("bytes on ready");
        assert_eq!(bytes.len(), 1920 * 1080 * 4);
        assert_eq!(bytes[..4], HEADLESS_CAPTURE_PIXEL);
        assert_eq!(bytes[bytes.len() - 4..], HEADLESS_CAPTURE_PIXEL, "the last pixel is written too");
    }
}

#[test]
fn an_argb_buffer_is_accepted_too() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (1920, 1080), Format::Argb8888);
    assert!(c.wait_answer(&frame, ANSWER_TIMEOUT));
    assert!(c.frame_events(&frame).ready, "{:?}", c.frame_events(&frame));
}

#[test]
fn a_second_image_copy_frame_waits_for_new_content_on_the_output() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let mut w = TestClient::new(&comp);
    let _first = w.map_toplevel((400, 300));
    let cast = c.session("HEADLESS-1", false);
    assert!(c.capture(&cast, (1920, 1080)).0.ready, "the first frame is always answered");
    let mut frame = c.frame(&cast);
    let mark = ready_mark(&comp, &frame);
    c.send_capture(&mut frame, (1920, 1080), Format::Xrgb8888);
    assert!(!c.wait_answer(&frame, NO_ANSWER_WINDOW), "answered with nothing new: {:?}", c.frame_events(&frame));
    let _second = w.map_toplevel((300, 200)); // a client commits a new buffer on the output
    assert_content_ready(&comp, &mut c, &frame, &mark, "a new window on the output");
    let events = c.frame_events(&frame);
    assert_eq!(events.damage, vec![(0, 0, 1920, 1080)], "{events:?}");
}

#[test]
fn new_content_on_another_output_does_not_answer_a_waiting_frame() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    assert_eq!(c.session_events(&cast).sizes, vec![(1920, 1080)]);
    assert!(c.capture(&cast, (1920, 1080)).0.ready);
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (1920, 1080), Format::Xrgb8888);
    let mut w = TestClient::new(&comp);
    let _on_second = window_on_second(&mut w, &comp);
    assert!(!c.wait_answer(&frame, NO_ANSWER_WINDOW), "a window on HEADLESS-2 answered a HEADLESS-1 frame");
    let other = c.session("HEADLESS-2", false);
    assert_eq!(c.session_events(&other).sizes, vec![(1280, 1024)]);
    assert!(c.capture(&other, (1280, 1024)).0.ready);
}

#[test]
fn the_pointer_wakes_only_a_session_that_paints_cursors() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let plain = c.session("HEADLESS-1", false);
    let cursors = c.session("HEADLESS-1", true);
    assert!(c.capture(&cursors, (1920, 1080)).0.ready);
    let mut cursor_frame = c.frame(&cursors);
    let cursor_mark = ready_mark(&comp, &cursor_frame);
    c.send_capture(&mut cursor_frame, (1920, 1080), Format::Xrgb8888);
    assert!(!c.wait_answer(&cursor_frame, NO_ANSWER_WINDOW), "answered with nothing new");
    // The plain session's last ready comes only now, so its 1 s keepalive
    // is not due within the watch below (Task 7b).
    assert!(c.capture(&plain, (1920, 1080)).0.ready);
    let mut plain_frame = c.frame(&plain);
    c.send_capture(&mut plain_frame, (1920, 1080), Format::Xrgb8888);
    pointer_to(&comp, 700, 500);
    assert_content_ready(&comp, &mut c, &cursor_frame, &cursor_mark, "the pointer moved: the paint_cursors frame is answered");
    assert!(!c.wait_answer(&plain_frame, NO_ANSWER_WINDOW), "the pointer is not in a frame without paint_cursors");
}

#[test]
fn an_image_copy_into_a_wrong_buffer_fails_with_buffer_constraints() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    let (events, bytes) = c.capture(&cast, (100, 100));
    assert_eq!(events.failed, Some(FAILED_BUFFER_CONSTRAINTS), "{events:?}");
    assert!(!events.ready && bytes.is_none());
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (1920, 1079), Format::Xrgb8888);
    assert!(c.wait_answer(&frame, ANSWER_TIMEOUT));
    assert_eq!(c.frame_events(&frame).failed, Some(FAILED_BUFFER_CONSTRAINTS), "one row short");
    c.destroy_frame(frame);
    let (events, _) = c.capture(&cast, (1920, 1080));
    assert!(events.ready, "a failed frame is not a successful one: the next is answered at once: {events:?}");
    c.roundtrip(); // still connected: no protocol error
}

#[test]
fn an_image_copy_frame_during_a_paused_session_is_answered_after_the_resume() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    session(&comp, false);
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (1920, 1080), Format::Xrgb8888);
    assert!(!c.wait_answer(&frame, NO_ANSWER_WINDOW), "answered while paused: {:?}", c.frame_events(&frame));
    session(&comp, true);
    assert!(c.wait_answer(&frame, ANSWER_TIMEOUT), "no answer after the resume");
    assert!(c.frame_events(&frame).ready, "{:?}", c.frame_events(&frame));
    assert!(comp.wait_log("captures paused: 0 held", ANSWER_TIMEOUT), "pause log line expected");
    assert!(comp.wait_log("captures resumed: 1 held", ANSWER_TIMEOUT), "the resume line counts the image copy frame");
}

#[test]
fn removing_the_output_stops_its_image_copy_sessions() {
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let kept = c.session("HEADLESS-1", false);
    let cast = c.session("HEADLESS-2", true);
    assert!(c.capture(&cast, (1280, 1024)).0.ready);
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    let id = cast.session.clone();
    assert!(c.wait_until(ANSWER_TIMEOUT, |app| app.sessions.get(&wayland_client::Proxy::id(&id)).is_some_and(|s| s.stopped)), "stopped expected");
    assert_eq!(comp.log_count("image copy: session"), 1, "one log line for the stop");
    let (events, _) = c.capture(&cast, (1280, 1024));
    assert_eq!(events.failed, Some(FAILED_STOPPED), "a frame of a stopped session: {events:?}");
    assert!(!c.session_events(&kept).stopped, "the session of the other output goes on");
    assert!(c.capture(&kept, (1920, 1080)).0.ready);
}

#[test]
fn an_output_removed_during_a_pause_fails_the_screencopy_and_stops_the_image_copy_session() {
    use wayland_client::protocol::wl_shm::Format;
    let mut comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-2", false);
    session(&comp, false);
    let (copy, _copy_buffer) = c.screencopy_send("HEADLESS-2");
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (1280, 1024), Format::Xrgb8888);
    c.roundtrip();
    assert!(comp.wait_log("captures paused: 0 held", ANSWER_TIMEOUT));
    assert_eq!(debug_outputs(&comp, json!({"remove": "HEADLESS-2"}))["ok"], true);
    let id = cast.session.clone();
    assert!(c.wait_until(ANSWER_TIMEOUT, |app| app.sessions.get(&wayland_client::Proxy::id(&id)).is_some_and(|s| s.stopped)), "stopped while paused");
    assert!(c.wait_answer(&frame, ANSWER_TIMEOUT));
    assert_eq!(c.frame_events(&frame).failed, Some(FAILED_STOPPED), "{:?}", c.frame_events(&frame));
    let copy_id = wayland_client::Proxy::id(&copy);
    assert!(!c.wait_until(NO_ANSWER_WINDOW, |app| app.screencopies.get(&copy_id).is_some_and(|e| e.ready || e.failed)), "the screencopy waits for the resume");
    session(&comp, true);
    assert!(c.wait_until(ANSWER_TIMEOUT, |app| app.screencopies.get(&copy_id).is_some_and(|e| e.failed)), "the screencopy of the removed output fails");
    assert_eq!(comp.log_count("image copy: session"), 1, "one log line for the stop");
    assert!(comp.wait_log("captures resumed: 1 held", ANSWER_TIMEOUT), "only the screencopy was still held");
    assert!(comp.is_running());
}

#[test]
fn an_image_copy_frame_destroyed_before_servicing_leaves_the_compositor_running() {
    use wayland_client::protocol::wl_shm::Format;
    let mut comp = Compositor::start_debug();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    session(&comp, false);
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (1920, 1080), Format::Xrgb8888);
    c.roundtrip();
    c.destroy_frame(frame);
    c.roundtrip();
    // A client that dies with a frame queued.
    let mut dying = image_capture_client::CaptureClient::new(&comp.socket);
    let other = dying.session("HEADLESS-1", true);
    let mut queued = dying.frame(&other);
    dying.send_capture(&mut queued, (1920, 1080), Format::Xrgb8888);
    dying.roundtrip();
    drop(queued);
    drop(other);
    drop(dying);
    session(&comp, true);
    assert!(comp.wait_log("captures resumed: ", ANSWER_TIMEOUT));
    let (events, _) = c.capture(&cast, (1920, 1080));
    assert!(events.ready, "a new frame after a destroyed one is answered: {events:?}");
    assert!(comp.is_running());
}

#[test]
fn a_second_frame_of_one_session_is_a_protocol_error() {
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    let _frame = c.frame(&cast);
    let _again = c.frame(&cast);
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.roundtrip()));
    assert!(failed.is_err(), "duplicate_frame must end the client");
}

/// Task 7c: frame A of `cast` answered `ready` and kept alive; frame B of
/// the same session is accepted (no `duplicate_frame`, as wlroots: an
/// answered frame frees the session) and answered `ready`; A destroyed
/// while B waits does not disturb B; then frame C after B is destroyed.
fn assert_answered_frame_frees_the_session(comp: &Compositor, c: &mut image_capture_client::CaptureClient, cast: &image_capture_client::Session, size: (i32, i32)) {
    use wayland_client::protocol::wl_shm::Format;
    let mut a = c.frame(cast);
    c.send_capture(&mut a, size, Format::Xrgb8888);
    assert!(c.wait_answer(&a, ANSWER_TIMEOUT), "frame A got no answer");
    assert!(c.frame_events(&a).ready, "frame A: {:?}", c.frame_events(&a));
    let mut b = c.frame(cast);
    c.send_capture(&mut b, size, Format::Xrgb8888);
    c.roundtrip(); // no duplicate_frame: the client is still connected
    // Nothing new on the source: B waits for the keepalive; A goes meanwhile.
    c.destroy_frame(a);
    c.roundtrip();
    assert!(c.wait_answer(&b, KEEPALIVE_ANSWER), "frame B got no answer after A was destroyed");
    assert!(c.frame_events(&b).ready, "frame B: {:?}", c.frame_events(&b));
    c.destroy_frame(b);
    let (events, _) = c.capture(cast, size);
    assert!(events.ready, "frame C: {events:?}");
    c.roundtrip();
    assert!(comp.log_lines("protocol error").is_empty(), "no protocol error expected: {:?}", comp.log_lines("protocol error"));
}

#[test]
fn a_ready_frame_kept_alive_does_not_block_the_next_output_frame() {
    let mut comp = Compositor::start_debug();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    assert_answered_frame_frees_the_session(&comp, &mut c, &cast, (1920, 1080));
    assert!(comp.is_running());
}

#[test]
fn a_ready_frame_kept_alive_does_not_block_the_next_toplevel_frame() {
    let mut comp = Compositor::start_debug();
    let mut w = TestClient::new(&comp);
    let _win = map_titled(&mut w, "shared");
    w.roundtrip();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.toplevel_session(&foreign_id_titled(&comp, "shared"));
    assert_answered_frame_frees_the_session(&comp, &mut c, &cast, (400, 300));
    assert!(comp.is_running());
}

#[test]
fn a_failed_frame_kept_alive_does_not_block_the_next_frame() {
    use wayland_client::protocol::wl_shm::Format;
    let mut comp = Compositor::start_debug();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    let mut a = c.frame(&cast);
    c.send_capture(&mut a, (100, 100), Format::Xrgb8888);
    assert!(c.wait_answer(&a, ANSWER_TIMEOUT), "frame A got no answer");
    assert_eq!(c.frame_events(&a).failed, Some(FAILED_BUFFER_CONSTRAINTS), "frame A: {:?}", c.frame_events(&a));
    let mut b = c.frame(&cast);
    c.send_capture(&mut b, (1920, 1080), Format::Xrgb8888);
    assert!(c.wait_answer(&b, ANSWER_TIMEOUT), "frame B got no answer");
    assert!(c.frame_events(&b).ready, "frame B: {:?}", c.frame_events(&b));
    c.destroy_frame(a);
    c.destroy_frame(b);
    c.roundtrip();
    assert!(comp.log_lines("protocol error").is_empty(), "no protocol error expected: {:?}", comp.log_lines("protocol error"));
    assert!(comp.is_running());
}

#[test]
fn a_new_frame_while_the_previous_one_waits_for_its_answer_is_a_protocol_error() {
    use wayland_client::protocol::wl_shm::Format;
    let mut comp = Compositor::start_debug();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    session(&comp, false);
    let mut a = c.frame(&cast);
    c.send_capture(&mut a, (1920, 1080), Format::Xrgb8888);
    assert!(!c.wait_answer(&a, NO_ANSWER_WINDOW), "answered while paused: {:?}", c.frame_events(&a));
    let _b = c.frame(&cast);
    assert!(c.ended_by_protocol_error(), "duplicate_frame must end the client");
    assert!(comp.wait_log("second frame on session", ANSWER_TIMEOUT));
    session(&comp, true);
    assert!(comp.is_running());
}

#[test]
fn a_capture_again_on_an_answered_frame_is_still_a_protocol_error() {
    let mut comp = Compositor::start_debug();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    let mut a = c.frame(&cast);
    c.send_capture(&mut a, (1920, 1080), wayland_client::protocol::wl_shm::Format::Xrgb8888);
    assert!(c.wait_answer(&a, ANSWER_TIMEOUT));
    assert!(c.frame_events(&a).ready);
    let _b = c.frame(&cast);
    c.roundtrip(); // B accepted
    a.frame.capture();
    assert!(c.ended_by_protocol_error(), "already_captured must end the client");
    assert!(comp.wait_log("second capture on frame", ANSWER_TIMEOUT));
    assert!(comp.is_running());
}


#[test]
fn capture_without_a_buffer_is_a_protocol_error() {
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    let frame = c.frame(&cast);
    frame.frame.capture();
    assert!(c.ended_by_protocol_error(), "no_buffer must end the client");
    assert!(comp.wait_log("without a buffer, protocol error", ANSWER_TIMEOUT));
}

#[test]
fn a_second_capture_on_one_frame_is_a_protocol_error() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (1920, 1080), Format::Xrgb8888);
    frame.frame.capture();
    assert!(c.ended_by_protocol_error(), "already_captured must end the client");
    assert!(comp.wait_log("second capture on frame", ANSWER_TIMEOUT));
}

#[test]
fn an_attach_after_capture_is_a_protocol_error() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (1920, 1080), Format::Xrgb8888);
    let other = c.buffer((1920, 1080), Format::Xrgb8888);
    frame.frame.attach_buffer(&other.buffer);
    assert!(c.ended_by_protocol_error(), "already_captured must end the client");
    assert!(comp.wait_log("attach_buffer after capture on frame", ANSWER_TIMEOUT));
}

#[test]
fn an_invalid_buffer_damage_is_a_protocol_error() {
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    let frame = c.frame(&cast);
    frame.frame.damage_buffer(-1, 0, 10, 10);
    assert!(c.ended_by_protocol_error(), "invalid_buffer_damage must end the client");
    assert!(comp.wait_log("invalid damage -1,0 10x10", ANSWER_TIMEOUT));
}

#[test]
fn an_unknown_option_bit_is_a_protocol_error() {
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let _cast = c.session_with_bits("HEADLESS-1", 0b10);
    assert!(c.ended_by_protocol_error(), "invalid_option must end the client");
    assert!(comp.wait_log("with invalid options 0x2, protocol error", ANSWER_TIMEOUT));
}

#[test]
fn an_output_size_change_announces_the_new_constraints_and_fails_an_old_buffer() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_outputs(TWO_OUTPUTS);
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-2", false);
    assert!(c.capture(&cast, (1280, 1024)).0.ready);
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (1280, 1024), Format::Xrgb8888);
    let turned = edited_layout(&comp, "HEADLESS-2", |m| m["rotation"] = json!("left"));
    assert_eq!(ipc_request(&comp, "outputs/apply", json!({"layout": turned}))["errors"], json!([]));
    let id = cast.session.clone();
    let announced = c.wait_until(ANSWER_TIMEOUT, |app| app.sessions.get(&wayland_client::Proxy::id(&id)).is_some_and(|s| s.done == 2));
    let events = c.session_events(&cast);
    assert!(announced, "a second done: {events:?}");
    assert_eq!(events.sizes, vec![(1280, 1024), (1024, 1280)], "{events:?}");
    assert!(c.wait_answer(&frame, ANSWER_TIMEOUT));
    assert_eq!(c.frame_events(&frame).failed, Some(FAILED_BUFFER_CONSTRAINTS), "the old size no longer fits");
    c.destroy_frame(frame);
    let bytes = capture_content(&comp, &mut c, &cast, (1024, 1280), "the turned output is new content");
    assert_eq!(bytes.map(|b| b.len()), Some(1024 * 1280 * 4));
}

#[test]
fn hovering_a_title_bar_button_answers_a_waiting_frame_without_a_commit() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let mut w = TestClient::new(&comp);
    let _win = decorated_focused(&mut w);
    pointer_to(&comp, TITLE_AT.0, TITLE_AT.1);
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    assert!(c.capture(&cast, (1920, 1080)).0.ready);
    let mut frame = c.frame(&cast);
    let mark = ready_mark(&comp, &frame);
    c.send_capture(&mut frame, (1920, 1080), Format::Xrgb8888);
    pointer_to(&comp, TITLE_AT.0 + 20, TITLE_AT.1);
    assert!(!c.wait_answer(&frame, NO_ANSWER_WINDOW), "a move on the title changes nothing drawn");
    pointer_to(&comp, CLOSE_AT.0, CLOSE_AT.1);
    assert_content_ready(&comp, &mut c, &frame, &mark, "the close button is drawn hovered");
}

#[test]
fn a_reloaded_title_layout_answers_a_waiting_frame() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let mut w = TestClient::new(&comp);
    let _win = decorated_focused(&mut w);
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    assert!(c.capture(&cast, (1920, 1080)).0.ready);
    let mut frame = c.frame(&cast);
    let mark = ready_mark(&comp, &frame);
    c.send_capture(&mut frame, (1920, 1080), Format::Xrgb8888);
    assert!(!c.wait_answer(&frame, NO_ANSWER_WINDOW), "answered with nothing new");
    comp.write_config("compositor.json", r#"{"title_layout": ":close"}"#);
    assert_eq!(ipc_request(&comp, "reload", json!({}))["errors"], json!([]));
    assert_content_ready(&comp, &mut c, &frame, &mark, "the buttons moved: new content");
}

// Window sharing (stage 5 Task 6): a toplevel source made from an
// ext-foreign-toplevel handle captures that window at its frame size.

/// The `foreign_id` of the window titled `title` (`windows/list`).
fn foreign_id_titled(comp: &Compositor, title: &str) -> String {
    let listed = wait_listed(comp, title);
    let id = listed["foreign_id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty(), "no foreign_id: {listed}");
    id
}

/// The IPC id of the window titled `title` (`windows/list`).
fn window_id_titled(comp: &Compositor, title: &str) -> u64 {
    let listed = wait_listed(comp, title);
    listed["id"].as_u64().unwrap_or_else(|| panic!("no id: {listed}"))
}

#[test]
fn a_toplevel_image_copy_session_announces_the_window_frame_size() {
    let comp = Compositor::start();
    let mut w = TestClient::new(&comp);
    let _plain = map_titled(&mut w, "plain");
    let framed = map_decorated(&mut w);
    framed.xdg().set_title("framed".into());
    framed.wl_surface().commit();
    w.roundtrip();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    assert_eq!(c.toplevel_sources_version(), 1, "ext_foreign_toplevel_image_capture_source_manager_v1 version 1");
    let plain = c.toplevel_session(&foreign_id_titled(&comp, "plain"));
    let events = c.session_events(&plain);
    assert_eq!(events.sizes, vec![(400, 300)], "{events:?}");
    let mut formats = events.shm_formats.clone();
    formats.sort_unstable();
    assert_eq!(formats, vec![ARGB8888, XRGB8888], "{events:?}");
    assert_eq!((events.done, events.dmabuf, events.stopped), (1, 0, false), "{events:?}");
    let framed = c.toplevel_session(&foreign_id_titled(&comp, "framed"));
    assert_eq!(c.session_events(&framed).sizes, vec![(408, 332)], "the frame with its title bar and border");
}

#[test]
fn a_toplevel_image_copy_frame_is_ready_with_the_headless_fill() {
    let comp = Compositor::start();
    let mut w = TestClient::new(&comp);
    let _win = map_titled(&mut w, "shared");
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.toplevel_session(&foreign_id_titled(&comp, "shared"));
    let (events, bytes) = c.capture(&cast, (400, 300));
    assert!(events.ready && events.failed.is_none(), "{events:?}");
    assert_eq!(events.transform, Some(0), "{events:?}");
    assert_eq!(events.damage, vec![(0, 0, 400, 300)], "{events:?}");
    assert!(events.presented, "{events:?}");
    let bytes = bytes.expect("bytes on ready");
    assert_eq!(bytes.len(), 400 * 300 * 4);
    assert_eq!(bytes[..4], HEADLESS_CAPTURE_PIXEL);
    assert_eq!(bytes[bytes.len() - 4..], HEADLESS_CAPTURE_PIXEL);
}

#[test]
fn a_window_resized_by_its_client_announces_new_constraints_and_fails_an_old_buffer() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let mut w = TestClient::new(&comp);
    let win = map_titled(&mut w, "resized");
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.toplevel_session(&foreign_id_titled(&comp, "resized"));
    assert!(c.capture(&cast, (400, 300)).0.ready);
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (400, 300), Format::Xrgb8888);
    let reply = ipc_request(&comp, "window/set-geometry", json!({"id": 1, "x": 100, "y": 100, "width": 500, "height": 350}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(w.wait_configure(&win, (500, 350), Duration::from_secs(2)));
    w.roundtrip();
    let announced = c.wait_done(&cast, 2, ANSWER_TIMEOUT);
    let events = c.session_events(&cast);
    assert!(announced, "a second done: {events:?}");
    assert_eq!(events.sizes, vec![(400, 300), (500, 350)], "{events:?}");
    assert!(!events.stopped, "the stream goes on: {events:?}");
    assert!(c.wait_answer(&frame, ANSWER_TIMEOUT));
    assert_eq!(c.frame_events(&frame).failed, Some(FAILED_BUFFER_CONSTRAINTS), "the old size no longer fits");
    c.destroy_frame(frame);
    let bytes = capture_content(&comp, &mut c, &cast, (500, 350), "the resized window is new content");
    assert_eq!(bytes.map(|b| b.len()), Some(500 * 350 * 4));
    c.roundtrip(); // no protocol error
}

#[test]
fn a_minimized_window_is_still_captured() {
    let comp = Compositor::start();
    let mut w = TestClient::new(&comp);
    let _win = map_titled(&mut w, "minimized");
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let foreign = foreign_id_titled(&comp, "minimized");
    let before = c.toplevel_session(&foreign);
    assert!(c.capture(&before, (400, 300)).0.ready);
    let reply = ipc_request(&comp, "window/minimize", json!({"id": 1, "state": true}));
    assert_eq!(reply["ok"], true, "{reply}");
    w.roundtrip();
    let cast = c.toplevel_session(&foreign);
    assert_eq!(c.session_events(&cast).sizes, vec![(400, 300)], "{:?}", c.session_events(&cast));
    let (events, bytes) = c.capture(&cast, (400, 300));
    assert!(events.ready && events.failed.is_none(), "a minimized window still has its last buffers: {events:?}");
    assert_eq!(bytes.map(|b| b.len()), Some(400 * 300 * 4));
    assert!(!c.session_events(&before).stopped, "a session made before the minimize goes on");
}

#[test]
fn a_window_on_another_desktop_is_still_captured() {
    let comp = Compositor::start();
    let mut w = TestClient::new(&comp);
    let _win = map_titled(&mut w, "elsewhere");
    let reply = ipc_request(&comp, "window/move-to-desktop", json!({"id": 1, "desktop": 1}));
    assert_eq!(reply["ok"], true, "{reply}");
    w.roundtrip();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.toplevel_session(&foreign_id_titled(&comp, "elsewhere"));
    assert_eq!(c.session_events(&cast).sizes, vec![(400, 300)]);
    let (events, _) = c.capture(&cast, (400, 300));
    assert!(events.ready && events.failed.is_none(), "a window on desktop 2 is captured: {events:?}");
}

#[test]
fn closing_a_window_stops_its_toplevel_capture() {
    use wayland_client::protocol::wl_shm::Format;
    let mut comp = Compositor::start();
    let mut w = TestClient::new(&comp);
    let win = map_titled(&mut w, "closing");
    let _kept = map_titled(&mut w, "kept");
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.toplevel_session(&foreign_id_titled(&comp, "closing"));
    let other = c.toplevel_session(&foreign_id_titled(&comp, "kept"));
    assert!(c.capture(&cast, (400, 300)).0.ready);
    let mut frame = c.frame(&cast);
    c.send_capture(&mut frame, (400, 300), Format::Xrgb8888);
    c.roundtrip();
    drop(win);
    w.roundtrip();
    assert!(c.wait_stopped(&cast, ANSWER_TIMEOUT), "stopped expected: {:?}", c.session_events(&cast));
    assert!(c.wait_answer(&frame, ANSWER_TIMEOUT));
    assert_eq!(c.frame_events(&frame).failed, Some(FAILED_STOPPED), "{:?}", c.frame_events(&frame));
    assert_eq!(comp.log_count("image copy: session"), 1, "one log line for the stop");
    c.destroy_frame(frame);
    let (events, _) = c.capture(&cast, (400, 300));
    assert_eq!(events.failed, Some(FAILED_STOPPED), "a frame of a stopped session: {events:?}");
    assert!(!c.session_events(&other).stopped, "the session of the other window goes on");
    assert!(c.capture(&other, (400, 300)).0.ready);
    assert!(comp.is_running());
}

#[test]
fn an_unmapped_xdg_window_stops_its_capture_and_its_old_handle_makes_stopped_sessions() {
    let comp = Compositor::start();
    let mut w = TestClient::new(&comp);
    let win = map_titled(&mut w, "remapped");
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let old = foreign_id_titled(&comp, "remapped");
    let cast = c.toplevel_session(&old);
    assert!(c.capture(&cast, (400, 300)).0.ready);
    w.unmap(&win);
    assert!(c.wait_stopped(&cast, ANSWER_TIMEOUT), "the window the handle named is gone: stopped");
    assert_eq!(comp.log_count("image copy: session"), 1, "one log line for the stop");
    assert!(w.remap(&win), "the window maps again");
    w.roundtrip();
    let new = foreign_id_titled(&comp, "remapped");
    assert_ne!(new, old, "a new handle for the mapped window");
    assert!(c.wait_until(ANSWER_TIMEOUT, |_| true));
    assert!(c.handle_closed(&old), "the old handle is closed");
    let stale = c.toplevel_session(&old);
    assert!(c.session_events(&stale).stopped, "a session of a closed handle stops at once");
    let fresh = c.toplevel_session(&new);
    assert_eq!(c.session_events(&fresh).sizes, vec![(400, 300)]);
    assert!(c.capture(&fresh, (400, 300)).0.ready);
}

#[test]
fn only_the_window_itself_answers_a_waiting_window_frame() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let mut w = TestClient::new(&comp);
    let shared = map_titled(&mut w, "shared");
    let other = map_titled(&mut w, "other");
    w.roundtrip();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.toplevel_session(&foreign_id_titled(&comp, "shared"));
    assert!(c.capture(&cast, (400, 300)).0.ready);
    let mut frame = c.frame(&cast);
    let mark = ready_mark(&comp, &frame);
    c.send_capture(&mut frame, (400, 300), Format::Xrgb8888);
    // One watch for "nothing new" and "another window, the pointer": two
    // would pass the 1 s keepalive of the session (Task 7b).
    other.xdg().set_title("other renamed".into());
    other.wl_surface().commit();
    w.roundtrip();
    pointer_to(&comp, 100, 100);
    pointer_to(&comp, 700, 500);
    assert!(!c.wait_answer(&frame, NO_ANSWER_WINDOW), "another window and the pointer are not in a window capture: {:?}", c.frame_events(&frame));
    let _menu = w.map_popup(&shared, Rect { x: 10, y: 10, w: 1, h: 1 }, (100, 80));
    assert_content_ready(&comp, &mut c, &frame, &mark, "a popup of the window is its new content");
}

#[test]
fn an_x11_window_is_captured_like_an_xdg_window() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let win = x.create_window(x11_spec("x11 shared"));
    assert!(x.wait_focus_in(win, X11_TIMEOUT));
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.toplevel_session(&foreign_id_titled(&comp, "x11 shared"));
    // An X11 window gets the server side frame: 400x300 + title bar and border.
    assert_eq!(c.session_events(&cast).sizes, vec![(408, 332)], "{:?}", c.session_events(&cast));
    assert!(c.capture(&cast, (408, 332)).0.ready);
    let id = window_id_titled(&comp, "x11 shared");
    let reply = ipc_request(&comp, "window/set-geometry", json!({"id": id, "x": 50, "y": 50, "width": 500, "height": 350}));
    assert_eq!(reply["ok"], true, "{reply}");
    let announced = c.wait_done(&cast, 2, X11_TIMEOUT);
    let events = c.session_events(&cast);
    assert!(announced, "a second done: {events:?}");
    assert_eq!(events.sizes.last(), Some(&(500, 350)), "set-geometry gives the frame size: {events:?}");
    assert!(capture_content(&comp, &mut c, &cast, (500, 350), "the resized X11 window is new content").is_some());
    let reply = ipc_request(&comp, "window/minimize", json!({"id": id, "state": true}));
    assert_eq!(reply["ok"], true, "{reply}");
    let hidden = c.toplevel_session(&foreign_id_titled(&comp, "x11 shared"));
    let (events, _) = c.capture(&hidden, (500, 350));
    assert!(events.ready, "a minimized X11 window is captured: {events:?}");
    x.conn.unmap_window(win).expect("unmap");
    x.conn.flush().expect("flush");
    assert!(c.wait_stopped(&cast, X11_TIMEOUT), "unmapped in X: stopped");
    assert!(c.wait_stopped(&hidden, X11_TIMEOUT), "unmapped in X: stopped");
}

// Capture keepalive (stage 5 Task 7b): a frame waiting on an idle source is
// answered once its session's last ready is `CAPTURE_KEEPALIVE` (1 s) old,
// so a consumer that lost the first frame still gets the picture.

/// The keepalive period of the compositor (`image_capture::CAPTURE_KEEPALIVE`).
const CAPTURE_KEEPALIVE: Duration = Duration::from_secs(1);

/// By when, from the `capture` request, an idle frame must have its keepalive answer.
const KEEPALIVE_ANSWER: Duration = Duration::from_millis(1500);

/// How long the paused session is watched for a keepalive answer that must not come.
const PAUSED_WINDOW: Duration = Duration::from_millis(2500);

/// Spacing tolerated below `CAPTURE_KEEPALIVE` between two keepalive answers
/// (the timestamps are taken in the test client, after the dispatch).
const KEEPALIVE_SLACK: Duration = Duration::from_millis(50);

/// Queues a frame of `cast` with nothing new on its idle source and checks
/// it gets no answer in `NO_ANSWER_WINDOW`, then a keepalive `ready` by
/// `KEEPALIVE_ANSWER` from the `capture`.
fn assert_keepalive_answer(c: &mut image_capture_client::CaptureClient, cast: &image_capture_client::Session, size: (i32, i32)) {
    use wayland_client::protocol::wl_shm::Format;
    let mut frame = c.frame(cast);
    c.send_capture(&mut frame, size, Format::Xrgb8888);
    let sent = Instant::now();
    assert!(!c.wait_answer(&frame, NO_ANSWER_WINDOW), "answered at once with nothing new: {:?}", c.frame_events(&frame));
    assert!(c.wait_answer(&frame, KEEPALIVE_ANSWER.saturating_sub(sent.elapsed())), "no keepalive answer within {KEEPALIVE_ANSWER:?}");
    let events = c.frame_events(&frame);
    assert!(events.ready && events.failed.is_none(), "{events:?}");
    assert_eq!(events.damage, vec![(0, 0, size.0, size.1)], "{events:?}");
    assert!(sent.elapsed() >= CAPTURE_KEEPALIVE - KEEPALIVE_SLACK, "the keepalive came after {:?}", sent.elapsed());
    c.destroy_frame(frame);
}

#[test]
fn an_idle_window_capture_gets_a_keepalive_frame_after_a_second() {
    let comp = Compositor::start();
    let mut w = TestClient::new(&comp);
    let _win = map_titled(&mut w, "static");
    w.roundtrip();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.toplevel_session(&foreign_id_titled(&comp, "static"));
    assert!(c.capture(&cast, (400, 300)).0.ready, "the first frame is answered at once");
    assert_keepalive_answer(&mut c, &cast, (400, 300));
}

#[test]
fn an_idle_output_capture_gets_a_keepalive_frame_after_a_second() {
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    assert!(c.capture(&cast, (1920, 1080)).0.ready, "the first frame is answered at once");
    assert_keepalive_answer(&mut c, &cast, (1920, 1080));
    let cursors = c.session("HEADLESS-1", true);
    assert!(c.capture(&cursors, (1920, 1080)).0.ready);
    assert_keepalive_answer(&mut c, &cursors, (1920, 1080));
}

#[test]
fn a_paused_session_sends_no_keepalive_until_the_resume() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let mut w = TestClient::new(&comp);
    let _win = map_titled(&mut w, "static");
    w.roundtrip();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let screen = c.session("HEADLESS-1", false);
    let window = c.toplevel_session(&foreign_id_titled(&comp, "static"));
    assert!(c.capture(&screen, (1920, 1080)).0.ready);
    assert!(c.capture(&window, (400, 300)).0.ready);
    session(&comp, false);
    let mut screen_frame = c.frame(&screen);
    c.send_capture(&mut screen_frame, (1920, 1080), Format::Xrgb8888);
    let mut window_frame = c.frame(&window);
    c.send_capture(&mut window_frame, (400, 300), Format::Xrgb8888);
    let watched = c.wait_until(PAUSED_WINDOW, |app| {
        [&screen_frame.frame, &window_frame.frame].iter().any(|f| app.frames.get(&wayland_client::Proxy::id(*f)).is_some_and(|e| e.ready || e.failed.is_some()))
    });
    assert!(!watched, "a keepalive while paused: {:?} {:?}", c.frame_events(&screen_frame), c.frame_events(&window_frame));
    session(&comp, true);
    assert!(c.wait_answer(&screen_frame, ANSWER_TIMEOUT), "no screen answer after the resume");
    assert!(c.wait_answer(&window_frame, ANSWER_TIMEOUT), "no window answer after the resume");
    assert!(c.frame_events(&screen_frame).ready, "{:?}", c.frame_events(&screen_frame));
    assert!(c.frame_events(&window_frame).ready, "{:?}", c.frame_events(&window_frame));
}

#[test]
fn keepalive_answers_of_an_idle_source_are_a_second_apart() {
    let comp = Compositor::start();
    let mut c = image_capture_client::CaptureClient::new(&comp.socket);
    let cast = c.session("HEADLESS-1", false);
    let start = Instant::now();
    let mut readies = Vec::new();
    for _ in 0..3 {
        assert!(c.capture(&cast, (1920, 1080)).0.ready);
        readies.push(start.elapsed());
    }
    let total = start.elapsed();
    assert!(total >= 2 * CAPTURE_KEEPALIVE - KEEPALIVE_SLACK, "three captures on an idle source took {total:?}: {readies:?}");
    for pair in readies.windows(2) {
        let gap = pair[1].saturating_sub(pair[0]);
        assert!(gap >= CAPTURE_KEEPALIVE - KEEPALIVE_SLACK, "keepalive answers {gap:?} apart: {readies:?}");
    }
}

// ---------------------------------------------------------------------------
// Lock mode (`lock.rs`): `lock/enter` / `lock/exit` from the hub connection.
// ---------------------------------------------------------------------------

/// Environment variable that turns `lock_helper_client` into a real client.
const LOCK_HELPER_ENV: &str = "OPUSDM_COMPOSITOR_LOCK_HELPER_SOCKET";

/// Line the lock helper prints once its window is mapped.
const LOCK_HELPER_READY: &str = "LOCK_HELPER_MAPPED";

/// Prefix of the state lines of the lock helper (`keys=N presses=N focus=B`).
const LOCK_HELPER_STATE: &str = "LOCK_HELPER_STATE";

/// How long a test waits for something that must NOT happen while locked.
const LOCKED_QUIET: Duration = Duration::from_millis(400);

/// A `sleep 30` child: a live pid with no window, given to `lock/enter` as
/// the locker when the test's own windows must all be "other" windows.
/// Killed and reaped when dropped.
struct NoWindowLocker(std::process::Child);

impl NoWindowLocker {
    /// Starts the `sleep 30` child.
    fn start() -> NoWindowLocker {
        NoWindowLocker(std::process::Command::new("sleep").arg("30").spawn().expect("spawn sleep"))
    }

    /// Its pid.
    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for NoWindowLocker {
    /// Kills and reaps the child (an error when it is already gone is fine).
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A hub connection (`hotkeys/set` with no hotkey, then `watch`).
fn lock_hub(comp: &Compositor) -> common::ipc::IpcWatch {
    ipc_hub(comp, json!({"hotkeys": []})).0
}

/// Sends `lock/enter {"pid": pid}` on the hub connection `hub` and checks the reply.
fn lock_enter(hub: &mut common::ipc::IpcWatch, pid: u32) {
    let reply = hub.request("lock/enter", json!({"pid": pid}));
    assert_eq!(reply["ok"], true, "lock/enter refused: {reply}");
}

/// Sends `lock/exit` on the hub connection `hub` and checks the reply.
fn lock_exit(hub: &mut common::ipc::IpcWatch) {
    let reply = hub.request("lock/exit", json!({}));
    assert_eq!(reply["ok"], true, "lock/exit refused: {reply}");
}

/// The scene of the output `name` as `debug/scene` reports it.
fn scene_of(comp: &Compositor, name: &str) -> serde_json::Value {
    let reply = ipc_request(comp, "debug/scene", json!({}));
    assert_eq!(reply["ok"], true, "debug/scene refused: {reply}");
    let outputs = reply["outputs"].as_array().expect("outputs");
    outputs.iter().find(|o| o["name"] == name).unwrap_or_else(|| panic!("no output {name} in {reply}")).clone()
}

/// The `windows/list` entries whose pid is `pid`.
fn windows_of_pid(comp: &Compositor, pid: u32) -> Vec<serde_json::Value> {
    let list = ipc_request(comp, "windows/list", json!({}));
    list["windows"].as_array().expect("windows").iter().filter(|w| w["pid"] == u64::from(pid)).cloned().collect()
}

/// The lock helper process: a client of another pid that maps one window
/// and reports what its window gets on stdout. Killed and reaped when
/// dropped.
struct LockHelper {
    child: std::process::Child,
    lines: std::sync::mpsc::Receiver<String>,
}

impl LockHelper {
    /// Starts the helper on the Wayland socket of `comp` and waits until it
    /// has mapped its window.
    fn start(comp: &Compositor) -> LockHelper {
        let exe = std::env::current_exe().expect("test binary path");
        let mut child = std::process::Command::new(exe)
            .args(["--exact", "lock_helper_client", "--ignored", "--nocapture", "--test-threads=1"])
            .env(LOCK_HELPER_ENV, &comp.socket)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .expect("spawn the lock helper");
        let stdout = child.stdout.take().expect("helper stdout");
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() { return; }
            }
        });
        let mut helper = LockHelper { child, lines };
        assert!(helper.wait_line(|l| l.ends_with(LOCK_HELPER_READY), Duration::from_secs(5)).is_some(), "the lock helper never mapped");
        helper
    }

    /// Its pid.
    fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The first line (after the ones read before) that `matches`, within `timeout`.
    fn wait_line(&mut self, matches: impl Fn(&str) -> bool, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            let line = self.lines.recv_timeout(left).ok()?;
            if matches(line.trim_end()) { return Some(line); }
        }
    }

    /// Waits for a state line of the helper that contains `part` (`keys=2`, `focus=true`).
    fn wait_state(&mut self, part: &str) -> bool {
        self.wait_line(|l| l.contains(LOCK_HELPER_STATE) && l.split_whitespace().any(|w| w == part), Duration::from_secs(3)).is_some()
    }
}

impl Drop for LockHelper {
    /// Kills and reaps the helper.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Not a test of its own: the locker process of the lock tests. With the
/// helper variable set it maps a 300x200 window, prints
/// `LOCK_HELPER_READY`, then a `LOCK_HELPER_STATE keys=N presses=N
/// focus=B pointer=B` line each time what its window got changes, for at
/// most 30 s; without the variable it returns at once.
#[test]
#[ignore = "helper process of the lock mode tests"]
fn lock_helper_client() {
    let Some(socket) = std::env::var_os(LOCK_HELPER_ENV) else { return };
    let mut c = TestClient::connect_to(&std::path::PathBuf::from(socket));
    let _w = c.map_toplevel((300, 200));
    println!("{LOCK_HELPER_READY}");
    let mut last = String::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        c.roundtrip();
        let line = format!(
            "{LOCK_HELPER_STATE} keys={} presses={} focus={} pointer={}",
            c.keys_received(),
            c.pointer_presses().len(),
            c.keyboard_focus().is_some(),
            c.pointer_focus().is_some()
        );
        if line != last {
            println!("{line}");
            last = line;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn while_locked_only_the_locker_pid_gets_keyboard_and_pointer() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let other = c.map_toplevel((800, 600));
    let mut locker = LockHelper::start(&comp);
    let other_id = windows_of_pid(&comp, std::process::id())[0]["id"].clone();
    let locker_win = windows_of_pid(&comp, locker.pid()).first().cloned().expect("the locker window");
    // The other window has the keyboard before the lock.
    assert_eq!(ipc_request(&comp, "window/activate", json!({"id": other_id}))["ok"], true);
    assert!(c.wait_keyboard_focus(&other, Duration::from_secs(2)));
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, locker.pid());
    assert!(locker.wait_state("focus=true"), "the locker gets the keyboard at lock/enter");
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), None, "the other window lost the keyboard");
    // Keys go to the locker only.
    assert_eq!(ipc_request(&comp, "debug/key", json!({"key": "a"}))["ok"], true);
    assert!(locker.wait_state("keys=2"), "press and release of a reach the locker");
    c.roundtrip();
    assert_eq!(c.keys_received(), 0, "the other window got no key");
    // A click on the other window reaches nobody and gives it no focus.
    let (ox, oy) = window_geometry(&comp, other_id.as_u64().expect("id"));
    let (lx, ly) = (locker_win["geometry"]["x"].as_i64().expect("x"), locker_win["geometry"]["y"].as_i64().expect("y"));
    let (lw, lh) = (locker_win["geometry"]["width"].as_i64().expect("w"), locker_win["geometry"]["height"].as_i64().expect("h"));
    let (px, py) = (ox + 780, oy + 580);
    assert!(px >= lx + lw || py >= ly + lh, "the probe point is outside the locker window");
    click(&comp, px, py);
    c.roundtrip();
    assert!(c.pointer_presses().is_empty(), "the other window got no press");
    assert_eq!(c.pointer_focus(), None, "the other window has no pointer");
    assert_eq!(c.keyboard_focus(), None, "a click gives the other window no keyboard");
    // A click on the locker reaches it.
    click(&comp, lx + 10, ly + 10);
    assert!(locker.wait_state("presses=1"), "the locker gets its click");
    // After lock/exit the desktop has its keyboard again.
    lock_exit(&mut hub);
    assert!(c.wait_keyboard_focus(&other, Duration::from_secs(2)), "the active window gets the keyboard back after lock/exit");
}

#[test]
fn while_locked_other_windows_and_layers_are_not_in_the_scene() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    let _panel = map_panel(&mut c);
    let before = scene_of(&comp, "HEADLESS-1");
    assert_eq!(before["black"], false, "{before}");
    assert_eq!(before["windows"].as_array().map(Vec::len), Some(1), "{before}");
    assert_eq!(before["layers"].as_array().map(Vec::len), Some(1), "{before}");
    let sleeper = NoWindowLocker::start();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, sleeper.pid());
    let locked = scene_of(&comp, "HEADLESS-1");
    assert_eq!(locked["black"], true, "{locked}");
    assert_eq!(locked["windows"], json!([]), "{locked}");
    assert_eq!(locked["layers"], json!([]), "{locked}");
    assert_eq!(locked["parts"], json!([]), "{locked}");
    lock_exit(&mut hub);
    assert_eq!(scene_of(&comp, "HEADLESS-1"), before, "the scene is back after lock/exit");
}

#[test]
fn a_lock_without_a_locker_is_black_takes_no_input_and_says_black() {
    let comp = Compositor::start_outputs("1280x800,1280x800+1280+0");
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)));
    let mut hub = lock_hub(&comp);
    let reply = hub.request("lock/enter", json!({"pid": null}));
    assert_eq!(reply["ok"], true, "lock/enter with no locker refused: {reply}");
    let black = hub.wait_for_event("lock", Duration::from_secs(2)).expect("black once every output drew the lock");
    assert_eq!(black["state"], "black", "{black}");
    for name in ["HEADLESS-1", "HEADLESS-2"] {
        let scene = scene_of(&comp, name);
        assert_eq!((scene["black"].clone(), scene["windows"].clone(), scene["layers"].clone()), (json!(true), json!([]), json!([])), "{name}: {scene}");
    }
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), None, "no input target without a locker");
    assert_eq!(ipc_request(&comp, "debug/key", json!({"key": "a"}))["ok"], true);
    c.roundtrip();
    assert_eq!(c.keys_received(), 0, "no key reaches the desktop");
    assert!(hub.wait_for_event("lock", LOCKED_QUIET).is_none(), "black is sent once, and no shown without a locker");
    // The locker comes later: its windows are shown and get the keyboard.
    let sleeper = NoWindowLocker::start();
    lock_enter(&mut hub, sleeper.pid());
    let scene = scene_of(&comp, "HEADLESS-1");
    assert_eq!(scene["black"], true, "{scene}");
    assert!(hub.wait_for_event("lock", LOCKED_QUIET).is_none(), "no second black for the same lock");
    lock_exit(&mut hub);
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)), "the window gets the keyboard back after lock/exit");
    // A new lock sends black again.
    assert_eq!(hub.request("lock/enter", json!({"pid": null}))["ok"], true);
    assert_eq!(hub.wait_for_event("lock", Duration::from_secs(2)).expect("black again")["state"], "black");
}

#[test]
fn a_lock_while_the_outputs_cannot_draw_says_black_at_once() {
    // A suspend while on another VT (session paused) or with the monitors
    // off: no frame can be drawn, nothing shows the desktop, so `black`
    // comes at once instead of the hub waiting for its 4.5 s timeout.
    let comp = Compositor::start_outputs("1280x800,1280x800+1280+0");
    let mut hub = lock_hub(&comp);
    session(&comp, false);
    hub_ok(&mut hub, "lock/enter", json!({"pid": null}));
    let black = hub.wait_for_event("lock", Duration::from_secs(2)).expect("black while the session is paused");
    assert_eq!(black["state"], "black", "{black}");
    lock_exit(&mut hub);
    session(&comp, true);
    hub_ok(&mut hub, "outputs/power", json!({"on": false}));
    hub_ok(&mut hub, "lock/enter", json!({"pid": null}));
    let black = hub.wait_for_event("lock", Duration::from_secs(2)).expect("black while the outputs are off");
    assert_eq!(black["state"], "black", "{black}");
    hub_ok(&mut hub, "outputs/power", json!({"on": true}));
    lock_exit(&mut hub);
}

#[test]
fn a_new_window_while_locked_stays_hidden_and_unfocused() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let sleeper = NoWindowLocker::start();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, sleeper.pid());
    let w = c.map_toplevel((400, 300));
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), None, "a window mapped while locked gets no keyboard");
    let scene = scene_of(&comp, "HEADLESS-1");
    assert_eq!(scene["windows"], json!([]), "{scene}");
    assert_eq!(ipc_request(&comp, "debug/key", json!({"key": "a"}))["ok"], true);
    c.roundtrip();
    assert_eq!(c.keys_received(), 0);
    lock_exit(&mut hub);
    assert!(c.wait_keyboard_focus(&w, Duration::from_secs(2)), "after lock/exit the new window is shown and focused");
    assert_eq!(scene_of(&comp, "HEADLESS-1")["windows"].as_array().map(Vec::len), Some(1));
}

#[test]
fn activation_and_foreign_activate_are_refused_while_locked() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let a = c.map_toplevel((400, 300));
    let _b = c.map_toplevel((400, 300));
    let token = c.activation_token();
    let sleeper = NoWindowLocker::start();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, sleeper.pid());
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), None);
    c.request_activation(&a, &token);
    c.roundtrip();
    assert!(comp.wait_log("refused: the session is locked", Duration::from_secs(2)), "xdg-activation refusal logged");
    let toplevels = c.toplevels();
    for t in &toplevels {
        c.activate(t);
    }
    c.roundtrip();
    assert!(comp.wait_log("foreign toplevel: activate of window", Duration::from_secs(2)), "foreign activate refusal logged");
    let id = windows_of_pid(&comp, std::process::id())[0]["id"].clone();
    let reply = ipc_request(&comp, "window/activate", json!({"id": id}));
    assert!(reply["error"].as_str().is_some_and(|e| e.contains("locked")), "{reply}");
    std::thread::sleep(LOCKED_QUIET);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), None, "no activation gave a window the keyboard");
    assert_eq!(scene_of(&comp, "HEADLESS-1")["windows"], json!([]));
}

#[test]
fn the_locker_dying_keeps_the_lock_and_sends_locker_gone() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    let mut sleeper = NoWindowLocker::start();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, sleeper.pid());
    sleeper.0.kill().expect("kill the locker");
    sleeper.0.wait().expect("reap the locker");
    let gone = hub.wait_for_lock(Duration::from_secs(3)).expect("a lock event");
    assert_eq!(gone["state"], "locker-gone", "{gone}");
    assert_eq!(gone["pid"], sleeper.0.id(), "locker-gone names the pid: {gone}");
    let scene = scene_of(&comp, "HEADLESS-1");
    assert_eq!((scene["black"].clone(), scene["windows"].clone()), (json!(true), json!([])), "still locked: {scene}");
    assert_eq!(ipc_request(&comp, "debug/key", json!({"key": "a"}))["ok"], true);
    c.roundtrip();
    assert_eq!((c.keyboard_focus(), c.keys_received()), (None, 0), "no input reaches the desktop");
}

#[test]
fn a_new_hub_connection_gets_locked() {
    let comp = Compositor::start();
    let sleeper = NoWindowLocker::start();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, sleeper.pid());
    drop(hub);
    let mut second = lock_hub(&comp);
    let event = second.wait_for_lock(Duration::from_secs(2)).expect("a lock event for the new hub");
    assert_eq!(event["state"], "locked", "{event}");
    // A plain watcher (the panel) never gets it.
    let mut panel = ipc_watch(&comp);
    assert!(panel.wait_for_lock(LOCKED_QUIET).is_none(), "lock events go to the hub only");
    lock_exit(&mut second);
    drop(second);
    let mut third = lock_hub(&comp);
    assert!(third.wait_for_lock(LOCKED_QUIET).is_none(), "no locked event once unlocked");
}

#[test]
fn an_output_added_while_locked_is_black() {
    let comp = Compositor::start_outputs("1280x800");
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    let sleeper = NoWindowLocker::start();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, sleeper.pid());
    let add = json!({"add": {"name": "VIRTUAL-2", "width": 1024, "height": 768, "x": 1280, "y": 0}});
    assert_eq!(ipc_request(&comp, "debug/outputs", add)["ok"], true);
    let scene = scene_of(&comp, "VIRTUAL-2");
    assert_eq!(scene["black"], true, "{scene}");
    assert_eq!((scene["windows"].clone(), scene["layers"].clone()), (json!([]), json!([])), "{scene}");
    // Moving the other window onto the new output does not show it there.
    let id = windows_of_pid(&comp, std::process::id())[0]["id"].clone();
    let geo = json!({"id": id, "x": 1300, "y": 10, "width": 400, "height": 300});
    assert_eq!(ipc_request(&comp, "window/set-geometry", geo)["ok"], true);
    assert_eq!(scene_of(&comp, "VIRTUAL-2")["windows"], json!([]));
}

#[test]
fn captures_are_held_while_locked_and_resume_after_exit() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let sleeper = NoWindowLocker::start();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, sleeper.pid());
    let mut capture = c.capture_frame(None);
    c.capture_send_copy(&mut capture, (1920, 1080), Format::Xrgb8888, false);
    let until = Instant::now() + LOCKED_QUIET;
    while Instant::now() < until {
        c.roundtrip();
        let events = c.capture_events(&capture);
        assert!(!events.ready && !events.failed, "answered while locked: {events:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(screencopy_pending(&comp, None), 1, "the copy waits while locked");
    // A session pause and resume while locked does not release it.
    session(&comp, false);
    session(&comp, true);
    std::thread::sleep(Duration::from_millis(100));
    c.roundtrip();
    assert!(!c.capture_events(&capture).ready, "the lock still holds the capture after a session resume");
    lock_exit(&mut hub);
    let events = c.capture_wait(&capture);
    assert!(events.ready && !events.failed, "{events:?}");
    assert!(comp.wait_log("captures paused: 0 held until the resume (locked)", Duration::from_secs(2)));
    assert!(comp.wait_log("captures resumed: 1 held", Duration::from_secs(2)));
}

#[test]
fn hub_hotkeys_are_not_sent_while_locked() {
    let comp = Compositor::start_debug();
    let (mut hub, set) = ipc_hub(&comp, json!({"hotkeys": [{"key": "Ctrl+backslash", "function": "terminal"}]}));
    assert_eq!(set["errors"], json!([]), "{set}");
    let sleeper = NoWindowLocker::start();
    lock_enter(&mut hub, sleeper.pid());
    assert_eq!(ipc_request(&comp, "debug/key", json!({"key": "Ctrl+backslash"}))["ok"], true);
    assert!(!hub.wait_for_hotkey("terminal", LOCKED_QUIET), "a hub hotkey reached the hub while locked");
    assert!(comp.wait_log("not run, the session is locked", Duration::from_secs(2)));
    // Built-ins do not run either: Ctrl+Alt+Right (next desktop) leaves the desktop as it is.
    assert_eq!(ipc_request(&comp, "debug/key", json!({"key": "Ctrl+Alt+Right"}))["ok"], true);
    assert_eq!(ipc_request(&comp, "desktops/list", json!({}))["current"], 0);
    lock_exit(&mut hub);
    assert_eq!(ipc_request(&comp, "debug/key", json!({"key": "Ctrl+backslash"}))["ok"], true);
    assert!(hub.wait_for_hotkey("terminal", Duration::from_secs(2)), "hotkeys work again after lock/exit");
}

#[test]
fn the_vt_keys_and_the_quit_binding_still_work_while_locked() {
    let mut comp = Compositor::start_debug();
    let sleeper = NoWindowLocker::start();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, sleeper.pid());
    assert_eq!(ipc_request(&comp, "debug/key", json!({"key": "Ctrl+Alt+F2"}))["ok"], true);
    assert!(comp.wait_log("VT switch to 2: no seat session", Duration::from_secs(2)), "the VT key still switches while locked");
    assert_eq!(ipc_request(&comp, "debug/key", json!({"key": "Ctrl+Alt+BackSpace"}))["ok"], true);
    assert!(comp.wait_exit(Duration::from_secs(5)).is_some(), "the quit binding still stops the compositor while locked");
}

#[test]
fn shown_is_sent_after_the_locker_has_a_buffer_on_every_output() {
    let comp = Compositor::start_outputs("1280x800,1280x800+1280+0");
    let mut hub = lock_hub(&comp);
    // The locker is this test process: every window of this client is a locker window.
    lock_enter(&mut hub, std::process::id());
    let mut c = TestClient::new(&comp);
    let _first = c.map_toplevel((400, 300));
    assert!(hub.wait_for_lock(LOCKED_QUIET).is_none(), "no shown with a locker window on one output of two");
    // Locker windows cannot be moved while locked: the second one asks for HEADLESS-2 itself.
    let second = c.map_toplevel_fullscreen_on((400, 300), "HEADLESS-2");
    let shown = hub.wait_for_lock(Duration::from_secs(2)).expect("shown once both outputs have a locker window");
    assert_eq!(shown["state"], "shown", "{shown}");
    assert!(hub.wait_for_lock(LOCKED_QUIET).is_none(), "shown is sent once");
    let scene = scene_of(&comp, "HEADLESS-2");
    assert_eq!(scene["black"], true, "{scene}");
    assert_eq!(scene["windows"].as_array().map(Vec::len), Some(2), "both locker windows are in the locked scene: {scene}");
    drop(second);
}

#[test]
fn a_fullscreen_request_before_the_map_maps_on_the_requested_output() {
    let comp = Compositor::start_outputs("1280x800,1024x768+1280+0");
    let mut c = TestClient::new(&comp);
    // The pointer is on HEADLESS-1: without the requested output the window would map there.
    let w = c.map_toplevel_fullscreen_on((300, 200), "HEADLESS-2");
    assert_eq!(c.last_configure(&w), (1024, 768), "the first configure has the size of the requested output");
    let list = ipc_request(&comp, "windows/list", json!({}));
    let geo = &list["windows"][0]["geometry"];
    assert_eq!((geo["x"].clone(), geo["y"].clone()), (json!(1280), json!(0)), "{list}");
    assert_eq!(list["windows"][0]["fullscreen"], true, "{list}");
    // A fullscreen request with no output still maps on the output under the pointer.
    let other = c.map_toplevel((300, 200));
    other.xdg().set_fullscreen(None);
    assert!(c.wait_configure(&other, (1280, 800), Duration::from_secs(2)), "fullscreen with no output: the pointer's output");
}

// Lock mode, fix round 1 (rulings R13 / R14).

#[test]
fn an_x11_window_with_the_locker_pid_is_never_the_locker() {
    use x11rb::protocol::xproto::AtomEnum;
    let comp = Compositor::start_xwayland();
    let x = common::X11Client::connect(&comp.x11_display());
    let sleeper = NoWindowLocker::start();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, sleeper.pid());
    let pid = sleeper.pid();
    // An X11 client claiming the locker's pid through _NET_WM_PID.
    let win = x11_window_with(&x, x11_spec("fake-prompt"), |win| x11_set_prop32(&x, win, "_NET_WM_PID", AtomEnum::CARDINAL.into(), &[pid]));
    let listed = wait_listed(&comp, "fake-prompt");
    assert_eq!(listed["pid"], pid, "the X11 window claims the locker pid: {listed}");
    std::thread::sleep(LOCKED_QUIET);
    let scene = scene_of(&comp, "HEADLESS-1");
    assert_eq!(scene["windows"], json!([]), "an X11 window is never drawn as the locker: {scene}");
    assert!(!x.wait_focus_in(win, LOCKED_QUIET), "the X11 window never gets the keyboard");
    let reply = ipc_request(&comp, "window/activate", json!({"id": listed["id"]}));
    assert!(reply["error"].is_string(), "{reply}");
    std::thread::sleep(LOCKED_QUIET);
    assert!(comp.log_count("which is not the locker's") <= 1, "no focus fight loop: {:?}", comp.log_lines("which is not the locker's"));
}

#[test]
fn the_keyboard_goes_to_the_locker_window_on_the_pointer_output_until_the_user_chooses() {
    let comp = Compositor::start_outputs("1280x800,1280x800+1280+0");
    let mut hub = lock_hub(&comp);
    // The locker is this test process.
    lock_enter(&mut hub, std::process::id());
    assert_eq!(ipc_request(&comp, "debug/pointer", json!({"x": 1900.0, "y": 400.0}))["ok"], true);
    let mut c = TestClient::new(&comp);
    let left = c.map_toplevel_fullscreen_on((300, 200), "HEADLESS-1");
    assert!(c.wait_keyboard_focus(&left, Duration::from_secs(2)), "the only locker window gets the keyboard");
    let right = c.map_toplevel_fullscreen_on((300, 200), "HEADLESS-2");
    assert!(c.wait_keyboard_focus(&right, Duration::from_secs(2)), "a locker window mapping on the pointer's output takes the keyboard");
    // The user clicks the left window: from now on the keyboard stays there.
    click(&comp, 600, 400);
    assert!(c.wait_keyboard_focus(&left, Duration::from_secs(2)), "a click chooses the locker window");
    assert_eq!(ipc_request(&comp, "debug/pointer", json!({"x": 1900.0, "y": 400.0}))["ok"], true);
    let _third = c.map_toplevel_fullscreen_on((300, 200), "HEADLESS-2");
    std::thread::sleep(LOCKED_QUIET);
    c.roundtrip();
    assert_eq!(c.keyboard_focus(), Some(left.wl_surface().clone()), "after a user choice a new locker window does not take the keyboard");
    assert!(comp.wait_log("lock: keyboard to locker window", Duration::from_secs(2)), "the choice is logged");
}

#[test]
fn a_second_lock_enter_hands_the_lock_to_the_new_locker() {
    let comp = Compositor::start();
    let mut old = LockHelper::start(&comp);
    let old_id = windows_of_pid(&comp, old.pid())[0]["id"].clone();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, old.pid());
    assert!(old.wait_state("focus=true"));
    // The hub restarted the locker: the new one is this test process.
    let mut c = TestClient::new(&comp);
    lock_enter(&mut hub, std::process::id());
    let new = c.map_toplevel((400, 300));
    assert!(c.wait_keyboard_focus(&new, Duration::from_secs(2)), "the new locker gets the keyboard");
    assert!(old.wait_state("focus=false"), "the old locker lost it");
    let scene = scene_of(&comp, "HEADLESS-1");
    let ids = scene["windows"].as_array().expect("windows").clone();
    assert!(!ids.contains(&old_id) && ids.len() == 1, "only the new locker is drawn: {scene}");
    assert_eq!(ipc_request(&comp, "debug/key", json!({"key": "a"}))["ok"], true);
    assert!(c.wait_keys(2, Duration::from_secs(2)), "keys reach the new locker");
    assert!(old.wait_line(|l| l.contains("keys=2"), LOCKED_QUIET).is_none(), "the old locker gets no key");
}

#[test]
fn locker_windows_cannot_be_closed_moved_or_hidden_while_locked() {
    let comp = Compositor::start_debug();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, std::process::id());
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let id = windows_of_pid(&comp, std::process::id())[0]["id"].clone();
    for (method, data) in [
        ("window/close", json!({"id": id})),
        ("window/set-geometry", json!({"id": id, "x": 5, "y": 5, "width": 100, "height": 100})),
        ("window/minimize", json!({"id": id, "state": true})),
        ("window/move-to-desktop", json!({"id": id, "desktop": 2})),
    ] {
        let reply = ipc_request(&comp, method, data);
        assert!(reply["error"].as_str().is_some_and(|e| e.contains("locker")), "{method}: {reply}");
    }
    let toplevels = c.toplevels();
    for t in &toplevels {
        t.handle.close();
        t.handle.set_fullscreen(None);
    }
    c.roundtrip();
    assert!(comp.wait_log("on locker window", Duration::from_secs(2)), "foreign requests on the locker refused");
    assert!(!c.wait_close_request(&w, LOCKED_QUIET), "the locker window was never asked to close");
    assert_eq!(scene_of(&comp, "HEADLESS-1")["windows"], json!([id]), "still shown");
}

#[test]
fn a_locker_client_that_disconnects_is_forgotten_at_once() {
    let comp = Compositor::start_debug();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, std::process::id());
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    assert_eq!(scene_of(&comp, "HEADLESS-1")["windows"].as_array().map(Vec::len), Some(1));
    drop(_w);
    drop(c);
    // This process is alive: only the disconnect tells that the locker is gone
    // (a `shown` for the window just mapped may come first).
    let deadline = Instant::now() + Duration::from_secs(2);
    let gone = loop {
        let left = deadline.checked_duration_since(Instant::now()).expect("locker-gone within 2 s");
        let event = hub.wait_for_lock(left).expect("locker-gone");
        if event["state"] != "shown" { break event; }
    };
    assert_eq!(gone["state"], "locker-gone", "{gone}");
    // A new client of the same pid (a reused pid) is not the locker.
    let mut d = TestClient::new(&comp);
    let _x = d.map_toplevel((400, 300));
    std::thread::sleep(LOCKED_QUIET);
    d.roundtrip();
    assert_eq!(d.keyboard_focus(), None);
    assert_eq!(scene_of(&comp, "HEADLESS-1")["windows"], json!([]));
}

#[test]
fn a_locker_window_that_maps_after_lock_enter_is_watched_for_its_disconnect() {
    let comp = Compositor::start_debug();
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, std::process::id());
    // Two locker clients (this pid): the second maps after lock/enter and
    // after the first, with no lock/enter in between.
    let mut first = TestClient::new(&comp);
    let w1 = first.map_toplevel((400, 300));
    let mut second = TestClient::new(&comp);
    let w2 = second.map_toplevel((400, 300));
    assert_eq!(scene_of(&comp, "HEADLESS-1")["windows"].as_array().map(Vec::len), Some(2), "both locker windows drawn");
    // The first goes: the second is still connected, the locker stays.
    drop(w1);
    drop(first);
    let quiet = Instant::now() + LOCKED_QUIET;
    while let Some(left) = quiet.checked_duration_since(Instant::now()) {
        let Some(event) = hub.wait_for_lock(left) else { break };
        assert_ne!(event["state"], "locker-gone", "the second locker client was recorded at its map: {event}");
    }
    assert!(second.wait_keyboard_focus(&w2, Duration::from_secs(2)), "the remaining locker window has the keyboard");
    // The second goes too: every recorded client is gone.
    drop(w2);
    drop(second);
    let deadline = Instant::now() + Duration::from_secs(2);
    let gone = loop {
        let left = deadline.checked_duration_since(Instant::now()).expect("locker-gone within 2 s");
        let event = hub.wait_for_lock(left).expect("locker-gone");
        if event["state"] != "shown" { break event; }
    };
    assert_eq!(gone["state"], "locker-gone", "{gone}");
}

#[test]
fn an_early_fullscreen_request_is_cleared_by_one_without_output() {
    let comp = Compositor::start_outputs("1280x800,1024x768+1280+0");
    let mut c = TestClient::new(&comp);
    let out = c.output("HEADLESS-2");
    let w = c.map_toplevel_prepared((300, 200), |w| {
        w.set_fullscreen(Some(&out));
        w.set_fullscreen(None);
    });
    assert_eq!(c.last_configure(&w), (1280, 800), "fullscreen on the pointer's output");
    let list = ipc_request(&comp, "windows/list", json!({}));
    assert_eq!(list["windows"][0]["geometry"]["x"], 0, "{list}");
}

#[test]
fn a_window_unmapped_then_asking_for_fullscreen_on_an_output_maps_there() {
    let comp = Compositor::start_outputs("1280x800,1024x768+1280+0");
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((300, 200));
    c.unmap(&w);
    let out = c.output("HEADLESS-2");
    w.xdg().set_fullscreen(Some(&out));
    assert!(c.remap(&w), "the window maps again");
    assert_eq!(c.last_configure(&w), (1024, 768));
    let list = ipc_request(&comp, "windows/list", json!({}));
    let geo = &list["windows"][0]["geometry"];
    assert_eq!((geo["x"].clone(), geo["y"].clone()), (json!(1280), json!(0)), "on the requested output, not at its old place: {list}");
}

/// How long a hub idle test waits for an idle event that must come.
const IDLE_EVENT_WAIT: Duration = Duration::from_secs(5);

/// The next `idle` event on the hub connection `hub` within `timeout`: its
/// `state` (`dim`, `lock`, `active`), `None` when none came.
fn next_idle(hub: &mut common::ipc::IpcWatch, timeout: Duration) -> Option<String> {
    hub.wait_for_event("idle", timeout).map(|e| e["state"].as_str().unwrap_or("?").to_string())
}

/// Sends `method` with `data` on the hub connection and checks the reply;
/// the events that come before the reply are kept for `next_idle`.
fn hub_ok(hub: &mut common::ipc::IpcWatch, method: &str, data: serde_json::Value) {
    let reply = hub.request_keeping_events(method, data);
    assert_eq!(reply["ok"], true, "{method} refused: {reply}");
}

/// `debug/scene` as a whole.
fn scene_all(comp: &Compositor) -> serde_json::Value {
    let reply = ipc_request(comp, "debug/scene", json!({}));
    assert_eq!(reply["ok"], true, "debug/scene refused: {reply}");
    reply
}

#[test]
fn idle_dim_then_lock_events_follow_the_set_timers() {
    let comp = Compositor::start_debug();
    let refused = ipc_request(&comp, "idle/set", json!({"dim_secs": 1, "lock_secs": 2}));
    assert!(refused["error"].as_str().unwrap_or("").contains("only accepted from the hub"), "{refused}");
    let mut hub = lock_hub(&comp);
    let set = Instant::now();
    hub_ok(&mut hub, "idle/set", json!({"dim_secs": 1, "lock_secs": 2}));
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("dim"));
    let dim = set.elapsed();
    assert!(dim >= Duration::from_millis(950) && dim < Duration::from_millis(1800), "dim after {dim:?}");
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("lock"));
    let lock = set.elapsed();
    assert!(lock >= Duration::from_millis(1950) && lock < Duration::from_millis(2800), "lock after {lock:?}");
    assert_eq!(next_idle(&mut hub, Duration::from_millis(1500)), None, "each event once per idle period");
    // 0 = never: new timers end the idle period (active) and nothing more comes.
    hub_ok(&mut hub, "idle/set", json!({"dim_secs": 0, "lock_secs": 0}));
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("active"), "new timers end the idle period");
    assert_eq!(next_idle(&mut hub, Duration::from_millis(1500)), None, "0 never fires");
}

#[test]
fn input_after_dim_sends_active() {
    let comp = Compositor::start_debug();
    let mut hub = lock_hub(&comp);
    hub_ok(&mut hub, "idle/set", json!({"dim_secs": 1, "lock_secs": 0}));
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("dim"));
    assert_eq!(scene_of(&comp, "HEADLESS-1")["dim"], true);
    let moved = Instant::now();
    assert_eq!(ipc_request(&comp, "debug/pointer", json!({"x": 10.0, "y": 10.0}))["ok"], true);
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("active"));
    assert_eq!(scene_of(&comp, "HEADLESS-1")["dim"], false, "input clears the dim");
    // The timer starts again from the input.
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("dim"));
    assert!(moved.elapsed() >= Duration::from_millis(950), "dim again only after a full period: {:?}", moved.elapsed());
    assert_eq!(ipc_request(&comp, "debug/key", json!({"keycode": 38}))["ok"], true);
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("active"), "a key undims too");
}

#[test]
fn a_shown_wayland_inhibitor_stops_the_idle_events() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let mut idle = idle_client::IdleClient::on(w.wl_surface());
    let _inhibitor = idle.inhibit(w.wl_surface());
    let mut hub = lock_hub(&comp);
    hub_ok(&mut hub, "idle/set", json!({"dim_secs": 1, "lock_secs": 2}));
    assert_eq!(next_idle(&mut hub, Duration::from_millis(2600)), None, "a shown inhibitor holds the hub timers");
    let minimized = Instant::now();
    w.xdg().set_minimized();
    c.roundtrip();
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("dim"), "dim once the inhibitor is hidden");
    assert!(minimized.elapsed() >= Duration::from_millis(900), "the timer starts at the end of the inhibition: {:?}", minimized.elapsed());
}

#[test]
fn an_external_inhibitor_count_stops_the_idle_events() {
    let comp = Compositor::start_debug();
    let refused = ipc_request(&comp, "idle/inhibit", json!({"count": 1}));
    assert!(refused["error"].as_str().unwrap_or("").contains("only accepted from the hub"), "{refused}");
    let mut hub = lock_hub(&comp);
    hub_ok(&mut hub, "idle/inhibit", json!({"count": 1}));
    hub_ok(&mut hub, "idle/set", json!({"dim_secs": 1, "lock_secs": 2}));
    assert_eq!(next_idle(&mut hub, Duration::from_millis(2600)), None, "an external inhibitor holds the hub timers");
    hub_ok(&mut hub, "idle/inhibit", json!({"count": 0}));
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("dim"), "dim once the count is 0");
    // An inhibitor that starts while dimmed ends the idle period.
    hub_ok(&mut hub, "idle/inhibit", json!({"count": 2}));
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("active"));
    assert_eq!(scene_of(&comp, "HEADLESS-1")["dim"], false);
    assert_eq!(next_idle(&mut hub, Duration::from_millis(2600)), None, "still inhibited");
}

#[test]
fn the_dim_overlay_is_in_the_scene_while_dimmed() {
    let comp = Compositor::start_debug();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    let before = scene_all(&comp);
    assert_eq!(before["dim_alpha"], serde_json::Value::Null, "{before}");
    assert_eq!(before["outputs"][0]["dim"], false);
    let mut hub = lock_hub(&comp);
    hub_ok(&mut hub, "idle/set", json!({"dim_secs": 1, "lock_secs": 0}));
    assert_eq!(next_idle(&mut hub, IDLE_EVENT_WAIT).as_deref(), Some("dim"));
    let ramp = scene_all(&comp);
    let alpha = ramp["dim_alpha"].as_f64().expect("dim_alpha while dimmed");
    assert!((0.0..0.6).contains(&alpha), "ramping: {alpha}");
    let out = &ramp["outputs"][0];
    assert_eq!(out["dim"], true, "{ramp}");
    assert!(out["windows"].as_array().is_some_and(|ws| !ws.is_empty()), "the windows stay under the overlay: {ramp}");
    std::thread::sleep(Duration::from_millis(2100));
    let full = scene_all(&comp)["dim_alpha"].as_f64().expect("dim_alpha");
    assert!((full - 0.6).abs() < 0.001, "full after 2 s: {full}");
    // While locked the overlay is not drawn: the lock is black.
    let sleeper = NoWindowLocker::start();
    lock_enter(&mut hub, sleeper.pid());
    let locked = scene_of(&comp, "HEADLESS-1");
    assert_eq!((locked["black"].clone(), locked["dim"].clone()), (json!(true), json!(false)), "{locked}");
    lock_exit(&mut hub);
    assert_eq!(scene_of(&comp, "HEADLESS-1")["dim"], true, "still dimmed after the unlock until input");
    drop(w);
}

#[test]
fn outputs_power_off_pauses_captures_and_on_resumes() {
    use wayland_client::protocol::wl_shm::Format;
    let comp = Compositor::start_debug();
    let refused = ipc_request(&comp, "outputs/power", json!({"on": false}));
    assert!(refused["error"].as_str().unwrap_or("").contains("only accepted from the hub"), "{refused}");
    let mut c = TestClient::new(&comp);
    let mut hub = lock_hub(&comp);
    hub_ok(&mut hub, "outputs/power", json!({"on": false}));
    assert!(comp.wait_log("headless: outputs power off: no-op", Duration::from_secs(2)));
    assert_eq!(scene_all(&comp)["outputs_off"], true);
    let mut capture = c.capture_frame(None);
    c.capture_send_copy(&mut capture, (1920, 1080), Format::Xrgb8888, false);
    let until = Instant::now() + LOCKED_QUIET;
    while Instant::now() < until {
        c.roundtrip();
        let events = c.capture_events(&capture);
        assert!(!events.ready && !events.failed, "answered while the outputs are off: {events:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(screencopy_pending(&comp, None), 1, "the copy waits while the outputs are off");
    hub_ok(&mut hub, "outputs/power", json!({"on": true}));
    let events = c.capture_wait(&capture);
    assert!(events.ready && !events.failed, "{events:?}");
    assert!(comp.wait_log("captures paused: 0 held until the resume (outputs off)", Duration::from_secs(2)));
    assert!(comp.wait_log("captures resumed: 1 held", Duration::from_secs(2)));
    assert_eq!(scene_all(&comp)["outputs_off"], false);
    // Any input powers them on too (the hub may be gone).
    hub_ok(&mut hub, "outputs/power", json!({"on": false}));
    assert_eq!(scene_all(&comp)["outputs_off"], true);
    assert_eq!(ipc_request(&comp, "debug/pointer", json!({"x": 20.0, "y": 20.0}))["ok"], true);
    assert_eq!(scene_all(&comp)["outputs_off"], false, "input powers the outputs on");
    assert!(comp.wait_log("outputs: powered on (input)", Duration::from_secs(2)));
}

#[test]
fn the_external_inhibitor_count_goes_with_the_hub() {
    let comp = Compositor::start_debug();
    let mut old = lock_hub(&comp);
    hub_ok(&mut old, "idle/inhibit", json!({"count": 1}));
    hub_ok(&mut old, "idle/set", json!({"dim_secs": 1, "lock_secs": 0}));
    assert_eq!(next_idle(&mut old, Duration::from_millis(1600)), None, "inhibited by the external count");
    drop(old);
    assert!(comp.wait_log("the count is reset to 0", Duration::from_secs(2)), "the count of a dead hub is dropped");
    let mut new = lock_hub(&comp);
    assert_eq!(next_idle(&mut new, IDLE_EVENT_WAIT).as_deref(), Some("dim"), "the timers run again for the new hub");
}

#[test]
fn a_new_hub_drops_the_external_count_of_the_old_one() {
    let comp = Compositor::start_debug();
    let mut old = lock_hub(&comp);
    hub_ok(&mut old, "idle/inhibit", json!({"count": 2}));
    hub_ok(&mut old, "idle/set", json!({"dim_secs": 1, "lock_secs": 0}));
    // A live update: the new hub connects while the old connection is still open.
    let mut new = lock_hub(&comp);
    assert!(comp.wait_log("the count is reset to 0", Duration::from_secs(2)));
    assert_eq!(next_idle(&mut new, IDLE_EVENT_WAIT).as_deref(), Some("dim"));
    drop(old);
}

/// Scrolls by `amount` through `debug/wheel`, the pointer not moved.
fn wheel(comp: &Compositor, amount: i64) {
    let reply = ipc_request(comp, "debug/wheel", json!({"amount": amount}));
    assert_eq!(reply["ok"], true, "debug/wheel refused: {reply}");
}

/// Maps an OVERLAY layer 600x400 at the top left corner that takes no
/// keyboard: it comes under a pointer that does not move.
fn map_under_the_pointer(c: &mut TestClient) -> common::TestLayer {
    c.map_layer(Layer::Overlay, Anchor::TOP | Anchor::LEFT, (600, 400), 0, KeyboardInteractivity::None)
}

#[test]
fn unmoved_pointer_a_press_goes_to_the_layer_mapped_under_it_and_to_the_window_after_it() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    pointer_to(&comp, 100, 50);
    let layer = map_under_the_pointer(&mut c);
    button(&comp, "right", "press");
    button(&comp, "right", "release");
    c.roundtrip();
    assert_eq!(c.pointer_presses(), vec![(layer.wl_surface().clone(), 100.0, 50.0)], "the layer gets the press, the window nothing");
    assert_eq!(c.pointer_releases(), vec![layer.wl_surface().clone()]);
    c.hide_layer(&layer);
    button(&comp, "middle", "press");
    button(&comp, "middle", "release");
    c.roundtrip();
    assert_eq!(c.pointer_presses().len(), 2);
    assert_eq!(&c.pointer_presses()[1].0, w.wl_surface(), "the layer is gone: the window gets it");
}

#[test]
fn unmoved_pointer_the_wheel_goes_to_the_layer_mapped_under_it() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    pointer_to(&comp, 100, 50);
    let layer = map_under_the_pointer(&mut c);
    wheel(&comp, 15);
    c.roundtrip();
    assert_eq!(c.pointer_scrolls(), vec![layer.wl_surface().clone()], "the layer scrolls, the window does not");
}

#[test]
fn unmoved_pointer_with_the_right_focus_gets_no_extra_motion() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    place_400x300(&comp, 1, 0, 0);
    pointer_to(&comp, 100, 50);
    // The same surface with another origin is still the right focus.
    place_400x300(&comp, 1, 20, 10);
    c.roundtrip();
    let moves = c.pointer_moves();
    button(&comp, "left", "press");
    button(&comp, "left", "release");
    wheel(&comp, 15);
    c.roundtrip();
    assert_eq!((c.pointer_presses().len(), c.pointer_scrolls()), (1, vec![w.wl_surface().clone()]));
    assert_eq!(c.pointer_moves(), moves, "no enter, leave or motion");
}

#[test]
fn unmoved_pointer_a_button_held_on_a_window_keeps_everything_there_until_its_release() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let w = c.map_toplevel((400, 300));
    pointer_to(&comp, 100, 50);
    button(&comp, "left", "press");
    let layer = map_under_the_pointer(&mut c);
    button(&comp, "right", "press");
    wheel(&comp, 15);
    button(&comp, "right", "release");
    button(&comp, "left", "release");
    c.roundtrip();
    let window = w.wl_surface().clone();
    assert!(c.pointer_presses().iter().all(|p| p.0 == window), "{:?}", c.pointer_presses());
    assert_eq!(c.pointer_presses().len(), 2);
    assert_eq!(c.pointer_releases(), vec![window.clone(), window.clone()], "a release goes where its press went");
    assert_eq!(c.pointer_scrolls(), vec![window]);
    drop(layer);
}

#[test]
fn unmoved_pointer_an_open_menu_keeps_its_grab() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let panel = map_panel(&mut c);
    let _w = c.map_toplevel((400, 300));
    click(&comp, 960, 20);
    c.roundtrip();
    let menu = c.map_popup_grabbed(&panel, Rect { x: 50, y: 10, w: 1, h: 1 }, (200, 200));
    pointer_to(&comp, 100, 100);
    c.roundtrip();
    assert_eq!(c.pointer_focus(), Some(menu.wl_surface().clone()));
    let before = c.pointer_presses().len();
    let _layer = map_under_the_pointer(&mut c);
    button(&comp, "left", "press");
    button(&comp, "left", "release");
    wheel(&comp, 15);
    c.roundtrip();
    assert!(!c.popup_dismissed(&menu), "the menu stays open");
    assert_eq!(c.pointer_presses().len(), before + 1);
    assert_eq!(&c.pointer_presses()[before].0, menu.wl_surface(), "the menu gets the press");
    assert_eq!(c.pointer_scrolls(), vec![menu.wl_surface().clone()], "and the wheel");
}

#[test]
fn unmoved_pointer_a_drag_and_drop_drops_on_the_target_it_entered() {
    let comp = Compositor::start();
    let (mut a, wa, mut b, _wb) = drag_setup(&comp);
    let _icon = a.start_drag(&wa, TEXT_MIME, TEXT);
    pointer_to(&comp, 1000, 150);
    assert!(b.wait_dnd_event("enter", SELECTION_TIMEOUT), "{:?}", b.dnd_events());
    b.dnd_accept(TEXT_MIME);
    let mut other = TestClient::new(&comp);
    let _layer = other.map_layer(Layer::Overlay, Anchor::TOP | Anchor::LEFT, (1200, 400), 0, KeyboardInteractivity::None);
    wheel(&comp, 15);
    button(&comp, "right", "press");
    button(&comp, "right", "release");
    b.roundtrip();
    assert!(!b.dnd_events().contains(&"leave"), "the drag goes on: {:?}", b.dnd_events());
    button(&comp, "left", "release");
    assert!(b.wait_dnd_event("drop", SELECTION_TIMEOUT), "{:?}", b.dnd_events());
    other.roundtrip();
    assert!(other.dnd_events().is_empty() && other.pointer_presses().is_empty() && other.pointer_scrolls().is_empty());
}

#[test]
fn unmoved_pointer_an_alt_drag_goes_on_over_a_new_layer() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let _w = c.map_toplevel((400, 300));
    place_400x300(&comp, 1, 0, 0);
    pointer_to(&comp, 200, 150);
    key_state(&comp, "Alt_L", "press");
    button(&comp, "left", "press");
    let _layer = map_under_the_pointer(&mut c);
    wheel(&comp, 15);
    button(&comp, "right", "press");
    button(&comp, "right", "release");
    pointer_to(&comp, 300, 250);
    pointer_to(&comp, 900, 500);
    button(&comp, "left", "release");
    key_state(&comp, "Alt_L", "release");
    c.roundtrip();
    assert_eq!(window_rect(&comp, 1).0, (700, 350, 400, 300), "the window followed the pointer to the end");
    assert!(c.pointer_presses().is_empty(), "no client saw a press of the drag: {:?}", c.pointer_presses());
}

#[test]
fn unmoved_pointer_while_locked_a_press_goes_to_the_locker_only() {
    let comp = Compositor::start();
    let mut c = TestClient::new(&comp);
    let mut locker = LockHelper::start(&comp);
    let window = windows_of_pid(&comp, locker.pid()).first().cloned().expect("the locker window");
    let mut hub = lock_hub(&comp);
    lock_enter(&mut hub, locker.pid());
    pointer_to(&comp, window["geometry"]["x"].as_i64().expect("x") + 10, window["geometry"]["y"].as_i64().expect("y") + 10);
    let _layer = c.map_layer(Layer::Overlay, Anchor::all(), (0, 0), 0, KeyboardInteractivity::None);
    button(&comp, "left", "press");
    button(&comp, "left", "release");
    wheel(&comp, 15);
    assert!(locker.wait_state("presses=1"), "the locker gets the press");
    c.roundtrip();
    assert_eq!((c.pointer_moves(), c.pointer_presses().len(), c.pointer_scrolls().len()), (0, 0, 0), "the layer gets nothing");
}
