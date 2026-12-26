//! The options of `opusdm-terminal` that outlive one run, kept in
//! `~/.config/opusdm/terminal.json`: theme, font, scrollback, cursor and the
//! hotkeys of the terminal actions.

use crate::actions::Action;
use crate::agent::config::{clean_choice, AgentConfig, SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH};
use crate::agent::options::OptionKind;
use opusdm_ipc::settings::{config_dir, load_json, save_json};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Scrollback kept by a new terminal unless the user picks another value.
pub const DEFAULT_SCROLLBACK_LINES: u32 = 2000;

/// Largest finite scrollback accepted (0 already means unlimited).
pub const MAX_SCROLLBACK_LINES: u32 = 1_000_000;

/// Width in pixels of the scrollbar slider unless the user picks another value.
pub const DEFAULT_SCROLLBAR_WIDTH: u32 = 4;

/// Smallest and largest scrollbar slider width accepted, in pixels.
pub const SCROLLBAR_WIDTH_RANGE: (u32, u32) = (2, 20);

/// Font used when the config does not name one.
pub const DEFAULT_FONT: &str = "Monospace 11";

/// Shape of the text cursor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorShape {
    #[default]
    Block,
    IBeam,
    Underline,
}

impl CursorShape {
    /// Every shape, in the order the Preferences dialog lists them.
    pub const ALL: [CursorShape; 3] = [CursorShape::Block, CursorShape::IBeam, CursorShape::Underline];

    /// Label shown in the Preferences dialog.
    pub fn label(self) -> &'static str {
        match self {
            CursorShape::Block => "Block",
            CursorShape::IBeam => "I-Beam",
            CursorShape::Underline => "Underline",
        }
    }
}

/// Persistent options of the terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    /// Name of the colour theme (a built-in preset or a user theme file).
    pub theme: String,
    /// Pango font description, e.g. `"Monospace 11"`.
    pub font: String,
    /// Lines of scrollback per terminal; 0 means unlimited.
    pub scrollback_lines: u32,
    /// Width in pixels of the scrollbar slider next to each terminal.
    pub scrollbar_width: u32,
    /// Shape of the text cursor.
    pub cursor_shape: CursorShape,
    /// Whether the cursor blinks.
    pub cursor_blink: bool,
    /// Whether the bell makes a sound.
    pub audible_bell: bool,
    /// Whether bold text uses the bright palette colours.
    pub bold_is_bright: bool,
    /// Whether the drop-down terminal hides when it loses the focus.
    pub drop_down_hide_on_focus_loss: bool,
    /// Accelerator (GTK syntax, e.g. `<Ctrl><Shift>o`) per action id. A
    /// missing entry falls back to the default; an empty string disables it.
    pub hotkeys: BTreeMap<String, String>,
    /// The AI agent sidebar: which ACP server to start.
    pub agent: AgentConfig,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            theme: crate::theme::DEFAULT_THEME.to_string(),
            font: DEFAULT_FONT.to_string(),
            scrollback_lines: DEFAULT_SCROLLBACK_LINES,
            scrollbar_width: DEFAULT_SCROLLBAR_WIDTH,
            cursor_shape: CursorShape::default(),
            cursor_blink: true,
            audible_bell: false,
            bold_is_bright: true,
            drop_down_hide_on_focus_loss: true,
            hotkeys: BTreeMap::new(),
            agent: AgentConfig::default(),
        }
    }
}

impl TerminalConfig {
    /// The config with every value inside its allowed range.
    fn sanitized(mut self) -> Self {
        self.scrollback_lines = self.scrollback_lines.min(MAX_SCROLLBACK_LINES);
        self.scrollbar_width = self.scrollbar_width.clamp(SCROLLBAR_WIDTH_RANGE.0, SCROLLBAR_WIDTH_RANGE.1);
        self.agent.sidebar_width = self.agent.sidebar_width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
        self.agent.model = clean_choice(self.agent.model.take());
        self.agent.effort = clean_choice(self.agent.effort.take());
        self.agent = self.agent.normalized();
        if self.font.trim().is_empty() {
            self.font = DEFAULT_FONT.to_string();
        }
        self
    }

    /// The accelerator bound to `action`: the user's entry when present
    /// (possibly empty, meaning "no hotkey"), otherwise the default.
    pub fn hotkey(&self, action: Action) -> String {
        match self.hotkeys.get(action.id()) {
            Some(accel) => accel.trim().to_string(),
            None => action.default_hotkey().to_string(),
        }
    }
}

/// The value VTE expects for a scrollback of `lines`: VTE takes -1 for an
/// unlimited buffer, while the config uses 0.
pub fn vte_scrollback(lines: u32) -> i64 {
    if lines == 0 { -1 } else { i64::from(lines) }
}

/// Path to `terminal.json` under the OpusDM config directory.
fn config_path() -> PathBuf {
    config_dir().join("terminal.json")
}

/// Load the config; a missing or malformed file gives the defaults.
pub fn load() -> TerminalConfig {
    load_from(&config_path())
}

/// Save the config. A failure is logged and returned as a message that
/// names the file, for the user to read.
pub fn save(config: &TerminalConfig) -> Result<(), String> {
    let result = save_to(&config_path(), config);
    if let Err(e) = &result {
        opusdm_ipc::err_log!("opusdm-terminal", "{e}");
    }
    result
}

/// Store `width` as `agent.sidebar_width` in the file at `path`, changing
/// nothing else: the file is read again, because another `opusdm-terminal`
/// process may have saved other options since this one started. A file
/// that exists but cannot be read or parsed is left alone (never replaced
/// by defaults) and an error is returned. A missing file is written from
/// `fallback` (the config of this process) with the width. `width` is
/// clamped to the allowed range.
pub(crate) fn save_sidebar_width_to(path: &Path, width: i32, fallback: &TerminalConfig) -> Result<(), String> {
    _update_file(path, fallback, "the sidebar width", |config| config.agent.sidebar_width = width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH))
}

/// Store `value` as the saved choice of `kind` (`agent.model` or
/// `agent.effort`) in the file at `path`, changing nothing else, exactly
/// like [`save_sidebar_width_to`]: the file is read again, an unreadable one
/// is left alone (error returned), a missing one is written from `fallback`.
pub(crate) fn save_agent_choice_to(path: &Path, kind: OptionKind, value: &str, fallback: &TerminalConfig) -> Result<(), String> {
    _update_file(path, fallback, "the agent choice", |config| config.agent.set_choice(kind, value))
}

/// Read the config at `path` again (or take `fallback` when there is no
/// file), apply `change` and save it. A file that exists but cannot be read
/// or parsed is never replaced: the error names `what` and the file.
fn _update_file(path: &Path, fallback: &TerminalConfig, what: &str, change: impl FnOnce(&mut TerminalConfig)) -> Result<(), String> {
    let mut config = if path.exists() {
        opusdm_ipc::settings::read_json::<TerminalConfig>(path, "opusdm-terminal", "terminal options")
            .ok_or_else(|| format!("Cannot save {what}: {} cannot be read, it is left as it is", path.display()))?
    } else {
        fallback.clone()
    };
    change(&mut config);
    save_to(path, &config)
}

/// Store the sidebar width in `terminal.json`, see [`save_sidebar_width_to`].
/// A failure is logged here (once, with the width) and returned.
pub fn save_sidebar_width(width: i32, fallback: &TerminalConfig) -> Result<(), String> {
    let result = save_sidebar_width_to(&config_path(), width, fallback);
    if let Err(e) = &result {
        opusdm_ipc::err_log!("opusdm-terminal", "the new sidebar width {width} was not saved, it stays for this run: {e}");
    }
    result
}

/// Store the saved choice of `kind` in `terminal.json`, see
/// [`save_agent_choice_to`]. A failure is logged here and returned.
pub fn save_agent_choice(kind: OptionKind, value: &str, fallback: &TerminalConfig) -> Result<(), String> {
    let result = save_agent_choice_to(&config_path(), kind, value, fallback);
    if let Err(e) = &result {
        opusdm_ipc::err_log!("opusdm-terminal", "the {} choice {value:?} was not saved, it stays for this run: {e}", kind.label());
    }
    result
}

/// Load the config from `path`.
pub(crate) fn load_from(path: &Path) -> TerminalConfig {
    load_json::<TerminalConfig>(path, "opusdm-terminal", "terminal options").sanitized()
}

/// Save the config to `path`; the error names the file.
pub(crate) fn save_to(path: &Path, config: &TerminalConfig) -> Result<(), String> {
    save_json(path, &config.clone().sanitized()).map_err(|e| format!("Cannot save the options to {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let config = load_from(&dir.path().join("terminal.json"));
        assert_eq!(config, TerminalConfig::default());
        assert_eq!(config.scrollback_lines, 2000);
    }

    #[test]
    fn the_config_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        let mut config = TerminalConfig { theme: "Dracula".into(), font: "Hack 13".into(), scrollback_lines: 0, ..Default::default() };
        config.hotkeys.insert("split-vertical".into(), "<Alt>v".into());
        save_to(&path, &config).unwrap();
        assert_eq!(load_from(&path), config);
    }

    #[test]
    fn an_old_file_hides_the_drop_down_on_focus_loss() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        std::fs::write(&path, "{}").unwrap();
        assert!(load_from(&path).drop_down_hide_on_focus_loss);
    }

    #[test]
    fn the_drop_down_option_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        let config = TerminalConfig { drop_down_hide_on_focus_loss: false, ..Default::default() };
        save_to(&path, &config).unwrap();
        assert!(!load_from(&path).drop_down_hide_on_focus_loss);
    }

    #[test]
    fn a_failed_save_is_reported_with_the_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, "x").unwrap();
        let path = blocker.join("terminal.json");
        let message = save_to(&path, &TerminalConfig::default()).unwrap_err();
        assert!(message.contains(&path.display().to_string()), "{message}");
    }

    #[test]
    fn a_huge_scrollback_is_clamped_and_an_empty_font_restored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        std::fs::write(&path, r#"{"scrollback_lines": 4000000000, "font": " "}"#).unwrap();
        let config = load_from(&path);
        assert_eq!(config.scrollback_lines, MAX_SCROLLBACK_LINES);
        assert_eq!(config.font, DEFAULT_FONT);
    }

    #[test]
    fn the_scrollbar_width_defaults_and_is_clamped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        std::fs::write(&path, r#"{"theme": "Dracula"}"#).unwrap();
        assert_eq!(load_from(&path).scrollbar_width, DEFAULT_SCROLLBAR_WIDTH);
        std::fs::write(&path, r#"{"scrollbar_width": 500}"#).unwrap();
        assert_eq!(load_from(&path).scrollbar_width, SCROLLBAR_WIDTH_RANGE.1);
        std::fs::write(&path, r#"{"scrollbar_width": 0}"#).unwrap();
        assert_eq!(load_from(&path).scrollbar_width, SCROLLBAR_WIDTH_RANGE.0);
    }

    #[test]
    fn zero_scrollback_means_unlimited_for_vte() {
        assert_eq!(vte_scrollback(0), -1);
        assert_eq!(vte_scrollback(2000), 2000);
    }

    #[test]
    fn hotkeys_fall_back_to_the_defaults_and_can_be_disabled() {
        let mut config = TerminalConfig::default();
        assert_eq!(config.hotkey(Action::SplitVertical), Action::SplitVertical.default_hotkey());
        config.hotkeys.insert(Action::SplitVertical.id().into(), String::new());
        assert_eq!(config.hotkey(Action::SplitVertical), "");
    }

    #[test]
    fn saving_the_sidebar_width_keeps_what_another_process_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        let a = TerminalConfig { theme: "Dracula".into(), font: "Hack 10".into(), ..Default::default() };
        save_to(&path, &a).unwrap();
        let mut b = TerminalConfig { theme: "Nord".into(), font: "Fira 14".into(), scrollback_lines: 77, ..Default::default() };
        b.hotkeys.insert("split-vertical".into(), "<Alt>v".into());
        save_to(&path, &b).unwrap();
        save_sidebar_width_to(&path, 555, &a).unwrap();
        let mut expected = b.clone();
        expected.agent.sidebar_width = 555;
        assert_eq!(load_from(&path), expected);
    }

    #[test]
    fn saving_the_sidebar_width_clamps_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        save_to(&path, &TerminalConfig::default()).unwrap();
        save_sidebar_width_to(&path, 99999, &TerminalConfig::default()).unwrap();
        assert_eq!(load_from(&path).agent.sidebar_width, SIDEBAR_MAX_WIDTH);
    }

    #[test]
    fn saving_the_sidebar_width_without_a_file_writes_the_fallback_with_the_width() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("terminal.json");
        let fallback = TerminalConfig { theme: "Dracula".into(), ..Default::default() };
        save_sidebar_width_to(&path, 450, &fallback).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.theme, "Dracula");
        assert_eq!(loaded.agent.sidebar_width, 450);
    }

    #[test]
    fn saving_a_choice_changes_only_that_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        let stale = TerminalConfig { theme: "Dracula".into(), ..Default::default() };
        let mut other = TerminalConfig { theme: "Nord".into(), font: "Fira 14".into(), scrollback_lines: 77, ..Default::default() };
        other.hotkeys.insert("split-vertical".into(), "<Alt>v".into());
        other.agent.sidebar_width = 640;
        other.agent.effort = Some("low".into());
        save_to(&path, &other).unwrap();
        save_agent_choice_to(&path, OptionKind::Model, "opus", &stale).unwrap();
        let mut expected = other.clone();
        expected.agent.model = Some("opus".into());
        assert_eq!(load_from(&path), expected);
        save_agent_choice_to(&path, OptionKind::Effort, "max", &stale).unwrap();
        expected.agent.effort = Some("max".into());
        assert_eq!(load_from(&path), expected);
    }

    #[test]
    fn the_width_save_and_the_choice_save_do_not_overwrite_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        // Two processes with old copies of the config, saving in turn.
        let a = TerminalConfig::default();
        let b = TerminalConfig::default();
        save_to(&path, &a).unwrap();
        save_agent_choice_to(&path, OptionKind::Model, "sonnet", &a).unwrap();
        save_sidebar_width_to(&path, 512, &b).unwrap();
        save_agent_choice_to(&path, OptionKind::Effort, "high", &a).unwrap();
        save_sidebar_width_to(&path, 300, &b).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.agent.sidebar_width, 300);
        assert_eq!((loaded.agent.model.as_deref(), loaded.agent.effort.as_deref()), (Some("sonnet"), Some("high")));
    }

    #[test]
    fn saving_a_choice_never_replaces_an_unparseable_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        std::fs::write(&path, "{ not json").unwrap();
        let message = save_agent_choice_to(&path, OptionKind::Model, "opus", &TerminalConfig::default()).unwrap_err();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn a_blank_saved_choice_is_sanitised_away() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        let mut config = TerminalConfig::default();
        config.agent.model = Some("  ".into());
        config.agent.effort = Some(String::new());
        save_to(&path, &config).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("model") && !text.contains("effort"), "{text}");
    }

    #[test]
    fn saving_the_sidebar_width_never_replaces_an_unparseable_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        std::fs::write(&path, "{ not json").unwrap();
        let message = save_sidebar_width_to(&path, 450, &TerminalConfig::default()).unwrap_err();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    }
}
