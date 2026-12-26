//! The log file of a drop-down launch. The hub starts the program of a hotkey
//! with stderr on `/dev/null`: without this a launch that fails would do
//! nothing and say nothing.

use std::fs::{self, File};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Name of the log file, in the OpusDM state directory.
const FILE: &str = "drop-down.log";

/// Name of the copy kept when the log file starts again.
const OLD_FILE: &str = "drop-down.log.1";

/// Size over which the log file starts again.
const MAX_BYTES: u64 = 1024 * 1024;

/// Permissions of the log file and of its copy: the owner only.
const PRIVATE: u32 = 0o600;

/// Send stderr to the log file when it is discarded; a terminal, a pipe or a
/// file is left alone. A failure is logged and the program goes on.
pub fn keep_stderr() {
    if let Err(e) = _redirect(&opusdm_ipc::settings::state_dir()) {
        opusdm_ipc::err_log!("opusdm-terminal", "drop-down: cannot write the log file {FILE}: {e}");
    }
}

/// Point stderr at the log file in `dir` when it is `/dev/null`. The file is
/// made private and starts again only after that, so a failure is in the log.
fn _redirect(dir: &Path) -> io::Result<()> {
    let stderr = io::stderr();
    if !_is_dev_null(stderr.as_fd())? { return Ok(()); }
    let file = _open(dir)?;
    // SAFETY: both descriptors are open; dup2 only replaces the second one.
    if unsafe { libc::dup2(file.as_raw_fd(), stderr.as_raw_fd()) } < 0 { return Err(io::Error::last_os_error()); }
    if let Err(e) = _keep_private(dir) {
        opusdm_ipc::err_log!("opusdm-terminal", "drop-down: other users may read {FILE} or {OLD_FILE}, cannot change the permissions: {e}");
    }
    if let Err(e) = _start_again(&file, dir) {
        opusdm_ipc::err_log!("opusdm-terminal", "drop-down: cannot copy {FILE} to {OLD_FILE}, it goes on growing: {e}");
    }
    Ok(())
}

/// Whether `fd` is `/dev/null`.
fn _is_dev_null(fd: BorrowedFd) -> io::Result<bool> {
    let (open, null) = (File::from(fd.try_clone_to_owned()?).metadata()?, fs::metadata("/dev/null")?);
    Ok(open.file_type().is_char_device() && open.rdev() == null.rdev())
}

/// Open the log file in `dir` for appending; both are created when missing.
fn _open(dir: &Path) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    File::options().create(true).append(true).mode(PRIVATE).open(dir.join(FILE))
}

/// Make the log file of `dir` and its copy readable by the owner only, also
/// when they were created with wider permissions; a missing one is skipped.
fn _keep_private(dir: &Path) -> io::Result<()> {
    for name in [FILE, OLD_FILE] {
        match fs::set_permissions(dir.join(name), fs::Permissions::from_mode(PRIVATE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// Copy the log `file` of `dir` to [`OLD_FILE`] and empty it when it is over
/// [`MAX_BYTES`]; it is left as it is when the copy fails. The copy gets the
/// permissions of the log. It is not renamed:
/// the resident process has it open and must go on writing to it when a later
/// launch does this.
fn _start_again(file: &File, dir: &Path) -> io::Result<()> {
    if file.metadata()?.len() <= MAX_BYTES { return Ok(()); }
    fs::copy(dir.join(FILE), dir.join(OLD_FILE))?;
    file.set_len(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsFd;

    #[test]
    fn the_file_is_created_with_its_directory_and_appended_to() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state/opusdm");
        for line in ["one\n", "two\n"] {
            _open(&state).unwrap().write_all(line.as_bytes()).unwrap();
        }
        assert_eq!(fs::read_to_string(state.join("drop-down.log")).unwrap(), "one\ntwo\n");
        assert!(!state.join("drop-down.log.1").exists());
    }

    #[test]
    fn a_file_over_the_limit_starts_again_and_keeps_one_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (log, old) = (dir.path().join(FILE), dir.path().join(OLD_FILE));
        fs::write(&log, vec![b'a'; MAX_BYTES as usize]).unwrap();
        // The resident process writes through a file it opened long before.
        let mut resident = _open(dir.path()).unwrap();
        _start_again(&resident, dir.path()).unwrap();
        assert!(!old.exists(), "exactly the limit is not over it");
        resident.write_all(b"b").unwrap();
        fs::write(&old, "older").unwrap();

        let mut second = _open(dir.path()).unwrap();
        _start_again(&second, dir.path()).unwrap();
        assert_eq!(fs::metadata(&old).unwrap().len(), MAX_BYTES + 1, "the older copy is replaced");
        second.write_all(b"second\n").unwrap();
        resident.write_all(b"resident\n").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "second\nresident\n", "both still write to the new file");
    }

    /// The permission bits of `path`.
    fn _mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn a_new_log_and_its_copy_are_for_the_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let (log, old) = (dir.path().join(FILE), dir.path().join(OLD_FILE));
        let mut file = _open(dir.path()).unwrap();
        assert_eq!(_mode(&log), 0o600);
        _keep_private(dir.path()).unwrap();
        assert!(!old.exists(), "a missing copy is not an error and is not created");
        file.write_all(&vec![b'a'; MAX_BYTES as usize + 1]).unwrap();
        _start_again(&file, dir.path()).unwrap();
        assert_eq!((_mode(&log), _mode(&old)), (0o600, 0o600));
    }

    #[test]
    fn files_with_wider_permissions_become_private() {
        let dir = tempfile::tempdir().unwrap();
        let (log, old) = (dir.path().join(FILE), dir.path().join(OLD_FILE));
        for path in [&log, &old] {
            fs::write(path, "older").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        _keep_private(dir.path()).unwrap();
        assert_eq!((_mode(&log), _mode(&old)), (0o600, 0o600));
        assert_eq!(fs::read_to_string(&log).unwrap(), "older");
    }

    #[test]
    fn a_failed_copy_leaves_the_log_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join(FILE);
        fs::write(&log, vec![b'a'; MAX_BYTES as usize + 1]).unwrap();
        fs::create_dir(dir.path().join(OLD_FILE)).unwrap();
        let mut file = _open(dir.path()).unwrap();
        assert!(_start_again(&file, dir.path()).is_err());
        file.write_all(b"b").unwrap();
        assert_eq!(fs::metadata(&log).unwrap().len(), MAX_BYTES + 2, "nothing lost, still appending");
    }

    #[test]
    fn an_unusable_directory_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        assert!(_open(&file).is_err());
    }

    #[test]
    fn only_dev_null_is_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let null = File::options().write(true).open("/dev/null").unwrap();
        assert!(_is_dev_null(null.as_fd()).unwrap());
        let file = File::create(dir.path().join("file")).unwrap();
        assert!(!_is_dev_null(file.as_fd()).unwrap());
        let zero = File::open("/dev/zero").unwrap();
        assert!(!_is_dev_null(zero.as_fd()).unwrap());
        let (_reader, writer) = std::io::pipe().unwrap();
        assert!(!_is_dev_null(writer.as_fd()).unwrap());
    }
}
