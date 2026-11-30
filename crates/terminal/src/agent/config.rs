//! Which ACP agent server the sidebar starts, kept in the `agent` section of
//! `terminal.json`.

use serde::{Deserialize, Serialize};

/// Program the presets run.
const PRESET_COMMAND: &str = "npx";

/// Arguments of the Claude Code preset.
pub const CLAUDE_CODE_ARGS: [&str; 2] = ["-y", "@agentclientprotocol/claude-agent-acp@latest"];

/// Arguments of the Pi preset.
pub const PI_ARGS: [&str; 2] = ["-y", "pi-acp"];

/// Log tag of this module.
const TAG: &str = "opusdm-terminal";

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

/// The `agent` section of `terminal.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// Which server to start (tolerant read, see [`_server_or_default`]).
    #[serde(deserialize_with = "_server_or_default")]
    pub server: AgentServer,
    /// Program of the `Custom` server (ignored by the presets).
    pub command: String,
    /// Arguments of the `Custom` server (ignored by the presets).
    pub arguments: Vec<String>,
}

impl AgentConfig {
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
        let config = AgentConfig { server: AgentServer::Custom, command: "my-agent".into(), arguments: vec!["--acp".into()] };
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
        assert_eq!(config.agent, AgentConfig { server: AgentServer::ClaudeCode, command: "g".into(), arguments: vec!["x".into()] });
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
        let config = AgentConfig { server: AgentServer::Custom, command: "x".into(), arguments: vec!["a".into(), "b".into()] };
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<AgentConfig>(&json).unwrap(), config);
    }
}
