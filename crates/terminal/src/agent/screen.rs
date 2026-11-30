//! Pure helpers that turn the rows of the VTE buffer into the output of an agent command.

/// Maximum number of output lines handed to the agent.
pub const OUTPUT_LINE_CAP: usize = 2000;

/// Where the typed block of an agent command started in the buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartMark {
    /// Row index (into the rows slice) of the first row of the typed block.
    pub row: usize,
    /// Text of that row, used to find it again when the rows shifted.
    pub text: String,
}

/// The output of a command, as read from the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    /// The output lines joined with `\n`.
    pub text: String,
    /// True when lines were lost (start row not found, or more than the cap).
    pub truncated: bool,
}

/// Finds the start row: `mark.row` when it still holds the text, else the last row with that text.
fn _find_start(rows: &[String], mark: &StartMark) -> Option<usize> {
    if rows.get(mark.row) == Some(&mark.text) {
        return Some(mark.row);
    }
    rows.iter().rposition(|r| *r == mark.text)
}

/// True when a row is empty or only whitespace.
fn _is_blank(row: &str) -> bool {
    row.trim().is_empty()
}

/// Joins the rows, trims the trailing empty ones and applies the cap.
fn _finish(body: &[String], cap: usize, mut truncated: bool) -> Captured {
    let mut end = body.len();
    while end > 0 && _is_blank(&body[end - 1]) {
        end -= 1;
    }
    let mut lines = &body[..end];
    if lines.len() > cap {
        lines = &lines[lines.len() - cap..];
        truncated = true;
    }
    Captured { text: lines.join("\n"), truncated }
}

/// Extracts the output of a command from the buffer rows (top of the scrollback to the cursor row).
///
/// The echo of the typed block (up to the first row holding `helper_marker`) and the new prompt
/// (the last non-empty row) are dropped; at most `cap` lines are kept, from the tail.
pub fn extract_output(rows: &[String], mark: &StartMark, helper_marker: &str, cap: usize) -> Captured {
    let prompt = rows.iter().rposition(|r| !_is_blank(r)).unwrap_or(0);
    let Some(start) = _find_start(rows, mark) else {
        return _finish(&rows[..prompt], cap, true);
    };
    let begin = match rows[start..].iter().position(|r| r.contains(helper_marker)) {
        Some(offset) => start + offset + 1,
        None => start + 1,
    };
    if begin >= prompt {
        return Captured { text: String::new(), truncated: false };
    }
    _finish(&rows[begin..prompt], cap, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARKER: &str = "--agent-done 7 ";

    fn rows(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn mark(row: usize, text: &str) -> StartMark {
        StartMark { row, text: text.to_string() }
    }

    fn session() -> Vec<String> {
        rows(&[
            "old stuff",
            "fabio@host:~$ { echo hi",
            "> }; /p/opusdm-terminal --agent-done 7 /run/s.sock $?",
            "hi",
            "there",
            "fabio@host:~$ ",
            "",
            "",
        ])
    }

    #[test]
    fn finds_the_output_between_echo_and_prompt() {
        let c = extract_output(&session(), &mark(1, "fabio@host:~$ { echo hi"), MARKER, 100);
        assert_eq!(c, Captured { text: "hi\nthere".into(), truncated: false });
    }

    #[test]
    fn row_shift_is_recovered_by_searching_backwards() {
        let c = extract_output(&session(), &mark(0, "fabio@host:~$ { echo hi"), MARKER, 100);
        assert_eq!(c.text, "hi\nthere");
        assert!(!c.truncated);
    }

    #[test]
    fn a_missing_start_row_returns_the_tail_truncated() {
        let c = extract_output(&session(), &mark(1, "gone"), MARKER, 3);
        assert_eq!(c.text, "> }; /p/opusdm-terminal --agent-done 7 /run/s.sock $?\nhi\nthere");
        assert!(c.truncated);
    }

    #[test]
    fn output_over_the_cap_keeps_the_tail() {
        let mut v = vec!["$ cmd".to_string(), format!("x {MARKER}y")];
        v.extend((1..=10).map(|i| format!("l{i}")));
        v.push("$ ".to_string());
        let c = extract_output(&v, &mark(0, "$ cmd"), MARKER, 3);
        assert_eq!(c.text, "l8\nl9\nl10");
        assert!(c.truncated);
    }

    #[test]
    fn a_command_with_no_output_gives_empty_text() {
        let v = rows(&["$ true", &format!("> {MARKER}x"), "$ ", ""]);
        let c = extract_output(&v, &mark(0, "$ true"), MARKER, 100);
        assert_eq!(c, Captured { text: String::new(), truncated: false });
    }

    #[test]
    fn a_multi_line_echo_is_skipped_up_to_the_helper_marker() {
        let v = rows(&["$ { a", "> b", &format!("> {MARKER}z"), "out", "$ "]);
        let c = extract_output(&v, &mark(0, "$ { a"), MARKER, 100);
        assert_eq!(c.text, "out");
    }

    #[test]
    fn the_marker_inside_the_output_does_not_end_the_echo_early() {
        let v = rows(&["$ c", &format!("> {MARKER}z"), &format!("out {MARKER}"), "more", "$ "]);
        let c = extract_output(&v, &mark(0, "$ c"), MARKER, 100);
        assert_eq!(c.text, format!("out {MARKER}\nmore"));
    }
}
