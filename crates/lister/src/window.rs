//! The Lister window: types and behavior once the window exists.
//! Construction and signal wiring live in `build.rs`.

use crate::client::{Client, Roles};
use crate::model::Row;
use gtk4 as gtk;
use gtk::gio;
use gtk::glib::{self, BoxedAnyObject};
use gtk::prelude::*;
use opusdm_fileactions::open::OpenAction;
use opusdm_ipc::{ListerId, Settings, ToHub};
use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// How often, and how far apart, a restored scroll offset is retried while
/// the list is still being laid out.
const RESTORE_SCROLL_TRIES: u32 = 25;
const RESTORE_SCROLL_RETRY_MS: u64 = 20;
/// Ticks a refresh keeps the scroll offset in place (see `keep_scroll`).
const KEEP_SCROLL_TRIES: u32 = 6;

/// Milliseconds between the tries to focus the cursor row.
const FOCUS_ROW_RETRY_MS: u64 = 20;
/// Tries to focus the cursor row before giving up.
const FOCUS_ROW_TRIES: u32 = 10;
/// Seconds a flashed message stays in the message line.
const FLASH_SECS: u64 = 4;

/// The variant name of `msg`, for log lines (the payload can be large).
fn hub_message_name(msg: &ToHub) -> String {
    let text = format!("{msg:?}");
    let end = text.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(text.len());
    text[..end].to_string()
}

/// Whether the keyboard focus currently sits in a text field, where a plain
/// letter is a character rather than a shortcut.
pub fn is_editing(window: &gtk::ApplicationWindow) -> bool {
    gtk::prelude::RootExt::focus(window)
        .map(|w| w.is::<gtk::Editable>() || w.is::<gtk::TextView>())
        .unwrap_or(false)
}

/// Which representation the file area shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Details,
    Icons,
}

/// This Lister's connection to the hub: identity, role state and the
/// settings/watch state the hub keeps it in sync with.
pub struct HubConnection {
    /// Hub connection (send half).
    pub client: Rc<Client>,
    /// This Lister's id.
    pub id: ListerId,
    /// Latest known global roles.
    pub roles: RefCell<Roles>,
    /// inotify watch on the open directory. `None` when the kernel refused an
    /// inotify instance (watch limit reached), in which case the Lister simply
    /// keeps working without auto-refresh.
    pub watcher: Option<crate::watcher::DirWatcher>,
    /// Current settings (colors, and whatever else joins later). Updated
    /// wholesale from `Welcome` and `SettingsUpdate`.
    pub settings: RefCell<Settings>,
    /// Latest hotkeys, user menu and script events. Updated wholesale from
    /// `Welcome` and `BindingsUpdate`.
    pub bindings: RefCell<opusdm_ipc::Bindings>,
    /// Latest saved formats. Updated wholesale from `Welcome` and
    /// `FormatsUpdate`.
    pub formats: RefCell<opusdm_ipc::FormatStore>,
    /// Latest saved Functions. Updated wholesale from `Welcome` and
    /// `FunctionsUpdate`.
    pub functions: RefCell<Vec<opusdm_ipc::function::Function>>,
    /// Lookup table of the local user hotkeys, rebuilt whenever `bindings`
    /// changes.
    pub hotkeys: RefCell<crate::hotkeys::HotkeyMap>,
}

/// The top status bar: D/F/B counts, the role badge and pin, and the
/// transient message line below the file area.
pub struct StatusBar {
    /// Status line (top bar with D/F/B counts).
    pub label: gtk::Label,
    /// Stat bar box (for background color based on role).
    pub container: gtk::Box,
    /// SOURCE / DEST badge.
    pub role_badge: gtk::Label,
    /// Pin: locks this Lister's current role against focus changes (stat bar).
    pub role_lock_btn: gtk::ToggleButton,
    /// Guards against feedback while syncing toggle state from the hub.
    pub role_guard: Cell<bool>,
    /// In-window transient message line (errors, job status).
    pub job_line: gtk::Label,
    /// Cached directory totals: (total_dirs, total_files, total_bytes)
    pub totals: Cell<(u32, u32, u64)>,
    /// Unit of the byte totals; a click on the status line cycles it.
    pub byte_unit: Cell<crate::status_format::ByteUnit>,
    /// Used-space gauge; visible only when the format asks for it.
    pub gauge: gtk::LevelBar,
    /// Counts gauge requests so a slow `statvfs` cannot overwrite a newer one.
    pub gauge_generation: Rc<Cell<u64>>,
    /// Spinner shown while a function started here is running.
    pub busy_spinner: gtk::Spinner,
    /// Text next to the spinner.
    pub busy_label: gtk::Label,
}

/// The file area: which representation is shown and the model/selection
/// feeding whichever one is active.
pub struct ViewState {
    /// Which view is active.
    pub mode: Cell<ViewMode>,
    /// The details / icons toggle button in the toolbar.
    pub mode_toggle: gtk::ToggleButton,
    /// Stack holding the column-view scroller ("details") and the icon field
    /// ("icons").
    pub stack: gtk::Stack,
    /// Reusable icon view, shown in place of the column view in
    /// `ViewMode::Icons`.
    pub icon_field: opusdm_iconview::IconField,
    /// Icon size in the icon view, cycled by Ctrl+scroll.
    pub icon_size: Cell<i32>,
    /// The file list itself, kept for cursor movement and scrolling.
    pub column_view: gtk::ColumnView,
    /// Selection model feeding the column view.
    pub selection: gtk::MultiSelection,
    /// Backing store of `BoxedAnyObject`-wrapped `Rc<Row>`.
    pub store: gio::ListStore,
    /// Row the keyboard cursor sits on. Kept in step with the mouse by
    /// `selection`'s changed signal.
    pub cursor: Cell<u32>,
    /// Filter bar widget (search entry, filter model, etc.)
    pub filter_bar: Rc<crate::filter::FilterBar>,
    /// Whether dotfiles are shown in the file list. Off by default.
    pub show_hidden: Cell<bool>,
    /// How the Size column is written in this Lister. Session only.
    pub size_format: Cell<crate::model::SizeFormat>,
    /// Every column with the format column it shows. The columns are built
    /// once; a format only changes visibility and order.
    pub col_map: Rc<Vec<(gtk::ColumnViewColumn, opusdm_ipc::FormatColumn)>>,
    /// Directory / file separation read by the model sorter.
    pub separate: Rc<Cell<opusdm_ipc::Separate>>,
    /// The sorter feeding the list; told when the separation changes.
    pub model_sorter: gtk::CustomSorter,
}

/// The back / forward buttons and the history drop-down of the path bar.
pub struct NavHistory {
    /// Go back one entry.
    pub back: gtk::Button,
    /// Go forward one entry.
    pub forward: gtk::Button,
    /// The rows of the history pop-over, newest first.
    pub list: gtk::ListBox,
}

/// Where the Lister has been and where it is going: the back / forward
/// history with its widgets, and the background read in flight.
pub struct Navigation {
    /// Back / forward history.
    pub history: RefCell<crate::history::History>,
    /// Back / forward buttons and the history drop-down.
    pub widgets: NavHistory,
    /// Bumped on every `navigate_to`; an in-flight background listing whose
    /// generation no longer matches was superseded by a later navigation and
    /// its result is dropped instead of applied.
    pub generation: Cell<u64>,
    /// Cancels the background read of the navigation in flight, so a read
    /// superseded before its worker started is skipped.
    pub cancel: RefCell<crate::background::CancelToken>,
    /// Scroll, cursor and selection of the folders left behind, for Back /
    /// Forward / Parent.
    pub saved: RefCell<crate::viewpos::SavedViews>,
}

/// Type-to-find: the text typed so far and the idle timeout that closes it.
pub struct Typeahead {
    /// Text typed so far; empty when no search is open.
    pub buffer: RefCell<String>,
    /// Idle timeout that closes type-to-find.
    pub timer: RefCell<Option<glib::SourceId>>,
}

/// The format of the folder on screen.
pub struct FormatState {
    /// The format applied to the current directory.
    pub current: RefCell<opusdm_ipc::ListerFormat>,
    /// A format applied with "Use": valid only for the directory it was
    /// applied in.
    pub temp: RefCell<Option<(PathBuf, opusdm_ipc::ListerFormat)>>,
}

/// What a Lister remembers about folders it already read.
pub struct Caches {
    /// Recently read directory listings (raw rows, before the Show / Hide filter).
    pub dirs: RefCell<crate::dircache::DirCache>,
    /// Directory sizes already calculated.
    pub sizes: RefCell<crate::sizecache::SizeCache>,
    /// Cancels the directory size calculation still running, if any.
    pub size_scan: RefCell<crate::background::CancelToken>,
}

impl Caches {
    /// Forget every cached listing and size.
    pub fn clear(&self) {
        self.dirs.borrow_mut().clear();
        self.sizes.borrow_mut().clear();
    }
}

/// Everything the window's callbacks need. Shared by `Rc` across Tasks 13-15.
pub struct Ui {
    /// The top-level window.
    pub window: gtk::ApplicationWindow,
    /// Hub connection and role/settings state.
    pub hub: HubConnection,
    /// Current directory.
    pub cwd: RefCell<PathBuf>,
    /// Whether the hub minimized this window when it hid the desktop, so a
    /// reveal knows it should bring it back.
    pub hidden_by_hub: Cell<bool>,
    /// The file area's model, selection and view-mode state.
    pub view: ViewState,
    /// Top status bar widgets and cached totals.
    pub status_bar: StatusBar,
    /// Editable path bar.
    pub path_entry: gtk::Entry,
    /// Empty box the button row is built into by `actions::attach`.
    pub button_row: gtk::Box,
    /// Quake-style dropdown terminal drawer.
    pub terminal: Rc<crate::terminal::TerminalDrawer>,
    /// Single stylesheet for settings-driven colors; reloaded in place on
    /// change rather than re-registered, so providers don't stack up on the
    /// display.
    pub css_provider: gtk::CssProvider,
    /// Back / forward history and the navigation in flight.
    pub nav: Navigation,
    /// Names selected when a job last started or the selection was last
    /// cleared, for Reselect.
    pub last_selection: RefCell<Vec<String>>,
    /// The "Menu" drop-down of the button row; its popup is built lazily by
    /// `user_menu::install`.
    pub user_menu_btn: gtk::MenuButton,
    /// Type-to-find state.
    pub typeahead: Typeahead,
    /// The toolbar's show-hidden toggle, so keyboard and palette changes can
    /// keep its state and icon in step.
    pub hidden_btn: RefCell<Option<gtk::ToggleButton>>,
    /// The format applied to the current directory.
    pub format_state: FormatState,
    /// Directory listings and directory sizes already read.
    pub caches: Caches,
    /// Open `Run` output windows by id.
    pub output_windows: RefCell<std::collections::HashMap<u64, gtk::TextBuffer>>,
    /// Functions this Lister started that are still running.
    pub busy: crate::busy::Busy,
    /// Open FTP / SFTP connections (F-39).
    pub remote: crate::remote_ui::RemoteState,
    /// Whether the latest mouse button press in the window held Ctrl, so a
    /// Ctrl+double click on a folder opens it in a new Lister. Key presses
    /// reset it, so keyboard activation always stays in this Lister.
    pub ctrl_click: Cell<bool>,
    /// The Sidecar viewer following the selection, while one is open.
    pub sidecar: RefCell<Option<crate::sidecar::Sidecar>>,
    /// The progress panel over the window (a slow archive being opened);
    /// while it is shown the rest of the window takes no input.
    pub progress: crate::progress_panel::ProgressPanel,
    /// Programs that Functions of this Lister wait on: closing the window
    /// asks about them first.
    pub close_guard: RefCell<crate::close_guard::CloseGuard>,
}

impl Ui {
    /// Reveal and focus the filter bar.
    pub fn reveal_filter(&self) {
        self.view.filter_bar.reveal();
    }

    /// Move the keyboard focus to the path bar and select all of its text.
    pub fn focus_path_entry(&self) {
        self.path_entry.grab_focus();
        self.path_entry.select_region(0, -1);
    }

    /// Dismiss and reset the filter bar.
    pub fn dismiss_filter(&self) {
        self.view.filter_bar.dismiss();
    }

    /// Toggle the Quake-style dropdown terminal drawer.
    pub fn toggle_terminal(&self) {
        self.terminal.toggle();
    }

    /// The scroll adjustment of the view on screen (list or icons).
    fn active_adjustment(&self) -> Option<gtk::Adjustment> {
        match self.view.mode.get() {
            ViewMode::Icons => self.view.icon_field.widget().downcast_ref::<gtk::ScrolledWindow>().map(|w| w.vadjustment()),
            _ => Some(gtk::prelude::ScrollableExt::vadjustment(&self.view.column_view)).flatten(),
        }
    }

    /// Remember where the user is in the folder on screen, so a later Back /
    /// Forward / Parent to it can restore it.
    pub(crate) fn save_view(&self) {
        let Some(adj) = self.active_adjustment() else {
            crate::dlog!("save_view: no scroll adjustment");
            return;
        };
        let cursor = self.row_at(self.view.cursor.get()).map(|r| r.name.clone());
        let view = crate::viewpos::SavedView { scroll: adj.value(), cursor, selected: self.selected_names() };
        self.nav.saved.borrow_mut().put(&self.cwd_path(), view);
    }

    /// Put the folder on screen back as it was when it was left: selection,
    /// cursor and scroll offset. Does nothing for a folder never left.
    pub(crate) fn restore_view(self: &Rc<Self>, dir: &Path) {
        let Some(saved) = self.nav.saved.borrow().get(dir) else { return };
        self.select_names(&saved.selected);
        let cursor = saved.cursor.as_ref().and_then(|name| (0..self.view.selection.n_items()).find(|&i| self.row_at(i).is_some_and(|r| &r.name == name)));
        if let Some(pos) = cursor {
            self.view.cursor.set(pos);
        }
        let Some(adj) = self.active_adjustment() else { return };
        // The list is laid out after the rows are in: wait until it is tall
        // enough to reach the saved offset, but not for ever.
        let gen = self.nav.generation.get();
        let weak = Rc::downgrade(self);
        let tries = Cell::new(RESTORE_SCROLL_TRIES);
        glib::timeout_add_local(std::time::Duration::from_millis(RESTORE_SCROLL_RETRY_MS), move || {
            let Some(ui) = weak.upgrade() else {
                opusdm_ipc::err_log!("opusdm-lister", "restore scroll: the Lister window is gone");
                return glib::ControlFlow::Break;
            };
            // Another navigation started: that folder owns the scroll now.
            if ui.nav.generation.get() != gen {
                return glib::ControlFlow::Break;
            }
            if adj.upper() - adj.page_size() >= saved.scroll - 0.5 {
                adj.set_value(saved.scroll);
                return glib::ControlFlow::Break;
            }
            tries.set(tries.get() - 1);
            if tries.get() == 0 {
                crate::dlog!("restore scroll: the list never got tall enough for {}", saved.scroll);
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    /// After rows were added or removed in the folder on screen (a delete, a
    /// watcher event), put the scroll offset back to `value`: the list may
    /// jump while it re-lays out. The adjustment clamps the value when the
    /// list got shorter. Retried a few times since the layout is not done yet.
    fn keep_scroll(self: &Rc<Self>, value: f64) {
        let Some(adj) = self.active_adjustment() else { return };
        let gen = self.nav.generation.get();
        let weak = Rc::downgrade(self);
        let tries = Cell::new(KEEP_SCROLL_TRIES);
        glib::timeout_add_local(std::time::Duration::from_millis(RESTORE_SCROLL_RETRY_MS), move || {
            let Some(ui) = weak.upgrade() else {
                opusdm_ipc::err_log!("opusdm-lister", "keep scroll: the Lister window is gone");
                return glib::ControlFlow::Break;
            };
            // Another navigation started: that folder owns the scroll now.
            if ui.nav.generation.get() != gen {
                return glib::ControlFlow::Break;
            }
            if (adj.value() - value).abs() > 0.5 {
                adj.set_value(value);
            }
            tries.set(tries.get() - 1);
            if tries.get() == 0 { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
        });
    }

    /// Go to `dir` (see [`Ui::navigate`]): a cached listing shows at once and
    /// the disk is re-read on a background thread.
    pub fn navigate_to(self: &Rc<Self>, dir: &Path) {
        self.navigate(dir, true, || {});
    }

    /// [`Ui::navigate_to`] that puts the folder back as it was when it was
    /// left (scroll, cursor, selection), for Parent.
    pub fn navigate_restoring(self: &Rc<Self>, dir: &Path) {
        let history_before = self.nav.history.borrow().clone();
        self.navigate_from(dir, true, true, history_before, || {});
    }

    /// Apply a listing produced by `navigate_to`'s background read.
    pub(crate) fn apply_navigation(self: &Rc<Self>, dir: &Path, rows: io::Result<crate::model::Listing>) {
        let rows = match rows {
            Ok(r) => r,
            Err(e) => {
                if let Some((arch, _)) = crate::archive::parse_archive_path(dir) {
                    self.status_bar.job_line.set_text(&format!("cannot read archive {}: {e}", arch.display()));
                } else if crate::remote::url_of(dir).is_some() {
                    self.status_bar.job_line.set_text(&format!("cannot open {dir}: {e}", dir = dir.display()));
                } else {
                    self.status_bar.job_line.set_text(&format!("cannot open {}: {e}", dir.display()));
                }
                return;
            }
        };
        // A refresh of the folder already shown (watcher, reload) keeps the
        // filter the user is typing, the cursor and the scroll position; only
        // a move to another folder resets them.
        let same_dir = *self.cwd.borrow() == dir;
        if !same_dir {
            self.dismiss_filter();
        }
        if let Some((arch, _)) = crate::archive::parse_archive_path(dir) {
            if let Some(parent) = arch.parent() {
                self.terminal.sync_cwd(parent);
            }
        } else if crate::remote::url_of(dir).is_none() {
            self.terminal.sync_cwd(dir);
        }
        *self.cwd.borrow_mut() = dir.to_path_buf();
        self.nav.history.borrow_mut().push(dir.to_path_buf());
        self.refresh_history_ui();
        // A "Use" format only lives in the directory it was applied in.
        if self.format_state.temp.borrow().as_ref().is_some_and(|(p, _)| p != dir) {
            *self.format_state.temp.borrow_mut() = None;
        }
        let format = self.effective_format(dir);
        if format != *self.format_state.current.borrow() {
            self.apply_format(&format);
        }
        let name_filter = opusdm_ipc::NameFilter::new(&format.show_glob, &format.hide_glob);
        let show_hidden = self.view.show_hidden.get();
        let visible = crate::model::visible_rows(&rows, show_hidden, &name_filter, |name| {
            self.caches.sizes.borrow().get(&dir.join(name))
        });
        // The store keeps name order, whatever order `read_dir` returned, so
        // two reads of an unchanged folder compare equal row by row.
        let mut new_rows = visible.rows;
        new_rows.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        self.sync_watch(dir);
        self.status_bar.totals.set((visible.dirs, visible.files, visible.bytes));
        if same_dir {
            let scroll = self.active_adjustment().map(|a| a.value());
            self.replace_changed_rows(&new_rows);
            if let Some(value) = scroll {
                self.keep_scroll(value);
            }
            // Keep the cursor where it was unless its row is gone.
            let last = new_rows.len().saturating_sub(1) as u32;
            self.view.cursor.set(self.view.cursor.get().min(last));
        } else {
            // A new listing invalidates the old cursor row.
            self.view.cursor.set(0);
            let items: Vec<BoxedAnyObject> = new_rows.iter().map(|r| BoxedAnyObject::new(r.clone())).collect();
            self.view.store.splice(0, self.view.store.n_items(), &items);
        }
        self.window.set_title(Some(&dir.to_string_lossy()));
        crate::dlog!("navigate_to {} done: {} items", dir.display(), new_rows.len());
        self.refresh_path_entry();
        self.update_status();
        crate::sidecar::follow(self);
        self.update_gauge(dir);
        self.refresh_icon_view();
        self.send_hub(&ToHub::PathChanged(dir.to_path_buf()));
    }

    /// Bring the store in line with `new_rows` (name order) by replacing only
    /// the span of rows that changed, so a refresh after one file changed
    /// does not rebind every row or reset the scroll position.
    fn replace_changed_rows(&self, new_rows: &[Rc<Row>]) {
        let store = &self.view.store;
        let old_rows: Vec<Rc<Row>> = (0..store.n_items())
            .filter_map(|i| store.item(i).and_downcast::<BoxedAnyObject>())
            .map(|o| o.borrow::<Rc<Row>>().clone())
            .collect();
        let (start, old_end, new_end) = crate::model::changed_range(&old_rows, new_rows);
        if start == old_end && start == new_end {
            return;
        }
        let items: Vec<BoxedAnyObject> =
            new_rows[start..new_end].iter().map(|r| BoxedAnyObject::new(r.clone())).collect();
        store.splice(start as u32, (old_end - start) as u32, &items);
    }

    /// Reconcile the icon view's entries with the current sorted model. A
    /// no-op unless the icon view is the active one. Incremental: selection,
    /// cached thumbnails and unchanged item widgets survive the update.
    pub fn refresh_icon_view(self: &Rc<Self>) {
        if self.view.mode.get() != ViewMode::Icons {
            return;
        }
        let dir = self.cwd.borrow().clone();
        let n = self.view.selection.n_items();
        let mut entries = Vec::with_capacity(n as usize);
        for i in 0..n {
            if let Some(row) = self.row_at(i) {
                entries.push(crate::model::row_to_entry(&row, &dir));
            }
        }
        self.view.icon_field.refresh_entries(&entries);
    }

    /// Rename one row in the store in place, without re-reading the
    /// directory. Falls back to a full `reload` if the row is gone (e.g. it
    /// was removed by something else between the rename and this call).
    pub fn rename_row(self: &Rc<Self>, old_name: &str, new_name: &str) {
        for i in 0..self.view.store.n_items() {
            let Some(item) = self.view.store.item(i) else { continue };
            let Some(boxed) = item.downcast_ref::<BoxedAnyObject>() else { continue };
            let row = boxed.borrow::<Rc<Row>>();
            if row.name != old_name {
                continue;
            }
            let mut updated = (**row).clone();
            updated.name = new_name.to_string();
            drop(row);
            self.view.store.splice(i, 1, &[BoxedAnyObject::new(Rc::new(updated))]);
            self.refresh_icon_view();
            self.update_status();
            for j in 0..self.view.selection.n_items() {
                if self.row_at(j).is_some_and(|r| r.name == new_name) {
                    self.view.selection.select_item(j, true);
                    break;
                }
            }
            return;
        }
        self.reload();
    }

    /// Force every row to rebind (e.g. after an icon-set or type-indicator
    /// setting change) by resplicing the store's current rows, without
    /// touching disk.
    pub fn touch_rows(self: &Rc<Self>) {
        let n = self.view.store.n_items();
        let items: Vec<_> = (0..n).filter_map(|i| self.view.store.item(i)).collect();
        self.view.store.splice(0, n, &items);
        self.refresh_icon_view();
    }

    /// Re-read the current directory from disk (never from the cache),
    /// keeping the selection by name once the new listing lands.
    pub fn reload(self: &Rc<Self>) {
        let selected = self.selected_names();
        let cwd = self.cwd.borrow().clone();
        let this = self.clone();
        self.navigate(&cwd, false, move || this.select_names(&selected));
    }

    /// The Reload command (Ctrl+R): [`Ui::reload`], and the thumbnails that
    /// failed are asked for again. Automatic reloads (watcher, jobs) keep
    /// skipping them.
    pub fn reload_by_user(self: &Rc<Self>) {
        self.view.icon_field.retry_failed_thumbs();
        self.reload();
    }

    /// Answer the hub hiding (`true`) or revealing (`false`) the desktop:
    /// minimize this window, or bring it back if the hub minimized it.
    pub fn set_hidden(&self, hidden: bool) {
        let minimized = self
            .window
            .surface()
            .and_then(|s| s.downcast::<gtk::gdk::Toplevel>().ok())
            .is_some_and(|t| t.state().contains(gtk::gdk::ToplevelState::MINIMIZED));
        let (action, hidden_by_hub) = crate::hidden::next_step(self.hidden_by_hub.get(), minimized, hidden);
        self.hidden_by_hub.set(hidden_by_hub);
        match action {
            crate::hidden::HideAction::Minimize => self.window.minimize(),
            // No `present()`: raising every restored window in turn would give
            // the focus (and the SOURCE role) to whichever comes last. The hub
            // raises the SOURCE Lister itself once everyone is back.
            crate::hidden::HideAction::Restore => self.window.unminimize(),
            crate::hidden::HideAction::Nothing => {}
        }
    }

    /// Absolute paths of the selected rows.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let cwd = self.cwd.borrow().clone();
        self.selected_names().into_iter().map(|n| cwd.join(n)).collect()
    }

    /// Names of all currently selected rows.
    pub fn selected_names(&self) -> Vec<String> {
        self.selected_positions()
            .into_iter()
            .filter_map(|i| self.row_at(i).map(|row| row.name.clone()))
            .collect()
    }

    /// Positions of all currently selected rows, without testing every row
    /// in the list: `MultiSelection::selection()` already tracks them as a
    /// `gtk::Bitset`, so walk only that instead of scanning `0..n_items()`.
    pub(crate) fn selected_positions(&self) -> Vec<u32> {
        let bitset = self.view.selection.selection();
        let mut out = Vec::with_capacity(bitset.size() as usize);
        if let Some((iter, first)) = gtk::BitsetIter::init_first(&bitset) {
            out.push(first);
            out.extend(iter);
        }
        out
    }

    /// Retrieve the row model at `position` in the visual list.
    pub fn row_at(&self, position: u32) -> Option<Rc<Row>> {
        self.view.selection
            .item(position)
            .and_downcast::<BoxedAnyObject>()
            .map(|o| o.borrow::<Rc<Row>>().clone())
    }

    pub fn refresh_path_entry(&self) {
        self.path_entry.set_text(&self.cwd.borrow().to_string_lossy());
    }

    /// Current directory (clone).
    pub fn cwd_path(&self) -> PathBuf {
        self.cwd.borrow().clone()
    }

    /// Recompute the status line and the role badge.
    pub fn update_status(&self) {
        let (total_dirs, total_files, total_bytes) = self.status_bar.totals.get();
        let mut sel_dirs = 0u32;
        let mut sel_files = 0u32;
        let mut sel_bytes = 0u64;

        for i in self.selected_positions() {
            if let Some(row) = self.row_at(i) {
                if row.is_dir {
                    sel_dirs += 1;
                } else {
                    sel_files += 1;
                    sel_bytes += row.size;
                }
            }
        }

        let roles = self.hub.roles.borrow();
        let (badge, stat_class) = if roles.source == Some(self.hub.id) {
            ("SOURCE", "stat-source")
        } else if roles.is_dest(self.hub.id) {
            ("DEST", "stat-dest")
        } else {
            ("NONE", "")
        };
        self.status_bar.role_badge.set_text(badge);

        // Update stat bar background color based on role.
        self.status_bar.container.remove_css_class("stat-source");
        self.status_bar.container.remove_css_class("stat-dest");
        if !stat_class.is_empty() {
            self.status_bar.container.add_css_class(stat_class);
        }
        drop(roles);

        let format = self.hub.settings.borrow().behavior.status_format.clone();
        let format = if format.is_empty() { opusdm_ipc::DEFAULT_STATUS_FORMAT.to_string() } else { format };
        let info = crate::status_format::StatusInfo {
            dirs: total_dirs,
            files: total_files,
            bytes: total_bytes,
            sel_dirs,
            sel_files,
            sel_bytes,
            path: self.cwd.borrow().to_string_lossy().into_owned(),
            unit: self.status_bar.byte_unit.get(),
        };
        self.status_bar.label.set_text(&crate::status_format::format_status(&format, &info));
    }

    /// Hand a function to the hub (`ToHub::RunFunction` or `RunFunctionById`)
    /// and show the busy indicator until it reports Done or Failed. A
    /// request that cannot be sent stops the indicator again at once.
    pub fn start_run(&self, request: opusdm_ipc::ToHub) {
        self.busy.start();
        self.refresh_busy();
        if !self.send_hub(&request) {
            self.run_finished();
        }
    }

    /// Send `msg` to the hub. A failure is logged and flashed in the message
    /// line, and `false` is returned so the caller can undo what it started.
    pub fn send_hub(&self, msg: &ToHub) -> bool {
        let Err(e) = self.hub.client.send(msg) else { return true };
        opusdm_ipc::err_log!("opusdm-lister", "cannot send {} to the hub: {e}", hub_message_name(msg));
        self.flash(&format!("lost the connection to the hub: {e}"));
        false
    }

    /// The window is closing: tell the hub, close the Sidecar, cancel the
    /// background work, close the remote connections and stop the folder
    /// watcher, so nothing outlives the window or keeps the `Ui` alive.
    pub fn shutdown(&self) {
        crate::dlog!("shutting down, sending Goodbye to hub");
        // The hub may already be gone (that is often why the window closes).
        if let Err(e) = self.hub.client.send(&ToHub::Goodbye) {
            crate::dlog!("Goodbye not sent: {e}");
        }
        crate::sidecar::stop(self);
        self.nav.cancel.borrow().cancel();
        self.caches.size_scan.borrow().cancel();
        self.remote.shutdown();
        if let Some(watcher) = &self.hub.watcher {
            watcher.stop();
        }
    }

    /// Show `text` in the transient message line for a few seconds.
    pub fn flash(&self, text: &str) {
        self.status_bar.job_line.set_text(text);
        let line = self.status_bar.job_line.clone();
        let expected = text.to_string();
        glib::timeout_add_local_once(std::time::Duration::from_secs(FLASH_SECS), move || {
            if line.text() == expected {
                line.set_text("");
            }
        });
    }

    /// A function finished or failed: update the indicator.
    pub(crate) fn run_finished(&self) {
        self.busy.finish();
        self.refresh_busy();
    }

    /// Show or hide the spinner to match the running count.
    fn refresh_busy(&self) {
        let label = self.busy.label();
        let running = label.is_some();
        self.status_bar.busy_spinner.set_visible(running);
        self.status_bar.busy_spinner.set_spinning(running);
        self.status_bar.busy_label.set_visible(running);
        self.status_bar.busy_label.set_text(label.as_deref().unwrap_or(""));
    }

    /// Carry out a binding resolved by [`crate::keys::resolve`].
    pub fn run_key_action(self: &Rc<Self>, action: crate::keys::Action) {
        use crate::keys::Action;
        match action {
            Action::Command(id) => crate::palette::execute_command(self, id),
            Action::Enter => self.activate_row(self.view.cursor.get()),
            Action::EnterNew => self.activate_row_in_new_lister(self.view.cursor.get()),
            Action::ToggleSelectAndAdvance => self.toggle_select_and_advance(),
            Action::SwapRoleFocus => self.swap_role_focus(),
            Action::OpenPalette => crate::palette::open_command_palette(self),
            Action::RevealFilter => self.reveal_filter(),
            Action::FocusPath => self.focus_path_entry(),
            Action::ToggleTerminal => self.toggle_terminal(),
            Action::Escape => self.dismiss_topmost(),
        }
    }

    /// Escape unwinds one layer at a time: filter bar, then terminal drawer,
    /// then - only once the focus is already back on the list - the selection.
    fn dismiss_topmost(self: &Rc<Self>) {
        if self.view.filter_bar.container.is_visible() {
            self.dismiss_filter();
        } else if self.terminal.container.is_visible() {
            self.terminal.container.set_visible(false);
        } else if is_editing(&self.window) {
            // Escape out of the path entry without touching the selection.
        } else {
            self.remember_selection();
            self.view.selection.unselect_all();
            return;
        }
        self.view.column_view.grab_focus();
    }

    /// Open the row at `position`: descend into a directory, step into an
    /// archive, run the double click function of its file type, or hand the
    /// file to its default application.
    pub fn activate_row(self: &Rc<Self>, position: u32) {
        let Some(row) = self.row_at(position) else { return };
        if row.is_dir && self.ctrl_click.get() {
            self.open_row_in_new_lister(&row);
            return;
        }
        let cwd = self.cwd.borrow().clone();
        if let Some((arch, inner)) = crate::archive::parse_archive_path(&cwd) {
            let next_inner = if inner.is_empty() {
                row.name.clone()
            } else {
                format!("{}/{}", inner.trim_end_matches('/'), row.name)
            };
            if row.is_dir {
                self.navigate_to(&crate::archive::make_archive_path(&arch, &next_inner));
                return;
            }
            // The external tool can take long on a big archive: run it off the GTK thread.
            let rx = crate::archive::extract_single_file_in_background(arch, next_inner);
            let ui = self.clone();
            glib::spawn_future_local(async move {
                let Ok(result) = rx.recv().await else {
                    opusdm_ipc::err_log!("opusdm-lister", "archive extraction worker ended without a result");
                    return;
                };
                match result {
                    Ok(temp_path) => ui.open_temp_copy(&temp_path, &row),
                    Err(e) => crate::actions::flash(&ui, &format!("cannot extract from the archive: {e}")),
                }
            });
            return;
        }
        let target = cwd.join(&row.name);
        if let Some(url) = crate::remote::url_of(&cwd) {
            if row.is_dir {
                self.navigate_to(&target);
            } else {
                let item = opusdm_ftp::RemoteItem { path: url.join(&row.name).path, name: row.name.clone(), is_dir: false, is_symlink: false };
                self.download_remote(&url, vec![item], move |ui, paths| {
                    let Some(path) = paths.first() else {
                        opusdm_ipc::err_log!("opusdm-lister", "download of {} gave no local file", row.name);
                        return;
                    };
                    ui.open_temp_copy(path, &row);
                });
            }
            return;
        }
        if row.is_dir {
            self.navigate_to(&target);
            return;
        }
        // The same decision as on the Desktop.
        let type_function = || crate::filetypes_ui::type_for(&target, &row).and_then(|t| t.actions.dblclick);
        match opusdm_fileactions::open::open_action(&target, type_function) {
            OpenAction::Archive(root) => self.navigate_to(&root),
            OpenAction::Function(function) => crate::filetypes_ui::run_on_row(self, &row.name, &function),
            OpenAction::Default => self.open_with_default(&target),
        }
    }

    /// Open `path`, the local temporary copy of `row` (extracted from an
    /// archive or downloaded from a server), the way a local file is opened:
    /// with the double click function of its file type (for example
    /// `opusdm-viewer`), else with its default application.
    fn open_temp_copy(self: &Rc<Self>, path: &Path, row: &Row) {
        let Some(function) = crate::filetypes_ui::type_for(path, row).and_then(|t| t.actions.dblclick) else {
            self.open_with_default(path);
            return;
        };
        crate::dlog!("temporary copy {} opens with {function}", path.display());
        self.start_run(ToHub::RunFunctionOnPaths { id: function, paths: vec![path.to_path_buf()] });
    }

    /// Hand the local file `path` to its default application, logging and
    /// flashing the error when the launch fails.
    fn open_with_default(self: &Rc<Self>, path: &Path) {
        let Err(e) = opusdm_fileactions::open::open_default(path) else { return };
        opusdm_ipc::err_log!("opusdm-lister", "{e}");
        crate::actions::flash(self, &e);
    }

    /// Ctrl+Return: open the folder at `position` in a new Lister. Anything
    /// that is not a folder is activated as usual.
    pub fn activate_row_in_new_lister(self: &Rc<Self>, position: u32) {
        let Some(row) = self.row_at(position) else { return };
        if row.is_dir {
            self.open_row_in_new_lister(&row);
        } else {
            self.activate_row(position);
        }
    }

    /// Open the folder `row` of the current directory in a new Lister,
    /// stepping into archives and remote sites the same way `activate_row`
    /// does.
    fn open_row_in_new_lister(&self, row: &Row) {
        let cwd = self.cwd.borrow().clone();
        let target = match crate::archive::parse_archive_path(&cwd) {
            Some((arch, inner)) if inner.is_empty() => crate::archive::make_archive_path(&arch, &row.name),
            Some((arch, inner)) => {
                crate::archive::make_archive_path(&arch, &format!("{}/{}", inner.trim_end_matches('/'), row.name))
            }
            None => cwd.join(&row.name),
        };
        self.send_hub(&ToHub::SpawnLister { start_path: Some(target) });
    }

    /// Put the keyboard cursor on `pos` and make that row the only
    /// selection, the way arrow keys already behave.
    pub fn jump_to_row(&self, pos: u32) {
        let n = self.view.selection.n_items();
        if pos >= n {
            return;
        }
        self.view.cursor.set(pos);
        self.view.selection.select_item(pos, true);
        self.scroll_to_cursor();
    }

    /// Toggle the row under the cursor and step down, so a run of `Insert`
    /// marks consecutive files the way Directory Opus does.
    pub fn toggle_select_and_advance(&self) {
        let n = self.view.selection.n_items();
        if n == 0 {
            return;
        }
        let pos = self.view.cursor.get().min(n - 1);
        if self.view.selection.is_selected(pos) {
            self.view.selection.unselect_item(pos);
        } else {
            self.view.selection.select_item(pos, false);
        }
        // Set the cursor after toggling: the selection-changed handler would
        // otherwise drag it back to whatever is selected.
        self.view.cursor.set((pos + 1).min(n - 1));
        self.scroll_to_cursor();
    }

    /// Bring the cursor row into view. `ColumnView::scroll_to` needs GTK 4.12,
    /// so this goes through the `GtkListBase` action available at 4.10.
    fn scroll_to_cursor(&self) {
        let pos = self.view.cursor.get();
        let _ = self
            .view
            .column_view
            .activate_action("list.scroll-to-item", Some(&pos.to_variant()));
        self.focus_cursor_row();
    }

    /// Give the cursor row the list's keyboard focus, so the arrows go on from
    /// it and not from the row GTK had focused before (the top one once that
    /// row is deleted). Only while the keyboard is in the list: a text field
    /// keeps it. The row widget may be built only at the next layout, so a
    /// few short retries follow.
    fn focus_cursor_row(&self) {
        let view = self.view.column_view.clone();
        let focus = gtk::prelude::RootExt::focus(&self.window);
        if focus.is_some_and(|w| w != view.clone().upcast::<gtk::Widget>() && !w.is_ancestor(&view)) {
            return;
        }
        let pos = self.view.cursor.get();
        let tries = Cell::new(FOCUS_ROW_TRIES);
        glib::timeout_add_local(std::time::Duration::from_millis(FOCUS_ROW_RETRY_MS), move || {
            if let Some(row) = crate::columns::row_widget(&view, pos) {
                row.grab_focus();
                return glib::ControlFlow::Break;
            }
            tries.set(tries.get() - 1);
            if tries.get() == 0 { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
        });
    }

    /// Follow the mouse: a plain click leaves exactly one row selected, and the
    /// cursor should continue from there.
    pub fn sync_cursor_from_selection(&self) {
        let positions = self.selected_positions();
        if let [only] = positions[..] {
            self.view.cursor.set(only);
        }
        // More than one (or zero) selected: leave the cursor alone.
    }

    /// Tab: raise the Lister holding the opposite role. A SOURCE jumps to the
    /// first DEST and vice versa; a Lister with no role jumps to SOURCE.
    fn swap_role_focus(self: &Rc<Self>) {
        let target = {
            let roles = self.hub.roles.borrow();
            let picked = if roles.source == Some(self.hub.id) {
                roles.dests.first().copied()
            } else if roles.is_dest(self.hub.id) {
                roles.source
            } else {
                roles.source.or_else(|| roles.dests.first().copied())
            };
            picked.filter(|t| *t != self.hub.id)
        };
        let Some(target) = target else {
            crate::actions::flash(self, "no other SOURCE/DEST Lister to switch to");
            return;
        };
        self.send_hub(&ToHub::PresentLister(target));
    }

    /// Point the inotify watch at `dir`, or drop it when auto-refresh is off or
    /// the path is a virtual archive (nothing on disk to watch).
    pub(crate) fn sync_watch(&self, dir: &Path) {
        let Some(watcher) = &self.hub.watcher else { return };
        let enabled = self.hub.settings.borrow().behavior.auto_refresh;
        if !enabled || crate::archive::parse_archive_path(dir).is_some() || crate::remote::url_of(dir).is_some() {
            watcher.unwatch();
            return;
        }
        let Err(e) = watcher.watch(dir) else { return };
        opusdm_ipc::err_log!("opusdm-lister", "auto-refresh off for {}: {e}", dir.display());
        if crate::watcher::is_watch_limit(&e) {
            self.flash("auto-refresh off: inotify watch limit reached (fs.inotify.max_user_watches)");
        }
    }

    /// A watched directory changed on disk. Reloads only if it is still the one
    /// on screen. `apply_navigation` leaves the filter bar alone when the
    /// folder does not change, so a filter being typed survives the refresh.
    pub fn on_directory_changed(self: &Rc<Self>, dir: &Path) {
        crate::dlog!("watch event: {}", dir.display());
        if *self.cwd.borrow() != dir {
            return;
        }
        self.reload();
    }

    /// Reload the settings-driven stylesheet in place (same provider, new
    /// content) instead of registering a fresh provider each time.
    pub fn update_css_for_colors(&self) {
        let s = self.hub.settings.borrow();
        let opusdm_ipc::IconSetId::Custom(slug) = &s.theme.icon_set;
        opusdm_ui::register_theme_fonts(slug);
        let css_data = crate::theme::generate_css(&s);
        self.css_provider.load_from_data(&css_data);
        crate::icons::set_icon_colour(&s.theme.colors.toolbar_button_fg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_messages_are_logged_by_their_variant_name() {
        assert_eq!(hub_message_name(&ToHub::Goodbye), "Goodbye");
        assert_eq!(hub_message_name(&ToHub::PathChanged(PathBuf::from("/a b"))), "PathChanged");
        assert_eq!(hub_message_name(&ToHub::SpawnLister { start_path: None }), "SpawnLister");
    }
}
