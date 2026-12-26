//! A terminal window: a notebook of tabs, each holding a split layout, plus
//! the hotkeys and the actions that work on the focused terminal.

use crate::actions::Action;
use crate::dropdown::{self, slide::SlideBin};
use crate::layout::{self, Direction, TAB_ROOT_CLASS};
use crate::pane;
use crate::shared::Shared;
use gtk4 as gtk;
use gtk::{gdk, gio, glib};
use std::path::Path;
use std::rc::Rc;
use vte4::prelude::*;

/// Title of a window (and label of a tab) whose shell set no title.
const DEFAULT_TITLE: &str = "OpusDM Terminal";

/// CSS class of the revealer that will hold the agent sidebar.
pub const SLOT_CLASS: &str = "agent-slot";

/// Duration of the agent slot transition, in milliseconds. Zero: an
/// animated slide resizes the terminals on every frame, and each resize
/// makes the shell redraw its prompt (a long, wrapped prompt leaves a trail
/// of broken copies in the scrollback). A cross-fade is no way out: a
/// hidden cross-fade revealer keeps the width of its child.
const SLOT_TRANSITION_MS: u32 = 0;

/// Default window size in pixels.
const DEFAULT_SIZE: (i32, i32) = (900, 560);

/// Shortest and longest tab label, in characters; a longer title is cut
/// with an ellipsis.
const TAB_LABEL_CHARS: (i32, i32) = (12, 28);

/// A terminal window as built by [`build_window`], still without child and
/// tabs.
pub struct Content {
    pub window: gtk::ApplicationWindow,
    /// The future window child (notebook and agent slot): the caller sets it,
    /// as it is or inside a `SlideBin`.
    pub root: gtk::Box,
    pub notebook: gtk::Notebook,
}

/// Open a new window with one tab running `command` (the shell when `None`)
/// in `cwd`.
pub fn open_window(shared: &Rc<Shared>, cwd: Option<&Path>, command: Option<&[String]>) {
    let Content { window, root, notebook } = build_window(shared, |w| w.close());
    window.set_child(Some(&root));
    if notebook_of(window.upcast_ref()).is_none() || agent_slot(window.upcast_ref()).is_none() {
        opusdm_ipc::err_log!("opusdm-terminal", "window layout self-check failed: notebook or agent slot not found right after build");
    }
    debug_assert!(notebook_of(window.upcast_ref()).is_some() && agent_slot(window.upcast_ref()).is_some());
    new_tab(shared, &notebook, cwd, command);
    window.present();
}

/// Build a terminal window with its notebook, agent slot and hotkeys. The
/// caller sets `Content::root` as the window child (directly or inside a
/// `SlideBin`), adds the first tab and presents the window. `on_empty` runs
/// with the window when the last tab is removed.
///
/// The application owns the window until it is destroyed; the notebook's
/// handlers own the window, `shared` and `on_empty` for as long as the
/// notebook lives.
pub fn build_window(shared: &Rc<Shared>, on_empty: impl Fn(&gtk::ApplicationWindow) + 'static) -> Content {
    let window = gtk::ApplicationWindow::builder()
        .application(&shared.app)
        .title(DEFAULT_TITLE)
        .default_width(DEFAULT_SIZE.0)
        .default_height(DEFAULT_SIZE.1)
        .build();
    window.add_css_class("opusdm-terminal");

    let notebook = gtk::Notebook::new();
    notebook.set_scrollable(true);
    notebook.set_show_border(false);
    notebook.set_show_tabs(false);
    notebook.connect_page_added(|nb, _, _| nb.set_show_tabs(nb.n_pages() > 1));
    {
        let window = window.clone();
        notebook.connect_page_removed(move |nb, _, _| {
            nb.set_show_tabs(nb.n_pages() > 1);
            if nb.n_pages() == 0 { on_empty(&window); }
        });
    }
    {
        let shared = shared.clone();
        notebook.connect_switch_page(move |_, page, _| {
            let page = page.clone();
            let shared = shared.clone();
            // The page is not mapped yet while the signal runs.
            glib::idle_add_local_once(move || focus_tab(&shared, &page));
        });
    }
    let root = build_root(&notebook);
    attach_hotkeys(&window, shared);
    Content { window, root, notebook }
}

/// Build the window child: a horizontal box with the notebook and a closed,
/// empty revealer (the slot of the agent sidebar). With the slot closed the
/// notebook gets all the width. The slot opens and closes at once (see
/// `SLOT_TRANSITION_MS`).
fn build_root(notebook: &gtk::Notebook) -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    notebook.set_hexpand(true);
    root.append(notebook);
    let slot = gtk::Revealer::new();
    slot.add_css_class(SLOT_CLASS);
    slot.set_transition_type(gtk::RevealerTransitionType::SlideLeft);
    slot.set_transition_duration(SLOT_TRANSITION_MS);
    slot.set_reveal_child(false);
    root.append(&slot);
    root
}

/// The root box of `window` (see [`build_root`]): its child, or the child of
/// the `SlideBin` that is its child.
fn _root_box(window: &gtk::Window) -> Option<gtk::Box> {
    let child = window.child()?;
    let child = match child.downcast::<SlideBin>() {
        Ok(bin) => bin.child()?,
        Err(child) => child,
    };
    child.downcast::<gtk::Box>().ok()
}

/// The notebook of `window`: the first child of the root box that is a
/// `gtk::Notebook`, wherever the layout puts it among the other children.
pub fn notebook_of(window: &gtk::Window) -> Option<gtk::Notebook> {
    let root = _root_box(window)?;
    let mut child = root.first_child();
    while let Some(w) = child {
        if let Ok(notebook) = w.clone().downcast::<gtk::Notebook>() { return Some(notebook); }
        child = w.next_sibling();
    }
    None
}

/// The revealer that holds the agent sidebar (closed and empty until the
/// sidebar is opened).
pub fn agent_slot(window: &gtk::Window) -> Option<gtk::Revealer> {
    let root = _root_box(window)?;
    let mut child = root.first_child();
    while let Some(w) = child {
        if w.has_css_class(SLOT_CLASS) { return w.downcast::<gtk::Revealer>().ok(); }
        child = w.next_sibling();
    }
    None
}

/// Add a tab to `notebook` running `command` in `cwd` and switch to it.
pub fn new_tab(shared: &Rc<Shared>, notebook: &gtk::Notebook, cwd: Option<&Path>, command: Option<&[String]>) {
    let term = pane::new_terminal(shared, cwd, command);
    let Some(pane_box) = term.parent() else { return };
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class(TAB_ROOT_CLASS);
    root.append(&pane_box);
    pane_box.set_vexpand(true);

    let label = gtk::Label::new(Some(DEFAULT_TITLE));
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_width_chars(TAB_LABEL_CHARS.0);
    label.set_max_width_chars(TAB_LABEL_CHARS.1);
    let close = gtk::Button::from_icon_name("window-close-symbolic");
    close.add_css_class("flat");
    close.set_tooltip_text(Some("Close tab"));
    {
        let root = root.clone();
        close.connect_clicked(move |_| close_tab(root.upcast_ref()));
    }
    let tab_label = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    tab_label.append(&label);
    tab_label.append(&close);

    let index = notebook.append_page(&root, Some(&tab_label));
    notebook.set_tab_reorderable(&root, true);
    notebook.set_current_page(Some(index));
    term.grab_focus();
}

/// Close the tab whose root box is `root`.
pub fn close_tab(root: &gtk::Widget) {
    let Some(notebook) = root.ancestor(gtk::Notebook::static_type()).and_downcast::<gtk::Notebook>() else { return };
    if let Some(index) = notebook.page_num(root) { notebook.remove_page(Some(index)); }
}

/// Give the focus to the terminal of `page` used last (or its first one).
fn focus_tab(shared: &Rc<Shared>, page: &gtk::Widget) {
    let term = shared.last_focused_in(page).or_else(|| layout::terminals_in(page).into_iter().next());
    if let Some(term) = term { term.grab_focus(); }
}

/// Give the focus to the terminal used last in the current tab of `notebook`.
pub fn focus_current_tab(shared: &Rc<Shared>, notebook: &gtk::Notebook) {
    match notebook.nth_page(notebook.current_page()) {
        Some(page) => focus_tab(shared, &page),
        None => opusdm_ipc::err_log!("opusdm-terminal", "no tab to give the focus to"),
    }
}

/// Update the label of the tab of `term` and, when it has the focus, the
/// window title, from the title its shell set.
pub fn refresh_titles(shared: &Rc<Shared>, term: &vte4::Terminal) {
    let Some(root) = layout::tab_root_of(term.upcast_ref()) else { return };
    // A tab shows the title of the terminal used last in it.
    if shared.last_focused_in(&root).is_some_and(|t| &t != term) { return; }
    let title = term.window_title().map(|t| t.to_string()).filter(|t| !t.is_empty());
    let title = title.as_deref().unwrap_or(DEFAULT_TITLE);
    let notebook = root.ancestor(gtk::Notebook::static_type()).and_downcast::<gtk::Notebook>();
    let label = notebook
        .and_then(|nb| nb.tab_label(&root))
        .and_then(|b| b.first_child())
        .and_downcast::<gtk::Label>();
    if let Some(label) = label {
        label.set_text(title);
        label.set_tooltip_text(Some(title));
    }
    let Some(window) = term.root().and_downcast::<gtk::Window>() else { return };
    if term.has_focus() { window.set_title(Some(title)); }
}

/// Run the configured hotkeys before VTE sees the keys (capture phase).
fn attach_hotkeys(window: &gtk::ApplicationWindow, shared: &Rc<Shared>) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let shared = shared.clone();
    let window_weak = window.downgrade();
    keys.connect_key_pressed(move |controller, _, _, _| {
        let Some(window) = window_weak.upgrade() else { return glib::Propagation::Proceed };
        let Some(event) = controller.current_event().and_then(|e| e.downcast::<gdk::KeyEvent>().ok()) else { return glib::Propagation::Proceed };
        let Some(action) = matching_action(&shared, &event) else { return glib::Propagation::Proceed };
        if !hotkey_handled_here(action, focus_in_agent_slot(&window)) { return glib::Propagation::Proceed; }
        let Some(term) = current_terminal(&shared, &window) else { return glib::Propagation::Proceed };
        run_action(&shared, action, &term);
        glib::Propagation::Stop
    });
    window.add_controller(keys);
}

/// True when the window-level hotkey controller runs `action` itself. While
/// the focus is inside the agent sidebar only the sidebar toggle is taken;
/// every other key (Ctrl+Shift+C / V / W, ...) goes on to the focused
/// sidebar widget instead of hitting a terminal.
fn hotkey_handled_here(action: Action, focus_in_sidebar: bool) -> bool {
    !focus_in_sidebar || action == Action::ToggleAgent
}

/// True when the keyboard focus of `window` is inside the agent slot.
fn focus_in_agent_slot(window: &gtk::ApplicationWindow) -> bool {
    let Some(focus) = gtk::prelude::GtkWindowExt::focus(window) else { return false };
    let Some(slot) = agent_slot(window.upcast_ref()) else { return false };
    focus.is_ancestor(&slot)
}

/// The action whose hotkey `event` is, if any. A hotkey on `+`, `-`, `*`,
/// `/` or a digit also fires with the same key of the numeric keypad.
pub fn matching_action(shared: &Shared, event: &gdk::KeyEvent) -> Option<Action> {
    let config = shared.config();
    let exact = |key: gdk::Key, mods: gdk::ModifierType| event.matches(key, mods) == gdk::KeyMatch::Exact;
    Action::ALL.into_iter().find(|&action| {
        let accel = config.hotkey(action);
        if accel.is_empty() { return false; }
        gtk::accelerator_parse(&accel)
            .is_some_and(|(key, mods)| exact(key, mods) || keypad_twin(key).is_some_and(|kp| exact(kp, mods)))
    })
}

/// The numeric keypad key that types the same character as `key`, if any.
fn keypad_twin(key: gdk::Key) -> Option<gdk::Key> {
    let twin = match key {
        gdk::Key::plus => gdk::Key::KP_Add,
        gdk::Key::minus => gdk::Key::KP_Subtract,
        gdk::Key::asterisk => gdk::Key::KP_Multiply,
        gdk::Key::slash => gdk::Key::KP_Divide,
        gdk::Key::_0 => gdk::Key::KP_0,
        gdk::Key::_1 => gdk::Key::KP_1,
        gdk::Key::_2 => gdk::Key::KP_2,
        gdk::Key::_3 => gdk::Key::KP_3,
        gdk::Key::_4 => gdk::Key::KP_4,
        gdk::Key::_5 => gdk::Key::KP_5,
        gdk::Key::_6 => gdk::Key::KP_6,
        gdk::Key::_7 => gdk::Key::KP_7,
        gdk::Key::_8 => gdk::Key::KP_8,
        gdk::Key::_9 => gdk::Key::KP_9,
        _ => return None,
    };
    Some(twin)
}

/// The terminal the keyboard is in, or the one used last in the current tab.
fn current_terminal(shared: &Shared, window: &gtk::ApplicationWindow) -> Option<vte4::Terminal> {
    if let Some(focus) = gtk::prelude::GtkWindowExt::focus(window) {
        let term = focus.downcast_ref::<vte4::Terminal>().cloned()
            .or_else(|| focus.ancestor(vte4::Terminal::static_type()).and_downcast());
        if term.is_some() { return term; }
    }
    let notebook = notebook_of(window.upcast_ref())?;
    let page = notebook.nth_page(notebook.current_page())?;
    shared.last_focused_in(&page).or_else(|| layout::terminals_in(&page).into_iter().next())
}

/// Run `action` on `term`.
pub fn run_action(shared: &Rc<Shared>, action: Action, term: &vte4::Terminal) {
    let notebook = || term.ancestor(gtk::Notebook::static_type()).and_downcast::<gtk::Notebook>();
    match action {
        Action::SplitHorizontal => layout::split(shared, term, gtk::Orientation::Vertical),
        Action::SplitVertical => layout::split(shared, term, gtk::Orientation::Horizontal),
        Action::ClosePane => layout::close_pane(shared, term),
        Action::NewTab => {
            let cwd = pane::working_directory(term);
            if let Some(nb) = notebook() { new_tab(shared, &nb, cwd.as_deref(), None); }
        }
        Action::NextTab => step_tab(notebook(), 1),
        Action::PrevTab => step_tab(notebook(), -1),
        Action::NewWindow => open_window(shared, pane::working_directory(term).as_deref(), None),
        Action::FocusNext => layout::focus_cycle(term, 1),
        Action::FocusPrev => layout::focus_cycle(term, -1),
        Action::FocusUp => layout::focus_direction(term, Direction::Up),
        Action::FocusDown => layout::focus_direction(term, Direction::Down),
        Action::FocusLeft => layout::focus_direction(term, Direction::Left),
        Action::FocusRight => layout::focus_direction(term, Direction::Right),
        Action::Copy => term.copy_clipboard_format(vte4::Format::Text),
        Action::Paste => term.paste_clipboard(),
        Action::SelectAll => term.select_all(),
        Action::ZoomIn => pane::zoom(term, Some(pane::zoom_factor(true))),
        Action::ZoomOut => pane::zoom(term, Some(pane::zoom_factor(false))),
        Action::ZoomReset => pane::zoom(term, None),
        Action::ResetClear => term.reset(true, true),
        Action::Export => export_contents(term),
        Action::Preferences => {
            if let Some(window) = term.root().and_downcast::<gtk::Window>() { crate::prefs::open(shared, &window); }
        }
        Action::ToggleAgent => match term.root().and_downcast::<gtk::ApplicationWindow>() {
            Some(window) => crate::agent::sidebar::toggle_for(shared, &window),
            None => opusdm_ipc::err_log!("opusdm-terminal", "toggle agent: the terminal is not in an application window"),
        },
    }
}

/// Switch `notebook` by `step` tabs, wrapping around.
fn step_tab(notebook: Option<gtk::Notebook>, step: i32) {
    let Some(notebook) = notebook else { return };
    let count = notebook.n_pages() as i32;
    if count < 2 { return; }
    let current = notebook.current_page().unwrap_or(0) as i32;
    notebook.set_current_page(Some((current + step).rem_euclid(count) as u32));
}

/// Ask for a file and write the whole text of `term` (scrollback included)
/// into it.
fn export_contents(term: &vte4::Terminal) {
    let Some(window) = term.root().and_downcast::<gtk::Window>() else { return };
    let stamp = glib::DateTime::now_local()
        .ok()
        .and_then(|d| d.format("%Y%m%d-%H%M%S").ok())
        .map_or_else(String::new, |s| format!("-{s}"));
    let dialog = gtk::FileDialog::builder()
        .title("Export Terminal Contents")
        .initial_name(format!("terminal{stamp}.txt"))
        .modal(true)
        .build();
    if let Some(cwd) = pane::working_directory(term) {
        dialog.set_initial_folder(Some(&gio::File::for_path(cwd)));
    }
    let term = term.clone();
    let parent = window.clone();
    let hold = dropdown::hold(&window);
    dialog.save(Some(&window), None::<&gio::Cancellable>, move |result| {
        // Before the write, which can take long: the drop-down takes the
        // focus back only right after the dialog closed.
        drop(hold);
        let Ok(file) = result else { return };
        if let Err(e) = write_contents(&term, &file) {
            let name = file.parse_name();
            opusdm_ipc::err_log!("opusdm-terminal", "cannot export to {name}: {e}");
            opusdm_ui::requester(&parent, "Export", &format!("Cannot write {name}"), Some(&e.to_string()), &[("OK", ())], |_| {});
        }
    });
}

/// Write the text of `term` into `file`, replacing it.
fn write_contents(term: &vte4::Terminal, file: &gio::File) -> Result<(), glib::Error> {
    let stream = file.replace(None, false, gio::FileCreateFlags::REPLACE_DESTINATION, None::<&gio::Cancellable>)?;
    term.write_contents_sync(&stream, vte4::WriteFlags::Default, None::<&gio::Cancellable>)?;
    stream.close(None::<&gio::Cancellable>)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run `body` on the GTK thread with a registered application of its own
    /// and the terminal state; say so on stderr when it is skipped. Every test
    /// has its own application id: two applications of one process cannot
    /// both register on the bus with the same one.
    fn _gtk(name: &str, body: impl FnOnce(gtk::Application, Rc<Shared>) + Send + 'static) {
        use std::io::Write;
        let id = format!("org.opusdm.Terminal.test.{name}");
        let ran = crate::gtk_test::run(move || {
            let app = gtk::Application::builder().application_id(id).flags(gio::ApplicationFlags::NON_UNIQUE).build();
            app.register(None::<&gio::Cancellable>).expect("the test application registers");
            let shared = Shared::new(&app);
            body(app, shared);
        });
        if !ran { let _ = writeln!(std::io::stderr(), "SKIPPED: no display, {name} did not run"); }
    }

    #[test]
    fn the_layout_is_found_directly_and_inside_a_slide_bin() {
        _gtk("the_layout_is_found_directly_and_inside_a_slide_bin", |_, shared| {
            for sliding in [false, true] {
                let content = build_window(&shared, |_| {});
                if sliding {
                    content.window.set_child(Some(&SlideBin::new(&content.root)));
                } else {
                    content.window.set_child(Some(&content.root));
                }
                let window: &gtk::Window = content.window.upcast_ref();
                assert_eq!(notebook_of(window).as_ref(), Some(&content.notebook), "sliding: {sliding}");
                assert!(agent_slot(window).is_some(), "sliding: {sliding}");
                content.window.destroy();
            }
        });
    }

    #[test]
    fn the_last_page_runs_on_empty() {
        _gtk("the_last_page_runs_on_empty", |app, shared| {
            let runs = Rc::new(std::cell::RefCell::new(Vec::new()));
            let seen = runs.clone();
            let content = build_window(&shared, move |w| seen.borrow_mut().push(w.clone()));
            content.window.set_child(Some(&content.root));
            // Nothing in the test holds the window from here on, as after
            // `open_window` returns: the weak reference only comes back when
            // the application and the widgets keep it.
            let weak = content.window.downgrade();
            drop(content);
            while glib::MainContext::default().iteration(false) {}
            let window = weak.upgrade().expect("the application keeps the window");
            let notebook = notebook_of(window.upcast_ref()).expect("the notebook is in the window");
            notebook.append_page(&gtk::Box::new(gtk::Orientation::Vertical, 0), None::<&gtk::Widget>);
            notebook.append_page(&gtk::Box::new(gtk::Orientation::Vertical, 0), None::<&gtk::Widget>);
            notebook.remove_page(Some(0));
            assert!(runs.borrow().is_empty(), "a page is left");
            notebook.remove_page(Some(0));
            assert_eq!(*runs.borrow(), vec![window.clone()], "ran once, with the window");
            assert!(app.windows().iter().any(|w| w == window.upcast_ref::<gtk::Window>()), "nothing closed the window");
            window.destroy();
        });
    }

    #[test]
    fn a_normal_window_closes_with_its_last_page() {
        _gtk("a_normal_window_closes_with_its_last_page", |app, shared| {
            // Longer than the test: the pages go because they are removed.
            let command = ["sleep".to_string(), "30".to_string()];
            open_window(&shared, None, Some(&command));
            let window = app.windows().into_iter().next().expect("the application has the new window").downgrade();
            let notebook = window.upgrade().and_then(|w| notebook_of(&w)).expect("the notebook is in the window");
            new_tab(&shared, &notebook, None, Some(&command));
            assert_eq!(notebook.n_pages(), 2);
            notebook.remove_page(Some(0));
            assert_eq!(app.windows().len(), 1, "a page is left");
            notebook.remove_page(Some(0));
            assert!(app.windows().is_empty(), "the window went with its last page");
        });
    }

    #[test]
    fn every_hotkey_runs_when_the_focus_is_not_in_the_sidebar() {
        for action in Action::ALL {
            assert!(hotkey_handled_here(action, false), "{action:?}");
        }
    }

    #[test]
    fn only_the_toggle_runs_when_the_focus_is_in_the_sidebar() {
        for action in Action::ALL {
            assert_eq!(hotkey_handled_here(action, true), action == Action::ToggleAgent, "{action:?}");
        }
    }

    #[test]
    fn the_zoom_keys_have_a_keypad_twin() {
        assert_eq!(keypad_twin(gdk::Key::plus), Some(gdk::Key::KP_Add));
        assert_eq!(keypad_twin(gdk::Key::minus), Some(gdk::Key::KP_Subtract));
        assert_eq!(keypad_twin(gdk::Key::_0), Some(gdk::Key::KP_0));
        assert_eq!(keypad_twin(gdk::Key::t), None);
    }

    #[test]
    fn the_default_zoom_hotkeys_have_a_keypad_twin() {
        for action in [Action::ZoomIn, Action::ZoomOut, Action::ZoomReset] {
            let name = action.default_hotkey().rsplit('>').next().unwrap_or_default();
            let key = gdk::Key::from_name(name).expect("valid key name");
            assert!(keypad_twin(key).is_some(), "{action:?}");
        }
    }
}
