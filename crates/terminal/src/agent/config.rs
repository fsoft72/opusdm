//! Which ACP agent server the sidebar starts, kept in the `agent` section of
//! `terminal.json`.
//!
//! The section holds a list of named profiles (`profiles`), each with a
//! kind, a program and its arguments, and the name of the one in use
//! (`selected`). Files written before the profiles existed carry a single
//! `server` (`ClaudeCode`, `Pi`, `Custom`) with `command` and `arguments`:
//! they are read into the two default profiles, plus a third one for the
//! custom command when there is one, see [`AgentConfig::from`].

use serde::{Deserialize, Serialize};

use super::options::OptionKind;

/// Program the default profiles run.
const PRESET_COMMAND: &str = "npx";

/// Arguments of the Claude Code preset.
pub const CLAUDE_CODE_ARGS: [&str; 2] = ["-y", "@agentclientprotocol/claude-agent-acp@latest"];

/// Arguments of the Pi preset.
pub const PI_ARGS: [&str; 2] = ["-y", "pi-acp"];

/// Name of the default Claude Code profile.
pub const CLAUDE_CODE_NAME: &str = "Claude Code";

/// Name of the default Pi profile.
pub const PI_NAME: &str = "Pi";

/// Name of a profile migrated from an old `Custom` server with no command.
const CUSTOM_NAME: &str = "Custom";

/// Name given to a profile whose name is blank, before numbering.
const UNNAMED_PROFILE: &str = "Agent";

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

/// What kind of agent server a profile runs: it decides the extras the
/// client adds (Claude Code gets the system prompt rule and the
/// `run_in_terminal` MCP tool). Written to `terminal.json` with its
/// canonical name (`ClaudeCode`, `Pi`, `Custom`); read back tolerantly,
/// see [`AgentServer::from_name`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentServer {
    /// Claude Code through its ACP adapter (the default).
    #[default]
    ClaudeCode,
    /// The pi coding agent through `pi-acp`.
    Pi,
    /// Any other ACP server.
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

/// One agent server the owner can pick: a name for the dropdowns and the
/// status line, its kind, the program and its arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentProfile {
    /// Unique name of the profile (see [`AgentConfig::normalized`]).
    pub name: String,
    /// What kind of server it is.
    pub kind: AgentServer,
    /// Program to spawn (looked up in `PATH` when it has no `/`).
    pub command: String,
    /// Arguments of the program.
    pub arguments: Vec<String>,
}

impl AgentProfile {
    /// The default Claude Code profile (`npx` with the ACP adapter).
    pub fn claude_code() -> Self {
        Self { name: CLAUDE_CODE_NAME.to_string(), kind: AgentServer::ClaudeCode, command: PRESET_COMMAND.to_string(), arguments: CLAUDE_CODE_ARGS.map(String::from).to_vec() }
    }

    /// The default Pi profile (`npx` with `pi-acp`).
    pub fn pi() -> Self {
        Self { name: PI_NAME.to_string(), kind: AgentServer::Pi, command: PRESET_COMMAND.to_string(), arguments: PI_ARGS.map(String::from).to_vec() }
    }

    /// The profile in `value`, read without ever failing: a missing or
    /// wrong field becomes blank (the kind becomes `Custom`) and is logged.
    /// `None`, logged, when `value` is not an object.
    fn from_value(value: &serde_json::Value) -> Option<Self> {
        let Some(object) = value.as_object() else {
            opusdm_ipc::err_log!(TAG, "terminal options: agent profile {value} is not an object, ignored");
            return None;
        };
        let name = object.get("name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let kind = match object.get("kind") {
            None => AgentServer::Custom,
            Some(kind) => kind.as_str().and_then(AgentServer::from_name).unwrap_or_else(|| {
                opusdm_ipc::err_log!(TAG, "terminal options: unknown agent kind {kind} in profile {name:?}, using Custom");
                AgentServer::Custom
            }),
        };
        let command = object.get("command").and_then(|v| v.as_str()).unwrap_or_default().trim().to_string();
        let arguments = match object.get("arguments") {
            None => Vec::new(),
            Some(serde_json::Value::Array(items)) => items.iter().filter_map(|item| item.as_str().map(String::from)).collect(),
            Some(other) => {
                opusdm_ipc::err_log!(TAG, "terminal options: invalid arguments {other} in agent profile {name:?}, ignored");
                Vec::new()
            }
        };
        Some(Self { name, kind, command, arguments })
    }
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

/// The `agent` section as it is in the file, every field optional and kept
/// raw, so that one bad field cannot reset the whole `terminal.json`.
#[derive(Deserialize)]
#[serde(default)]
struct RawAgentConfig {
    /// The profiles (new format).
    profiles: Option<serde_json::Value>,
    /// Name of the profile in use (new format).
    selected: Option<serde_json::Value>,
    /// The single server of the old format.
    server: Option<serde_json::Value>,
    /// Program of the old `Custom` server.
    command: Option<serde_json::Value>,
    /// Arguments of the old `Custom` server.
    arguments: Option<serde_json::Value>,
    #[serde(deserialize_with = "_sidebar_width_or_default")]
    sidebar_width: i32,
    #[serde(deserialize_with = "_choice_or_none")]
    model: Option<String>,
    #[serde(deserialize_with = "_choice_or_none")]
    effort: Option<String>,
}

impl Default for RawAgentConfig {
    /// Nothing set, the default sidebar width.
    fn default() -> Self {
        Self { profiles: None, selected: None, server: None, command: None, arguments: None, sidebar_width: SIDEBAR_DEFAULT_WIDTH, model: None, effort: None }
    }
}

/// The `agent` section of `terminal.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RawAgentConfig")]
pub struct AgentConfig {
    /// The servers the owner can pick, never empty once normalized.
    pub profiles: Vec<AgentProfile>,
    /// Name of the profile in use.
    pub selected: String,
    /// Width of the sidebar in pixels, changed only by dragging its left
    /// edge (tolerant read, see [`_sidebar_width_or_default`]).
    pub sidebar_width: i32,
    /// The value id of the model the owner chose last in the sidebar,
    /// applied again when a session starts and the server offers it
    /// (tolerant read, see [`_choice_or_none`]; not written when `None`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The value id of the effort (thinking level) the owner chose last,
    /// like `model`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl Default for AgentConfig {
    /// The Claude Code and Pi profiles, Claude Code in use, the default
    /// sidebar width.
    fn default() -> Self {
        Self { profiles: default_profiles(), selected: CLAUDE_CODE_NAME.to_string(), sidebar_width: SIDEBAR_DEFAULT_WIDTH, model: None, effort: None }
    }
}

/// The profiles of a new config: Claude Code and Pi.
pub fn default_profiles() -> Vec<AgentProfile> {
    vec![AgentProfile::claude_code(), AgentProfile::pi()]
}

impl From<RawAgentConfig> for AgentConfig {
    /// The config in `raw`: its profiles when it has a list of them,
    /// otherwise the old single server moved into profiles. Always
    /// normalized.
    fn from(raw: RawAgentConfig) -> Self {
        let (profiles, selected) = match &raw.profiles {
            Some(serde_json::Value::Array(items)) => {
                let profiles = items.iter().filter_map(AgentProfile::from_value).collect();
                let selected = raw.selected.as_ref().and_then(|v| v.as_str()).unwrap_or_default().to_string();
                (profiles, selected)
            }
            Some(other) => {
                opusdm_ipc::err_log!(TAG, "terminal options: agent profiles {other} is not a list, using the defaults");
                (Vec::new(), String::new())
            }
            None => _migrate_old_server(&raw),
        };
        Self { profiles, selected, sidebar_width: raw.sidebar_width, model: raw.model, effort: raw.effort }.normalized()
    }
}

/// The profiles and the selected name for a section in the old format: the
/// default profiles, plus one for the custom command when there is one or
/// when `Custom` was the server in use (so the choice survives). An unknown
/// server is logged and gives the default one.
fn _migrate_old_server(raw: &RawAgentConfig) -> (Vec<AgentProfile>, String) {
    let server = match &raw.server {
        None => AgentServer::default(),
        Some(value) => value.as_str().and_then(AgentServer::from_name).unwrap_or_else(|| {
            opusdm_ipc::err_log!(TAG, "terminal options: unknown agent server {value}, using {:?}", AgentServer::default());
            AgentServer::default()
        }),
    };
    let command = raw.command.as_ref().and_then(|v| v.as_str()).unwrap_or_default().trim().to_string();
    let arguments: Vec<String> = match &raw.arguments {
        Some(serde_json::Value::Array(items)) => items.iter().filter_map(|item| item.as_str().map(String::from)).collect(),
        _ => Vec::new(),
    };
    let mut profiles = default_profiles();
    let custom_name = _custom_profile_name(&command);
    if !command.is_empty() || server == AgentServer::Custom {
        profiles.push(AgentProfile { name: custom_name.clone(), kind: AgentServer::Custom, command, arguments });
    }
    let selected = match server {
        AgentServer::ClaudeCode => CLAUDE_CODE_NAME.to_string(),
        AgentServer::Pi => PI_NAME.to_string(),
        AgentServer::Custom => custom_name,
    };
    (profiles, selected)
}

/// Name of a profile migrated from an old custom `command`: its file name
/// (what the old status line showed), `Custom` when there is none.
fn _custom_profile_name(command: &str) -> String {
    let name = command.rsplit('/').next().unwrap_or_default().trim();
    if name.is_empty() { CUSTOM_NAME.to_string() } else { name.to_string() }
}

/// `name` made unique among `taken`: kept when free, otherwise with
/// ` (2)`, ` (3)` and so on. A blank name becomes `Agent` first.
pub fn unique_name(name: &str, taken: &[String]) -> String {
    let base = name.trim();
    let base = if base.is_empty() { UNNAMED_PROFILE } else { base };
    if !taken.iter().any(|t| t == base) { return base.to_string(); }
    (2..).map(|n| format!("{base} ({n})")).find(|candidate| !taken.contains(candidate)).unwrap_or_default()
}

impl AgentConfig {
    /// A config with `profile` as its only profile, in use.
    #[cfg(test)]
    pub fn single(profile: AgentProfile) -> Self {
        Self { selected: profile.name.clone(), profiles: vec![profile], ..Default::default() }.normalized()
    }

    /// The config with names that are trimmed, never blank and unique, at
    /// least one profile (the defaults when there is none, logged) and a
    /// `selected` naming one of them (the first when it does not).
    pub fn normalized(mut self) -> Self {
        if self.profiles.is_empty() {
            opusdm_ipc::err_log!(TAG, "terminal options: no agent profile, using the defaults");
            self.profiles = default_profiles();
        }
        let selected_index = self.profiles.iter().position(|p| p.name == self.selected);
        let mut taken: Vec<String> = Vec::new();
        for profile in &mut self.profiles {
            profile.name = unique_name(&profile.name, &taken);
            profile.command = profile.command.trim().to_string();
            taken.push(profile.name.clone());
        }
        self.selected = self.profiles[selected_index.unwrap_or(0)].name.clone();
        self
    }

    /// The profile in use: the one named `selected`, the first one when
    /// none is, the default Claude Code profile when there is none.
    pub fn active(&self) -> AgentProfile {
        let found = self.profiles.iter().find(|p| p.name == self.selected).or_else(|| self.profiles.first());
        found.cloned().unwrap_or_else(AgentProfile::claude_code)
    }

    /// The kind of the profile in use.
    pub fn kind(&self) -> AgentServer {
        self.active().kind
    }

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

    /// The program and arguments to spawn for the profile in use.
    pub fn resolved(&self) -> (String, Vec<String>) {
        let profile = self.active();
        (profile.command, profile.arguments)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TerminalConfig;

    /// A `Custom` profile named `name` running `command` with `arguments`.
    fn custom(name: &str, command: &str, arguments: &[&str]) -> AgentProfile {
        AgentProfile { name: name.into(), kind: AgentServer::Custom, command: command.into(), arguments: arguments.iter().map(|a| a.to_string()).collect() }
    }

    #[test]
    fn the_default_profiles_resolve_to_npx_commands() {
        let claude = AgentConfig::default();
        assert_eq!(claude.kind(), AgentServer::ClaudeCode);
        assert_eq!(claude.resolved(), ("npx".to_string(), vec!["-y".to_string(), "@agentclientprotocol/claude-agent-acp@latest".to_string()]));
        let pi = AgentConfig { selected: PI_NAME.into(), ..Default::default() };
        assert_eq!(pi.kind(), AgentServer::Pi);
        assert_eq!(pi.resolved(), ("npx".to_string(), vec!["-y".to_string(), "pi-acp".to_string()]));
    }

    #[test]
    fn a_custom_profile_uses_its_fields() {
        let config = AgentConfig::single(custom("Mine", "my-agent", &["--acp"]));
        assert_eq!(config.kind(), AgentServer::Custom);
        assert_eq!(config.resolved(), ("my-agent".to_string(), vec!["--acp".to_string()]));
    }

    #[test]
    fn a_missing_agent_section_gives_the_default() {
        let config: TerminalConfig = serde_json::from_str(r#"{"theme": "Dracula"}"#).unwrap();
        assert_eq!(config.agent.kind(), AgentServer::ClaudeCode);
        assert_eq!(config.agent, AgentConfig::default());
    }

    #[test]
    fn an_old_preset_server_is_migrated_to_the_default_profiles() {
        for (server, selected) in [("ClaudeCode", CLAUDE_CODE_NAME), ("claude-code", CLAUDE_CODE_NAME), ("Pi", PI_NAME), ("pi", PI_NAME)] {
            let config: AgentConfig = serde_json::from_str(&format!(r#"{{"server": "{server}"}}"#)).unwrap();
            assert_eq!(config.profiles, default_profiles(), "{server}");
            assert_eq!(config.selected, selected, "{server}");
        }
    }

    #[test]
    fn an_old_custom_server_becomes_a_third_profile_named_after_its_program() {
        let config: AgentConfig = serde_json::from_str(r#"{"server": "Custom", "command": " /usr/local/bin/my-agent ", "arguments": ["--acp", "-v"], "sidebar_width": 500}"#).unwrap();
        assert_eq!(config.profiles.len(), 3);
        assert_eq!(config.profiles[2], custom("my-agent", "/usr/local/bin/my-agent", &["--acp", "-v"]));
        assert_eq!(config.selected, "my-agent");
        assert_eq!(config.resolved(), ("/usr/local/bin/my-agent".to_string(), vec!["--acp".to_string(), "-v".to_string()]));
        assert_eq!(config.sidebar_width, 500);
    }

    #[test]
    fn an_old_custom_command_is_kept_when_a_preset_was_in_use() {
        let config: AgentConfig = serde_json::from_str(r#"{"server": "Pi", "command": "g", "arguments": ["x"]}"#).unwrap();
        assert_eq!(config.profiles[2], custom("g", "g", &["x"]));
        assert_eq!(config.selected, PI_NAME);
    }

    #[test]
    fn an_old_custom_server_with_no_command_stays_selected_and_empty() {
        let config: AgentConfig = serde_json::from_str(r#"{"server": "Custom"}"#).unwrap();
        assert_eq!(config.profiles[2], custom(CUSTOM_NAME, "", &[]));
        assert_eq!(config.selected, CUSTOM_NAME);
        assert!(config.resolved().0.is_empty(), "the client rejects it later");
    }

    #[test]
    fn an_unknown_server_falls_back_and_keeps_the_rest_of_the_config() {
        let json = r#"{"theme": "Dracula", "font": "Mono 13", "hotkeys": {"copy": "<Ctrl>c"}, "agent": {"server": "Gemini", "command": "g", "arguments": ["x"]}}"#;
        let config: TerminalConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.theme, "Dracula");
        assert_eq!(config.font, "Mono 13");
        assert_eq!(config.hotkeys.get("copy").map(String::as_str), Some("<Ctrl>c"));
        assert_eq!(config.agent.kind(), AgentServer::ClaudeCode);
        assert_eq!(config.agent.profiles[2], custom("g", "g", &["x"]));
    }

    #[test]
    fn a_server_that_is_not_a_string_falls_back() {
        let config: TerminalConfig = serde_json::from_str(r#"{"theme": "Dracula", "agent": {"server": 3}}"#).unwrap();
        assert_eq!(config.theme, "Dracula");
        assert_eq!(config.agent.kind(), AgentServer::ClaudeCode);
    }

    #[test]
    fn kind_aliases_are_accepted_and_canonical_names_written() {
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
            let config: AgentConfig = serde_json::from_str(&format!(r#"{{"profiles": [{{"name": "a", "kind": "{text}", "command": "c"}}], "selected": "a"}}"#)).unwrap();
            assert_eq!(config.kind(), server, "{text}");
        }
        let json = serde_json::to_string(&AgentConfig::default()).unwrap();
        assert!(json.contains(r#""kind":"ClaudeCode""#) && json.contains(r#""kind":"Pi""#), "{json}");
        assert!(json.contains(r#""selected":"Claude Code""#), "{json}");
        assert!(!json.contains(r#""server""#), "the old field is not written: {json}");
    }

    #[test]
    fn the_agent_config_round_trips() {
        let config = AgentConfig {
            profiles: vec![AgentProfile::claude_code(), custom("x", "x", &["a", "b"])],
            selected: "x".into(),
            sidebar_width: 555,
            model: Some("opus".into()),
            effort: Some("high".into()),
        };
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<AgentConfig>(&json).unwrap(), config);
    }

    #[test]
    fn edited_default_profiles_round_trip() {
        let mut claude = AgentProfile::claude_code();
        claude.command = "/home/u/node/bin/npx".into();
        let config = AgentConfig { profiles: vec![claude.clone()], selected: CLAUDE_CODE_NAME.into(), ..Default::default() };
        let back: AgentConfig = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(back.profiles, vec![claude]);
        assert_eq!(back.kind(), AgentServer::ClaudeCode, "an edited Claude Code profile keeps its kind");
    }

    #[test]
    fn bad_profiles_are_read_tolerantly() {
        let json = r#"{"theme": "Dracula", "agent": {"profiles": [5, {"name": "a", "kind": "Gemini", "command": 3, "arguments": "x"}, {"name": "a", "kind": "Pi", "command": "p", "arguments": ["1", 2]}, {}], "selected": "zz"}}"#;
        let config: TerminalConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.theme, "Dracula");
        let names: Vec<&str> = config.agent.profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["a", "a (2)", "Agent"]);
        assert_eq!(config.agent.profiles[0], custom("a", "", &[]));
        assert_eq!(config.agent.profiles[1], AgentProfile { name: "a (2)".into(), kind: AgentServer::Pi, command: "p".into(), arguments: vec!["1".into()] });
        assert_eq!(config.agent.selected, "a", "an unknown selected name gives the first profile");
    }

    #[test]
    fn profiles_that_are_not_a_list_or_empty_give_the_defaults() {
        for profiles in ["3", "{}", "[]", "[1, 2]"] {
            let config: AgentConfig = serde_json::from_str(&format!(r#"{{"profiles": {profiles}, "selected": "Pi", "sidebar_width": 410}}"#)).unwrap();
            assert_eq!(config.profiles, default_profiles(), "{profiles}");
            assert_eq!(config.sidebar_width, 410, "{profiles}");
        }
    }

    #[test]
    fn the_selected_profile_follows_its_renamed_duplicate() {
        let config = AgentConfig { profiles: vec![custom("a", "1", &[]), custom("a", "2", &[])], selected: "a".into(), ..Default::default() }.normalized();
        assert_eq!(config.selected, "a");
        assert_eq!(config.profiles[1].name, "a (2)");
        assert_eq!(config.resolved().0, "1");
    }

    #[test]
    fn unique_names_are_numbered() {
        let taken = vec!["a".to_string(), "a (2)".to_string()];
        assert_eq!(unique_name("b", &taken), "b");
        assert_eq!(unique_name(" a ", &taken), "a (3)");
        assert_eq!(unique_name("  ", &[]), "Agent");
        assert_eq!(unique_name("", &["Agent".to_string()]), "Agent (2)");
    }

    #[test]
    fn an_empty_config_built_in_code_still_has_an_active_profile() {
        let config = AgentConfig { profiles: Vec::new(), ..Default::default() };
        assert_eq!(config.active(), AgentProfile::claude_code());
        assert_eq!(config.normalized().profiles, default_profiles());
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
        config.agent = AgentConfig { sidebar_width: 512, ..AgentConfig::single(custom("c", "c", &["a"])) };
        crate::config::save_to(&path, &config).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"sidebar_width\": 512"), "{text}");
        assert_eq!(crate::config::load_from(&path), config);
    }

    #[test]
    fn an_old_file_is_migrated_on_load_and_written_in_the_new_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminal.json");
        std::fs::write(&path, r#"{"theme": "Dracula", "agent": {"server": "Custom", "command": "my-agent", "arguments": ["--acp"], "model": "opus"}}"#).unwrap();
        let config = crate::config::load_from(&path);
        assert_eq!(config.agent.resolved(), ("my-agent".to_string(), vec!["--acp".to_string()]));
        crate::config::save_to(&path, &config).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"profiles\"") && !text.contains("\"server\""), "{text}");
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
            assert_eq!((config.agent.kind(), config.agent.sidebar_width), (AgentServer::Pi, 420), "{bad}");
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
            assert_eq!(config.agent.kind(), AgentServer::Pi, "{bad}");
            assert_eq!(config.agent.sidebar_width, SIDEBAR_DEFAULT_WIDTH, "{bad}");
        }
    }
}
