//! The chooser window: a filter entry over a list of screens and windows.

use crate::lines::{self, Offer, CHOOSER_TIMEOUT};
use crate::Enrichment;
use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Width of the window in pixels.
const WINDOW_WIDTH: i32 = 560;

/// Padding around the window content.
const WINDOW_PADDING: i32 = 8;

/// Icon size of a row.
const ROW_ICON_SIZE: i32 = 24;

/// Tallest the list grows before it scrolls.
const LIST_MAX_HEIGHT: i32 = 360;

/// CSS class of the window.
const WINDOW_CLASS: &str = "opusdm-share-chooser";

/// Window-specific style, added to the shared OpusDM theme.
pub const CHOOSER_CSS: &str = "window.opusdm-share-chooser { border: 1px solid alpha(currentColor, 0.3); } \
     .chooser-input { font-size: 120%; } \
     .chooser-section { opacity: 0.6; font-weight: bold; margin: 6px 8px 2px 8px; } \
     .chooser-detail { opacity: 0.6; }";

/// Everything the window's callbacks share.
struct State {
    window: gtk::ApplicationWindow,
    input: gtk::Entry,
    list: gtk::ListBox,
    /// Offers in row order (screens first, then windows).
    offers: Vec<Offer>,
    chosen: Rc<RefCell<Option<String>>>,
}

/// Offers with the screens first, the order of input kept inside each group.
fn ordered(offers: Vec<Offer>) -> Vec<Offer> {
    let (monitors, windows): (Vec<Offer>, Vec<Offer>) = offers.into_iter().partition(|o| matches!(o, Offer::Monitor { .. }));
    monitors.into_iter().chain(windows).collect()
}

/// Open the chooser for `offers`. A choice is stored in `chosen`; a close or
/// the timeout leaves it empty.
pub fn open(app: &gtk::Application, offers: Vec<Offer>, enrichment: Option<&Enrichment>, chosen: Rc<RefCell<Option<String>>>) {
    let offers = ordered(offers);
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Choose what to share")
        .resizable(false)
        .default_width(WINDOW_WIDTH)
        .build();
    window.add_css_class(WINDOW_CLASS);
    // Wayland: an overlay layer surface centered on the screen (a no-op on X11).
    opusdm_ui::layer::init(&window, &opusdm_ui::layer::LayerSpec::modal_overlay("opusdm-share-chooser"));

    let input = gtk::Entry::new();
    input.add_css_class("chooser-input");
    input.set_placeholder_text(Some("Filter screens and windows"));
    input.set_primary_icon_name(Some("system-search-symbolic"));
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    // A double click chooses; Enter in the entry chooses the selected row.
    list.set_activate_on_single_click(false);
    for offer in &offers {
        list.append(&build_row(offer, enrichment));
    }
    let scroller = gtk::ScrolledWindow::builder().child(&list).propagate_natural_height(true).max_content_height(LIST_MAX_HEIGHT).hscrollbar_policy(gtk::PolicyType::Never).build();
    let cancel = gtk::Button::with_label("Cancel");
    cancel.set_halign(gtk::Align::End);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
    for set in [gtk::Widget::set_margin_start, gtk::Widget::set_margin_end, gtk::Widget::set_margin_top, gtk::Widget::set_margin_bottom] {
        set(root.upcast_ref(), WINDOW_PADDING);
    }
    root.append(&input);
    root.append(&scroller);
    root.append(&cancel);
    window.set_child(Some(&root));

    let state = Rc::new(State { window: window.clone(), input: input.clone(), list: list.clone(), offers, chosen });
    wire(&state, &cancel);
    set_headers(&state);
    select_first_match(&state);
    start_timeout(&window);
    window.present();
    input.grab_focus();
}

/// Cancel the chooser when nobody answered within `CHOOSER_TIMEOUT`.
fn start_timeout(window: &gtk::ApplicationWindow) {
    let weak = window.downgrade();
    glib::timeout_add_local_once(CHOOSER_TIMEOUT, move || {
        let Some(window) = weak.upgrade() else {
            opusdm_ipc::err_log!(crate::LOG_TAG, "the timeout fired but the window is already gone");
            return;
        };
        opusdm_ipc::err_log!(crate::LOG_TAG, "no answer within {} s: cancelling", CHOOSER_TIMEOUT.as_secs());
        window.close();
    });
}

/// One row: the icon, the name and the dimmed detail.
fn build_row(offer: &Offer, enrichment: Option<&Enrichment>) -> gtk::ListBoxRow {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    line.set_margin_top(4);
    line.set_margin_bottom(4);
    let (icon, name, detail) = describe(offer, enrichment);
    if let Some(icon) = icon {
        let image = gtk::Image::from_icon_name(&icon);
        image.set_pixel_size(ROW_ICON_SIZE);
        line.append(&image);
    }
    let name = gtk::Label::new(Some(&name));
    name.set_xalign(0.0);
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    line.append(&name);
    let detail = gtk::Label::new(Some(&detail));
    detail.add_css_class("chooser-detail");
    detail.set_xalign(1.0);
    detail.set_hexpand(true);
    line.append(&detail);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&line));
    row
}

/// The icon name (none in the plain list), the main text and the detail text
/// of `offer`. Without the compositor's answer the main text is the line
/// portal-wlr sent.
fn describe(offer: &Offer, enrichment: Option<&Enrichment>) -> (Option<String>, String, String) {
    let Some(enrichment) = enrichment else { return (None, offer.line().to_string(), String::new()) };
    match offer {
        Offer::Monitor { name, description, .. } => {
            let size = enrichment.outputs.as_ref().and_then(|o| lines::monitor_size(o, name));
            let detail = [Some(description.clone()).filter(|d| !d.is_empty()), size].into_iter().flatten().collect::<Vec<_>>().join("  ");
            (Some("video-display".to_string()), name.clone(), detail)
        }
        Offer::Window { title, identifier, .. } => {
            let found = enrichment.windows.as_deref().and_then(|w| lines::find_window(w, identifier));
            let icon = found.map(|w| w.app_id.to_lowercase()).filter(|id| !id.is_empty() && has_icon(id)).unwrap_or_else(|| "application-x-executable".to_string());
            let detail = found.map(|w| format!("Desktop {}", w.desktop + 1)).unwrap_or_default();
            (Some(icon), title.clone(), detail)
        }
    }
}

/// Whether the icon theme has an icon called `name`.
fn has_icon(name: &str) -> bool {
    gtk::gdk::Display::default().map(|d| gtk::IconTheme::for_display(&d).has_icon(name)).unwrap_or(false)
}

/// "Screens" / "Windows" headers on the first visible row of each kind.
fn set_headers(state: &Rc<State>) {
    let offers = state.offers.clone();
    state.list.set_header_func(move |row, before| {
        let kind = |r: &gtk::ListBoxRow| offers.get(usize::try_from(r.index()).unwrap_or(usize::MAX)).map(|o| matches!(o, Offer::Monitor { .. }));
        let this = kind(row);
        if before.is_some() && before.and_then(kind) == this {
            row.set_header(None::<&gtk::Widget>);
            return;
        }
        let label = gtk::Label::new(Some(if this == Some(true) { "Screens" } else { "Windows" }));
        label.add_css_class("chooser-section");
        label.set_xalign(0.0);
        row.set_header(Some(&label));
    });
}

/// Indexes of the offers that match the typed filter.
fn visible(state: &State) -> Vec<usize> {
    let text = state.input.text();
    (0..state.offers.len()).filter(|&i| lines::matches(&state.offers[i], &text)).collect()
}

/// Select the first offer that matches the filter.
fn select_first_match(state: &State) {
    if let Some(row) = visible(state).first().and_then(|&i| state.list.row_at_index(i as i32)) {
        state.list.select_row(Some(&row));
    }
}

/// Move the selection by `step` among the visible rows, staying inside.
fn move_selection(state: &State, step: i32) {
    let shown = visible(state);
    if shown.is_empty() { return; }
    let current = state.list.selected_row().and_then(|r| shown.iter().position(|&i| i as i32 == r.index())).map(|p| p as i32).unwrap_or(-1);
    let next = (current + step).clamp(0, shown.len() as i32 - 1) as usize;
    if let Some(row) = state.list.row_at_index(shown[next] as i32) {
        state.list.select_row(Some(&row));
    }
}

/// Choose row `index`: store its line and close the window.
fn choose(state: &State, index: usize) {
    let Some(offer) = state.offers.get(index) else {
        opusdm_ipc::err_log!(crate::LOG_TAG, "row {index} has no offer, ignored");
        return;
    };
    *state.chosen.borrow_mut() = Some(offer.line().to_string());
    state.window.close();
}

/// Connect the filter, the list, the buttons and the keys.
fn wire(state: &Rc<State>, cancel: &gtk::Button) {
    {
        let state = state.clone();
        state.input.clone().connect_changed(move |_| {
            let text = state.input.text();
            let offers = state.offers.clone();
            state.list.set_filter_func(move |row| offers.get(usize::try_from(row.index()).unwrap_or(usize::MAX)).is_some_and(|o| lines::matches(o, &text)));
            select_first_match(&state);
        });
    }
    {
        let state = state.clone();
        state.input.clone().connect_activate(move |_| match state.list.selected_row() {
            Some(row) => choose(&state, usize::try_from(row.index()).unwrap_or(usize::MAX)),
            None => opusdm_ipc::err_log!(crate::LOG_TAG, "Enter with no selected row (nothing matches the filter)"),
        });
    }
    {
        let state = state.clone();
        state.list.clone().connect_row_activated(move |_, row| choose(&state, usize::try_from(row.index()).unwrap_or(usize::MAX)));
    }
    {
        let window = state.window.clone();
        cancel.connect_clicked(move |_| window.close());
    }
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let state = state.clone();
        keys.connect_key_pressed(move |_, key, _, _| match key {
            gtk::gdk::Key::Escape => {
                state.window.close();
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Down => {
                move_selection(&state, 1);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Up => {
                move_selection(&state, -1);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
    }
    state.window.add_controller(keys);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screens_come_before_windows_keeping_the_input_order() {
        let (offers, _) = lines::parse_offers("Window: a (1)\nMonitor: M1 x\nWindow: b (2)\nMonitor: M2 y\n");
        let names: Vec<String> = ordered(offers).iter().map(|o| o.line().to_string()).collect();
        assert_eq!(names, vec!["Monitor: M1 x", "Monitor: M2 y", "Window: a (1)", "Window: b (2)"]);
    }

    #[test]
    fn without_the_compositor_a_row_shows_the_plain_line() {
        let (offers, _) = lines::parse_offers("Window: foot (x1)\n");
        assert_eq!(describe(&offers[0], None), (None, "Window: foot (x1)".to_string(), String::new()));
    }

    #[test]
    fn a_window_without_a_foreign_id_match_shows_the_plain_title() {
        let (offers, _) = lines::parse_offers("Window: foot (x1)\n");
        let enrichment = Enrichment { outputs: None, windows: Some(Vec::new()) };
        let (_, name, detail) = describe(&offers[0], Some(&enrichment));
        assert_eq!((name.as_str(), detail.as_str()), ("foot", ""));
    }
}
