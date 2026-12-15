//! Details box shown when the pointer rests on an icon: full name, absolute
//! path, size and permissions. Off unless the consumer sets a delay with
//! `IconField::set_hover_info_delay_ms` (the desktop does, a file manager has
//! its own columns).

use super::IconField;
use crate::types::{IconEntry, IconKind};
use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::fs::Metadata;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

/// Widest the path line gets before it wraps, in characters.
const MAX_WIDTH_CHARS: i32 = 60;

/// State of the details box: the delay, the wait in progress and the box.
pub(crate) struct HoverInfo {
    /// Wait before the box appears, in milliseconds; 0 means off.
    delay_ms: Cell<u32>,
    /// The wait in progress, if any.
    pending: RefCell<Option<glib::SourceId>>,
    /// The box on screen, if any. Parented to the field only while shown.
    popover: RefCell<Option<gtk::Popover>>,
    /// The icon under the pointer, whether its box is shown, pending or was
    /// dismissed (it does not come back until the pointer changes icon).
    item: Cell<Option<usize>>,
    /// Last pointer position, in the `Fixed`'s space.
    pos: Cell<(f64, f64)>,
}

impl HoverInfo {
    /// A state with the box off.
    pub(crate) fn new() -> HoverInfo {
        HoverInfo {
            delay_ms: Cell::new(0),
            pending: RefCell::new(None),
            popover: RefCell::new(None),
            item: Cell::new(None),
            pos: Cell::new((0.0, 0.0)),
        }
    }
}

/// Wire the pointer controllers that drive the box.
pub(super) fn install(field: &IconField) {
    let motion = gtk::EventControllerMotion::new();
    let weak = field.downgrade();
    motion.connect_motion(move |_, x, y| match weak.upgrade() {
        Some(this) => this.hover_moved(x, y),
        None => opusdm_ipc::err_log!("iconview", "hover info: pointer moved over a field that is gone"),
    });
    let weak = field.downgrade();
    motion.connect_leave(move |_| match weak.upgrade() {
        Some(this) => this.hover_reset(),
        None => opusdm_ipc::err_log!("iconview", "hover info: pointer left a field that is gone"),
    });
    field.inner.layout.fixed.add_controller(motion);

    // A press (select, drag, context menu) dismisses the box. The gesture
    // never claims the sequence, so the other controllers still get it.
    let press = gtk::GestureClick::new();
    press.set_button(0);
    press.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = field.downgrade();
    press.connect_pressed(move |_, _, _, _| match weak.upgrade() {
        Some(this) => this.hover_hide(),
        None => opusdm_ipc::err_log!("iconview", "hover info: press on a field that is gone"),
    });
    field.inner.layout.fixed.add_controller(press);

    // Scrolling moves the icons away from the box.
    let weak = field.downgrade();
    field.inner.layout.scroller.vadjustment().connect_value_changed(move |_| match weak.upgrade() {
        Some(this) => this.hover_hide(),
        None => opusdm_ipc::err_log!("iconview", "hover info: scroll of a field that is gone"),
    });
}

impl IconField {
    /// Show the details box after the pointer rests `ms` milliseconds on an
    /// icon; 0 turns it off.
    pub fn set_hover_info_delay_ms(&self, ms: u32) {
        self.inner.layout.hover.delay_ms.set(ms);
        if ms == 0 {
            self.hover_reset();
        }
    }

    /// The pointer moved to `(x, y)`: keep, or restart, the wait.
    fn hover_moved(&self, x: f64, y: f64) {
        let hover = &self.inner.layout.hover;
        hover.pos.set((x, y));
        let item = self.item_at(x, y);
        if item == hover.item.get() { return; }
        self.hover_hide();
        hover.item.set(item);
        let delay = hover.delay_ms.get();
        let Some(index) = item.filter(|_| delay > 0 && !self.inner.layout.reposition_active.get()) else { return };
        let weak = self.downgrade();
        let id = glib::timeout_add_local_once(Duration::from_millis(delay as u64), move || {
            let Some(this) = weak.upgrade() else {
                opusdm_ipc::err_log!("iconview", "hover info: the field is gone before the box could show");
                return;
            };
            // The source is spent: forget its id so hide does not remove it.
            this.inner.layout.hover.pending.borrow_mut().take();
            this.hover_show(index);
        });
        *hover.pending.borrow_mut() = Some(id);
    }

    /// Show the box for the icon `index`, if the pointer is still on it.
    fn hover_show(&self, index: usize) {
        let hover = &self.inner.layout.hover;
        let (x, y) = hover.pos.get();
        if self.item_at(x, y) != Some(index) { return; }
        let Some(entry) = self.inner.layout.entries.borrow().get(index).cloned() else { return };
        // A group has a virtual path: there is nothing to stat.
        if entry.group { return; }
        let Some(&(rx, ry, rw, rh)) = self.inner.layout.item_rects.borrow().get(index) else { return };
        let label = gtk::Label::new(Some(&info_text(&entry)));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_max_width_chars(MAX_WIDTH_CHARS);
        label.set_margin_top(6);
        label.set_margin_bottom(6);
        label.set_margin_start(8);
        label.set_margin_end(8);
        let popover = gtk::Popover::new();
        popover.set_child(Some(&label));
        popover.set_autohide(false);
        popover.set_has_arrow(false);
        popover.set_can_target(false);
        popover.set_can_focus(false);
        popover.set_position(gtk::PositionType::Bottom);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(rx as i32, ry as i32, rw as i32, rh as i32)));
        popover.set_parent(&self.inner.layout.fixed);
        popover.popup();
        *hover.popover.borrow_mut() = Some(popover);
    }

    /// Cancel the wait and remove the box. The icon under the pointer is
    /// kept, so a dismissed box does not come back until the pointer moves to
    /// another icon.
    pub(super) fn hover_hide(&self) {
        let hover = &self.inner.layout.hover;
        if let Some(id) = hover.pending.borrow_mut().take() { id.remove(); }
        if let Some(popover) = hover.popover.borrow_mut().take() {
            popover.popdown();
            popover.unparent();
        }
    }

    /// Hide the box and forget the icon under the pointer: the pointer left,
    /// or the entries (and so the indices) changed.
    pub(super) fn hover_reset(&self) {
        self.hover_hide();
        self.inner.layout.hover.item.set(None);
    }
}

/// The lines of the box for `entry`: name, path, size and permissions.
pub(super) fn info_text(entry: &IconEntry) -> String {
    let meta = std::fs::metadata(&entry.path).or_else(|_| std::fs::symlink_metadata(&entry.path));
    let (size, perms) = match &meta {
        Ok(m) => (size_text(m), permissions_text(entry.kind, m.permissions().mode())),
        Err(e) => {
            opusdm_ipc::err_log!("iconview", "hover info: cannot stat {}: {e}", entry.path.display());
            ("unavailable".to_string(), "unavailable".to_string())
        }
    };
    format!("Name: {}\nPath: {}\nSize: {size}\nPermissions: {perms}", entry.name, entry.path.display())
}

/// The size of a file in the shared human form; a folder has none.
fn size_text(meta: &Metadata) -> String {
    if meta.is_dir() { return "-".to_string(); }
    opusdm_ipc::size::binary_size(meta.len())
}

/// `mode` as `rwxr-xr-x` after a type letter (`d`, `l` or `-`), then the
/// octal permission bits: `drwxr-xr-x (0755)`.
pub(super) fn permissions_text(kind: IconKind, mode: u32) -> String {
    const BITS: [(u32, char); 9] = [
        (0o400, 'r'), (0o200, 'w'), (0o100, 'x'),
        (0o040, 'r'), (0o020, 'w'), (0o010, 'x'),
        (0o004, 'r'), (0o002, 'w'), (0o001, 'x'),
    ];
    let letter = match kind {
        IconKind::Dir => 'd',
        IconKind::Symlink | IconKind::Broken => 'l',
        IconKind::File => '-',
    };
    let rwx: String = BITS.iter().map(|&(bit, c)| if mode & bit != 0 { c } else { '-' }).collect();
    format!("{letter}{rwx} ({:04o})", mode & 0o7777)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_show_letters_and_octal() {
        assert_eq!(permissions_text(IconKind::File, 0o100_644), "-rw-r--r-- (0644)");
        assert_eq!(permissions_text(IconKind::Dir, 0o040_755), "drwxr-xr-x (0755)");
        assert_eq!(permissions_text(IconKind::Symlink, 0o120_777), "lrwxrwxrwx (0777)");
    }

    #[test]
    fn the_box_lists_name_path_size_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a file.txt");
        std::fs::write(&path, vec![0u8; 2048]).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let entry = IconEntry {
            name: "a file.txt".into(),
            path: path.clone(),
            kind: IconKind::File,
            mode: 0o100_640,
            ext: Some("txt".into()),
            modified: 0,
            left_out: false,
            group: false,
        };
        let text = info_text(&entry);
        assert_eq!(text, format!("Name: a file.txt\nPath: {}\nSize: 2.0 KiB\nPermissions: -rw-r----- (0640)", path.display()));
    }
}
