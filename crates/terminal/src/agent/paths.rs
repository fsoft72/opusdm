//! Path guard for the file requests of the agent (`fs/read_text_file`,
//! `fs/write_text_file`): the agent may only touch files under the session
//! cwd. Mirrors lapce `goldenide-proxy/src/agent/paths.rs`.

use std::path::{Component, Path, PathBuf};

/// Normalizes `path` lexically (no filesystem access): drops `.` and resolves
/// `..`. Fails when a `..` would climb above the root.
fn _normalize(path: &Path) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() { return Err(format!("path climbs above the root: {}", path.display())); }
            }
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}

/// The real location of `path`: the deepest existing ancestor is
/// canonicalized (symlinks resolved) and the missing tail appended as is.
fn _canonical_prefix(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut current = path;
    loop {
        if let Ok(real) = current.canonicalize() { return tail.iter().rev().fold(real, |acc, name| acc.join(name)); }
        let (Some(parent), Some(name)) = (current.parent(), current.file_name()) else { return path.to_path_buf() };
        tail.push(name.to_owned());
        current = parent;
    }
}

/// Validates a path sent by the agent and returns its normalized form.
///
/// The path must be absolute, must stay inside `cwd` after normalization
/// (`..` cannot climb out), and its real location (symlinks resolved) must
/// stay inside the real `cwd` too.
pub fn resolve_in_cwd(cwd: &Path, path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() { return Err(format!("path must be absolute: {}", path.display())); }
    let target = _normalize(path)?;
    let root = _normalize(cwd)?;
    if !target.starts_with(&root) { return Err(format!("path is outside the session directory {}: {}", root.display(), path.display())); }
    if !_canonical_prefix(&target).starts_with(_canonical_prefix(&root)) {
        return Err(format!("path escapes the session directory through a link: {}", path.display()));
    }
    Ok(target)
}

/// Returns `limit` lines of `content` starting at the 1-based `line`.
/// `line == 0` counts as the first line; a missing bound means no bound.
pub fn slice_lines(content: &str, line: Option<u32>, limit: Option<u32>) -> String {
    if line.is_none() && limit.is_none() { return content.to_string(); }
    let skip = line.unwrap_or(1).saturating_sub(1) as usize;
    let take = limit.map_or(usize::MAX, |l| l as usize);
    content.split_inclusive('\n').skip(skip).take(take).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_file_inside_the_cwd_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let ok = resolve_in_cwd(dir.path(), &dir.path().join("src/./main.rs")).unwrap();
        assert_eq!(ok, dir.path().join("src/main.rs"));
    }

    #[test]
    fn a_relative_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(resolve_in_cwd(dir.path(), Path::new("src/main.rs")).is_err());
    }

    #[test]
    fn a_parent_dir_escape_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(resolve_in_cwd(dir.path(), &dir.path().join("../outside.txt")).is_err());
        assert!(resolve_in_cwd(dir.path(), Path::new("/etc/passwd")).is_err());
    }

    #[test]
    fn a_sibling_sharing_the_prefix_is_refused() {
        let base = tempfile::tempdir().unwrap();
        let cwd = base.path().join("ws");
        let evil = base.path().join("ws-evil");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&evil).unwrap();
        assert!(resolve_in_cwd(&cwd, &evil.join("a.txt")).is_err());
    }

    #[test]
    fn a_symlink_escape_is_refused() {
        let base = tempfile::tempdir().unwrap();
        let cwd = base.path().join("ws");
        let outside = base.path().join("outside");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, cwd.join("link")).unwrap();
        let err = resolve_in_cwd(&cwd, &cwd.join("link/secret.txt")).unwrap_err();
        assert!(err.contains("link"), "{err}");
    }

    #[test]
    fn slice_lines_applies_line_and_limit() {
        assert_eq!(slice_lines("a\nb\nc\n", None, None), "a\nb\nc\n");
        assert_eq!(slice_lines("a\nb\nc\nd\n", Some(2), Some(2)), "b\nc\n");
        assert_eq!(slice_lines("a\nb\n", Some(0), Some(1)), "a\n");
        assert_eq!(slice_lines("a\nb\n", Some(9), None), "");
    }
}
