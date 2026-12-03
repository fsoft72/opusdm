//! The model and effort options an ACP server advertises, as the sidebar
//! shows them: the pure mapping from the ACP `configOptions` and the small
//! decisions around them (which saved choice to apply, when the dropdowns
//! can be used). Nothing here touches GTK or the connection.
//!
//! What the real servers send (read from their installed sources):
//!
//! - claude-agent-acp (0.73.0 and 0.113.0): a `select` option `model`
//!   (category `model`, ungrouped, the first value usually `default`) and,
//!   when the current model supports it, a `select` option `effort` (category
//!   `thought_level`, values `default` then the levels of the model, from
//!   `low` to `max`). It also sends a `mode` option (category `mode`) and,
//!   on some models, a Fast mode select (category `model_config` in 0.73.0,
//!   `speed` in 0.113.0): both are ignored here.
//! - pi-acp (0.0.35): a `select` option `model` (category `model`, values
//!   `provider/id`) and a `select` option `thought_level` (category
//!   `thought_level`, names `Thinking: <level>`).
//!
//! No server seen uses grouped choices; they are flattened anyway.

use agent_client_protocol::schema::v1::{SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption, SessionConfigSelectOptions};

use super::client::AgentStatus;

/// Log tag of this module.
const TAG: &str = "opusdm-terminal";

/// What an option chooses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionKind {
    /// The model (ACP category `model`).
    Model,
    /// The effort or thinking level (ACP category `thought_level`).
    Effort,
}

impl OptionKind {
    /// Every kind, in the order the saved choices are applied: the model
    /// first, because a model switch can change the effort levels offered.
    pub const ALL: [OptionKind; 2] = [OptionKind::Model, OptionKind::Effort];

    /// The word shown in the tooltip of its dropdown.
    pub fn label(self) -> &'static str {
        match self {
            OptionKind::Model => "Model",
            OptionKind::Effort => "Effort",
        }
    }
}

/// One value of an option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChoice {
    /// The value id sent back in `session/set_config_option`.
    pub value: String,
    /// The name the server gave it (the value when the name is empty).
    pub name: String,
    /// The description the server gave it, if any.
    pub description: Option<String>,
    /// The name of its group, for grouped choices.
    pub group: Option<String>,
}

/// A model or effort option of the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOption {
    /// The ACP config id (`model`, `effort`, `thought_level`, ...).
    pub id: String,
    /// The name the server gave the option.
    pub name: String,
    /// What it chooses.
    pub kind: OptionKind,
    /// The value id in use.
    pub current: String,
    /// The values offered, flattened; `current` is always one of them.
    pub choices: Vec<ConfigChoice>,
}

impl ConfigOption {
    /// The index of the current value in `choices`.
    pub fn current_index(&self) -> Option<usize> {
        self.choices.iter().position(|c| c.value == self.current)
    }

    /// True when `value` is one of the choices.
    pub fn offers(&self, value: &str) -> bool {
        self.choices.iter().any(|c| c.value == value)
    }
}

/// The kind of an ACP option, `None` for the categories the sidebar does
/// not show (mode, model_config, speed, unknown, none).
fn _kind_of(category: Option<&SessionConfigOptionCategory>) -> Option<OptionKind> {
    match category {
        Some(SessionConfigOptionCategory::Model) => Some(OptionKind::Model),
        Some(SessionConfigOptionCategory::ThoughtLevel) => Some(OptionKind::Effort),
        _ => None,
    }
}

/// A choice of the sidebar for an ACP select value of group `group`.
fn _choice(option: &SessionConfigSelectOption, group: Option<&str>) -> ConfigChoice {
    let value = option.value.to_string();
    let name = if option.name.trim().is_empty() { value.clone() } else { option.name.clone() };
    ConfigChoice { value, name, description: option.description.clone().filter(|d| !d.trim().is_empty()), group: group.map(String::from) }
}

/// The flattened choices of a select, `None` for a shape this client does not know.
fn _choices(options: &SessionConfigSelectOptions) -> Option<Vec<ConfigChoice>> {
    match options {
        SessionConfigSelectOptions::Ungrouped(options) => Some(options.iter().map(|o| _choice(o, None)).collect()),
        SessionConfigSelectOptions::Grouped(groups) => Some(groups.iter().flat_map(|g| g.options.iter().map(|o| _choice(o, Some(&g.name)))).collect()),
        _ => None,
    }
}

/// The model and effort options of `options`, in their order: only the
/// `select` options of category `model` or `thought_level`, the first one
/// of each kind. Grouped choices are flattened. An option with another
/// type, no choices or an unknown shape is skipped (debug log). A current
/// value missing from the choices is added as a choice of its own, so the
/// dropdown can show what runs.
pub fn map_config_options(options: &[SessionConfigOption]) -> Vec<ConfigOption> {
    let mut mapped: Vec<ConfigOption> = Vec::new();
    for option in options {
        let Some(kind) = _kind_of(option.category.as_ref()) else { continue };
        let id = option.id.to_string();
        if mapped.iter().any(|m| m.kind == kind) {
            opusdm_ipc::debug_log!(TAG, "agent: a second {} option ({id}) is not shown", kind.label());
            continue;
        }
        let SessionConfigKind::Select(select) = &option.kind else {
            opusdm_ipc::debug_log!(TAG, "agent: the {} option {id} is not a select, not shown", kind.label());
            continue;
        };
        let Some(mut choices) = _choices(&select.options) else {
            opusdm_ipc::debug_log!(TAG, "agent: the {} option {id} has choices of an unknown shape, not shown", kind.label());
            continue;
        };
        if choices.is_empty() {
            opusdm_ipc::debug_log!(TAG, "agent: the {} option {id} offers no choice, not shown", kind.label());
            continue;
        }
        let current = select.current_value.to_string();
        if !choices.iter().any(|c| c.value == current) {
            opusdm_ipc::debug_log!(TAG, "agent: the current value {current:?} of {id} is not among its choices, added");
            choices.push(ConfigChoice { value: current.clone(), name: current.clone(), description: None, group: None });
        }
        mapped.push(ConfigOption { id, name: option.name.clone(), kind, current, choices });
    }
    mapped
}

/// The option of `kind` in `options`, if the server offers one.
pub fn option_of(options: &[ConfigOption], kind: OptionKind) -> Option<&ConfigOption> {
    options.iter().find(|o| o.kind == kind)
}

/// The value to set at the start of a session for the `saved` choice:
/// `Some` only when it is offered by `option` and is not already current.
pub fn saved_choice_to_apply(saved: Option<&str>, option: &ConfigOption) -> Option<String> {
    let saved = saved?;
    if saved == option.current || !option.offers(saved) { return None; }
    Some(saved.to_string())
}

/// True when the dropdowns can be used: the session is Ready and no turn runs.
pub fn dropdown_state(turn_running: bool, status: AgentStatus) -> bool {
    status == AgentStatus::Ready && !turn_running
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::schema::v1::SessionConfigSelectGroup;

    /// An ungrouped select of `category` with `(value, name)` choices.
    fn select(id: &str, name: &str, category: Option<SessionConfigOptionCategory>, current: &str, values: &[(&str, &str)]) -> SessionConfigOption {
        let choices: Vec<SessionConfigSelectOption> = values.iter().map(|(v, n)| SessionConfigSelectOption::new(v.to_string(), n.to_string())).collect();
        SessionConfigOption::select(id.to_string(), name.to_string(), current.to_string(), choices).category(category)
    }

    /// The options of claude-agent-acp 0.113.0 for a model with effort
    /// support (order model, effort, Fast mode, mode, as `orderedConfigOptions`).
    fn claude_113() -> Vec<SessionConfigOption> {
        vec![
            SessionConfigOption::select(
                "model",
                "Model",
                "default",
                vec![
                    SessionConfigSelectOption::new("default", "Default (recommended)").description("Opus".to_string()),
                    SessionConfigSelectOption::new("opus", "Opus").description("Most capable".to_string()),
                    SessionConfigSelectOption::new("sonnet", "Sonnet"),
                    SessionConfigSelectOption::new("haiku", "Haiku"),
                ],
            )
            .description("AI model to use".to_string())
            .category(SessionConfigOptionCategory::Model),
            select("effort", "Effort", Some(SessionConfigOptionCategory::ThoughtLevel), "default", &[("default", "Default"), ("low", "Low"), ("medium", "Medium"), ("high", "High"), ("max", "Max")]),
            select("fast", "Fast mode", Some(SessionConfigOptionCategory::Other("speed".into())), "off", &[("off", "Off"), ("on", "On")]),
            select("mode", "Mode", Some(SessionConfigOptionCategory::Mode), "default", &[("default", "Default"), ("plan", "Plan")]),
        ]
    }

    /// The options of pi-acp 0.0.35 (model first, then `thought_level`).
    fn pi() -> Vec<SessionConfigOption> {
        vec![
            select("model", "Model", Some(SessionConfigOptionCategory::Model), "anthropic/claude-sonnet-4-5", &[("anthropic/claude-sonnet-4-5", "anthropic/Claude Sonnet 4.5"), ("openai/gpt-5", "openai/GPT-5")]),
            select("thought_level", "Thinking", Some(SessionConfigOptionCategory::ThoughtLevel), "medium", &[("off", "Thinking: off"), ("low", "Thinking: low"), ("medium", "Thinking: medium"), ("high", "Thinking: high")]),
        ]
    }

    /// The values of the choices of `option`.
    fn values(option: &ConfigOption) -> Vec<&str> {
        option.choices.iter().map(|c| c.value.as_str()).collect()
    }

    #[test]
    fn the_claude_options_give_a_model_and_an_effort_and_skip_mode_and_fast() {
        let mapped = map_config_options(&claude_113());
        assert_eq!(mapped.len(), 2, "{mapped:?}");
        assert_eq!((mapped[0].id.as_str(), mapped[0].kind, mapped[0].current.as_str()), ("model", OptionKind::Model, "default"));
        assert_eq!(values(&mapped[0]), ["default", "opus", "sonnet", "haiku"]);
        assert_eq!(mapped[0].choices[0].name, "Default (recommended)");
        assert_eq!(mapped[0].choices[1].description.as_deref(), Some("Most capable"));
        assert_eq!(mapped[0].choices[2].description, None);
        assert_eq!((mapped[1].id.as_str(), mapped[1].kind, mapped[1].current.as_str()), ("effort", OptionKind::Effort, "default"));
        assert_eq!(values(&mapped[1]), ["default", "low", "medium", "high", "max"]);
    }

    #[test]
    fn the_claude_073_order_with_the_mode_first_gives_the_same_options() {
        let mut options = claude_113();
        options.rotate_right(1);
        let mapped = map_config_options(&options);
        assert_eq!(mapped.iter().map(|o| o.kind).collect::<Vec<_>>(), [OptionKind::Model, OptionKind::Effort]);
    }

    #[test]
    fn the_pi_options_give_a_model_and_a_thinking_level() {
        let mapped = map_config_options(&pi());
        assert_eq!(mapped.len(), 2);
        assert_eq!((mapped[0].kind, mapped[0].current.as_str()), (OptionKind::Model, "anthropic/claude-sonnet-4-5"));
        assert_eq!((mapped[1].id.as_str(), mapped[1].kind, mapped[1].name.as_str()), ("thought_level", OptionKind::Effort, "Thinking"));
        assert_eq!(mapped[1].choices[2].name, "Thinking: medium");
    }

    #[test]
    fn grouped_choices_are_flattened_with_their_group_name() {
        let groups = vec![
            SessionConfigSelectGroup::new("anthropic", "Anthropic", vec![SessionConfigSelectOption::new("a/1", "One"), SessionConfigSelectOption::new("a/2", "Two")]),
            SessionConfigSelectGroup::new("openai", "OpenAI", vec![SessionConfigSelectOption::new("o/1", "Three")]),
        ];
        let option = SessionConfigOption::select("model", "Model", "o/1", groups).category(SessionConfigOptionCategory::Model);
        let mapped = map_config_options(&[option]);
        assert_eq!(values(&mapped[0]), ["a/1", "a/2", "o/1"]);
        assert_eq!(mapped[0].choices[0].group.as_deref(), Some("Anthropic"));
        assert_eq!(mapped[0].choices[2].group.as_deref(), Some("OpenAI"));
        assert_eq!(mapped[0].current_index(), Some(2));
    }

    #[test]
    fn a_boolean_an_uncategorised_or_an_empty_option_is_skipped() {
        let boolean = SessionConfigOption::boolean("model", "Model", true).category(SessionConfigOptionCategory::Model);
        let none = select("model", "Model", None, "a", &[("a", "A")]);
        let empty = select("effort", "Effort", Some(SessionConfigOptionCategory::ThoughtLevel), "x", &[]);
        let config = select("fast", "Fast", Some(SessionConfigOptionCategory::ModelConfig), "on", &[("on", "On")]);
        assert_eq!(map_config_options(&[boolean, none, empty, config]), Vec::new());
    }

    #[test]
    fn only_the_first_option_of_a_kind_is_kept() {
        let first = select("model", "Model", Some(SessionConfigOptionCategory::Model), "a", &[("a", "A")]);
        let second = select("model2", "Other", Some(SessionConfigOptionCategory::Model), "b", &[("b", "B")]);
        let mapped = map_config_options(&[first, second]);
        assert_eq!(mapped.len(), 1);
        assert_eq!(mapped[0].id, "model");
    }

    #[test]
    fn a_current_value_missing_from_the_choices_is_added() {
        let option = select("model", "Model", Some(SessionConfigOptionCategory::Model), "claude-opus-4-6", &[("default", "Default")]);
        let mapped = map_config_options(&[option]);
        assert_eq!(values(&mapped[0]), ["default", "claude-opus-4-6"]);
        assert_eq!(mapped[0].current_index(), Some(1));
    }

    #[test]
    fn an_empty_name_shows_the_value() {
        let option = select("model", "Model", Some(SessionConfigOptionCategory::Model), "a", &[("a", " ")]);
        assert_eq!(map_config_options(&[option])[0].choices[0].name, "a");
    }

    #[test]
    fn the_wire_json_of_the_real_servers_maps_too() {
        // pi-acp sends `description: null`; claude sends a `_meta` on mode values.
        let json = serde_json::json!([
            {"type": "select", "id": "model", "category": "model", "name": "Model", "description": "Select the model for this session",
             "currentValue": "openai/gpt-5", "options": [{"value": "openai/gpt-5", "name": "openai/GPT-5", "description": null}]},
            {"type": "select", "id": "thought_level", "category": "thought_level", "name": "Thinking", "description": "Set the reasoning effort for this session",
             "currentValue": "low", "options": [{"value": "low", "name": "Thinking: low", "description": null}]},
            {"type": "select", "id": "fast", "category": "speed", "name": "Fast mode", "currentValue": "off", "options": [{"value": "off", "name": "Off"}]}
        ]);
        let options: Vec<SessionConfigOption> = serde_json::from_value(json).unwrap();
        let mapped = map_config_options(&options);
        assert_eq!(mapped.len(), 2);
        assert_eq!(mapped[0].choices[0].description, None);
        assert_eq!(mapped[1].current, "low");
    }

    /// A model option offering `a`, `b`, `c` with `current`.
    fn abc(current: &str) -> ConfigOption {
        let choice = |v: &str| ConfigChoice { value: v.into(), name: v.to_uppercase(), description: None, group: None };
        ConfigOption { id: "model".into(), name: "Model".into(), kind: OptionKind::Model, current: current.into(), choices: vec![choice("a"), choice("b"), choice("c")] }
    }

    #[test]
    fn a_saved_choice_is_applied_only_when_offered_and_different() {
        assert_eq!(saved_choice_to_apply(Some("b"), &abc("a")), Some("b".to_string()));
        assert_eq!(saved_choice_to_apply(Some("a"), &abc("a")), None, "already current");
        assert_eq!(saved_choice_to_apply(Some("zzz"), &abc("a")), None, "not offered");
        assert_eq!(saved_choice_to_apply(None, &abc("a")), None, "nothing saved");
    }

    #[test]
    fn the_dropdowns_work_only_when_ready_and_idle() {
        assert!(dropdown_state(false, AgentStatus::Ready));
        assert!(!dropdown_state(true, AgentStatus::Ready));
        for status in [AgentStatus::Starting, AgentStatus::Disconnected] {
            assert!(!dropdown_state(false, status), "{status:?}");
            assert!(!dropdown_state(true, status), "{status:?}");
        }
    }

    #[test]
    fn the_option_of_a_kind_is_found() {
        let mapped = map_config_options(&pi());
        assert_eq!(option_of(&mapped, OptionKind::Effort).map(|o| o.id.as_str()), Some("thought_level"));
        assert_eq!(option_of(&[], OptionKind::Model), None);
    }
}
