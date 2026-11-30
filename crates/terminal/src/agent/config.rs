//! Which ACP agent server the sidebar starts, kept in the `agent` section of
//! `terminal.json`.

use serde::{Deserialize, Serialize};

use super::options::OptionKind;

/// Program the presets run.
const PRESET_COMMAND: &str = "npx";

/// Arguments of the Claude Code preset.
pub const CLAUDE_CODE_ARGS: [&str; 2] = ["-y", "@agentclientprotocol/claude-agent-acp@latest"];

/// Arguments of the Pi preset.
pub const PI_ARGS: [&str; 2] = ["-y", "pi-acp"];

/// Log tag of this module.
const TAG: &str = "opusdm-terminal";

/// Width of the agent sidebar, in pixels, until the owner drags its edge.
pub const SIDEBAR_DEFAULT_WIDTH: i32 = 380;

/// Narrowest the sidebar can be, in pixels (stored and dragged widths, and
/// what a narrow window limits it to).
pub const SIDEBAR_MIN_WIDTH: i32 = 200;

/// Widest the sidebar can be, in pixels (stored and dragged widths).
pub const SIDEBAR_MAX_WIDTH: i32 = 1200;

/// Width, in pixels, that a window keeps for the terminals when it is too
/// narrow for the sidebar at its stored width.
pub const TERMINAL_MIN_WIDTH: i32 = 200;

/// The agent server the sidebar talks to. Written to `terminal.json` with
/// its canonical name (`ClaudeCode`, `Pi`, `Custom`); read back
/// tolerantly, see [`AgentServer::from_name`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentServer {
    /// Claude Code through its ACP adapter, run with `npx` (the default).
    #[default]
    ClaudeCode,
    /// The pi coding agent through `pi-acp`, run with `npx`.
    Pi,
    /// The command and arguments typed by the user.
    Custom,
}

impl AgentServer {
    /// The server named `name`: the canonical names and the hand-written
    /// aliases (`claude-code`, `pi`, `custom`), case-insensitive, with `-`
    /// and `_` ignored. `None` for anything else.
    pub fn from_name(name: &str) -> Option<Self> {
        let key: String = name.chars().filter(|c| *c != '-' && *c != '_').collect::<String>().to_lowercase();
        match key.as_str() {
            "claudecode" => Some(Self::ClaudeCode),
            "pi" => Some(Self::Pi),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

/// Reads the `server` field without ever failing: an unknown name or a
/// value that is not a string falls back to the default server and is
/// logged, so one bad field cannot reset the whole `terminal.json`.
fn _server_or_default<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<AgentServer, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let server = value.as_str().and_then(AgentServer::from_name);
    if let Some(server) = server { return Ok(server); }
    opusdm_ipc::err_log!(TAG, "terminal options: unknown agent server {value}, using {:?}", AgentServer::default());
    Ok(AgentServer::default())
}

/// Reads the `sidebar_width` field without ever failing: a value that is
/// not a whole number falls back to the default width and is logged, so one
/// bad field cannot reset the whole `terminal.json`. Whole numbers out of
/// range are kept here and clamped by `TerminalConfig::sanitized`.
fn _sidebar_width_or_default<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<i32, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if let Some(number) = value.as_i64() { return Ok(number.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32); }
    opusdm_ipc::err_log!(TAG, "terminal options: invalid agent sidebar width {value}, using {SIDEBAR_DEFAULT_WIDTH}");
    Ok(SIDEBAR_DEFAULT_WIDTH)
}

/// Reads the `model` and `effort` fields without ever failing: a string
/// that is blank becomes `None`, `null` is `None`, and any other type is
/// logged and read as `None`, so one bad field cannot reset the whole
/// `terminal.json`.
fn _choice_or_none<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(text) => Ok(clean_choice(Some(text))),
        other => {
            opusdm_ipc::err_log!(TAG, "terminal options: invalid agent model or effort {other}, ignored");
            Ok(None)
        }
    }
}

/// A saved choice as it is kept: `None` for a missing or blank value, the
/// value as it is otherwise (value ids are compared byte for byte).
pub fn clean_choice(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// The `agent` section of `terminal.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// Which server to start (tolerant read, see [`_server_or_default`]).
    #[serde(deserialize_with = "_server_or_default")]
    pub server: AgentServer,
    /// Program of the `Custom` server (ignored by the presets).
    pub command: String,
    /// Arguments of the `Custom` server (ignored by the presets).
    pub arguments: Vec<String>,
    /// Width of the sidebar in pixels, changed only by dragging its left
    /// edge (tolerant read, see [`_sidebar_width_or_default`]).
    #[serde(deserialize_with = "_sidebar_width_or_default")]
    pub sidebar_width: i32,
    /// The value id of the model the owner chose last in the sidebar,
    /// applied again when a session starts and the server offers it
    /// (tolerant read, see [`_choice_or_none`]; not written when `None`).
    #[serde(deserialize_with = "_choice_or_none", skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The value id of the effort (thinking level) the owner chose last,
    /// like `model`.
    #[serde(deserialize_with = "_choice_or_none", skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl Default for AgentConfig {
    /// The default server, no custom command, the default sidebar width.
    fn default() -> Self {
        Self { server: AgentServer::default(), command: String::new(), arguments: Vec::new(), sidebar_width: SIDEBAR_DEFAULT_WIDTH, model: None, effort: None }
    }
}

impl AgentConfig {
    /// The saved choice for an option of `kind`, if any.
    pub fn saved_choice(&self, kind: OptionKind) -> Option<&str> {
        match kind {
            OptionKind::Model => self.model.as_deref(),
            OptionKind::Effort => self.effort.as_deref(),
        }
    }

    /// Remember `value` as the choice for `kind` (a blank value forgets it).
    pub fn set_choice(&mut self, kind: OptionKind, value: &str) {
        let value = clean_choice(Some(value.to_string()));
        match kind {
            OptionKind::Model => self.model = value,
            OptionKind::Effort => self.effort = value,
        }
    }

    /// The program and arguments to spawn for the chosen server.
    pub fn resolved(&self) -> (String, Vec<String>) {
        match self.server {
            AgentServer::ClaudeCode => (PRESET_COMMAND.to_string(), CLAUDE_CODE_ARGS.map(String::from).to_vec()),
            AgentServer::Pi => (PRESET_COMMAND.to_string(), PI_ARGS.map(String::from).to_vec()),
            AgentServer::Custom => (self.command.clone(), self.arguments.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TerminalConfig;

    #[test]
    fn presets_resolve_to_npx_commands() {
        let claude = AgentConfig { server: AgentServer::ClaudeCode, ..Default::default() };
        assert_eq!(claude.resolved(), ("npx".to_string(), vec!["-y".to_string(), "@agentclientprotocol/claude-agent-acp@latest".to_string()]));
        let pi = AgentConfig { server: AgentServer::Pi, ..Default::default() };
        assert_eq!(pi.resolved(), ("npx".to_string(), vec!["-y".to_string(), "pi-acp".to_string()]));
    }

    #[test]
    fn custom_uses_the_fields() {
        let config = AgentConfig { server: AgentServer::Custom, command: "my-agent".into(), arguments: vec!["--acp".into()], ..Default::default() };
        assert_eq!(config.resolved(), ("my-agent".to_string(), vec!["--acp".to_string()]));
    }

    #[test]
    fn a_missing_agent_section_gives_the_default() {
        let config: TerminalConfig = serde_json::from_str(r#"{"theme": "Dracula"}"#).unwrap();
        assert_eq!(config.agent.server, AgentServer::ClaudeCode);
        assert_eq!(config.agent, AgentConfig::default());
    }

    #[test]
    fn an_unknown_server_falls_back_and_keeps_the_rest_of_the_config() {
        let json = r#"{"theme": "Dracula", "font": "Mono 13", "hotkeys": {"copy": "<Ctrl>c"}, "agent": {"server": "Gemini", "command": "g", "arguments": ["x"]}}"#;
        let config: TerminalConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.theme, "Dracula");
        assert_eq!(config.font, "Mono 13");
        assert_eq!(config.hotkeys.get("copy").map(String::as_str), Some("<Ctrl>c"));
        assert_eq!(config.agent, AgentConfig { server: AgentServer::ClaudeCode, command: "g".into(), arguments: vec!["x".into()], ..Default::default() });
    }

    #[test]
    fn a_server_that_is_not_a_string_falls_back() {
        let config: TerminalConfig = serde_json::from_str(r#"{"theme": "Dracula", "agent": {"server": 3}}"#).unwrap();
        assert_eq!(config.theme, "Dracula");
        assert_eq!(config.agent.server, AgentServer::ClaudeCode);
    }

    #[test]
    fn server_aliases_are_accepted_and_canonical_names_written() {
        for (text, server) in [
            ("ClaudeCode", AgentServer::ClaudeCode),
            ("claude-code", AgentServer::ClaudeCode),
            ("Claude-Code", AgentServer::ClaudeCode),
            ("claudecode", AgentServer::ClaudeCode),
            ("Pi", AgentServer::Pi),
            ("PI", AgentServer::Pi),
            ("pi", AgentServer::Pi),
            ("Custom", AgentServer::Custom),
            ("custom", AgentServer::Custom),
        ] {
            let config: AgentConfig = serde_json::from_str(&format!(r#"{{"server": "{text}"}}"#)).unwrap();
            assert_eq!(config.server, server, "{text}");
        }
        let json = serde_json::to_string(&AgentConfig { server: AgentServer::ClaudeCode, ..Default::default() }).unwrap();
        assert!(json.contains(r#""server":"ClaudeCode""#), "{json}");
        let json = serde_json::to_string(&AgentConfig { server: AgentServer::Custom, ..Default::default() }).unwrap();
        assert!(json.contains(r#""server":"Custom""#), "{json}");
    }

    #[test]
    fn the_agent_config_round_trips() {
        let config = AgentConfig { server: AgentServer::Custom, command: "x".into(), arguments: vec!["a".into(), "b".into()], sidebar_width: 555, model: Some("opus".into()), effort: Some("high".into()) };
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<AgentConfig>(&json).unwrap(), config);
    }

    #[test]
    fn a_missing_sidebar_width_gives_the_default() {
        let config: TerminalConfig = serde_json::from_str(r#"{"agent": {"server": "Pi"}}"#).unwrap();
        assert_eq!(config.agent.sidebar_width, SIDEBAR_DEFAULT_WIDTH);
        assert_eq!(SIDEBAR_DEFAULT_WIDTH, 380);
        assert_eq!(AgentConfig::default().sidebar_width, 380);
    }

    #[test]
    fn an_out_of_range_sidebar_width_is_sanitised() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        for (text, expected) in [("0", SIDEBAR_MIN_WIDTH), ("-5", SIDEBAR_MIN_WIDTH), ("99999", SIDEBAR_MAX_WIDTH), ("640", 640), ("99999999999999", SIDEBAR_MAX_WIDTH)] {
            std::fs::write(&path, format!(r#"{{"theme": "Dracula", "agent": {{"sidebar_width": {text}}}}}"#)).unwrap();
            let config = crate::config::load_from(&path);
            assert_eq!(config.agent.sidebar_width, expected, "{text}");
            assert_eq!(config.theme, "Dracula", "{text}");
        }
    }

    #[test]
    fn the_sidebar_width_round_trips_in_terminal_json_and_other_options_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        let mut config = TerminalConfig { theme: "Dracula".into(), font: "Hack 13".into(), scrollback_lines: 77, ..Default::default() };
        config.hotkeys.insert("split-vertical".into(), "<Alt>v".into());
        config.agent = AgentConfig { server: AgentServer::Custom, command: "c".into(), arguments: vec!["a".into()], sidebar_width: 512, ..Default::default() };
        crate::config::save_to(&path, &config).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"sidebar_width\": 512"), "{text}");
        assert_eq!(crate::config::load_from(&path), config);
    }

    #[test]
    fn the_model_and_effort_are_absent_from_old_files() {
        let config: TerminalConfig = serde_json::from_str(r#"{"theme": "Dracula", "agent": {"server": "Pi", "sidebar_width": 400}}"#).unwrap();
        assert_eq!((config.agent.model.as_deref(), config.agent.effort.as_deref()), (None, None));
        let json = serde_json::to_string(&AgentConfig::default()).unwrap();
        assert!(!json.contains("model") && !json.contains("effort"), "None is not written: {json}");
    }

    #[test]
    fn the_model_and_effort_are_read_and_written() {
        let config: AgentConfig = serde_json::from_str(r#"{"model": "anthropic/claude-sonnet-4-5", "effort": "high"}"#).unwrap();
        assert_eq!(config.saved_choice(OptionKind::Model), Some("anthropic/claude-sonnet-4-5"));
        assert_eq!(config.saved_choice(OptionKind::Effort), Some("high"));
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains(r#""model":"anthropic/claude-sonnet-4-5""#) && json.contains(r#""effort":"high""#), "{json}");
    }

    #[test]
    fn a_wrong_or_blank_model_or_effort_is_none_and_keeps_the_rest() {
        for bad in ["5", "true", "[\"a\"]", "{}", "null", "\"\"", "\"  \""] {
            let json = format!(r#"{{"theme": "Dracula", "agent": {{"server": "Pi", "sidebar_width": 420, "model": {bad}, "effort": {bad}}}}}"#);
            let config: TerminalConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(config.theme, "Dracula", "{bad}");
            assert_eq!((config.agent.server, config.agent.sidebar_width), (AgentServer::Pi, 420), "{bad}");
            assert_eq!((config.agent.model.as_deref(), config.agent.effort.as_deref()), (None, None), "{bad}");
        }
    }

    #[test]
    fn a_blank_choice_set_in_code_is_forgotten() {
        let mut config = AgentConfig::default();
        config.set_choice(OptionKind::Model, "opus");
        config.set_choice(OptionKind::Effort, "max");
        assert_eq!((config.model.as_deref(), config.effort.as_deref()), (Some("opus"), Some("max")));
        config.set_choice(OptionKind::Model, " ");
        assert_eq!(config.model, None);
    }

    #[test]
    fn a_sidebar_width_that_is_not_a_number_falls_back_and_keeps_the_rest() {
        for bad in [r#""x""#, "null", "true", "[1]", "12.5"] {
            let json = format!(r#"{{"theme": "Dracula", "font": "Mono 13", "agent": {{"server": "Pi", "sidebar_width": {bad}}}}}"#);
            let config: TerminalConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(config.theme, "Dracula", "{bad}");
            assert_eq!(config.font, "Mono 13", "{bad}");
            assert_eq!(config.agent.server, AgentServer::Pi, "{bad}");
            assert_eq!(config.agent.sidebar_width, SIDEBAR_DEFAULT_WIDTH, "{bad}");
        }
    }
}
