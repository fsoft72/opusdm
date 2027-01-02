//! What a double click on a local file does, the same in a Lister, on the
//! Desktop and in a program group, and the launch of the default application.
//!
//! The `file://` URI is built by GIO, which escapes `#`, `%`, `?`, spaces
//! and non-UTF-8 bytes; a hand-made `format!("file://{}")` breaks on them.

use gtk4::gio;
use gtk4::prelude::*;
use opusdm_ipc::function::FunctionId;
use std::path::{Path, PathBuf};

/// What a double click on a file does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenAction {
    /// Show the content of the archive in a Lister, at this virtual path.
    Archive(PathBuf),
    /// Run the double click function of the user file type.
    Function(FunctionId),
    /// Hand the file to its default application.
    Default,
}

/// Decide what a double click on `path`, a local file and not a folder, does:
/// an archive opens as a folder, then comes the double click function of the
/// file type (`type_function`, asked only when needed: it can read the file),
/// then the default application.
pub fn open_action(path: &Path, type_function: impl FnOnce() -> Option<FunctionId>) -> OpenAction {
    if let Some(root) = archive_root(path) {
        return OpenAction::Archive(root);
    }
    type_function().map_or(OpenAction::Default, OpenAction::Function)
}

/// The virtual path of the top folder of the archive `path`
/// (`/x/disc.iso` -> `/x/disc.iso#`), `None` when the name is not one of an
/// archive OpusDM can read.
fn archive_root(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy();
    if !opusdm_fsops::extract::is_extractable(&name) { return None; }
    // Appended as raw bytes, so a name that is not UTF-8 stays valid.
    let mut root = path.as_os_str().to_os_string();
    root.push("#");
    Some(PathBuf::from(root))
}

/// The escaped `file://` URI of the local path `path`.
pub fn file_uri(path: &Path) -> String {
    gio::File::for_path(path).uri().to_string()
}

/// Open `path` with its default application, returning the launch error.
pub fn open_default(path: &Path) -> Result<(), String> {
    gio::AppInfo::launch_default_for_uri(&file_uri(path), gio::AppLaunchContext::NONE)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn an_archive_opens_as_a_folder_before_its_file_type() {
        for name in ["/x/disc.ISO", "/x/a.zip", "/x/b.tar.gz"] {
            let action = open_action(Path::new(name), || panic!("the file type must not be asked"));
            assert_eq!(action, OpenAction::Archive(PathBuf::from(format!("{name}#"))));
        }
    }

    #[test]
    fn a_file_type_comes_before_the_default_application() {
        let path = Path::new("/x/song.mp3");
        assert_eq!(open_action(path, || Some("play".into())), OpenAction::Function("play".into()));
        assert_eq!(open_action(path, || None), OpenAction::Default);
    }

    #[test]
    fn an_archive_name_that_is_not_utf8_keeps_its_bytes() {
        let path = Path::new(OsStr::from_bytes(b"/x/caf\xe9.iso"));
        assert_eq!(open_action(path, || None), OpenAction::Archive(PathBuf::from(OsStr::from_bytes(b"/x/caf\xe9.iso#"))));
    }

    #[test]
    fn plain_paths_keep_their_shape() {
        assert_eq!(file_uri(Path::new("/tmp/a.txt")), "file:///tmp/a.txt");
    }

    #[test]
    fn reserved_characters_are_escaped() {
        let uri = file_uri(Path::new("/tmp/a #1 100%?.txt"));
        assert_eq!(uri, "file:///tmp/a%20%231%20100%25%3F.txt");
    }

    #[test]
    fn escaped_uris_lead_back_to_the_same_path() {
        let odd = Path::new("/tmp/a #1 50% why?.txt");
        let uri = file_uri(odd);
        assert!(uri.starts_with("file:///tmp/"), "{uri}");
        assert!(!uri.contains('#') && !uri.contains('?') && !uri.contains(' '), "{uri}");
        assert_eq!(gio::File::for_uri(&uri).path().as_deref(), Some(odd));
        let not_utf8 = PathBuf::from(OsStr::from_bytes(b"/tmp/caf\xe9.txt"));
        assert_eq!(gio::File::for_uri(&file_uri(&not_utf8)).path(), Some(not_utf8));
    }

    #[test]
    fn non_utf8_bytes_are_escaped() {
        let path = Path::new(OsStr::from_bytes(b"/tmp/caf\xe9"));
        assert_eq!(file_uri(path), "file:///tmp/caf%E9");
    }
}
