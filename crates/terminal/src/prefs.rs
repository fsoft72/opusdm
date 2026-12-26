//! The Preferences dialog: General (font, cursor, scrollback), Theme (pick
//! and edit the colours, export a new theme) and Hotkeys. Changes are
//! previewed live; Save keeps them, Cancel puts the saved ones back.

use crate::actions::Action;
use crate::agent::config::{unique_name, AgentConfig, AgentProfile, AgentServer};
use crate::config::{CursorShape, TerminalConfig, MAX_SCROLLBACK_LINES, SCROLLBAR_WIDTH_RANGE};
use crate::shared::Shared;
use crate::theme::{user_theme_path, user_themes_dir};
use crate::theme_editor::ThemeEditor;
use gtk4 as gtk;
use gtk::{gdk, gio, glib, pango};
use gtk::prelude::*;
use std::path::Path;
use std::cell::RefCell;
use std::rc::Rc;

/// Gap between the columns and rows of the option grids.
const GRID_SPACING: i32 = 8;
/// Room above a section heading.
const HEADING_MARGIN_TOP: i32 = 6;

/// Labels of the agent kinds in the Type dropdown, in `AGENT_KINDS` order.
const AGENT_KIND_LABELS: [&str; 3] = ["Claude Code", "Pi", "Other ACP server"];
/// The agent kinds in Type dropdown order.
const AGENT_KINDS: [AgentServer; 3] = [AgentServer::ClaudeCode, AgentServer::Pi, AgentServer::Custom];
/// Name of a profile made with Add (numbered when taken).
const AGENT_NEW_NAME: &str = "New agent";
/// Warning shown on the Agent page when the profile has no command (saving
/// is still allowed; the sidebar then reports the error at start).
const AGENT_EMPTY_COMMAND_WARNING: &str = "This agent needs a command: with none it cannot start.";
/// The note under the agent options.
const AGENT_HINT: &str = "The default agents run npx, so they need Node.js and network at the first start: when npx is not in the PATH of the session, write its full path in Command (its folder is then searched for node too). Type Claude Code adds the terminal tools and the working directory rule. Changes apply when the agent is (re)started: use Restart in the agent sidebar.";

/// One agent profile as the Agent page edits it: the arguments are kept as
/// the typed text and `kind` is the Type dropdown index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDraft {
    /// Name as typed.
    pub name: String,
    /// Index in `AGENT_KINDS`.
    pub kind: u32,
    /// Program as typed.
    pub command: String,
    /// Arguments as typed, separated by whitespace.
    pub arguments: String,
}

/// The drafts the Agent page shows for `config` and the index of the
/// profile in use.
pub fn agent_drafts(config: &AgentConfig) -> (Vec<AgentDraft>, u32) {
    let drafts = config.profiles.iter().map(|p| AgentDraft {
        name: p.name.clone(),
        kind: AGENT_KINDS.iter().position(|k| *k == p.kind).unwrap_or(0) as u32,
        command: p.command.clone(),
        arguments: p.arguments.join(" "),
    }).collect();
    let selected = config.profiles.iter().position(|p| p.name == config.selected).unwrap_or(0) as u32;
    (drafts, selected)
}

/// The agent config described by `drafts` with the one at `selected` in
/// use (an index out of range selects the first). Names are made unique in
/// order, the command is trimmed and the arguments are split on
/// whitespace: quotes are not interpreted, so an argument cannot hold a
/// space. An unknown kind index gives `Custom`. The sidebar width and the
/// saved choices are the defaults (see `_keep_sidebar_values`).
pub fn agent_config_from_drafts(drafts: &[AgentDraft], selected: u32) -> AgentConfig {
    let mut taken: Vec<String> = Vec::new();
    let profiles: Vec<AgentProfile> = drafts.iter().map(|d| {
        let name = unique_name(&d.name, &taken);
        taken.push(name.clone());
        AgentProfile { name, kind: AGENT_KINDS.get(d.kind as usize).copied().unwrap_or(AgentServer::Custom), command: d.command.trim().to_string(), arguments: split_arguments(&d.arguments) }
    }).collect();
    let selected = profiles.get(selected as usize).or(profiles.first()).map(|p| p.name.clone()).unwrap_or_default();
    AgentConfig { profiles, selected, ..Default::default() }.normalized()
}

/// A new profile for Add: a free `New agent` name, kind Other, no command.
pub fn new_agent_draft(drafts: &[AgentDraft]) -> AgentDraft {
    let taken: Vec<String> = drafts.iter().map(|d| d.name.trim().to_string()).collect();
    AgentDraft { name: unique_name(AGENT_NEW_NAME, &taken), kind: AGENT_KINDS.len() as u32 - 1, command: String::new(), arguments: String::new() }
}

/// The warning the Agent page shows for the typed `command`: only a blank
/// command gets one.
pub fn agent_command_warning(command: &str) -> Option<&'static str> {
    if !command.trim().is_empty() { return None; }
    Some(AGENT_EMPTY_COMMAND_WARNING)
}

/// `text` split on whitespace (no quote handling).
fn split_arguments(text: &str) -> Vec<String> {
    text.split_whitespace().map(String::from).collect()
}

/// The widgets holding the edited values.
struct Form {
    theme: Rc<ThemeEditor>,
    reset_theme: gtk::Button,
    export_theme: gtk::Button,
    font: gtk::FontDialogButton,
    scrollback: gtk::SpinButton,
    scrollbar_width: gtk::SpinButton,
    cursor_shape: gtk::DropDown,
    cursor_blink: gtk::CheckButton,
    audible_bell: gtk::CheckButton,
    bold_is_bright: gtk::CheckButton,
    drop_down_hide_on_focus_loss: gtk::CheckButton,
    hotkeys: Vec<(Action, gtk::Entry)>,
    agent: AgentWidgets,
}

/// The widgets of the Agent page.
struct AgentWidgets {
    page: gtk::Box,
    editor: Rc<AgentEditor>,
}

/// The state of the Agent page: the edited profiles and the widgets that
/// show the one picked in the Agent dropdown. Owned by the `Form` and by
/// the handlers of its own widgets (GTK drops those when the dialog is
/// destroyed, which frees it).
struct AgentEditor {
    /// The profiles as edited, in dropdown order.
    drafts: RefCell<Vec<AgentDraft>>,
    /// Names shown by the Agent dropdown, one per draft.
    names: gtk::StringList,
    /// The Agent dropdown: the profile shown and the one used after Save.
    profile: gtk::DropDown,
    name: gtk::Entry,
    kind: gtk::DropDown,
    command: gtk::Entry,
    arguments: gtk::Entry,
    remove_button: gtk::Button,
    warning: gtk::Label,
    /// Set while the page writes into its own widgets, so their change
    /// handlers do not write the values back into the drafts.
    loading: std::cell::Cell<bool>,
}

impl AgentEditor {
    /// Index of the profile shown, `None` when the dropdown has none.
    fn current(&self) -> Option<usize> {
        let index = self.profile.selected();
        if index == gtk::INVALID_LIST_POSITION { return None; }
        Some(index as usize).filter(|i| *i < self.drafts.borrow().len())
    }

    /// Show the fields of the selected profile.
    fn load(&self) {
        let Some(index) = self.current() else {
            opusdm_ipc::err_log!("opusdm-terminal", "agent preferences: no profile selected, fields left as they are");
            return;
        };
        let draft = self.drafts.borrow()[index].clone();
        self.loading.set(true);
        self.name.set_text(&draft.name);
        self.kind.set_selected(draft.kind);
        self.command.set_text(&draft.command);
        self.arguments.set_text(&draft.arguments);
        self.loading.set(false);
        self.remove_button.set_sensitive(self.drafts.borrow().len() > 1);
        self.update_warning();
    }

    /// Store the fields into the selected profile and rename its dropdown
    /// entry to the typed name.
    fn store(&self) {
        if self.loading.get() { return; }
        let Some(index) = self.current() else {
            opusdm_ipc::err_log!("opusdm-terminal", "agent preferences: no profile selected, the edit is not kept");
            return;
        };
        let name = self.name.text().to_string();
        let renamed = {
            let mut drafts = self.drafts.borrow_mut();
            let draft = &mut drafts[index];
            let renamed = draft.name != name;
            *draft = AgentDraft { name: name.clone(), kind: self.kind.selected(), command: self.command.text().to_string(), arguments: self.arguments.text().to_string() };
            renamed
        };
        if renamed { self.relabel(index, &name); }
        self.update_warning();
    }

    /// Put `name` on dropdown entry `index`, keeping it selected.
    fn relabel(&self, index: usize, name: &str) {
        self.loading.set(true);
        self.names.splice(index as u32, 1, &[name]);
        self.profile.set_selected(index as u32);
        self.loading.set(false);
    }

    /// Show or hide the blank command warning.
    fn update_warning(&self) {
        let text = agent_command_warning(self.command.text().as_str());
        self.warning.set_text(text.unwrap_or_default());
        self.warning.set_visible(text.is_some());
    }

    /// Add a new profile after the others, select it and focus its name.
    fn add(&self) {
        let draft = new_agent_draft(&self.drafts.borrow());
        let index = self.drafts.borrow().len() as u32;
        self.drafts.borrow_mut().push(draft.clone());
        self.loading.set(true);
        self.names.append(&draft.name);
        self.profile.set_selected(index);
        self.loading.set(false);
        self.load();
        self.name.grab_focus();
    }

    /// Remove the selected profile, never the last one, and select the
    /// one that takes its place.
    fn remove(&self) {
        let Some(index) = self.current() else {
            opusdm_ipc::err_log!("opusdm-terminal", "agent preferences: Remove with no profile selected, ignored");
            return;
        };
        if self.drafts.borrow().len() <= 1 { return; }
        self.drafts.borrow_mut().remove(index);
        let next = index.min(self.drafts.borrow().len() - 1) as u32;
        self.loading.set(true);
        self.names.remove(index as u32);
        self.profile.set_selected(next);
        self.loading.set(false);
        self.load();
    }

    /// The agent config described by the page.
    fn config(&self) -> AgentConfig {
        agent_config_from_drafts(&self.drafts.borrow(), self.profile.selected())
    }
}

/// Open the Preferences dialog over `parent`.
pub fn open(shared: &Rc<Shared>, parent: &gtk::Window) {
    shared.reload_themes();
    let config = shared.config();
    let shell = opusdm_ui::DialogShell::new(parent, "Terminal Preferences").size(560, 640);
    let form = Rc::new(build_form(shared, &config, shell.content()));
    connect_preview(shared, &form);
    connect_theme_buttons(shared, &form, shell.window());
    // Closing without Save (Cancel, Escape, the window button) drops the
    // previewed options; after Save this re-applies what was just saved.
    {
        let shared = shared.clone();
        shell.window().connect_close_request(move |_| {
            shared.preview(&shared.config());
            glib::Propagation::Proceed
        });
    }

    let themes_btn = shell.button("Themes Folder");
    themes_btn.set_tooltip_text(Some("Open the folder of the user themes (one JSON file per theme)"));
    themes_btn.connect_clicked(open_themes_folder);
    shell.button_spacer();
    shell.close_button("Cancel");
    let save = shell.button("Save");
    save.add_css_class("suggested-action");
    {
        let shared = shared.clone();
        let form = form.clone();
        let window = shell.window().clone();
        save.connect_clicked(move |_| {
            if !form.theme.is_dirty() { return save_and_close(&shared, &form, &window); }
            // The edited colours live only in the dialog: offer to export
            // them before they are lost.
            let (shared, form, parent) = (shared.clone(), form.clone(), window.clone());
            opusdm_ui::requester(
                &window,
                "Preferences",
                "The theme colours were changed but not exported as a theme.",
                Some("Export them as a new theme, or discard the changes and save the other options."),
                &[("Export...", true), ("Discard", false)],
                move |export| {
                    if !export {
                        form.theme.reset();
                        return save_and_close(&shared, &form, &parent);
                    }
                    let (shared2, form2, parent2) = (shared.clone(), form.clone(), parent.clone());
                    export_theme(&shared, &form.theme, &parent, move || save_and_close(&shared2, &form2, &parent2));
                },
            );
        });
    }
    shell.present();
}

/// Store the options of `form`, apply them and close `window`. An invalid
/// hotkey or a failed save is reported and keeps the dialog open.
fn save_and_close(shared: &Shared, form: &Form, window: &gtk::Window) {
    match read_form(form, shared.config()).and_then(|config| shared.update_config(config)) {
        Ok(()) => window.close(),
        Err(message) => opusdm_ui::requester(window, "Preferences", &message, None, &[("OK", ())], |_| {}),
    }
}

/// Wire the Reset and Export buttons of the Theme tab.
fn connect_theme_buttons(shared: &Rc<Shared>, form: &Rc<Form>, window: &gtk::Window) {
    {
        let editor = form.theme.clone();
        form.reset_theme.connect_clicked(move |_| editor.reset());
    }
    let shared = shared.clone();
    let editor = form.theme.clone();
    let window = window.clone();
    form.export_theme.connect_clicked(move |_| export_theme(&shared, &editor, &window, || {}));
}

/// Ask a name and export the edited colours of `editor` as a user theme,
/// asking before an existing theme file is replaced. `on_done` runs after a
/// successful export.
fn export_theme(shared: &Rc<Shared>, editor: &Rc<ThemeEditor>, window: &gtk::Window, on_done: impl Fn() + 'static) {
    let initial = format!("{} (custom)", editor.selected_name());
    let (shared, editor, parent) = (shared.clone(), editor.clone(), window.clone());
    let on_done = Rc::new(on_done);
    opusdm_ui::requester_entry(window, "Name of the new theme", &initial, &[("Export", true), ("Cancel", false)], move |ok, name| {
        let name = name.trim().to_string();
        if !ok || name.is_empty() { return; }
        let path = user_theme_path(&user_themes_dir(), &name);
        let write = {
            let (shared, editor, parent, on_done) = (shared.clone(), editor.clone(), parent.clone(), on_done.clone());
            move || match editor.export(&name) {
                Ok(path) => {
                    opusdm_ipc::err_log!("opusdm-terminal", "theme exported to {}", path.display());
                    shared.reload_themes();
                    on_done();
                }
                Err(message) => opusdm_ui::requester(&parent, "Export Theme", &message, None, &[("OK", ())], |_| {}),
            }
        };
        if !path.exists() { return write(); }
        opusdm_ui::requester(
            &parent,
            "Export Theme",
            &format!("A theme file {} already exists.", path.display()),
            Some("Replace it with the edited colours?"),
            &[("Replace", true), ("Cancel", false)],
            move |replace| if replace { write() },
        );
    });
}

/// A section heading with some room above it.
fn heading(text: &str) -> gtk::Label {
    let label = opusdm_ui::section_heading(text);
    label.set_margin_top(HEADING_MARGIN_TOP);
    label
}

/// A grid for label/value rows.
fn grid() -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.set_column_spacing(GRID_SPACING as u32);
    grid.set_row_spacing(GRID_SPACING as u32);
    grid
}

/// Add a `label` + `widget` row to `grid`.
fn row(grid: &gtk::Grid, index: i32, label: &str, widget: &impl IsA<gtk::Widget>) {
    let l = gtk::Label::new(Some(label));
    l.set_xalign(0.0);
    grid.attach(&l, 0, index, 1, 1);
    widget.set_hexpand(true);
    grid.attach(widget, 1, index, 1, 1);
}

/// The padded vertical box of one notebook page.
fn page_box() -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, GRID_SPACING);
    page.set_margin_start(GRID_SPACING);
    page.set_margin_end(GRID_SPACING);
    page.set_margin_top(GRID_SPACING);
    page.set_margin_bottom(GRID_SPACING);
    page
}

/// `page` inside a vertical scroller, so a long page never grows the dialog.
fn scrolled(page: &gtk::Box) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .child(page)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build()
}

/// Build the form widgets into `content`, filled from `config`: a
/// notebook with the General page (appearance, scrolling), the Theme page
/// and the Hotkeys page.
fn build_form(shared: &Shared, config: &TerminalConfig, content: &gtk::Box) -> Form {
    let general = page_box();
    let keys_page = page_box();
    general.append(&heading("Appearance"));
    let look = grid();
    let font = gtk::FontDialogButton::new(Some(gtk::FontDialog::builder().title("Terminal Font").build()));
    font.set_font_desc(&pango::FontDescription::from_string(&config.font));
    row(&look, 0, "Font", &font);

    let shapes: Vec<&str> = CursorShape::ALL.iter().map(|s| s.label()).collect();
    let cursor_shape = gtk::DropDown::from_strings(&shapes);
    let shape_index = CursorShape::ALL.iter().position(|s| *s == config.cursor_shape).unwrap_or(0);
    cursor_shape.set_selected(shape_index as u32);
    row(&look, 1, "Cursor", &cursor_shape);
    general.append(&look);

    let cursor_blink = gtk::CheckButton::with_label("Blinking cursor");
    cursor_blink.set_active(config.cursor_blink);
    let bold_is_bright = gtk::CheckButton::with_label("Show bold text in bright colours");
    bold_is_bright.set_active(config.bold_is_bright);
    let drop_down_hide_on_focus_loss = gtk::CheckButton::with_label("Hide the drop-down terminal when it loses the focus");
    drop_down_hide_on_focus_loss.set_active(config.drop_down_hide_on_focus_loss);
    let audible_bell = gtk::CheckButton::with_label("Audible bell");
    audible_bell.set_active(config.audible_bell);
    general.append(&cursor_blink);
    general.append(&bold_is_bright);
    general.append(&drop_down_hide_on_focus_loss);
    general.append(&audible_bell);

    general.append(&heading("Scrolling"));
    let scroll = grid();
    let scrollback = gtk::SpinButton::with_range(0.0, f64::from(MAX_SCROLLBACK_LINES), 100.0);
    scrollback.set_value(f64::from(config.scrollback_lines));
    scrollback.set_tooltip_text(Some("0 keeps every line (unlimited)"));
    row(&scroll, 0, "Scrollback lines (0 = unlimited)", &scrollback);
    let scrollbar_width = gtk::SpinButton::with_range(f64::from(SCROLLBAR_WIDTH_RANGE.0), f64::from(SCROLLBAR_WIDTH_RANGE.1), 1.0);
    scrollbar_width.set_value(f64::from(config.scrollbar_width));
    scrollbar_width.set_tooltip_text(Some("Width of the scrollbar slider, in pixels"));
    row(&scroll, 1, "Scrollbar width (px)", &scrollbar_width);
    general.append(&scroll);

    let hint = gtk::Label::new(Some("Grab... records a key combination; or type it in GTK syntax, e.g. <Ctrl><Shift>e. Leave empty to disable."));
    hint.set_wrap(true);
    hint.set_xalign(0.0);
    hint.add_css_class("dim-label");
    keys_page.append(&hint);
    let keys = grid();
    let hotkeys: Vec<(Action, gtk::Entry)> = Action::ALL
        .into_iter()
        .enumerate()
        .map(|(i, action)| {
            let entry = gtk::Entry::new();
            entry.set_text(&config.hotkey(action));
            entry.set_placeholder_text(Some("(none)"));
            entry.set_hexpand(true);
            let grab = gtk::Button::with_label("Grab...");
            grab.set_tooltip_text(Some("Press the key combination to bind"));
            {
                let entry = entry.clone();
                grab.connect_clicked(move |b| grab_key(b, &entry));
            }
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, GRID_SPACING);
            cell.append(&entry);
            cell.append(&grab);
            row(&keys, i as i32, action.label(), &cell);
            (action, entry)
        })
        .collect();
    keys_page.append(&keys);

    let theme = ThemeEditor::new(shared.themes(), &shared.theme().name);
    let theme_page = page_box();
    theme_page.append(&theme.widget);
    let reset_theme = gtk::Button::with_label("Reset");
    reset_theme.set_tooltip_text(Some("Put the colours of the selected theme back"));
    let export_theme = gtk::Button::with_label("Export as New Theme...");
    export_theme.set_tooltip_text(Some("Save these colours as a new theme in the themes folder"));
    let theme_buttons = gtk::Box::new(gtk::Orientation::Horizontal, GRID_SPACING);
    theme_buttons.set_halign(gtk::Align::End);
    theme_buttons.set_margin_top(GRID_SPACING);
    theme_buttons.append(&reset_theme);
    theme_buttons.append(&export_theme);
    theme_page.append(&theme_buttons);

    let agent = build_agent_page(&config.agent);

    let notebook = gtk::Notebook::new();
    notebook.set_vexpand(true);
    notebook.append_page(&scrolled(&general), Some(&gtk::Label::new(Some("General"))));
    notebook.append_page(&scrolled(&theme_page), Some(&gtk::Label::new(Some("Theme"))));
    notebook.append_page(&scrolled(&keys_page), Some(&gtk::Label::new(Some("Hotkeys"))));
    notebook.append_page(&scrolled(&agent.page), Some(&gtk::Label::new(Some("Agent"))));
    content.set_vexpand(true);
    content.append(&notebook);

    Form {
        theme, reset_theme, export_theme, font, scrollback, scrollbar_width, cursor_shape, cursor_blink, audible_bell, bold_is_bright,
        drop_down_hide_on_focus_loss, hotkeys,
        agent,
    }
}

/// The Agent page: the Agent dropdown with Add and Remove, then the name,
/// type, command and arguments of the profile it shows (all editable) and
/// the hint. Nothing here touches a running agent session: the options are
/// read when the agent (re)starts.
fn build_agent_page(agent: &AgentConfig) -> AgentWidgets {
    let page = page_box();
    page.append(&heading("AI Agent"));
    let (drafts, selected) = agent_drafts(agent);
    let labels: Vec<&str> = drafts.iter().map(|d| d.name.as_str()).collect();
    let names = gtk::StringList::new(&labels);
    let profile = gtk::DropDown::new(Some(names.clone()), None::<gtk::Expression>);
    let add = gtk::Button::with_label("Add");
    add.set_tooltip_text(Some("Add a new agent server"));
    let remove = gtk::Button::with_label("Remove");
    remove.set_tooltip_text(Some("Remove the agent shown (the last one cannot be removed)"));
    let picker = gtk::Box::new(gtk::Orientation::Horizontal, GRID_SPACING);
    profile.set_hexpand(true);
    picker.append(&profile);
    picker.append(&add);
    picker.append(&remove);

    let name = gtk::Entry::new();
    name.set_placeholder_text(Some("Name shown in the sidebar"));
    let kind = gtk::DropDown::from_strings(&AGENT_KIND_LABELS);
    let command = gtk::Entry::new();
    command.set_placeholder_text(Some("Program of the agent server"));
    let arguments = gtk::Entry::new();
    arguments.set_placeholder_text(Some("Arguments, separated by spaces"));
    let options = grid();
    row(&options, 0, "Agent", &picker);
    row(&options, 1, "Name", &name);
    row(&options, 2, "Type", &kind);
    row(&options, 3, "Command", &command);
    row(&options, 4, "Arguments", &arguments);
    page.append(&options);
    let warning = gtk::Label::new(None);
    warning.set_wrap(true);
    warning.set_xalign(0.0);
    warning.add_css_class("error");
    warning.set_visible(false);
    page.append(&warning);
    let hint = gtk::Label::new(Some(AGENT_HINT));
    hint.set_wrap(true);
    hint.set_xalign(0.0);
    hint.add_css_class("dim-label");
    page.append(&hint);

    let editor = Rc::new(AgentEditor {
        drafts: RefCell::new(drafts),
        names,
        profile: profile.clone(),
        name: name.clone(),
        kind: kind.clone(),
        command: command.clone(),
        arguments: arguments.clone(),
        remove_button: remove.clone(),
        warning,
        loading: std::cell::Cell::new(false),
    });
    profile.set_selected(selected);
    editor.load();
    {
        let editor = editor.clone();
        profile.connect_selected_notify(move |_| if !editor.loading.get() { editor.load() });
    }
    for entry in [&name, &command, &arguments] {
        let editor = editor.clone();
        entry.connect_changed(move |_| editor.store());
    }
    {
        let editor = editor.clone();
        kind.connect_selected_notify(move |_| editor.store());
    }
    {
        let editor = editor.clone();
        add.connect_clicked(move |_| editor.add());
    }
    {
        let editor = editor.clone();
        remove.connect_clicked(move |_| editor.remove());
    }
    AgentWidgets { page, editor }
}

/// The config described by `form`, starting from `config`. Fails with a
/// message naming the first hotkey GTK cannot parse, or two actions on the
/// same keys.
fn read_form(form: &Form, config: TerminalConfig) -> Result<TerminalConfig, String> {
    let mut config = read_general(form, config);
    config.agent = _keep_sidebar_values(&config.agent, read_agent(form));
    config.hotkeys.clear();
    let mut used: Vec<(Action, gdk::Key, gdk::ModifierType)> = Vec::new();
    for (action, entry) in &form.hotkeys {
        let accel = entry.text().trim().to_string();
        if accel.is_empty() {
            config.hotkeys.insert(action.id().to_string(), accel);
            continue;
        }
        let Some((key, mods)) = gtk::accelerator_parse(&accel) else {
            return Err(format!("The hotkey \"{accel}\" of \"{}\" is not valid.", action.label()));
        };
        if let Some((other, _, _)) = used.iter().find(|(_, k, m)| *k == key && *m == mods) {
            return Err(format!("\"{}\" and \"{}\" use the same hotkey {accel}.", other.label(), action.label()));
        }
        used.push((*action, key, mods));
        // Only the changed hotkeys are stored, so new defaults still reach
        // the actions the user never touched. Compared by key, not text:
        // a grabbed "<Shift><Control>e" equals the default "<Ctrl><Shift>e".
        if gtk::accelerator_parse(action.default_hotkey()) != Some((key, mods)) {
            config.hotkeys.insert(action.id().to_string(), accel);
        }
    }
    Ok(config)
}

/// `from_form` with the sidebar width and the saved model and effort of
/// `current`: the Preferences page has no control for them (only a drag of
/// the sidebar edge and the sidebar dropdowns change them), so saving the
/// page must never reset them.
fn _keep_sidebar_values(current: &AgentConfig, mut from_form: AgentConfig) -> AgentConfig {
    from_form.sidebar_width = current.sidebar_width;
    from_form.model = current.model.clone();
    from_form.effort = current.effort.clone();
    from_form
}

/// The agent config of `form`.
fn read_agent(form: &Form) -> AgentConfig {
    form.agent.editor.config()
}

/// `config` with the General options (appearance, scrolling) of `form`.
fn read_general(form: &Form, mut config: TerminalConfig) -> TerminalConfig {
    config.theme = form.theme.selected_name();
    if let Some(desc) = form.font.font_desc() {
        config.font = desc.to_string();
    }
    config.scrollback_lines = form.scrollback.value_as_int().max(0) as u32;
    config.scrollbar_width = form.scrollbar_width.value_as_int().max(0) as u32;
    config.cursor_shape = CursorShape::ALL.get(form.cursor_shape.selected() as usize).copied().unwrap_or_default();
    config.cursor_blink = form.cursor_blink.is_active();
    config.audible_bell = form.audible_bell.is_active();
    config.bold_is_bright = form.bold_is_bright.is_active();
    config.drop_down_hide_on_focus_loss = form.drop_down_hide_on_focus_loss.is_active();
    config
}

/// Apply the General options of `form` to every open terminal as soon as
/// one of them changes, so a theme or a font can be tried before saving.
fn connect_preview(shared: &Rc<Shared>, form: &Rc<Form>) {
    let refresh = {
        let shared = shared.clone();
        let form = Rc::downgrade(form);
        Rc::new(move || {
            let Some(form) = form.upgrade() else { return };
            let config = read_general(&form, shared.config());
            shared.preview_with(&config, &form.theme.edited_theme(&config.theme));
        })
    };
    let r = refresh.clone();
    form.theme.connect_changed(move || r());
    let r = refresh.clone();
    form.font.connect_font_desc_notify(move |_| r());
    let r = refresh.clone();
    form.cursor_shape.connect_selected_notify(move |_| r());
    let r = refresh.clone();
    form.scrollback.connect_value_changed(move |_| r());
    let r = refresh.clone();
    form.scrollbar_width.connect_value_changed(move |_| r());
    for check in [&form.cursor_blink, &form.audible_bell, &form.bold_is_bright] {
        let r = refresh.clone();
        check.connect_toggled(move |_| r());
    }
}

/// Ask for a key combination in a small modal window and write it into
/// `entry` in GTK accelerator syntax. Escape cancels (so Escape itself
/// cannot be bound), as in the hotkey editor of the Lister.
fn grab_key(button: &gtk::Button, entry: &gtk::Entry) {
    let Some(parent) = button.root().and_downcast::<gtk::Window>() else { return };
    let shell = opusdm_ui::DialogShell::new(&parent, "Press a key combination").size(340, 120).resizable(false);
    shell.content().append(&gtk::Label::new(Some("Press the key combination now.\nLetters and digits need Ctrl, Alt or Super.\nEscape cancels.")));
    shell.close_button("Cancel");
    let window = shell.window().clone();

    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let entry = entry.clone();
        let window = window.clone();
        controller.connect_key_pressed(move |_, key, _, state| {
            if key == gdk::Key::Escape {
                window.close();
                return glib::Propagation::Stop;
            }
            let Some(accel) = grabbed_accel(key, state) else { return glib::Propagation::Stop };
            entry.set_text(&accel);
            window.close();
            glib::Propagation::Stop
        });
    }
    window.add_controller(controller);
    shell.present();
}

/// The accelerator text for a key press. `None` for a modifier-only press
/// and for a printable key without Ctrl, Alt or Super, which would steal
/// that character from the shell. Lock keys (Caps Lock, Num Lock) are
/// dropped from the modifiers.
fn grabbed_accel(key: gdk::Key, state: gdk::ModifierType) -> Option<String> {
    let mods = state & gtk::accelerator_get_default_mod_mask();
    if !gtk::accelerator_valid(key, mods) { return None; }
    let chord = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK;
    let printable = key.to_unicode().is_some_and(|c| !c.is_control());
    if printable && !mods.intersects(chord) { return None; }
    Some(gtk::accelerator_name(key.to_lower(), mods).to_string())
}

/// Create the user themes folder if needed and open it in a Lister. Without
/// a running hub (outside an OpusDM session) the system's default folder
/// application opens it instead.
fn open_themes_folder(button: &gtk::Button) {
    let dir = user_themes_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        opusdm_ipc::err_log!("opusdm-terminal", "cannot create {}: {e}", dir.display());
        return;
    }
    let Err(e) = open_in_lister(&dir) else { return };
    opusdm_ipc::err_log!("opusdm-terminal", "cannot reach the hub to open a Lister: {e}; using the default application");
    let window = button.root().and_downcast::<gtk::Window>();
    gtk::FileLauncher::new(Some(&gio::File::for_path(&dir))).launch(window.as_ref(), None::<&gio::Cancellable>, |result| {
        if let Err(e) = result {
            opusdm_ipc::err_log!("opusdm-terminal", "cannot open the themes folder: {e}");
        }
    });
}

/// Ask the running hub to open a Lister on `dir`.
fn open_in_lister(dir: &Path) -> std::io::Result<()> {
    let msg = opusdm_ipc::ToHub::SpawnLister { start_path: Some(dir.to_path_buf()) };
    opusdm_ipc::sockpath::send_oneshot(&opusdm_ipc::sockpath::hub_sock_path(), &[msg])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A draft with the given fields.
    fn draft(name: &str, kind: u32, command: &str, arguments: &str) -> AgentDraft {
        AgentDraft { name: name.into(), kind, command: command.into(), arguments: arguments.into() }
    }

    #[test]
    fn the_page_shows_every_profile_and_the_one_in_use() {
        let config = AgentConfig { selected: "Pi".into(), ..Default::default() };
        let (drafts, selected) = agent_drafts(&config);
        assert_eq!(drafts, vec![draft("Claude Code", 0, "npx", "-y @agentclientprotocol/claude-agent-acp@latest"), draft("Pi", 1, "npx", "-y pi-acp")]);
        assert_eq!(selected, 1);
    }

    #[test]
    fn the_page_round_trips_the_config() {
        let mine = AgentProfile { name: "Mine".into(), kind: AgentServer::Custom, command: "my-agent".into(), arguments: vec!["--acp".into(), "-v".into()] };
        for config in [AgentConfig::default(), AgentConfig { selected: "Pi".into(), ..Default::default() }, AgentConfig::single(mine)] {
            let (drafts, selected) = agent_drafts(&config);
            assert_eq!(agent_config_from_drafts(&drafts, selected), config);
        }
    }

    #[test]
    fn every_field_of_a_default_profile_can_be_edited() {
        let (mut drafts, _) = agent_drafts(&AgentConfig::default());
        drafts[0] = draft(" My Claude ", 0, " /opt/node/bin/npx ", "  -y   pkg@latest	--x ");
        let config = agent_config_from_drafts(&drafts, 0);
        assert_eq!(config.selected, "My Claude");
        assert_eq!(config.kind(), AgentServer::ClaudeCode);
        assert_eq!(config.resolved(), ("/opt/node/bin/npx".to_string(), vec!["-y".to_string(), "pkg@latest".to_string(), "--x".to_string()]));
    }

    #[test]
    fn added_profiles_get_free_names_and_kind_other() {
        let (mut drafts, _) = agent_drafts(&AgentConfig::default());
        let first = new_agent_draft(&drafts);
        assert_eq!(first, draft("New agent", 2, "", ""));
        drafts.push(first);
        assert_eq!(new_agent_draft(&drafts).name, "New agent (2)");
        let config = agent_config_from_drafts(&drafts, 2);
        assert_eq!((config.selected.as_str(), config.kind()), ("New agent", AgentServer::Custom));
        assert!(config.resolved().0.is_empty(), "the client rejects it later");
    }

    #[test]
    fn duplicate_and_blank_names_are_fixed_and_the_selection_follows_the_index() {
        let drafts = [draft("a", 2, "1", ""), draft(" a ", 2, "2", ""), draft("", 9, "3", "")];
        let config = agent_config_from_drafts(&drafts, 1);
        let names: Vec<&str> = config.profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["a", "a (2)", "Agent"]);
        assert_eq!(config.selected, "a (2)");
        assert_eq!(config.resolved().0, "2");
        assert_eq!(config.profiles[2].kind, AgentServer::Custom, "an unknown kind index gives Custom");
        assert_eq!(agent_config_from_drafts(&drafts, 99).selected, "a", "an index out of range selects the first");
    }

    #[test]
    fn removing_every_profile_gives_the_defaults() {
        assert_eq!(agent_config_from_drafts(&[], 0).profiles, crate::agent::config::default_profiles());
    }

    #[test]
    fn saving_the_form_keeps_the_dragged_sidebar_width_and_the_saved_choices() {
        let current = AgentConfig { sidebar_width: 640, model: Some("opus".into()), effort: Some("high".into()), ..Default::default() };
        let (drafts, _) = agent_drafts(&current);
        let saved = _keep_sidebar_values(&current, agent_config_from_drafts(&drafts, 1));
        assert_eq!(saved.sidebar_width, 640);
        assert_eq!(saved.kind(), AgentServer::Pi);
        assert_eq!((saved.model.as_deref(), saved.effort.as_deref()), (Some("opus"), Some("high")));
    }

    #[test]
    fn only_a_blank_command_warns() {
        assert_eq!(agent_command_warning(""), Some(AGENT_EMPTY_COMMAND_WARNING));
        assert_eq!(agent_command_warning("   "), Some(AGENT_EMPTY_COMMAND_WARNING));
        assert_eq!(agent_command_warning("my-agent"), None);
    }

    /// The button labelled `label` under `root`.
    fn _find_button(root: &gtk::Widget, label: &str) -> gtk::Button {
        let mut stack = vec![root.clone()];
        while let Some(widget) = stack.pop() {
            if let Some(button) = widget.downcast_ref::<gtk::Button>().filter(|b| b.label().as_deref() == Some(label)) { return button.clone(); }
            let mut child = widget.first_child();
            while let Some(c) = child {
                child = c.next_sibling();
                stack.push(c);
            }
        }
        panic!("no {label} button on the page");
    }

    /// The names the Agent dropdown lists.
    fn _listed(editor: &AgentEditor) -> Vec<String> {
        (0..editor.names.n_items()).filter_map(|i| editor.names.string(i)).map(|s| s.to_string()).collect()
    }

    /// The Agent page through its real widgets and signals: every field of
    /// a default profile is editable, Add, rename, Type, switching profile
    /// and Remove (never the last one) all reach the saved config. Skipped,
    /// and said so on stderr, without a display.
    #[test]
    fn the_agent_page_edits_adds_and_removes_profiles() {
        use std::io::Write;
        let ran = crate::gtk_test::run(|| {
            let widgets = build_agent_page(&AgentConfig::default());
            let editor = widgets.editor.clone();
            let page: gtk::Widget = widgets.page.clone().upcast();
            let (add, remove) = (_find_button(&page, "Add"), _find_button(&page, "Remove"));
            for entry in [&editor.name, &editor.command, &editor.arguments] {
                assert!(entry.is_sensitive() && entry.is_editable(), "a default profile is editable");
            }
            assert!(editor.kind.is_sensitive() && remove.is_sensitive());
            assert_eq!(editor.command.text(), "npx");

            editor.command.set_text("/opt/node/bin/npx");
            assert_eq!(editor.config().resolved().0, "/opt/node/bin/npx");

            add.emit_clicked();
            assert_eq!(_listed(&editor), ["Claude Code", "Pi", "New agent"]);
            assert_eq!(editor.profile.selected(), 2);
            assert_eq!((editor.name.text().as_str(), editor.kind.selected(), editor.command.text().as_str()), ("New agent", 2, ""));
            assert!(editor.warning.is_visible(), "a blank command warns");

            editor.name.set_text("Mine");
            editor.command.set_text("my-agent");
            editor.arguments.set_text("--acp  -v");
            editor.kind.set_selected(0);
            assert_eq!(_listed(&editor), ["Claude Code", "Pi", "Mine"]);
            assert_eq!(editor.profile.selected(), 2, "a rename keeps the profile selected");
            assert!(!editor.warning.is_visible());
            let config = editor.config();
            assert_eq!((config.selected.as_str(), config.kind()), ("Mine", AgentServer::ClaudeCode));
            assert_eq!(config.resolved(), ("my-agent".to_string(), vec!["--acp".to_string(), "-v".to_string()]));

            editor.profile.set_selected(1);
            assert_eq!((editor.name.text().as_str(), editor.command.text().as_str(), editor.arguments.text().as_str()), ("Pi", "npx", "-y pi-acp"));
            editor.profile.set_selected(2);
            assert_eq!((editor.name.text().as_str(), editor.arguments.text().as_str()), ("Mine", "--acp  -v"), "switching back shows the edits");

            remove.emit_clicked();
            assert_eq!(_listed(&editor), ["Claude Code", "Pi"]);
            assert_eq!((editor.profile.selected(), editor.name.text().as_str()), (1, "Pi"));
            remove.emit_clicked();
            assert_eq!(_listed(&editor), ["Claude Code"]);
            assert!(!remove.is_sensitive(), "the last profile cannot be removed");
            remove.emit_clicked();
            assert_eq!(_listed(&editor), ["Claude Code"]);

            let config = editor.config();
            assert_eq!(config.profiles.len(), 1);
            assert_eq!((config.selected.as_str(), config.kind(), config.resolved().0.as_str()), ("Claude Code", AgentServer::ClaudeCode, "/opt/node/bin/npx"));
            drop(widgets);
            editor.name.set_text("Still wired");
            assert_eq!(editor.config().selected, "Still wired", "the handlers outlive the AgentWidgets value");
        });
        if !ran { let _ = writeln!(std::io::stderr(), "SKIPPED: no display, the_agent_page_edits_adds_and_removes_profiles did not run"); }
    }

    /// The focus loss option of the General page through the real form: the
    /// check button shows the config value and is read back. Skipped, and
    /// said so on stderr, without a display.
    #[test]
    fn the_general_page_round_trips_the_drop_down_option() {
        use std::io::Write;
        let ran = crate::gtk_test::run(|| {
            let app = gtk::Application::builder().flags(gio::ApplicationFlags::NON_UNIQUE).build();
            let shared = Shared::new(&app);
            for value in [false, true] {
                let config = TerminalConfig { drop_down_hide_on_focus_loss: value, ..Default::default() };
                let form = build_form(&shared, &config, &gtk::Box::new(gtk::Orientation::Vertical, 0));
                assert_eq!(form.drop_down_hide_on_focus_loss.label().as_deref(), Some("Hide the drop-down terminal when it loses the focus"));
                let start = TerminalConfig { drop_down_hide_on_focus_loss: !value, ..Default::default() };
                assert_eq!(read_general(&form, start).drop_down_hide_on_focus_loss, value);
            }
        });
        if !ran { let _ = writeln!(std::io::stderr(), "SKIPPED: no display, the_general_page_round_trips_the_drop_down_option did not run"); }
    }

    #[test]
    fn the_kind_labels_and_kinds_line_up() {
        assert_eq!(AGENT_KIND_LABELS.len(), AGENT_KINDS.len());
        assert_eq!(AGENT_KINDS[AGENT_KINDS.len() - 1], AgentServer::Custom);
    }
}
