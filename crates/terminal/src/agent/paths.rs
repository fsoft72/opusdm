//! Path guard for the file requests of the agent (`fs/read_text_file`,
//! `fs/write_text_file`): the agent may only touch files under the root
//! given at each request, the directory of the active shell (see
//! [`FileRoot`]). Mirrors lapce `goldenide-proxy/src/agent/paths.rs`.

use std::fs::File;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::guard::is_safe_directory;

/// Largest file the agent may read, and largest content it may write, in
/// bytes (8 MiB). A bigger file would grow the terminal process, which holds
/// all of the owner's shells, so it is refused with a clear error.
pub const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
/// Flags of every open done for the agent: never follow a link as the last
/// component, never block (a FIFO with no peer would block `open()`), and do
/// not leak the descriptor into the shells.
const OPEN_FLAGS: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;

/// What the agent is told when a file request leaves the root.
const ASK_FIRST: &str = "ask the user before working outside it";

/// The directory the file requests of the agent are confined to. It starts
/// as the directory the session started in and follows the active shell
/// directory: the GTK side moves it ([`FileRoot::follow`]), the session
/// thread reads it at every request ([`FileRoot::get`]). The lock is held
/// only to copy or replace the path, never across an `await`.
#[derive(Debug, Clone)]
pub struct FileRoot {
    /// The current root, shared by every clone.
    dir: Arc<Mutex<PathBuf>>,
}

impl FileRoot {
    /// A root at `dir`.
    pub fn new(dir: PathBuf) -> Self {
        FileRoot { dir: Arc::new(Mutex::new(dir)) }
    }

    /// The current root (a poisoned lock is recovered: a panic elsewhere
    /// must not stop the file requests).
    pub fn get(&self) -> PathBuf {
        self.dir.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// Moves the root to the active shell directory `dir`. Returns whether
    /// it changed. An unknown (`None`), relative or unsafe directory (see
    /// [`is_safe_directory`]) keeps the current root and returns why, for
    /// the caller to log: the root is never widened to anything else.
    pub fn follow(&self, dir: Option<&Path>) -> Result<bool, String> {
        let dir = dir.ok_or("the active shell directory is unknown")?;
        if !dir.is_absolute() { return Err(format!("the active shell directory {dir:?} is not absolute")); }
        if !is_safe_directory(dir) { return Err(format!("the active shell directory {dir:?} is not UTF-8 or holds a control character or a line separator")); }
        let mut current = self.dir.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if current.as_path() == dir { return Ok(false); }
        *current = dir.to_path_buf();
        Ok(true)
    }
}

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
    if !target.starts_with(&root) { return Err(format!("path is outside the active shell directory {}, {ASK_FIRST}: {}", root.display(), path.display())); }
    if let Some(link) = _dangling_link(&root, &target) {
        return Err(format!("path goes through a dangling symbolic link {}: {}", link.display(), path.display()));
    }
    if !_canonical_prefix(&target).starts_with(_canonical_prefix(&root)) {
        return Err(format!("path escapes the active shell directory {} through a link, {ASK_FIRST}: {}", root.display(), path.display()));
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

/// Refuses `path` when something already there is not a regular file. A
/// missing file is fine (a write creates it). Checked before the open so a
/// device or FIFO is not even opened when it is there from the start.
fn _refuse_special(path: &Path) -> Result<(), String> {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return Ok(()) };
    if meta.file_type().is_symlink() { return Err(format!("refusing to follow a symbolic link: {}", path.display())); }
    if !meta.is_file() { return Err(format!("not a regular file: {}", path.display())); }
    Ok(())
}

/// Checks the opened `file` (fstat, so no race with the path): it must be a
/// regular file no larger than `MAX_READ_BYTES`.
fn _check_opened(file: &File, path: &Path, check_size: bool) -> Result<(), String> {
    let meta = file.metadata().map_err(|err| format!("cannot stat {}: {err}", path.display()))?;
    if !meta.is_file() { return Err(format!("not a regular file: {}", path.display())); }
    if check_size && meta.len() > MAX_READ_BYTES {
        return Err(format!("file too large ({} bytes, the limit is {MAX_READ_BYTES}): {}", meta.len(), path.display()));
    }
    Ok(())
}

/// Turns an `open()` failure on `path` into a clear message.
fn _open_error(err: std::io::Error, verb: &str, path: &Path) -> String {
    match err.raw_os_error() {
        Some(libc::ELOOP) => format!("refusing to {verb} through a symbolic link: {}", path.display()),
        Some(libc::ENXIO) => format!("not a regular file (a FIFO or socket with no peer): {}", path.display()),
        _ => format!("cannot {verb} {}: {err}", path.display()),
    }
}

/// Reads the text file `path` named by the agent, inside `cwd` only (see
/// [`resolve_in_cwd`]), and returns `limit` lines from the 1-based `line`.
///
/// A live link that resolves inside the cwd is followed (the real path is
/// opened, with `O_NOFOLLOW`). Only a regular file of at most
/// `MAX_READ_BYTES` is read, and the read itself stops after that many
/// bytes, so a file that grows meanwhile cannot fill the memory. A file that
/// is not UTF-8 is refused with a clear error.
pub fn read_in_cwd(cwd: &Path, path: &Path, line: Option<u32>, limit: Option<u32>) -> Result<String, String> {
    let target = resolve_in_cwd(cwd, path)?;
    let real = target.canonicalize().map_err(|err| format!("cannot read {}: {err}", target.display()))?;
    _refuse_special(&real)?;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(OPEN_FLAGS).open(&real).map_err(|err| _open_error(err, "read", &real))?;
    _check_opened(&file, &real, true)?;
    let mut bytes = Vec::new();
    file.take(MAX_READ_BYTES + 1).read_to_end(&mut bytes).map_err(|err| format!("cannot read {}: {err}", real.display()))?;
    if bytes.len() as u64 > MAX_READ_BYTES {
        return Err(format!("file too large (it grew past the limit of {MAX_READ_BYTES} bytes while read): {}", real.display()));
    }
    let content = String::from_utf8(bytes)
        .map_err(|err| format!("not a UTF-8 text file (invalid byte at offset {}): {}", err.utf8_error().valid_up_to(), real.display()))?;
    Ok(slice_lines(&content, line, limit))
}

/// Writes `content` to the file `path` named by the agent, inside `cwd`
/// only (see [`resolve_in_cwd`]), creating the missing parent directories.
/// The file is opened with `O_NOFOLLOW`: a symbolic link as the last
/// component is never written through, not even one planted after the check.
/// Only a regular file is written (`O_NONBLOCK` keeps a FIFO from blocking
/// the open, `fstat` refuses it), and content larger than `MAX_READ_BYTES`
/// is refused. Returns the written path.
pub fn write_in_cwd(cwd: &Path, path: &Path, content: &str) -> Result<PathBuf, String> {
    use std::io::Write;
    if content.len() as u64 > MAX_READ_BYTES {
        return Err(format!("content too large ({} bytes, the limit is {MAX_READ_BYTES}): {}", content.len(), path.display()));
    }
    let target = resolve_in_cwd(cwd, path)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    _refuse_special(&target).map_err(|err| if err.contains("symbolic link") { format!("refusing to write through a symbolic link: {}", target.display()) } else { err })?;
    let opened = std::fs::OpenOptions::new().write(true).create(true).custom_flags(OPEN_FLAGS).open(&target);
    let mut file = opened.map_err(|err| _open_error(err, "write", &target))?;
    _check_opened(&file, &target, false)?;
    file.set_len(0).map_err(|err| format!("cannot truncate {}: {err}", target.display()))?;
    file.write_all(content.as_bytes()).map_err(|err| format!("cannot write {}: {err}", target.display()))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_file_root_set_from_another_thread_is_seen_by_the_next_request() {
        let (_base, cwd, outside) = layout();
        fs::write(outside.join("note.txt"), "moved").unwrap();
        let root = FileRoot::new(cwd.clone());
        let other = root.clone();
        let target = outside.clone();
        std::thread::spawn(move || other.follow(Some(&target))).join().unwrap().unwrap();
        assert_eq!(root.get(), outside);
        assert_eq!(read_in_cwd(&root.get(), &outside.join("note.txt"), None, None).unwrap(), "moved");
    }

    #[test]
    fn a_changed_root_refuses_the_old_directory_and_allows_the_new_one() {
        let (_base, cwd, outside) = layout();
        fs::write(cwd.join("old.txt"), "old").unwrap();
        fs::write(outside.join("new.txt"), "new").unwrap();
        let root = FileRoot::new(cwd.clone());
        assert_eq!(read_in_cwd(&root.get(), &cwd.join("old.txt"), None, None).unwrap(), "old");
        assert_eq!(root.follow(Some(&outside)), Ok(true));
        let err = read_in_cwd(&root.get(), &cwd.join("old.txt"), None, None).unwrap_err();
        assert!(err.contains("outside") && err.contains("ask the user") && err.contains(&outside.display().to_string()), "{err}");
        assert!(write_in_cwd(&root.get(), &cwd.join("w.txt"), "x").unwrap_err().contains("ask the user"));
        assert!(!cwd.join("w.txt").exists());
        assert_eq!(read_in_cwd(&root.get(), &outside.join("new.txt"), None, None).unwrap(), "new");
        assert_eq!(root.follow(Some(&outside)), Ok(false), "the same directory is no change");
    }

    #[test]
    fn an_unknown_or_unsafe_directory_keeps_the_last_root() {
        let (_base, cwd, outside) = layout();
        let root = FileRoot::new(cwd.clone());
        assert!(root.follow(None).is_err());
        assert!(root.follow(Some(Path::new("relative/dir"))).is_err());
        let forged = outside.join("a\nb");
        fs::create_dir_all(&forged).unwrap();
        assert!(root.follow(Some(&forged)).is_err());
        assert!(root.follow(Some(&outside.join("line\u{2028}sep"))).is_err());
        assert_eq!(root.get(), cwd, "never widened, never moved to an unsafe name");
    }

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

    /// Longest time a FIFO request may take before the test calls it a hang.
    const FIFO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

    /// Makes a FIFO at `path`.
    fn _mkfifo(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_path` is a valid NUL-terminated path for the whole call.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo failed");
    }

    /// Runs `job` on a thread and returns its result, failing the test when
    /// it does not finish within `FIFO_TIMEOUT` (so a regression cannot hang
    /// the run).
    fn _within_timeout<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(job());
        });
        rx.recv_timeout(FIFO_TIMEOUT).expect("the fs request blocked")
    }

    #[test]
    fn a_fifo_read_is_refused_promptly() {
        let (_base, cwd, _outside) = layout();
        _mkfifo(&cwd.join("pipe"));
        let path = cwd.join("pipe");
        let err = _within_timeout(move || read_in_cwd(&cwd, &path, None, None)).unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn a_fifo_write_is_refused_promptly() {
        let (_base, cwd, _outside) = layout();
        _mkfifo(&cwd.join("pipe"));
        let path = cwd.join("pipe");
        let err = _within_timeout(move || write_in_cwd(&cwd, &path, "x")).unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn a_fifo_with_a_reader_is_still_refused_for_write() {
        // With a reader the open succeeds: the fstat check must refuse it.
        let (_base, cwd, _outside) = layout();
        let pipe = cwd.join("pipe");
        _mkfifo(&pipe);
        let _reader = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&pipe).unwrap();
        let err = _within_timeout(move || {
            // Skip the pre-open check to exercise the fstat one.
            let file = std::fs::OpenOptions::new().write(true).custom_flags(OPEN_FLAGS).open(&pipe).unwrap();
            _check_opened(&file, &pipe, false)
        })
        .unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn a_directory_read_is_refused() {
        let (_base, cwd, _outside) = layout();
        fs::create_dir_all(cwd.join("sub")).unwrap();
        let err = read_in_cwd(&cwd, &cwd.join("sub"), None, None).unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn an_oversized_file_is_refused() {
        let (_base, cwd, _outside) = layout();
        let file = fs::File::create(cwd.join("big")).unwrap();
        file.set_len(MAX_READ_BYTES + 1).unwrap();
        let err = read_in_cwd(&cwd, &cwd.join("big"), None, Some(1)).unwrap_err();
        assert!(err.contains("too large"), "{err}");
    }

    #[test]
    fn a_file_at_the_cap_is_read() {
        let (_base, cwd, _outside) = layout();
        let content = "a".repeat(MAX_READ_BYTES as usize);
        fs::write(cwd.join("cap"), &content).unwrap();
        assert_eq!(read_in_cwd(&cwd, &cwd.join("cap"), None, None).unwrap().len(), content.len());
    }

    #[test]
    fn oversized_content_is_refused_for_write() {
        let (_base, cwd, _outside) = layout();
        let content = "a".repeat(MAX_READ_BYTES as usize + 1);
        let err = write_in_cwd(&cwd, &cwd.join("big"), &content).unwrap_err();
        assert!(err.contains("too large"), "{err}");
        assert!(!cwd.join("big").exists());
    }

    #[test]
    fn a_normal_file_is_read_with_line_and_limit() {
        let (_base, cwd, _outside) = layout();
        fs::write(cwd.join("f.txt"), "a\nb\nc\nd\n").unwrap();
        assert_eq!(read_in_cwd(&cwd, &cwd.join("f.txt"), None, None).unwrap(), "a\nb\nc\nd\n");
        assert_eq!(read_in_cwd(&cwd, &cwd.join("f.txt"), Some(2), Some(2)).unwrap(), "b\nc\n");
    }

    #[test]
    fn a_live_link_inside_the_cwd_is_followed_for_read() {
        let (_base, cwd, _outside) = layout();
        fs::write(cwd.join("real.txt"), "real").unwrap();
        std::os::unix::fs::symlink(cwd.join("real.txt"), cwd.join("alias")).unwrap();
        assert_eq!(read_in_cwd(&cwd, &cwd.join("alias"), None, None).unwrap(), "real");
    }

    #[test]
    fn a_file_that_is_not_utf8_is_a_clear_error() {
        let (_base, cwd, _outside) = layout();
        fs::write(cwd.join("bin"), [b'o', b'k', 0xff, 0xfe]).unwrap();
        let err = read_in_cwd(&cwd, &cwd.join("bin"), None, None).unwrap_err();
        assert!(err.contains("UTF-8") && err.contains("offset 2"), "{err}");
    }

    #[test]
    fn a_write_replaces_a_longer_file() {
        let (_base, cwd, _outside) = layout();
        fs::write(cwd.join("f.txt"), "a much longer old content").unwrap();
        write_in_cwd(&cwd, &cwd.join("f.txt"), "new").unwrap();
        assert_eq!(fs::read_to_string(cwd.join("f.txt")).unwrap(), "new");
    }

    #[test]
    fn slice_lines_applies_line_and_limit() {
        assert_eq!(slice_lines("a\nb\nc\n", None, None), "a\nb\nc\n");
        assert_eq!(slice_lines("a\nb\nc\nd\n", Some(2), Some(2)), "b\nc\n");
        assert_eq!(slice_lines("a\nb\n", Some(0), Some(1)), "a\n");
        assert_eq!(slice_lines("a\nb\n", Some(9), None), "");
    }
}
