//! Wrapping of an agent command so the shell reports when it is done.

use std::path::Path;

use crate::quote::shell_quote;

/// The kind of shell the terminal runs, which decides the wrapping syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    /// Bash, zsh, sh and any other POSIX-like shell.
    Posix,
    /// The fish shell (`begin ... end`, `$status`).
    Fish,
}

impl ShellKind {
    /// Detect the kind from a shell path or name: a basename of `fish` is
    /// `Fish`, anything else is `Posix`.
    pub fn detect(shell: &str) -> ShellKind {
        let base = Path::new(shell).file_name().and_then(|n| n.to_str()).unwrap_or(shell);
        if base == "fish" { ShellKind::Fish } else { ShellKind::Posix }
    }
}

/// The text the screen reader looks for in the echoed rows: exactly
/// `--agent-done <id> ` (with a trailing space).
pub fn helper_marker(id: u64) -> String {
    format!("--agent-done {id} ")
}

/// Wrap `command` so that, once it ends, the helper `helper_exe` is run with
/// the id, the socket path and the exit status. The text has no final
/// newline: the caller types Enter separately.
pub fn wrap_command(kind: ShellKind, command: &str, helper_exe: &Path, socket: &Path, id: u64) -> String {
    let exe = shell_quote(&helper_exe.to_string_lossy());
    let sock = shell_quote(&socket.to_string_lossy());
    let marker = helper_marker(id);
    match kind {
        ShellKind::Posix => format!("{{ {command}\n}}; {exe} {marker}{sock} $?"),
        ShellKind::Fish => format!("begin; {command}\nend; {exe} {marker}{sock} $status"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(kind: ShellKind, cmd: &str) -> String {
        wrap_command(kind, cmd, Path::new("/p/opusdm-terminal"), Path::new("/run/s.sock"), 7)
    }

    #[test]
    fn posix_wrapping_puts_the_trailer_on_its_own_line() {
        assert_eq!(
            wrap(ShellKind::Posix, "ls -l"),
            "{ ls -l\n}; /p/opusdm-terminal --agent-done 7 /run/s.sock $?"
        );
    }

    #[test]
    fn fish_uses_begin_end_and_status() {
        assert_eq!(
            wrap(ShellKind::Fish, "ls -l"),
            "begin; ls -l\nend; /p/opusdm-terminal --agent-done 7 /run/s.sock $status"
        );
    }

    #[test]
    fn a_trailing_comment_cannot_swallow_the_trailer() {
        for kind in [ShellKind::Posix, ShellKind::Fish] {
            let w = wrap(kind, "ls # list");
            let line = w.lines().nth(1).unwrap();
            assert!(line.contains("--agent-done"), "{w}");
            assert!(!line.contains('#'), "{w}");
        }
    }

    #[test]
    fn a_heredoc_command_is_kept_intact() {
        let cmd = "cat <<EOF\nhello\nEOF";
        let w = wrap(ShellKind::Posix, cmd);
        assert!(w.starts_with("{ cat <<EOF\nhello\nEOF\n}; "), "{w}");
    }

    #[test]
    fn paths_with_spaces_are_quoted() {
        let w = wrap_command(
            ShellKind::Posix,
            "true",
            Path::new("/opt/my dir/term"),
            Path::new("/run/it's.sock"),
            3,
        );
        assert!(w.contains("'/opt/my dir/term' --agent-done 3 "), "{w}");
        assert!(w.contains(r"'/run/it'\''s.sock' $?"), "{w}");
    }

    #[test]
    fn the_wrapped_line_contains_the_helper_marker() {
        for kind in [ShellKind::Posix, ShellKind::Fish] {
            assert!(wrap(kind, "ls").contains(&helper_marker(7)));
        }
        assert_eq!(helper_marker(7), "--agent-done 7 ");
    }

    #[test]
    fn detect_reads_the_basename() {
        assert_eq!(ShellKind::detect("/usr/bin/fish"), ShellKind::Fish);
        assert_eq!(ShellKind::detect("fish"), ShellKind::Fish);
        assert_eq!(ShellKind::detect("/bin/zsh"), ShellKind::Posix);
        assert_eq!(ShellKind::detect("/bin/bash"), ShellKind::Posix);
        assert_eq!(ShellKind::detect("/opt/fish/bash"), ShellKind::Posix);
    }
}
