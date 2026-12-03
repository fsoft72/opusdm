//! The last choice, remembered for a short time so that a second chooser
//! started right after the first (Brave and Chrome open two portal sessions
//! for one "share") preselects the same row. It never chooses by itself.

use crate::lines::Offer;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A choice older than this is ignored.
pub const LAST_CHOICE_WINDOW: Duration = Duration::from_secs(30);

/// File name inside `$XDG_RUNTIME_DIR` (a tmpfs, mode 0700 directory).
const LAST_CHOICE_FILE: &str = "opusdm-share-chooser.last";

/// Seconds since the Unix epoch of `now`; 0 when the clock is before it.
pub fn unix_secs(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Where the last choice is kept: `None` without `XDG_RUNTIME_DIR`.
pub fn path(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    env("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join(LAST_CHOICE_FILE))
}

/// The file content for `line` chosen at `now_secs`: seconds, newline, line.
pub fn encode(now_secs: u64, line: &str) -> String {
    format!("{now_secs}\n{line}\n")
}

/// The line stored in `content` when it is younger than the window at
/// `now_secs`. `None` for a malformed, empty, future or stale content.
pub fn fresh_line(content: &str, now_secs: u64) -> Option<&str> {
    let (stamp, rest) = content.split_once('\n')?;
    let stamp: u64 = stamp.trim().parse().ok()?;
    let line = rest.trim_end_matches(['\n', '\r']);
    if line.is_empty() || stamp > now_secs || now_secs - stamp > LAST_CHOICE_WINDOW.as_secs() { return None; }
    Some(line)
}

/// Index in `offers` of the row to preselect: the one whose line equals the
/// fresh remembered line.
pub fn preselect(content: &str, now_secs: u64, offers: &[Offer]) -> Option<usize> {
    let line = fresh_line(content, now_secs)?;
    offers.iter().position(|o| o.line() == line)
}

/// Read the remembered choice and return the index to preselect in `offers`.
/// Every miss is a debug line, never an error.
pub fn load(env: &dyn Fn(&str) -> Option<String>, offers: &[Offer]) -> Option<usize> {
    let Some(path) = path(env) else {
        opusdm_ipc::debug_log!(crate::LOG_TAG, "no XDG_RUNTIME_DIR: no last choice");
        return None;
    };
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) => {
            opusdm_ipc::debug_log!(crate::LOG_TAG, "no last choice ({}): {e}", path.display());
            return None;
        }
    };
    let index = preselect(&content, unix_secs(SystemTime::now()), offers);
    if index.is_none() { opusdm_ipc::debug_log!(crate::LOG_TAG, "the last choice is stale, malformed or not offered now: first row"); }
    index
}

/// Remember `line` as the last choice (file mode 0600). A failure is logged
/// and never fatal.
pub fn save(env: &dyn Fn(&str) -> Option<String>, line: &str) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let Some(path) = path(env) else {
        opusdm_ipc::debug_log!(crate::LOG_TAG, "no XDG_RUNTIME_DIR: the choice is not remembered");
        return;
    };
    let text = encode(unix_secs(SystemTime::now()), line);
    let result = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path).and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) = result { opusdm_ipc::err_log!(crate::LOG_TAG, "cannot remember the choice in {}: {e}", path.display()); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines::parse_offers;

    fn offers() -> Vec<Offer> {
        parse_offers("Monitor: M1 x\nWindow: foot (a)\n").0
    }

    #[test]
    fn a_fresh_choice_that_is_offered_is_preselected() {
        assert_eq!(preselect(&encode(100, "Window: foot (a)"), 110, &offers()), Some(1));
    }

    #[test]
    fn the_window_edge_is_still_fresh_and_one_second_later_is_stale() {
        assert_eq!(preselect(&encode(100, "Monitor: M1 x"), 130, &offers()), Some(0));
        assert_eq!(preselect(&encode(100, "Monitor: M1 x"), 131, &offers()), None);
    }

    #[test]
    fn a_line_that_is_not_offered_any_more_is_ignored() {
        assert_eq!(preselect(&encode(100, "Window: gone (z)"), 101, &offers()), None);
    }

    #[test]
    fn a_choice_from_the_future_is_ignored() {
        assert_eq!(preselect(&encode(200, "Monitor: M1 x"), 100, &offers()), None);
    }

    #[test]
    fn malformed_content_is_ignored() {
        for bad in ["", "\n", "abc\nMonitor: M1 x\n", "100", "100\n", "100\n\n", "-5\nMonitor: M1 x\n"] {
            assert_eq!(preselect(bad, 101, &offers()), None, "{bad:?}");
        }
    }

    #[test]
    fn the_path_needs_a_runtime_dir() {
        assert_eq!(path(&|_| None), None);
        assert_eq!(path(&|_| Some(String::new())), None);
        assert_eq!(path(&|_| Some("/run/x".into())), Some(PathBuf::from("/run/x/opusdm-share-chooser.last")));
    }

    #[test]
    fn save_then_load_round_trips_with_mode_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("odm-last-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_string_lossy().to_string();
        let env = move |k: &str| (k == "XDG_RUNTIME_DIR").then(|| d.clone());
        save(&env, "Window: foot (a)");
        assert_eq!(load(&env, &offers()), Some(1));
        let mode = std::fs::metadata(path(&env).unwrap()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
