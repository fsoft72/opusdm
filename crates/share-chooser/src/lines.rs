//! The data side of the chooser: the offers portal-wlr writes on stdin, the
//! compositor socket lookup and the replies of the compositor's IPC.

use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

/// How long the chooser waits for an answer before it cancels itself:
/// portal-wlr waits for it with no timeout and is blocked meanwhile.
pub const CHOOSER_TIMEOUT: Duration = Duration::from_secs(60);

/// Prefix of a monitor offer line.
const MONITOR_PREFIX: &str = "Monitor: ";

/// Prefix of a window offer line.
const WINDOW_PREFIX: &str = "Window: ";

/// One thing the user can share, as portal-wlr offers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    /// `Monitor: <name> <description>`.
    Monitor { name: String, description: String, line: String },
    /// `Window: <title> (<identifier>)`.
    Window { title: String, identifier: String, line: String },
}

impl Offer {
    /// The exact line to print on stdout when this offer is chosen.
    pub fn line(&self) -> &str {
        match self {
            Offer::Monitor { line, .. } | Offer::Window { line, .. } => line,
        }
    }
}

/// A window of the compositor's `windows/list`, with the fields the chooser
/// needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub app_id: String,
    /// 0-based desktop.
    pub desktop: u32,
    /// The foreign-toplevel identifier portal-wlr offers; absent until the
    /// compositor reports it in `windows/list`.
    pub foreign_id: Option<String>,
}

/// Parse the offer lines of `stdin`. Returns the offers in input order and
/// the non-empty lines that are not an offer (for the log).
pub fn parse_offers(stdin: &str) -> (Vec<Offer>, Vec<String>) {
    let mut offers = Vec::new();
    let mut unparsable = Vec::new();
    for line in stdin.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.trim().is_empty()) {
        match _parse_line(line) {
            Some(offer) => offers.push(offer),
            None => unparsable.push(line.to_string()),
        }
    }
    (offers, unparsable)
}

/// One offer line; `None` when it is neither a monitor nor a window line.
fn _parse_line(line: &str) -> Option<Offer> {
    if let Some(rest) = line.strip_prefix(MONITOR_PREFIX) {
        let rest = rest.trim();
        if rest.is_empty() { return None; }
        let (name, description) = rest.split_once(' ').unwrap_or((rest, ""));
        return Some(Offer::Monitor { name: name.to_string(), description: description.trim().to_string(), line: line.to_string() });
    }
    let rest = line.strip_prefix(WINDOW_PREFIX)?.strip_suffix(')')?;
    let (title, identifier) = rest.rsplit_once(" (")?;
    if identifier.is_empty() { return None; }
    Some(Offer::Window { title: title.to_string(), identifier: identifier.to_string(), line: line.to_string() })
}

/// The compositor IPC socket: `OPUSDM_COMPOSITOR_SOCKET` when set, else
/// `$XDG_RUNTIME_DIR/opusdm-compositor-$WAYLAND_DISPLAY.sock`. portal-wlr
/// does not pass the compositor's environment on, so both are tried.
pub fn chooser_socket(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |key: &str| env(key).filter(|v| !v.is_empty());
    if let Some(path) = set("OPUSDM_COMPOSITOR_SOCKET") { return Some(PathBuf::from(path)); }
    let runtime = set("XDG_RUNTIME_DIR")?;
    let display = set("WAYLAND_DISPLAY")?;
    Some(PathBuf::from(runtime).join(format!("opusdm-compositor-{display}.sock")))
}

/// The windows of a `windows/list` reply; an entry that is not an object is
/// left out.
pub fn parse_windows(reply: &Value) -> Vec<WindowInfo> {
    let Some(list) = reply.get("windows").and_then(Value::as_array) else { return Vec::new() };
    list.iter().filter(|v| v.is_object()).map(|v| WindowInfo {
        app_id: v.get("app_id").and_then(Value::as_str).unwrap_or_default().to_string(),
        desktop: v.get("desktop").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
        foreign_id: v.get("foreign_id").and_then(Value::as_str).map(str::to_string),
    }).collect()
}

/// The window whose foreign id is `identifier`.
pub fn find_window<'a>(windows: &'a [WindowInfo], identifier: &str) -> Option<&'a WindowInfo> {
    windows.iter().find(|w| w.foreign_id.as_deref() == Some(identifier))
}

/// The size "WIDTHxHEIGHT" of monitor `name` in an `outputs/list` reply:
/// its mode in the layout when enabled, else its preferred size.
pub fn monitor_size(reply: &Value, name: &str) -> Option<String> {
    let in_layout = reply.get("layout")?.get("monitors")?.as_array()?.iter()
        .find(|m| m.get("name").and_then(Value::as_str) == Some(name) && m.get("enabled").and_then(Value::as_bool) != Some(false))
        .and_then(|m| m.get("mode")).and_then(_size_pair);
    let size = in_layout.or_else(|| {
        let monitor = reply.get("monitors")?.as_array()?.iter().find(|m| m.get("name").and_then(Value::as_str) == Some(name))?;
        monitor.get("preferred").and_then(_size_pair)
    })?;
    Some(format!("{}x{}", size.0, size.1))
}

/// A `[width, height]` array.
fn _size_pair(v: &Value) -> Option<(u64, u64)> {
    let a = v.as_array()?;
    Some((a.first()?.as_u64()?, a.get(1)?.as_u64()?))
}

/// Whether `offer` matches the filter `text` (case-insensitive, every word).
pub fn matches(offer: &Offer, text: &str) -> bool {
    let line = offer.line().to_lowercase();
    text.to_lowercase().split_whitespace().all(|word| line.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| pairs.iter().find(|(key, _)| *key == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn a_monitor_and_a_window_line_are_parsed() {
        let (offers, bad) = parse_offers("Monitor: eDP-1 BOE 0x0BCA\nWindow: foot - ~ (a1b2c3)\n");
        assert!(bad.is_empty());
        assert_eq!(offers, vec![
            Offer::Monitor { name: "eDP-1".into(), description: "BOE 0x0BCA".into(), line: "Monitor: eDP-1 BOE 0x0BCA".into() },
            Offer::Window { title: "foot - ~".into(), identifier: "a1b2c3".into(), line: "Window: foot - ~ (a1b2c3)".into() },
        ]);
    }

    #[test]
    fn a_title_with_parentheses_keeps_them() {
        let (offers, _) = parse_offers("Window: f(x) (id9)\n");
        assert_eq!(offers, vec![Offer::Window { title: "f(x)".into(), identifier: "id9".into(), line: "Window: f(x) (id9)".into() }]);
    }

    #[test]
    fn an_empty_stdin_has_no_offers() {
        assert_eq!(parse_offers(""), (Vec::new(), Vec::new()));
        assert_eq!(parse_offers("\n\n"), (Vec::new(), Vec::new()));
    }

    #[test]
    fn garbage_goes_to_the_unparsable_list() {
        let (offers, bad) = parse_offers("garbage\nWindow: no id\nMonitor: eDP-1\n");
        assert_eq!(bad, vec!["garbage".to_string(), "Window: no id".to_string()]);
        assert_eq!(offers.len(), 1);
    }

    #[test]
    fn the_socket_comes_from_the_override() {
        let env = env_of(&[("OPUSDM_COMPOSITOR_SOCKET", "/tmp/x.sock")]);
        assert_eq!(chooser_socket(&env), Some(PathBuf::from("/tmp/x.sock")));
    }

    #[test]
    fn the_socket_is_found_from_the_runtime_dir_and_the_display() {
        let env = env_of(&[("XDG_RUNTIME_DIR", "/run/user/1000"), ("WAYLAND_DISPLAY", "wayland-1")]);
        assert_eq!(chooser_socket(&env), Some(PathBuf::from("/run/user/1000/opusdm-compositor-wayland-1.sock")));
    }

    #[test]
    fn a_missing_variable_gives_no_socket() {
        assert_eq!(chooser_socket(&env_of(&[("XDG_RUNTIME_DIR", "/run/user/1000")])), None);
        assert_eq!(chooser_socket(&env_of(&[("WAYLAND_DISPLAY", "wayland-1")])), None);
        assert_eq!(chooser_socket(&env_of(&[])), None);
    }

    #[test]
    fn a_window_is_found_by_its_foreign_id() {
        let reply = json!({"windows": [{"id": 1, "app_id": "foot", "desktop": 2, "foreign_id": "x1"}, {"id": 2, "app_id": "a"}]});
        let windows = parse_windows(&reply);
        assert_eq!(find_window(&windows, "x1").map(|w| (w.app_id.as_str(), w.desktop)), Some(("foot", 2)));
        assert_eq!(find_window(&windows, "nope"), None);
    }

    #[test]
    fn a_monitor_size_comes_from_the_layout_then_the_preferred_mode() {
        let reply = json!({"monitors": [{"name": "A", "preferred": [800, 600]}, {"name": "B", "preferred": [1024, 768]}],
            "layout": {"monitors": [{"name": "A", "enabled": true, "mode": [1920, 1080]}, {"name": "B", "enabled": false, "mode": [1, 1]}]}});
        assert_eq!(monitor_size(&reply, "A").as_deref(), Some("1920x1080"));
        assert_eq!(monitor_size(&reply, "B").as_deref(), Some("1024x768"));
        assert_eq!(monitor_size(&reply, "C"), None);
    }

    #[test]
    fn the_filter_matches_every_word_ignoring_case() {
        let (offers, _) = parse_offers("Window: Foot - ~ (x1)\n");
        assert!(matches(&offers[0], "foot x1"));
        assert!(matches(&offers[0], ""));
        assert!(!matches(&offers[0], "firefox"));
    }
}
