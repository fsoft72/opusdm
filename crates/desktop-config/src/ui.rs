//! The three sections of the desktop-config window. Each is a builder that
//! owns its widgets and can read its values back into a settings struct.

use gtk4 as gtk;
use gtk::gio;
use gtk::prelude::*;
use opusdm_ipc::{PanelPosition, StartupApp};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::model::{hex_to_rgba, rgba_to_hex};
use opusdm_ui::{labeled_row, pick_file, section_heading, FilePick, LabelWidth};

/// True when `p` points at a file that exists and can be used as a background.
pub fn image_path_is_usable(p: Option<&Path>) -> bool {
    p.map(|p| p.is_file()).unwrap_or(false)
}

/// A "hex entry + colour swatch" control. Clicking the swatch opens a GTK
/// colour picker; the entry text is the source of truth (`#rrggbb`).
pub struct ColorRow {
    pub root: gtk::Box,
    entry: gtk::Entry,
}

impl ColorRow {
    /// Build the control seeded with `initial_hex`, using `window` as the
    /// colour dialog's parent. `label` is omitted (no leading name) when
    /// `None` - used where the caller supplies the row's identity some
    /// other way, e.g. a grid row label.
    pub fn new(window: &gtk::ApplicationWindow, label: Option<&str>, initial_hex: &str) -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let name = label.map(|text| {
            let name = gtk::Label::new(Some(text));
            name.set_xalign(0.0);
            name.set_size_request(60, -1);
            name
        });

        let entry = gtk::Entry::new();
        entry.set_text(initial_hex);
        entry.set_max_width_chars(9);

        let swatch = gtk::DrawingArea::new();
        swatch.set_content_width(40);
        swatch.set_content_height(24);
        {
            let entry = entry.clone();
            swatch.set_draw_func(move |_da, cr, w, h| {
                let c = hex_to_rgba(&entry.text());
                cr.set_source_rgb(c.red() as f64, c.green() as f64, c.blue() as f64);
                cr.rectangle(0.0, 0.0, w as f64, h as f64);
                cr.fill().ok();
            });
        }
        {
            let swatch = swatch.clone();
            entry.connect_changed(move |_| swatch.queue_draw());
        }
        {
            let entry = entry.clone();
            let window = window.clone();
            let gesture = gtk::GestureClick::new();
            gesture.connect_released(move |_, _, _, _| {
                let dialog = gtk::ColorDialog::new();
                let start = hex_to_rgba(&entry.text());
                let entry = entry.clone();
                dialog.choose_rgba(
                    Some(&window),
                    Some(&start),
                    gio::Cancellable::NONE,
                    move |res| {
                        if let Ok(c) = res {
                            entry.set_text(&rgba_to_hex(&c));
                        }
                    },
                );
            });
            swatch.add_controller(gesture);
        }

        if let Some(name) = &name {
            row.append(name);
        }
        row.append(&entry);
        row.append(&swatch);
        Self { root: row, entry }
    }

    /// The chosen colour as `#rrggbb`.
    pub fn hex(&self) -> String {
        rgba_to_hex(&hex_to_rgba(&self.entry.text()))
    }

    /// Call `f` every time the colour text changes.
    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        self.entry.connect_changed(move |_| f());
    }

    /// Overwrite the entry, which redraws the swatch too.
    pub fn set_hex(&self, hex: &str) {
        self.entry.set_text(hex);
    }
}

const ICON_PRESETS: [(&str, i32); 3] = [("S", 48), ("M", 64), ("L", 96)];
const SPACING_PRESETS: [(&str, i32); 3] = [("S", 56), ("M", 96), ("L", 140)];
const GAP_PRESETS: [(&str, i32); 3] = [("0", 0), ("4", 4), ("12", 12)];
const INFO_DELAY_PRESETS: [(&str, i32); 3] = [("Off", 0), ("200", 200), ("600", 600)];

/// The ICON GRID section: three spin buttons (icon size, grid spacing, grid
/// gap), each with preset buttons that fill the spin value. The pitch of the
/// desktop grid is `grid spacing + grid gap`, independent of the label widths.
pub struct GridSection {
    pub root: gtk::Box,
    icon_spin: gtk::SpinButton,
    spacing_spin: gtk::SpinButton,
    gap_spin: gtk::SpinButton,
    info_delay_spin: gtk::SpinButton,
}

impl GridSection {
    /// Build the section seeded from the current values.
    pub fn new(icon_size: i32, grid_spacing: i32, grid_gap: i32, info_delay_ms: u32) -> Self {
        let (imin, imax) = opusdm_ipc::ICON_SIZE_RANGE;
        let (smin, smax) = opusdm_ipc::GRID_SPACING_RANGE;
        let (gmin, gmax) = opusdm_ipc::GRID_GAP_RANGE;

        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.append(&section_heading("ICON GRID"));

        let icon_spin = gtk::SpinButton::with_range(imin as f64, imax as f64, 1.0);
        icon_spin.set_value(icon_size.clamp(imin, imax) as f64);
        root.append(&preset_row("Icon size", &icon_spin, &ICON_PRESETS));

        let spacing_spin = gtk::SpinButton::with_range(smin as f64, smax as f64, 1.0);
        spacing_spin.set_value(grid_spacing.clamp(smin, smax) as f64);
        root.append(&preset_row("Grid spacing", &spacing_spin, &SPACING_PRESETS));

        let gap_spin = gtk::SpinButton::with_range(gmin as f64, gmax as f64, 1.0);
        gap_spin.set_value(grid_gap.clamp(gmin, gmax) as f64);
        root.append(&preset_row("Grid gap", &gap_spin, &GAP_PRESETS));

        let (dmin, dmax) = opusdm_ipc::ICON_INFO_DELAY_RANGE;
        let info_delay_spin = gtk::SpinButton::with_range(dmin as f64, dmax as f64, 50.0);
        info_delay_spin.set_value(info_delay_ms.clamp(dmin, dmax) as f64);
        info_delay_spin.set_tooltip_text(Some("Milliseconds the pointer rests on an icon before its details appear (0 = never)"));
        root.append(&preset_row("Info delay", &info_delay_spin, &INFO_DELAY_PRESETS));

        Self { root, icon_spin, spacing_spin, gap_spin, info_delay_spin }
    }

    /// Current icon size in pixels.
    pub fn icon_size(&self) -> i32 {
        self.icon_spin.value() as i32
    }

    /// Current grid spacing (cell size) in pixels.
    pub fn grid_spacing(&self) -> i32 {
        self.spacing_spin.value() as i32
    }

    /// Current grid gap (space between cells) in pixels.
    pub fn grid_gap(&self) -> i32 {
        self.gap_spin.value() as i32
    }

    /// Current delay of the icon details box in milliseconds (0 = off).
    pub fn info_delay_ms(&self) -> u32 {
        self.info_delay_spin.value() as u32
    }

    #[cfg(test)]
    fn set_icon_size_for_test(&self, v: i32) {
        self.icon_spin.set_value(v as f64);
    }
}

/// A row: a label, a spin button, and preset buttons that set the spin value.
fn preset_row(
    label: &str,
    spin: &gtk::SpinButton,
    presets: &'static [(&'static str, i32)],
) -> gtk::Box {
    let row = labeled_row(label, LabelWidth::Pixels(90), 6, spin);
    for (text, value) in presets {
        let b = gtk::Button::with_label(text);
        b.add_css_class("flat");
        let spin = spin.clone();
        let value = *value;
        b.connect_clicked(move |_| spin.set_value(value as f64));
        row.append(&b);
    }
    row
}

/// The DESKTOP FOLDER section: an override path with Browse and Reset.
/// An empty entry means "no override - use the XDG/~ resolution".
pub struct FolderSection {
    pub root: gtk::Box,
    entry: gtk::Entry,
}

impl FolderSection {
    /// Build the section. `override_dir` seeds the entry; `None` leaves it
    /// empty (the placeholder shows the default behaviour).
    pub fn new(override_dir: Option<&Path>) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.append(&section_heading("DESKTOP FOLDER"));

        let entry = gtk::Entry::new();
        entry.set_editable(false);
        entry.set_hexpand(true);
        entry.set_placeholder_text(Some("Default ($XDG_DESKTOP_DIR, then ~/Desktop)"));
        if let Some(p) = override_dir {
            entry.set_text(&p.to_string_lossy());
        }

        let browse = gtk::Button::with_label("Browse...");
        let reset = gtk::Button::with_label("Reset to default");
        {
            let entry = entry.clone();
            browse.connect_clicked(move |btn| {
                let dialog = gtk::FileDialog::builder()
                    .title("Choose the desktop folder")
                    .build();
                let entry = entry.clone();
                let win = btn.root().and_downcast::<gtk::Window>();
                dialog.select_folder(win.as_ref(), gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            entry.set_text(&path.to_string_lossy());
                        }
                    }
                });
            });
        }
        {
            let entry = entry.clone();
            reset.connect_clicked(move |_| entry.set_text(""));
        }

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.append(&entry);
        row.append(&browse);
        row.append(&reset);
        root.append(&row);
        Self { root, entry }
    }

    /// The chosen override, or `None` when the entry is empty.
    pub fn override_dir(&self) -> Option<PathBuf> {
        let t = self.entry.text().to_string();
        (!t.is_empty()).then(|| PathBuf::from(t))
    }
}

/// Quick values for the minimum width of the panel window buttons, in pixels.
const BUTTON_WIDTH_PRESETS: [(&str, i32); 4] = [("Off", 0), ("S", 80), ("M", 120), ("L", 200)];

/// The PANEL section: a drop-down choosing which screen edge the panel is
/// docked to, and the minimum width of its window buttons.
pub struct PanelSection {
    pub root: gtk::Box,
    position: gtk::DropDown,
    button_width_spin: gtk::SpinButton,
}

impl PanelSection {
    /// Build the section seeded with the current panel position and minimum
    /// width of the window buttons.
    pub fn new(initial: PanelPosition, button_min_width: i32) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.append(&section_heading("PANEL"));

        let position = gtk::DropDown::from_strings(&["Top", "Bottom"]);
        position.set_selected(match initial {
            PanelPosition::Top => 0,
            PanelPosition::Bottom => 1,
        });

        root.append(&labeled_row("Position", LabelWidth::Pixels(90), 8, &position));

        let (min, max) = opusdm_ipc::PANEL_BUTTON_MIN_WIDTH_RANGE;
        let button_width_spin = gtk::SpinButton::with_range(min as f64, max as f64, 10.0);
        button_width_spin.set_value(button_min_width.clamp(min, max) as f64);
        button_width_spin.set_tooltip_text(Some("Minimum width in pixels of the window buttons (0 = as wide as the title). They get narrower when the bar is full"));
        root.append(&preset_row("Button width", &button_width_spin, &BUTTON_WIDTH_PRESETS));
        Self { root, position, button_width_spin }
    }

    /// Call `f` with the new panel position whenever the drop-down changes,
    /// so a sibling section (the Dock tab) can react live.
    pub fn connect_position_changed(&self, f: impl Fn(PanelPosition) + 'static) {
        let position_dropdown = self.position.clone();
        self.position.connect_selected_notify(move |_| {
            f(Self::position_of(position_dropdown.selected()));
        });
    }

    /// Decode the drop-down's selected index into a position.
    fn position_of(selected: u32) -> PanelPosition {
        match selected {
            1 => PanelPosition::Bottom,
            _ => PanelPosition::Top,
        }
    }

    /// The chosen minimum width of the window buttons, in pixels.
    pub fn button_min_width(&self) -> i32 {
        self.button_width_spin.value() as i32
    }

    /// The chosen panel position.
    pub fn position(&self) -> PanelPosition {
        match self.position.selected() {
            1 => PanelPosition::Bottom,
            _ => PanelPosition::Top,
        }
    }
}

/// The virtual screens section: how many virtual desktops the window
/// manager offers.
pub struct VirtualScreensSection {
    pub root: gtk::Box,
    spin: gtk::SpinButton,
    wrap: gtk::CheckButton,
}

impl VirtualScreensSection {
    /// Build the section seeded with the current number of virtual screens
    /// and whether the next/previous steps wrap around.
    pub fn new(initial: u32, wrap_initial: bool) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.append(&section_heading("VIRTUAL SCREENS"));

        let (lo, hi) = opusdm_ipc::VIRTUAL_SCREENS_RANGE;
        let spin = gtk::SpinButton::with_range(lo as f64, hi as f64, 1.0);
        spin.set_value(initial as f64);

        root.append(&labeled_row("Number of screens", LabelWidth::Pixels(130), 8, &spin));

        let wrap = gtk::CheckButton::with_label("Loop from the last screen to the first (and back)");
        wrap.set_active(wrap_initial);
        root.append(&wrap);
        Self { root, spin, wrap }
    }

    /// Whether going past the last (or first) screen wraps around.
    pub fn wrap(&self) -> bool {
        self.wrap.is_active()
    }

    /// The chosen number of virtual screens.
    pub fn count(&self) -> u32 {
        self.spin.value_as_int().max(1) as u32
    }
}

/// The brightness section: a slider that changes the monitor brightness as it
/// moves. Detection and every change run on the `opusdm-brightness` worker,
/// so the window never waits for `ddcutil`.
pub struct BrightnessSection {
    pub root: gtk::Box,
}

impl BrightnessSection {
    /// Build the section; the slider stays disabled until a method is found.
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.append(&section_heading("BRIGHTNESS"));

        let scale = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            opusdm_brightness::MIN_PERCENT as f64,
            opusdm_brightness::MAX_PERCENT as f64,
            1.0,
        );
        scale.set_hexpand(true);
        scale.set_draw_value(true);
        scale.set_value_pos(gtk::PositionType::Right);
        scale.set_sensitive(false);

        root.append(&labeled_row("Monitor brightness", LabelWidth::Pixels(130), 8, &scale));

        let status = gtk::Label::new(Some("Looking for a way to change it..."));
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.add_css_class("dim-label");
        root.append(&status);

        let (controller, events) = opusdm_brightness::spawn(opusdm_brightness::detect);
        // Set while the slider is moved by the code, so it is not sent back.
        let syncing = Rc::new(Cell::new(false));
        {
            let syncing = syncing.clone();
            let status = status.clone();
            scale.connect_value_changed(move |s| {
                if syncing.get() {
                    return;
                }
                if let Err(e) = controller.set(s.value().round() as u8) {
                    status.set_text(&e.to_string());
                }
            });
        }

        // The future holds weak references, so closing the window drops the
        // controller, which stops the worker and ends the loop.
        let scale_weak = scale.downgrade();
        let status_weak = status.downgrade();
        gtk::glib::spawn_future_local(async move {
            let mut method = String::new();
            while let Ok(event) = events.recv().await {
                let (Some(scale), Some(status)) = (scale_weak.upgrade(), status_weak.upgrade()) else { break };
                match event {
                    opusdm_brightness::Event::Ready { method: name, percent } => {
                        method = format!("Method: {name}");
                        syncing.set(true);
                        scale.set_value(opusdm_brightness::clamp_percent(percent) as f64);
                        syncing.set(false);
                        scale.set_sensitive(true);
                        status.set_text(&method);
                    }
                    opusdm_brightness::Event::Unavailable(reason) => status.set_text(&reason),
                    opusdm_brightness::Event::Applied(_) | opusdm_brightness::Event::Current(_) => status.set_text(&method),
                    opusdm_brightness::Event::Failed(reason) => status.set_text(&reason),
                }
            }
        });
        Self { root }
    }
}

impl Default for BrightnessSection {
    fn default() -> Self {
        Self::new()
    }
}

/// One row of the startup apps list: its widget and the three inputs.
struct StartupRow {
    row: gtk::Box,
    command: gtk::Entry,
    wait: gtk::SpinButton,
    in_tray: gtk::CheckButton,
}

/// The startup apps section: whether a Lister opens at start, and the
/// programs started with the session, each with the seconds to wait (from
/// the hub start) before it is launched and whether it starts with no
/// window, only in the tray.
pub struct StartupAppsSection {
    pub root: gtk::Box,
    open_lister: gtk::CheckButton,
    list: gtk::Box,
    rows: Rc<RefCell<Vec<StartupRow>>>,
}

impl StartupAppsSection {
    /// Build the section seeded with the saved startup apps and the saved
    /// "open a Lister at start" choice.
    pub fn new(initial: &[StartupApp], open_lister_at_start: bool) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.append(&section_heading("STARTUP APPS"));
        let open_lister = gtk::CheckButton::with_label("Open a Lister on the home folder at start");
        open_lister.set_active(open_lister_at_start);
        root.append(&open_lister);
        let hint = gtk::Label::new(Some(
            "Started with the session, each after its own wait (seconds from when the panel tray is ready). \
             Tray: start with no window, only the tray icon (an app with no tray icon quits instead).",
        ));
        hint.set_wrap(true);
        hint.set_xalign(0.0);
        hint.add_css_class("dim-label");
        root.append(&hint);

        let list = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.append(&list);
        let add = gtk::Button::with_label("Add");
        add.set_halign(gtk::Align::Start);
        root.append(&add);

        let section = Self { root, open_lister, list, rows: Rc::new(RefCell::new(Vec::new())) };
        for app in initial {
            section.add_row(app);
        }
        {
            let (list, rows) = (section.list.clone(), section.rows.clone());
            add.connect_clicked(move |_| Self::append_row(&list, &rows, &StartupApp { command: String::new(), wait_secs: 0, start_in_tray: false }));
        }
        section
    }

    /// Append a row seeded with `app`.
    fn add_row(&self, app: &StartupApp) {
        Self::append_row(&self.list, &self.rows, app);
    }

    /// Build a row for `app`, add it to `list` and track it in `rows`.
    fn append_row(list: &gtk::Box, rows: &Rc<RefCell<Vec<StartupRow>>>, app: &StartupApp) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);

        let command = gtk::Entry::new();
        command.set_hexpand(true);
        command.set_placeholder_text(Some("Command, e.g. firefox or nm-applet"));
        command.set_text(&app.command);

        let browse = gtk::Button::with_label("Browse...");
        {
            let command = command.clone();
            browse.connect_clicked(move |btn| {
                let command = command.clone();
                let win = btn.root().and_downcast::<gtk::Window>();
                pick_file(win.as_ref(), &FilePick { title: "Choose the program to start", ..Default::default() }, move |path| {
                    command.set_text(&path.to_string_lossy());
                });
            });
        }

        let (lo, hi) = opusdm_ipc::STARTUP_WAIT_SECS_RANGE;
        let wait = gtk::SpinButton::with_range(lo as f64, hi as f64, 1.0);
        wait.set_value(app.wait_secs as f64);
        wait.set_tooltip_text(Some("Seconds to wait before starting it"));
        let wait_label = gtk::Label::new(Some("Wait (s)"));

        let in_tray = gtk::CheckButton::with_label("Tray");
        in_tray.set_active(app.start_in_tray);
        in_tray.set_tooltip_text(Some(
            "Start with no window: the first window the app opens is minimized and closed, so it stays only in the tray",
        ));

        let remove = gtk::Button::with_label("Remove");
        {
            let (list, rows, row) = (list.clone(), rows.clone(), row.clone());
            remove.connect_clicked(move |_| {
                list.remove(&row);
                rows.borrow_mut().retain(|r| r.row != row);
            });
        }

        row.append(&command);
        row.append(&browse);
        row.append(&wait_label);
        row.append(&wait);
        row.append(&in_tray);
        row.append(&remove);
        list.append(&row);
        rows.borrow_mut().push(StartupRow { row, command, wait, in_tray });
    }

    /// Whether a Lister opens at start.
    pub fn open_lister_at_start(&self) -> bool {
        self.open_lister.is_active()
    }

    /// The apps as edited, in list order. Blank commands are left for
    /// `DesktopSettings::sanitized` to drop.
    pub fn apps(&self) -> Vec<StartupApp> {
        self.rows
            .borrow()
            .iter()
            .map(|r| StartupApp {
                command: r.command.text().to_string(),
                wait_secs: r.wait.value_as_int().max(0) as u32,
                start_in_tray: r.in_tray.is_active(),
            })
            .collect()
    }

    /// Drop the row at `index`, as the Remove button does.
    #[cfg(test)]
    fn remove_row_for_test(&self, index: usize) {
        let row = self.rows.borrow()[index].row.clone();
        self.list.remove(&row);
        self.rows.borrow_mut().remove(index);
    }
}

/// The window transparency section: a master switch and the opacity of the
/// inactive and of the active windows, in percent.
pub struct WindowsSection {
    pub root: gtk::Box,
    enabled: gtk::CheckButton,
    inactive: gtk::Scale,
    active: gtk::Scale,
    snap: gtk::CheckButton,
}

impl WindowsSection {
    /// Build the section seeded with the current transparency and snapping settings.
    pub fn new(enabled: bool, inactive_opacity: u32, active_opacity: u32, snap_enabled: bool) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.append(&section_heading("TRANSPARENCY"));

        let enabled_check = gtk::CheckButton::with_label("Enable window transparency");
        enabled_check.set_active(enabled);
        root.append(&enabled_check);

        let inactive = Self::opacity_scale(inactive_opacity);
        let active = Self::opacity_scale(active_opacity);
        root.append(&Self::scale_row("Inactive windows", &inactive));
        root.append(&Self::scale_row("Active window", &active));

        // The sliders only matter while the switch is on.
        let sync = {
            let (inactive, active) = (inactive.clone(), active.clone());
            move |on: bool| {
                inactive.set_sensitive(on);
                active.set_sensitive(on);
            }
        };
        sync(enabled);
        enabled_check.connect_toggled(move |c| sync(c.is_active()));

        root.append(&section_heading("SNAPPING"));
        let snap = gtk::CheckButton::with_label("Snap windows dragged to the screen edges");
        snap.set_active(snap_enabled);
        root.append(&snap);

        Self { root, enabled: enabled_check, inactive, active, snap }
    }

    /// A horizontal 0-100 percent slider seeded with `value`, clamped to the accepted range.
    fn opacity_scale(value: u32) -> gtk::Scale {
        let (lo, hi) = opusdm_ipc::WINDOW_OPACITY_RANGE;
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, lo as f64, hi as f64, 1.0);
        scale.set_value(value.clamp(lo, hi) as f64);
        scale.set_digits(0);
        scale.set_draw_value(true);
        scale.set_value_pos(gtk::PositionType::Right);
        scale.set_hexpand(true);
        scale
    }

    /// A labelled row holding `scale`.
    fn scale_row(label: &str, scale: &gtk::Scale) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let name = gtk::Label::new(Some(label));
        name.set_xalign(0.0);
        name.set_size_request(130, -1);
        row.append(&name);
        row.append(scale);
        row
    }

    /// Whether transparency is switched on.
    pub fn enabled(&self) -> bool {
        self.enabled.is_active()
    }

    /// The chosen opacity of the inactive windows, in percent.
    pub fn inactive_opacity(&self) -> u32 {
        self.inactive.value().round() as u32
    }

    /// The chosen opacity of the active window, in percent.
    pub fn active_opacity(&self) -> u32 {
        self.active.value().round() as u32
    }

    /// Whether snapping windows to the screen edges is switched on.
    pub fn snap_enabled(&self) -> bool {
        self.snap.is_active()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_path_usable_only_for_an_existing_file() {
        assert!(!image_path_is_usable(None));
        assert!(!image_path_is_usable(Some(Path::new("/no/such/file.png"))));
        let f = tempfile::NamedTempFile::new().unwrap();
        assert!(image_path_is_usable(Some(f.path())));
    }

    #[test]
    fn grid_section_reports_seeded_then_edited_values() {
        crate::gtk_test::run(|| {
            let s = GridSection::new(64, 96, 4, 200);
            assert_eq!(s.icon_size(), 64);
            assert_eq!(s.grid_spacing(), 96);
            assert_eq!(s.grid_gap(), 4);
            assert_eq!(s.info_delay_ms(), 200);
            s.set_icon_size_for_test(120);
            assert_eq!(s.icon_size(), 120);
        });
    }

    #[test]
    fn windows_section_reports_seeded_values_and_clamps() {
        crate::gtk_test::run(|| {
            let s = WindowsSection::new(true, 70, 95, true);
            assert!(s.enabled());
            assert_eq!((s.inactive_opacity(), s.active_opacity()), (70, 95));
            assert!(s.snap_enabled());
            let s = WindowsSection::new(false, 0, 500, false);
            assert!(!s.enabled());
            assert!(!s.snap_enabled());
            assert_eq!((s.inactive_opacity(), s.active_opacity()), (20, 100));
        });
    }

    #[test]
    fn startup_apps_section_reports_seeded_rows_in_order() {
        crate::gtk_test::run(|| {
            let seeded = vec![
                StartupApp { command: "firefox".into(), wait_secs: 5, start_in_tray: false },
                StartupApp { command: "nm-applet --indicator".into(), wait_secs: 0, start_in_tray: false },
                StartupApp { command: "megasync".into(), wait_secs: 10, start_in_tray: true },
            ];
            let s = StartupAppsSection::new(&seeded, true);
            assert_eq!(s.apps(), seeded);
            assert!(s.open_lister_at_start());
            let empty = StartupAppsSection::new(&[], false);
            assert!(empty.apps().is_empty());
            assert!(!empty.open_lister_at_start());
        });
    }

    #[test]
    fn startup_apps_section_reports_added_and_removed_rows() {
        crate::gtk_test::run(|| {
            let s = StartupAppsSection::new(&[StartupApp { command: "a".into(), wait_secs: 1, start_in_tray: false }], true);
            s.add_row(&StartupApp { command: "b".into(), wait_secs: 700, start_in_tray: false });
            assert_eq!(s.apps().iter().map(|a| a.command.as_str()).collect::<Vec<_>>(), ["a", "b"]);
            assert_eq!(s.apps()[1].wait_secs, opusdm_ipc::STARTUP_WAIT_SECS_RANGE.1, "spin clamps the wait");
            s.remove_row_for_test(0);
            assert_eq!(s.apps().iter().map(|a| a.command.as_str()).collect::<Vec<_>>(), ["b"]);
        });
    }

    #[test]
    fn folder_section_reports_none_when_empty_and_some_when_set() {
        crate::gtk_test::run(|| {
            let s = FolderSection::new(None);
            assert_eq!(s.override_dir(), None);
            let s = FolderSection::new(Some(Path::new("/home/u/Desk")));
            assert_eq!(s.override_dir(), Some(PathBuf::from("/home/u/Desk")));
        });
    }
}
