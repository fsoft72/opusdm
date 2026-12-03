//! Pure text checks shared by the agent modules: which characters are never
//! typed into a shell nor shown in a widget, and how agent-supplied text is
//! shortened before it reaches a log.

/// Characters of agent text kept in a log line (see [`log_excerpt`]).
pub const LOG_EXCERPT_CHARS: usize = 40;

/// True for a bidirectional override or isolate character (U+202A to
/// U+202E, U+2066 to U+2069): it reorders the text around it, so a command
/// shown with one can look different from what the shell runs.
pub fn is_bidi_control(c: char) -> bool {
    matches!(c as u32, 0x202a..=0x202e | 0x2066..=0x2069)
}

/// True for the characters that are never typed into the owner's shell nor
/// shown in a widget: NUL and every other C0 control but tab and newline,
/// DEL, the C1 controls (U+0080 to U+009F) and the bidirectional overrides
/// ([`is_bidi_control`]). Tab stays allowed: heredocs and Makefile snippets
/// need it.
pub fn is_unsafe_char(c: char) -> bool {
    let code = c as u32;
    (code < 0x20 && c != '\t' && c != '\n') || code == 0x7f || (0x80..=0x9f).contains(&code) || is_bidi_control(c)
}

/// A short, safe form of agent-supplied `text` for a log line: its length
/// in bytes and its first `LOG_EXCERPT_CHARS` characters, quoted and
/// escaped, with an ellipsis when cut. Commands may hold tokens, so the
/// full text is never logged.
pub fn log_excerpt(text: &str) -> String {
    let head: String = text.chars().take(LOG_EXCERPT_CHARS).collect();
    let cut = if head.len() < text.len() { "..." } else { "" };
    format!("{} bytes, {:?}{cut}", text.len(), head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_and_bidi_overrides_are_unsafe_but_tab_and_newline_are_not() {
        for c in ['\0', '\r', '\x1b', '\x7f', '\u{85}', '\u{9f}', '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}'] {
            assert!(is_unsafe_char(c), "U+{:04X}", c as u32);
        }
        for c in ['\t', '\n', ' ', 'a', '\u{e8}', '\u{a0}', '\u{2029}', '\u{202f}', '\u{2065}', '\u{206a}', '\u{200f}'] {
            assert!(!is_unsafe_char(c), "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn a_log_excerpt_keeps_the_length_and_the_head_only() {
        assert_eq!(log_excerpt("ls -l"), r#"5 bytes, "ls -l""#);
        let long = format!("curl -H 'Authorization: Bearer {}'", "s".repeat(60));
        let excerpt = log_excerpt(&long);
        assert!(excerpt.starts_with(&format!("{} bytes, ", long.len())), "{excerpt}");
        assert!(excerpt.ends_with("...") && !excerpt.contains(&"s".repeat(20)), "{excerpt}");
        assert_eq!(log_excerpt("a\nb\x1b"), r#"4 bytes, "a\nb\u{1b}""#);
    }
}
