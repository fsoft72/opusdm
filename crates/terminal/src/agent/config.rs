//! Which ACP agent server the sidebar starts, kept in the `agent` section of
//! `terminal.json`.

use serde::{Deserialize, Serialize};

/// Program the presets run.
const PRESET_COMMAND: &str = "npx";

/// Arguments of the Claude Code preset.
pub const CLAUDE_CODE_ARGS: [&str; 2] = ["-y", "@agentclientprotocol/claude-agent-acp@latest"];

/// Arguments of the Pi preset.
pub const PI_ARGS: [&str; 2] = ["-y", "pi-acp"];

/// The agent server the sidebar talks to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentServer {
    #[default]
    ClaudeCode,
    Pi,
    /// The command and arguments typed by the user.
    Custom,
}

/// The `agent` section of `terminal.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// Which server to start.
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
    fn the_agent_config_round_trips() {
        let config = AgentConfig { server: AgentServer::Custom, command: "x".into(), arguments: vec!["a".into(), "b".into()] };
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<AgentConfig>(&json).unwrap(), config);
    }
}
