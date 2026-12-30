//! The "Default Apps" page of the Advanced tab: makes OpusDM Viewer the
//! default application of the types it declares, picked one by one or by group.
//! It writes through GIO, as the hub does for folders
//! (`opusdm-hub/src/folder_handler.rs`), so the result is the same as
//! `xdg-mime default` (`~/.config/mimeapps.list`).

use gtk4 as gtk;
use gtk::gio;
use gtk::glib;
use gtk::pango;
use gtk::prelude::*;
use opusdm_ui::EmbeddedTool;
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

/// Desktop entry of the Viewer, written by `scripts/build-release.sh`.
const VIEWER_DESKTOP_ID: &str = "org.opusdm.Viewer.desktop";

/// Log tag of this crate.
const TAG: &str = "theme-config";

/// Gap between the rows and around the page.
const MARGIN: i32 = 12;

/// Indentation of the types under their group.
const TYPE_INDENT: i32 = 48;

/// Smallest height of the scrolling list.
const LIST_MIN_HEIGHT: i32 = 200;

/// Shown when the Viewer entry cannot be read.
const MISSING_VIEWER: &str = "OpusDM Viewer is not installed: nothing to associate.";

/// A group of types the user can pick as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Images,
    Video,
    Documents,
    Text,
}

/// The groups in the order of the page.
const GROUPS: [Group; 4] = [Group::Images, Group::Video, Group::Documents, Group::Text];

impl Group {
    /// Text of the check button.
    fn label(self) -> &'static str {
        match self {
            Group::Images => "Images",
            Group::Video => "Video",
            Group::Documents => "PDF, comics, books",
            Group::Text => "Text and Markdown",
        }
    }

    /// Whether the group starts checked. Text does not: it would take plain
    /// text files away from the editor.
    fn checked_at_start(self) -> bool {
        self != Group::Text
    }

    /// The group of `mime`.
    fn of(mime: &str) -> Group {
        match mime.split_once('/').map(|(kind, _)| kind) {
            Some("image") => Group::Images,
            Some("video") => Group::Video,
            Some("text") => Group::Text,
            _ => Group::Documents,
        }
    }
}

/// What the page needs from the system, so tests never touch the real
/// associations.
trait Associations {
    /// The types of the Viewer entry, `None` when the entry is not usable.
    fn types(&self) -> Option<Vec<String>>;
    /// Readable name of the type `mime`.
    fn describe(&self, mime: &str) -> String;
    /// Name of the default application of `mime`.
    fn current(&self, mime: &str) -> Option<String>;
    /// Make the Viewer the default application of `mime`.
    fn set(&self, mime: &str) -> Result<(), String>;
}

/// The associations of the running session, through GIO.
struct GioAssociations;

impl Associations for GioAssociations {
    fn types(&self) -> Option<Vec<String>> {
        let viewer = gio_unix::DesktopAppInfo::new(VIEWER_DESKTOP_ID)?;
        Some(viewer.supported_types().iter().map(|t| t.to_string()).collect())
    }

    fn describe(&self, mime: &str) -> String {
        gio::content_type_get_description(mime).to_string()
    }

    fn current(&self, mime: &str) -> Option<String> {
        gio::AppInfo::default_for_type(mime, false).map(|app| app.name().to_string())
    }

    fn set(&self, mime: &str) -> Result<(), String> {
        let Some(viewer) = gio_unix::DesktopAppInfo::new(VIEWER_DESKTOP_ID) else {
            return Err(format!("{VIEWER_DESKTOP_ID} is not installed"));
        };
        viewer.set_as_default_for_type(mime).map_err(|e| e.to_string())
    }
}

/// `mimes` split by group, in page order, each type once; a group with no
/// types is left out.
fn _group_mimes(mimes: &[String]) -> Vec<(Group, Vec<String>)> {
    let mut seen = HashSet::new();
    let unique: Vec<&String> = mimes.iter().filter(|m| seen.insert(m.as_str())).collect();
    GROUPS
        .iter()
        .map(|&group| (group, unique.iter().filter(|m| Group::of(m) == group).map(|m| m.to_string()).collect::<Vec<_>>()))
        .filter(|(_, mimes)| !mimes.is_empty())
        .collect()
}

/// The "now:" text of a group from the default application of each type:
/// distinct names in order, `none` when no type has one.
fn _now_text(names: &[Option<String>]) -> String {
    let mut distinct: Vec<&str> = Vec::new();
    for name in names.iter().flatten() {
        if !distinct.contains(&name.as_str()) { distinct.push(name); }
    }
    if distinct.is_empty() { return "now: none".to_string(); }
    format!("now: {}", distinct.join(", "))
}

/// Set every type of `mimes`, going on after a failure. Returns how many were
/// set and how many failed.
fn _apply(apps: &dyn Associations, mimes: &[String]) -> (usize, usize) {
    let mut failed = 0;
    for mime in mimes {
        let Err(e) = apps.set(mime) else { continue };
        opusdm_ipc::err_log!(TAG, "default apps: cannot set {mime}: {e}");
        failed += 1;
    }
    (mimes.len() - failed, failed)
}

/// How the group box looks with `checked` of `total` types: `(active,
/// inconsistent)`. A dash is not active, so a click on it checks all.
fn _group_state(checked: usize, total: usize) -> (bool, bool) {
    (total > 0 && checked == total, checked > 0 && checked < total)
}

/// One type on the page.
#[derive(Clone)]
struct TypeRow {
    mime: String,
    check: gtk::CheckButton,
    now: gtk::Label,
}

/// One group on the page: its header and the list of its types.
#[derive(Clone)]
struct GroupRow {
    open: gtk::ToggleButton,
    check: gtk::CheckButton,
    count: gtk::Label,
    now: gtk::Label,
    list: gtk::Grid,
    types: Vec<TypeRow>,
}

impl GroupRow {
    /// Show the current default applications of the group and of its types.
    fn refresh(&self, apps: &dyn Associations) {
        let names: Vec<Option<String>> = self.types.iter().map(|t| apps.current(&t.mime)).collect();
        for (row, name) in self.types.iter().zip(&names) {
            _set_cell(&row.now, &_now_text(std::slice::from_ref(name)));
        }
        _set_cell(&self.now, &_now_text(&names));
    }
}

/// Keeps a group box and its count in step with the type boxes. It holds the
/// widgets weakly: their own handlers own it, so a strong reference would be a
/// cycle. The page owns the widgets for as long as it is shown.
struct Summary {
    check: glib::WeakRef<gtk::CheckButton>,
    count: glib::WeakRef<gtk::Label>,
    types: Vec<glib::WeakRef<gtk::CheckButton>>,
    /// True while the code, not the user, sets the boxes.
    quiet: Cell<bool>,
}

impl Summary {
    /// The group box and the type boxes, `None` (logged) when one is gone.
    fn boxes(&self) -> Option<(gtk::CheckButton, Vec<gtk::CheckButton>)> {
        let types: Option<Vec<_>> = self.types.iter().map(|t| t.upgrade()).collect();
        let found = self.check.upgrade().zip(types);
        if found.is_none() {
            opusdm_ipc::err_log!(TAG, "default apps: a check box of the page is gone");
        }
        found
    }

    /// Repaint the group box and the count from the type boxes.
    fn update(&self) {
        if self.quiet.get() { return; }
        let Some((check, types)) = self.boxes() else { return };
        let Some(count) = self.count.upgrade() else {
            opusdm_ipc::err_log!(TAG, "default apps: a count label of the page is gone");
            return;
        };
        let checked = types.iter().filter(|t| t.is_active()).count();
        let (active, inconsistent) = _group_state(checked, types.len());
        self.quiet.set(true);
        check.set_inconsistent(inconsistent);
        check.set_active(active);
        self.quiet.set(false);
        count.set_text(&format!("{checked} of {}", types.len()));
    }

    /// The user clicked the group box: every type follows it.
    fn drive(&self) {
        if self.quiet.get() { return; }
        let Some((check, types)) = self.boxes() else { return };
        let active = check.is_active();
        self.quiet.set(true);
        types.iter().for_each(|t| t.set_active(active));
        self.quiet.set(false);
        self.update();
    }
}

/// A left aligned one line label that shortens instead of widening the window.
fn _cell(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_ellipsize(pango::EllipsizeMode::End);
    _set_cell(&label, text);
    label
}

/// Put `text` in a cell, with the whole of it as tooltip in case it is cut.
fn _set_cell(label: &gtk::Label, text: &str) {
    label.set_text(text);
    label.set_tooltip_text(Some(text));
}

/// The widgets of `group`, closed, over the types `mimes`.
fn _group_row(apps: &dyn Associations, group: Group, mimes: Vec<String>) -> GroupRow {
    let open = gtk::ToggleButton::new();
    open.set_icon_name("pan-end-symbolic");
    open.add_css_class("flat");
    let check = gtk::CheckButton::with_label(group.label());
    let count = gtk::Label::new(None);
    let now = _cell("");
    now.set_hexpand(true);

    let list = gtk::Grid::new();
    list.set_row_spacing(4);
    list.set_column_spacing(MARGIN as u32 * 2);
    list.set_margin_start(TYPE_INDENT);
    list.set_visible(false);
    let types: Vec<TypeRow> = (0..)
        .zip(mimes)
        .map(|(line, mime)| {
            let check = gtk::CheckButton::new();
            check.set_child(Some(&_cell(&apps.describe(&mime))));
            check.set_active(group.checked_at_start());
            let now = _cell("");
            now.set_hexpand(true);
            list.attach(&check, 0, line, 1, 1);
            list.attach(&_cell(&mime), 1, line, 1, 1);
            list.attach(&now, 2, line, 1, 1);
            TypeRow { mime, check, now }
        })
        .collect();

    let summary = Rc::new(Summary {
        check: check.downgrade(),
        count: count.downgrade(),
        types: types.iter().map(|t| t.check.downgrade()).collect(),
        quiet: Cell::new(false),
    });
    summary.update();
    for row in &types {
        let summary = summary.clone();
        row.check.connect_toggled(move |_| summary.update());
    }
    check.connect_toggled(move |_| summary.drive());

    let weak_list = list.downgrade();
    open.connect_toggled(move |button| {
        let Some(list) = weak_list.upgrade() else {
            opusdm_ipc::err_log!(TAG, "default apps: the list of a group is gone");
            return;
        };
        list.set_visible(button.is_active());
        button.set_icon_name(if button.is_active() { "pan-down-symbolic" } else { "pan-end-symbolic" });
    });
    GroupRow { open, check, count, now, list, types }
}

/// The widgets of the page.
struct Page {
    root: gtk::Box,
    #[cfg_attr(not(test), allow(dead_code))]
    rows: Vec<GroupRow>,
    #[cfg_attr(not(test), allow(dead_code))]
    button: gtk::Button,
    #[cfg_attr(not(test), allow(dead_code))]
    status: gtk::Label,
}

/// A left aligned label.
fn _label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label
}

/// Build the page over `apps`. The button handler owns clones of everything it
/// uses (none of them contains the button), so it lives as long as the button.
fn _page(apps: Rc<dyn Associations>) -> Page {
    let root = gtk::Box::new(gtk::Orientation::Vertical, MARGIN);
    root.set_margin_top(MARGIN);
    root.set_margin_bottom(MARGIN);
    root.set_margin_start(MARGIN);
    root.set_margin_end(MARGIN);
    root.append(&_label("Use OpusDM Viewer to open:"));

    let groups = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let scroller = gtk::ScrolledWindow::builder()
        .child(&groups)
        .vexpand(true)
        .min_content_height(LIST_MIN_HEIGHT)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    root.append(&scroller);

    let button = gtk::Button::with_label("Set as default");
    button.set_halign(gtk::Align::Start);
    root.append(&button);
    let status = _label("");
    root.append(&status);

    let types = apps.types();
    if types.is_none() {
        opusdm_ipc::err_log!(TAG, "default apps: {VIEWER_DESKTOP_ID} cannot be read");
        status.set_text(MISSING_VIEWER);
        button.set_sensitive(false);
    }
    let mut rows = Vec::new();
    // One width per header column, so the groups line up. The widgets keep
    // their size group alive.
    let checks = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
    let counts = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
    for (group, mimes) in _group_mimes(&types.unwrap_or_default()) {
        let row = _group_row(apps.as_ref(), group, mimes);
        row.refresh(apps.as_ref());
        checks.add_widget(&row.check);
        counts.add_widget(&row.count);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, MARGIN);
        header.append(&row.open);
        header.append(&row.check);
        header.append(&row.count);
        header.append(&row.now);
        groups.append(&header);
        groups.append(&row.list);
        rows.push(row);
    }

    let (handler_rows, handler_status) = (rows.clone(), status.clone());
    button.connect_clicked(move |_| {
        let mimes: Vec<String> = handler_rows.iter().flat_map(|r| &r.types).filter(|t| t.check.is_active()).map(|t| t.mime.clone()).collect();
        if mimes.is_empty() {
            handler_status.set_text("Nothing selected.");
            return;
        }
        let (set, failed) = _apply(apps.as_ref(), &mimes);
        for row in &handler_rows {
            row.refresh(apps.as_ref());
        }
        handler_status.set_text(&if failed == 0 { format!("{set} types set.") } else { format!("{set} types set, {failed} failed (see the log).") });
    });
    Page { root, rows, button, status }
}

/// The page inside the Advanced tab. It applies at once, so it never holds
/// unsaved changes.
struct DefaultApps {
    root: gtk::Box,
}

impl EmbeddedTool for DefaultApps {
    fn title(&self) -> &str {
        "Default Apps"
    }

    fn widget(&self) -> gtk::Widget {
        self.root.clone().upcast()
    }

    fn is_dirty(&self) -> bool {
        false
    }

    fn save(&self, done: Box<dyn FnOnce(bool)>) {
        done(true);
    }

    fn revert(&self, done: Box<dyn FnOnce()>) {
        done();
    }
}

/// The "Default Apps" tool for the Advanced tab.
pub fn embedded(_window: &gtk::Window) -> Rc<dyn EmbeddedTool> {
    Rc::new(DefaultApps { root: _page(Rc::new(GioAssociations)).root })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Associations kept in memory; `refuse` is the type that cannot be set.
    #[derive(Default)]
    struct Fake {
        types: Option<Vec<String>>,
        refuse: &'static str,
        written: RefCell<Vec<String>>,
    }

    impl Associations for Fake {
        fn types(&self) -> Option<Vec<String>> {
            self.types.clone()
        }

        fn describe(&self, mime: &str) -> String {
            format!("{mime} file")
        }

        fn current(&self, mime: &str) -> Option<String> {
            self.written.borrow().iter().any(|m| m == mime).then(|| "Viewer".to_string())
        }

        fn set(&self, mime: &str) -> Result<(), String> {
            if mime == self.refuse { return Err("refused".to_string()); }
            self.written.borrow_mut().push(mime.to_string());
            Ok(())
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn fake(types: &[&str], refuse: &'static str) -> Rc<Fake> {
        Rc::new(Fake { types: Some(strings(types)), refuse, ..Fake::default() })
    }

    #[test]
    fn types_are_grouped_in_page_order_without_empty_groups() {
        let grouped = _group_mimes(&strings(&["text/plain", "application/pdf", "image/png", "application/epub+zip"]));
        let expected = vec![
            (Group::Images, strings(&["image/png"])),
            (Group::Documents, strings(&["application/pdf", "application/epub+zip"])),
            (Group::Text, strings(&["text/plain"])),
        ];
        assert_eq!(grouped, expected);
    }

    #[test]
    fn now_lists_distinct_names_or_none() {
        let name = |n: &str| Some(n.to_string());
        assert_eq!(_now_text(&[name("GLiv"), None, name("Viewer"), name("GLiv")]), "now: GLiv, Viewer");
        assert_eq!(_now_text(&[None, None]), "now: none");
    }

    #[test]
    fn the_button_sets_only_the_checked_groups_and_keeps_working() {
        crate::gtk_test::run(|| {
            let apps = fake(&["image/png", "video/mp4", "text/plain"], "");
            let page = _page(apps.clone());
            assert!(!page.rows[2].check.is_active(), "text starts unchecked");
            let (button, status, video) = (page.button.clone(), page.status.clone(), page.rows[1].check.clone());
            let _root = page.root.clone();
            drop(page);
            while gtk::glib::MainContext::default().iteration(false) {}
            button.emit_clicked();
            assert_eq!(*apps.written.borrow(), strings(&["image/png", "video/mp4"]));
            assert_eq!(status.text(), "2 types set.");
            apps.written.borrow_mut().clear();
            video.set_active(false);
            button.emit_clicked();
            assert_eq!(*apps.written.borrow(), strings(&["image/png"]));
        });
    }

    #[test]
    fn a_failing_type_does_not_stop_the_others() {
        crate::gtk_test::run(|| {
            let apps = fake(&["image/png", "image/gif", "image/bmp"], "image/gif");
            let page = _page(apps.clone());
            page.button.emit_clicked();
            assert_eq!(*apps.written.borrow(), strings(&["image/png", "image/bmp"]));
            assert_eq!(page.status.text(), "2 types set, 1 failed (see the log).");
            assert_eq!(page.rows[0].now.text(), "now: Viewer");
        });
    }

    #[test]
    fn nothing_checked_writes_nothing() {
        crate::gtk_test::run(|| {
            let apps = fake(&["image/png"], "");
            let page = _page(apps.clone());
            page.rows[0].check.set_active(false);
            page.button.emit_clicked();
            assert!(apps.written.borrow().is_empty());
            assert_eq!(page.status.text(), "Nothing selected.");
        });
    }

    #[test]
    fn without_the_viewer_entry_the_button_is_off() {
        crate::gtk_test::run(|| {
            let page = _page(Rc::new(Fake::default()));
            assert!(!page.button.is_sensitive());
            assert_eq!(page.status.text(), MISSING_VIEWER);
        });
    }

    #[test]
    fn group_state_is_all_some_or_none() {
        assert_eq!(_group_state(3, 3), (true, false));
        assert_eq!(_group_state(1, 3), (false, true));
        assert_eq!(_group_state(0, 3), (false, false));
    }

    #[test]
    fn a_type_listed_twice_gets_one_row() {
        let grouped = _group_mimes(&strings(&["image/png", "image/png"]));
        assert_eq!(grouped, vec![(Group::Images, strings(&["image/png"]))]);
    }

    #[test]
    fn the_button_sets_only_the_checked_types() {
        crate::gtk_test::run(|| {
            let apps = fake(&["image/png", "image/gif"], "");
            let page = _page(apps.clone());
            let (button, group) = (page.button.clone(), page.rows[0].check.clone());
            let (count, gif) = (page.rows[0].count.clone(), page.rows[0].types[1].check.clone());
            let _root = page.root.clone();
            drop(page);
            while gtk::glib::MainContext::default().iteration(false) {}
            assert_eq!(count.text(), "2 of 2");
            gif.set_active(false);
            assert!(group.is_inconsistent() && !group.is_active());
            assert_eq!(count.text(), "1 of 2");
            button.emit_clicked();
            assert_eq!(*apps.written.borrow(), strings(&["image/png"]));
            assert!(!gif.is_active(), "the selection stays");
        });
    }

    #[test]
    fn the_group_box_drives_its_types() {
        crate::gtk_test::run(|| {
            let page = _page(fake(&["image/png", "image/gif"], ""));
            let row = &page.rows[0];
            row.types[1].check.set_active(false);
            row.check.set_active(true);
            assert!(row.types.iter().all(|t| t.check.is_active()));
            assert!(row.check.is_active() && !row.check.is_inconsistent());
            row.check.set_active(false);
            assert!(row.types.iter().all(|t| !t.check.is_active()));
            assert_eq!(row.count.text(), "0 of 2");
        });
    }

    #[test]
    fn a_group_opens_and_closes() {
        crate::gtk_test::run(|| {
            let page = _page(fake(&["image/png"], ""));
            let row = &page.rows[0];
            assert!(!row.list.is_visible(), "closed at start");
            row.open.set_active(true);
            assert!(row.list.is_visible());
            row.open.set_active(false);
            assert!(!row.list.is_visible());
        });
    }

    #[test]
    fn a_type_row_shows_its_current_application() {
        crate::gtk_test::run(|| {
            let page = _page(fake(&["image/png"], ""));
            let row = &page.rows[0].types[0];
            assert_eq!(row.now.text(), "now: none");
            page.button.emit_clicked();
            assert_eq!(row.now.text(), "now: Viewer");
            assert_eq!(row.now.tooltip_text().as_deref(), Some("now: Viewer"));
            assert_eq!(page.rows[0].now.tooltip_text().as_deref(), Some("now: Viewer"));
        });
    }

    #[test]
    fn the_page_is_released() {
        crate::gtk_test::run(|| {
            let page = _page(fake(&["image/png", "image/gif"], ""));
            let group = page.rows[0].check.downgrade();
            let type_check = page.rows[0].types[0].check.downgrade();
            drop(page);
            assert!(group.upgrade().is_none() && type_check.upgrade().is_none());
        });
    }
}
