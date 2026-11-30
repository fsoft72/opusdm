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

/// The first dangling symbolic link among `target` and its ancestors under
/// `root`. A dangling link has no real location to check, so it is never
/// followed, wherever it points.
fn _dangling_link(root: &Path, target: &Path) -> Option<PathBuf> {
    target
        .ancestors()
        .take_while(|ancestor| ancestor.starts_with(root))
        .find(|ancestor| std::fs::symlink_metadata(ancestor).is_ok_and(|meta| meta.file_type().is_symlink()) && ancestor.canonicalize().is_err())
        .map(Path::to_path_buf)
}

/// Validates a path sent by the agent and returns its normalized form.
///
/// The path must be absolute, must stay inside `cwd` after normalization
/// (`..` cannot climb out), must not go through a dangling symbolic link,
/// and its real location (symlinks resolved) must stay inside the real
/// `cwd` too.
pub fn resolve_in_cwd(cwd: &Path, path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() { return Err(format!("path must be absolute: {}", path.display())); }
    let target = _normalize(path)?;
    let root = _normalize(cwd)?;
    if !target.starts_with(&root) { return Err(format!("path is outside the session directory {}: {}", root.display(), path.display())); }
    if let Some(link) = _dangling_link(&root, &target) {
        return Err(format!("path goes through a dangling symbolic link {}: {}", link.display(), path.display()));
    }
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

/// Writes `content` to the file `path` named by the agent, inside `cwd`
/// only (see [`resolve_in_cwd`]), creating the missing parent directories.
/// The file is opened with `O_NOFOLLOW`: a symbolic link as the last
/// component is never written through, not even one planted after the check.
/// Returns the written path.
pub fn write_in_cwd(cwd: &Path, path: &Path, content: &str) -> Result<PathBuf, String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let target = resolve_in_cwd(cwd, path)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    let opened = std::fs::OpenOptions::new().write(true).create(true).truncate(true).custom_flags(libc::O_NOFOLLOW).open(&target);
    let mut file = match opened {
        Ok(file) => file,
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => return Err(format!("refusing to write through a symbolic link: {}", target.display())),
        Err(err) => return Err(format!("cannot write {}: {err}", target.display())),
    };
    file.write_all(content.as_bytes()).map_err(|err| format!("cannot write {}: {err}", target.display()))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A temp base with an empty `ws` cwd and an `outside` directory.
    fn layout() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let base = tempfile::tempdir().unwrap();
        let cwd = base.path().join("ws");
        let outside = base.path().join("outside");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&outside).unwrap();
        (base, cwd, outside)
    }

    #[test]
    fn a_dangling_link_to_an_outside_file_is_refused_for_write() {
        let (_base, cwd, outside) = layout();
        std::os::unix::fs::symlink(outside.join("pwned.txt"), cwd.join("evil")).unwrap();
        let err = write_in_cwd(&cwd, &cwd.join("evil"), "x").unwrap_err();
        assert!(err.contains("link"), "{err}");
        assert!(!outside.join("pwned.txt").exists());
    }

    #[test]
    fn a_dangling_link_inside_the_cwd_is_refused_too() {
        // Rule: a dangling link is never followed, wherever it points.
        let (_base, cwd, _outside) = layout();
        std::os::unix::fs::symlink(cwd.join("missing.txt"), cwd.join("alias")).unwrap();
        let err = write_in_cwd(&cwd, &cwd.join("alias"), "x").unwrap_err();
        assert!(err.contains("dangling"), "{err}");
        assert!(!cwd.join("missing.txt").exists());
        let err = resolve_in_cwd(&cwd, &cwd.join("alias")).unwrap_err();
        assert!(err.contains("dangling"), "{err}");
    }

    #[test]
    fn a_dangling_directory_link_in_the_middle_is_refused() {
        let (_base, cwd, outside) = layout();
        std::os::unix::fs::symlink(outside.join("newdir"), cwd.join("dir")).unwrap();
        assert!(write_in_cwd(&cwd, &cwd.join("dir/f.txt"), "x").is_err());
        assert!(!outside.join("newdir").exists());
    }

    #[test]
    fn a_live_link_to_an_outside_file_is_refused_for_write() {
        let (_base, cwd, outside) = layout();
        fs::write(outside.join("target.txt"), "keep").unwrap();
        std::os::unix::fs::symlink(outside.join("target.txt"), cwd.join("live")).unwrap();
        assert!(write_in_cwd(&cwd, &cwd.join("live"), "x").is_err());
        assert_eq!(fs::read_to_string(outside.join("target.txt")).unwrap(), "keep");
    }

    #[test]
    fn a_live_link_to_an_inside_file_is_refused_for_write_but_resolves() {
        // The write opens with O_NOFOLLOW, so even a link inside the cwd is
        // not written through; reads may follow it (it resolves inside).
        let (_base, cwd, _outside) = layout();
        fs::write(cwd.join("real.txt"), "real").unwrap();
        std::os::unix::fs::symlink(cwd.join("real.txt"), cwd.join("alias")).unwrap();
        assert!(resolve_in_cwd(&cwd, &cwd.join("alias")).is_ok());
        assert!(write_in_cwd(&cwd, &cwd.join("alias"), "x").is_err());
        assert_eq!(fs::read_to_string(cwd.join("real.txt")).unwrap(), "real");
    }

    #[test]
    fn a_new_file_in_a_new_or_existing_subdirectory_is_written() {
        let (_base, cwd, _outside) = layout();
        fs::create_dir_all(cwd.join("sub")).unwrap();
        assert_eq!(write_in_cwd(&cwd, &cwd.join("sub/new.txt"), "one").unwrap(), cwd.join("sub/new.txt"));
        assert_eq!(fs::read_to_string(cwd.join("sub/new.txt")).unwrap(), "one");
        write_in_cwd(&cwd, &cwd.join("sub/new.txt"), "two").unwrap();
        assert_eq!(fs::read_to_string(cwd.join("sub/new.txt")).unwrap(), "two");
        write_in_cwd(&cwd, &cwd.join("a/b/c.txt"), "deep").unwrap();
        assert_eq!(fs::read_to_string(cwd.join("a/b/c.txt")).unwrap(), "deep");
    }

    #[test]
    fn a_read_of_a_dangling_link_is_a_clear_error() {
        let (_base, cwd, outside) = layout();
        std::os::unix::fs::symlink(outside.join("nothing.txt"), cwd.join("ghost")).unwrap();
        let err = resolve_in_cwd(&cwd, &cwd.join("ghost")).unwrap_err();
        assert!(err.contains("dangling") && err.contains("ghost"), "{err}");
    }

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
