//! State shared by every window of one `opusdm-terminal` process: the
//! config, the loaded themes and the order in which terminals got the focus.

use crate::agent::config::{SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH};
use crate::agent::exec::Bridge;
use crate::agent::options::OptionKind;
use crate::config::{self, TerminalConfig};
use crate::theme::{self, TerminalTheme};
use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Process-wide terminal state.
pub struct Shared {
    /// The application owning every terminal window.
    pub app: gtk::Application,
    config: RefCell<TerminalConfig>,
    themes: RefCell<Vec<TerminalTheme>>,
    /// Terminals by most recent focus, newest first.
    focus_history: RefCell<Vec<glib::WeakRef<vte4::Terminal>>>,
    /// The agent bridge (and its done socket), created on first use so a
    /// process that never runs an agent command creates no socket.
    bridge: RefCell<Option<Rc<Bridge>>>,
    /// Display-wide style of the pane scrollbars, reloaded when the
    /// scrollbar width changes (Preferences preview or Save).
    scrollbar_css: gtk::CssProvider,
}

impl Shared {
    /// Load the config and the themes for `app`.
    pub fn new(app: &gtk::Application) -> Rc<Self> {
        let shared = Rc::new(Self {
            app: app.clone(),
            config: RefCell::new(config::load()),
            themes: RefCell::new(theme::all_themes()),
            focus_history: RefCell::new(Vec::new()),
            bridge: RefCell::new(None),
            scrollbar_css: gtk::CssProvider::new(),
        });
        shared.install_scrollbar_css();
        // `Shared` is kept alive by closures until the process ends, so the
        // bridge is closed here (its socket file removed) and not by a drop.
        let weak = Rc::downgrade(&shared);
        app.connect_shutdown(move |_| match weak.upgrade() {
            Some(shared) => shared.close_bridge(),
            None => opusdm_ipc::err_log!("opusdm-terminal", "shutdown: the terminal state is already gone, no bridge to close"),
        });
        shared
    }

    /// Add the scrollbar style to the default display, above the app CSS,
    /// and load the width of the current config.
    fn install_scrollbar_css(&self) {
        let Some(display) = gtk::gdk::Display::default() else {
            opusdm_ipc::err_log!("opusdm-terminal", "no default display: the scrollbar width option is not applied");
            return;
        };
        gtk::style_context_add_provider_for_display(&display, &self.scrollbar_css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
        self.apply_scrollbar_width(self.config.borrow().scrollbar_width);
    }

    /// Give every pane scrollbar a slider `width` pixels wide.
    fn apply_scrollbar_width(&self, width: u32) {
        self.scrollbar_css.load_from_data(&crate::pane::scrollbar_css(width));
    }

    /// A copy of the current config.
    pub fn config(&self) -> TerminalConfig {
        self.config.borrow().clone()
    }

    /// Store `config` without saving it: a test never writes the user's file.
    #[cfg(test)]
    pub fn set_config(&self, config: TerminalConfig) {
        *self.config.borrow_mut() = config;
    }

    /// Every theme available, presets first.
    pub fn themes(&self) -> Vec<TerminalTheme> {
        self.themes.borrow().clone()
    }

    /// The theme the config selects (or the default one).
    pub fn theme(&self) -> TerminalTheme {
        theme::find(&self.themes.borrow(), &self.config.borrow().theme).clone()
    }

    /// Re-read the user themes from disk.
    pub fn reload_themes(&self) {
        *self.themes.borrow_mut() = theme::all_themes();
    }

    /// Save `config`, store it and apply it to every open terminal. When the
    /// save fails nothing changes and the error message is returned.
    pub fn update_config(&self, config: TerminalConfig) -> Result<(), String> {
        config::save(&config)?;
        *self.config.borrow_mut() = config;
        self.reload_themes();
        self.preview(&self.config());
        Ok(())
    }

    /// Remember `width` as the agent sidebar width (clamped to the allowed
    /// range) and save it to `terminal.json`. Lighter than `update_config`:
    /// the themes are not reloaded and no terminal is touched. Only the
    /// width is written: the file is read again first (`config::save_sidebar_width`),
    /// so options saved by another terminal process are not overwritten by
    /// this process's older copy, and an unreadable file is left alone. The
    /// width is kept for the rest of the run even when the save fails (the
    /// failure is logged by `config::save_sidebar_width`, once), so a drag is never
    /// undone by a full disk.
    pub fn set_agent_sidebar_width(&self, width: i32) -> Result<(), String> {
        let mut config = self.config();
        config.agent.sidebar_width = width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
        *self.config.borrow_mut() = config.clone();
        config::save_sidebar_width(config.agent.sidebar_width, &config)
    }

    /// Remember `value` as the saved choice of `kind` (the model or the
    /// effort picked in the agent sidebar) and save it to `terminal.json`,
    /// like `set_agent_sidebar_width`: only that field is written (the file
    /// is read again first, so the width and the options saved by another
    /// terminal process stay), an unreadable file is left alone, and the
    /// choice is kept for the rest of the run even when the save fails
    /// (logged by `config::save_agent_choice`).
    pub fn set_agent_choice(&self, kind: OptionKind, value: &str) -> Result<(), String> {
        let mut config = self.config();
        config.agent.set_choice(kind, value);
        *self.config.borrow_mut() = config.clone();
        config::save_agent_choice(kind, value, &config)
    }

    /// Apply `config` to every open terminal without storing it, for the
    /// live preview of the Preferences dialog. `preview(&self.config())`
    /// puts the saved options back.
    pub fn preview(&self, config: &TerminalConfig) {
        let theme = theme::find(&self.themes.borrow(), &config.theme).clone();
        self.preview_with(config, &theme);
    }

    /// Apply `config` with the colours of `theme` (which may be an unsaved
    /// edit) to every open terminal.
    pub fn preview_with(&self, config: &TerminalConfig, theme: &TerminalTheme) {
        self.apply_scrollbar_width(config.scrollbar_width);
        for term in self.all_terminals() {
            crate::pane::apply_config(&term, config, theme);
        }
    }

    /// Every terminal in every window of the application.
    pub fn all_terminals(&self) -> Vec<vte4::Terminal> {
        self.app
            .windows()
            .iter()
            .flat_map(|w| crate::layout::terminals_in(w.upcast_ref()))
            .collect()
    }

    /// Record that `term` just got the keyboard focus.
    pub fn remember_focus(&self, term: &vte4::Terminal) {
        let mut history = self.focus_history.borrow_mut();
        history.retain(|w| w.upgrade().is_some_and(|t| &t != term));
        history.insert(0, term.downgrade());
    }

    /// Every live terminal, newest focus first.
    pub fn focus_history(&self) -> Vec<vte4::Terminal> {
        self.focus_history.borrow().iter().filter_map(glib::WeakRef::upgrade).collect()
    }

    /// The terminal inside `ancestor` that had the focus most recently.
    pub fn last_focused_in(&self, ancestor: &gtk::Widget) -> Option<vte4::Terminal> {
        self.focus_history
            .borrow()
            .iter()
            .filter_map(glib::WeakRef::upgrade)
            .find(|t| t.is_ancestor(ancestor))
    }

    /// Close the agent bridge, if one was created: its socket file is removed.
    pub fn close_bridge(&self) {
        let Some(bridge) = self.bridge.borrow_mut().take() else { return };
        bridge.close();
    }

    /// The agent bridge of the process, created (and its socket bound) on
    /// the first call. A failure is logged and returned, and the next call
    /// tries again.
    pub fn bridge(self: &Rc<Self>) -> Result<Rc<Bridge>, String> {
        if let Some(bridge) = self.bridge.borrow().as_ref() { return Ok(bridge.clone()); }
        let bridge = Rc::new(Bridge::new().inspect_err(|e| {
            opusdm_ipc::err_log!("opusdm-terminal", "agent: cannot start the terminal bridge: {e}");
        })?);
        *self.bridge.borrow_mut() = Some(bridge.clone());
        Ok(bridge)
    }
}
