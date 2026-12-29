//! The "Default Apps" page of the Advanced tab: makes OpusDM Viewer the
//! default application of the types it declares, one group of types at a time.
//! It writes through GIO, as the hub does for folders
//! (`opusdm-hub/src/folder_handler.rs`), so the result is the same as
//! `xdg-mime default` (`~/.config/mimeapps.list`).

use gtk4 as gtk;
use gtk::gio;
use gtk::prelude::*;
use opusdm_ui::EmbeddedTool;
use std::rc::Rc;

/// Desktop entry of the Viewer, written by `scripts/build-release.sh`.
const VIEWER_DESKTOP_ID: &str = "org.opusdm.Viewer.desktop";

/// Log tag of this crate.
const TAG: &str = "theme-config";

/// Gap between the rows and around the page.
const MARGIN: i32 = 12;

/// Shown when the Viewer entry cannot be read.
const MISSING_VIEWER: &str = "OpusDM Viewer is not installed: nothing to associate.";

/// A group of types the user picks as one.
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

/// `mimes` split by group, in page order; a group with no types is left out.
fn _group_mimes(mimes: &[String]) -> Vec<(Group, Vec<String>)> {
    GROUPS
        .iter()
        .map(|&group| (group, mimes.iter().filter(|m| Group::of(m) == group).cloned().collect::<Vec<_>>()))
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

/// One group on the page.
#[derive(Clone)]
struct Row {
    check: gtk::CheckButton,
    now: gtk::Label,
    mimes: Vec<String>,
}

impl Row {
    /// Show the current default applications of the group.
    fn refresh(&self, apps: &dyn Associations) {
        let names: Vec<Option<String>> = self.mimes.iter().map(|m| apps.current(m)).collect();
        self.now.set_text(&_now_text(&names));
    }
}

/// The widgets of the page.
struct Page {
    root: gtk::Box,
    #[cfg_attr(not(test), allow(dead_code))]
    rows: Vec<Row>,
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

    let grid = gtk::Grid::new();
    grid.set_row_spacing(6);
    grid.set_column_spacing(MARGIN as u32 * 2);
    root.append(&grid);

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
    for (line, (group, mimes)) in (0..).zip(_group_mimes(&types.unwrap_or_default())) {
        let check = gtk::CheckButton::with_label(group.label());
        check.set_active(group.checked_at_start());
        let count = _label(&format!("{} types", mimes.len()));
        let row = Row { check, now: _label(""), mimes };
        row.now.set_hexpand(true);
        row.refresh(apps.as_ref());
        grid.attach(&row.check, 0, line, 1, 1);
        grid.attach(&count, 1, line, 1, 1);
        grid.attach(&row.now, 2, line, 1, 1);
        rows.push(row);
    }

    let (handler_rows, handler_status) = (rows.clone(), status.clone());
    button.connect_clicked(move |_| {
        let mimes: Vec<String> = handler_rows.iter().filter(|r| r.check.is_active()).flat_map(|r| r.mimes.iter().cloned()).collect();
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
}
