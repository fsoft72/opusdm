//! The "done" channel of the agent: the helper (`opusdm-terminal --agent-done`)
//! typed after an agent command tells the running terminal, through a Unix
//! socket, that the command ended and with which exit code.
//!
//! Wire format: one text line `<id> <code>\n` per connection.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Longest socket path a `sockaddr_un` can hold (108 bytes with the NUL).
pub(crate) const MAX_SOCKET_PATH: usize = 107;
/// Total time a connected client has to send its line.
const READ_DEADLINE: Duration = Duration::from_secs(2);
/// How often the accept thread looks at the stop flag, in milliseconds.
const POLL_MS: i32 = 100;
/// Pause after a failed accept so an error cannot spin the thread.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(50);
/// Longest line read from a client.
const MAX_LINE: usize = 256;
/// Log tag of this module.
const TAG: &str = "opusdm-terminal";

/// Path of the done socket of the terminal process `pid` under `runtime_dir`.
/// Fails when the path would not fit a Unix socket address.
pub fn socket_path(runtime_dir: &Path, pid: u32) -> Result<PathBuf, String> {
    let path = runtime_dir.join(format!("opusdm-terminal-{pid}.sock"));
    let len = path.as_os_str().len();
    if len > MAX_SOCKET_PATH {
        return Err(format!("socket path is too long ({len} bytes, the limit is {MAX_SOCKET_PATH}): {}", path.display()));
    }
    Ok(path)
}

/// The listening end: accepts the lines sent by `send_done` on a background
/// thread and delivers them as `(id, code)` through a channel.
pub struct DoneListener {
    /// Socket file, removed on drop if it is still the one created at bind.
    path: PathBuf,
    /// Inode of the socket file created at bind.
    inode: u64,
    /// Receiving side of the delivered `(id, code)` pairs.
    rx: async_channel::Receiver<(u64, i32)>,
    /// Asks the accept thread to end.
    stop: Arc<AtomicBool>,
    /// Connections accepted so far (lets the tests know a client was taken).
    #[cfg_attr(not(test), allow(dead_code))]
    accepted: Arc<AtomicUsize>,
    /// The accept thread, joined on drop.
    thread: Option<JoinHandle<()>>,
}

impl DoneListener {
    /// Bind the socket at `path` (mode 0600, a stale file is replaced) and
    /// start the accept thread.
    pub fn bind(path: &Path) -> Result<Self, String> {
        let (listener, inode) = bind_private(path)?;
        let (tx, rx) = async_channel::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let accepted = Arc::new(AtomicUsize::new(0));
        let thread = {
            let stop = stop.clone();
            let accepted = accepted.clone();
            std::thread::Builder::new()
                .name("opusdm-agent-done".into())
                .spawn(move || _accept_loop(listener, tx, stop, accepted))
                .map_err(|e| {
                    let _ = std::fs::remove_file(path);
                    format!("cannot start the done listener thread: {e}")
                })?
        };
        Ok(Self { path: path.to_path_buf(), inode, rx, stop, accepted, thread: Some(thread) })
    }

    /// A receiver of the `(id, code)` pairs sent by the helper.
    pub fn rx(&self) -> async_channel::Receiver<(u64, i32)> {
        self.rx.clone()
    }
}

impl Drop for DoneListener {
    /// End the accept thread (it sees the flag within `POLL_MS`) and remove
    /// the socket file when it is still the one created at bind.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                opusdm_ipc::err_log!(TAG, "done listener: the accept thread panicked");
            }
        }
        match std::fs::symlink_metadata(&self.path) {
            Ok(m) if m.file_type().is_socket() && m.ino() == self.inode => {
                if let Err(e) = std::fs::remove_file(&self.path) {
                    opusdm_ipc::err_log!(TAG, "done listener: cannot remove {}: {e}", self.path.display());
                }
            }
            Ok(_) => opusdm_ipc::err_log!(TAG, "done listener: {} is not ours any more, left in place", self.path.display()),
            Err(e) => opusdm_ipc::err_log!(TAG, "done listener: socket file {} is gone: {e}", self.path.display()),
        }
    }
}

/// Bind a private listening socket at `path`: a stale file is replaced, the
/// file gets mode 0600 and the listener is non blocking. Returns the listener
/// and the inode of the file created, so the owner can later remove it only
/// if it is still the same file.
pub(crate) fn bind_private(path: &Path) -> Result<(UnixListener, u64), String> {
    _clear_stale(path)?;
    let listener = UnixListener::bind(path).map_err(|e| format!("cannot bind {}: {e}", path.display()))?;
    listener.set_nonblocking(true).map_err(|e| {
        let _ = std::fs::remove_file(path);
        format!("cannot set {} non blocking: {e}", path.display())
    })?;
    let inode = std::fs::symlink_metadata(path).map_err(|e| format!("cannot stat {}: {e}", path.display()))?.ino();
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        let _ = std::fs::remove_file(path);
        return Err(format!("cannot restrict {}: {e}", path.display()));
    }
    Ok((listener, inode))
}

/// Make room at `path`: nothing there is fine, a dead socket file is removed,
/// anything else (regular file, symlink, live socket) is refused.
fn _clear_stale(path: &Path) -> Result<(), String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("cannot stat {}: {e}", path.display())),
    };
    if !meta.file_type().is_socket() { return Err(format!("{} exists and is not a socket, not touching it", path.display())); }
    if UnixStream::connect(path).is_ok() { return Err(format!("{} is in use by another listener", path.display())); }
    std::fs::remove_file(path).map_err(|e| format!("cannot remove the stale socket {}: {e}", path.display()))
}

/// Wait up to `POLL_MS` for the listener to become readable.
pub(crate) fn wait_readable(listener: &UnixListener) {
    let mut fds = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: `fds` is one valid pollfd that lives for the whole call.
    unsafe { libc::poll(&mut fds, 1, POLL_MS) };
}

/// Accept connections until asked to stop or the channel is closed;
/// `accepted` counts the connections taken.
fn _accept_loop(listener: UnixListener, tx: async_channel::Sender<(u64, i32)>, stop: Arc<AtomicBool>, accepted: Arc<AtomicUsize>) {
    loop {
        if stop.load(Ordering::SeqCst) { return; }
        let stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                wait_readable(&listener);
                continue;
            }
            Err(e) => {
                opusdm_ipc::err_log!(TAG, "done listener: accept failed: {e}");
                std::thread::sleep(ACCEPT_ERROR_PAUSE);
                continue;
            }
        };
        accepted.fetch_add(1, Ordering::SeqCst);
        let Some(pair) = _read_line(stream) else { continue };
        if tx.send_blocking(pair).is_err() {
            opusdm_ipc::err_log!(TAG, "done listener: the receiver is gone, ending");
            return;
        }
    }
}

/// Read and parse the one line of a connection within `READ_DEADLINE`;
/// failures are logged.
fn _read_line(mut stream: UnixStream) -> Option<(u64, i32)> {
    if let Err(e) = stream.set_nonblocking(false) {
        opusdm_ipc::err_log!(TAG, "done listener: cannot make the client blocking: {e}");
        return None;
    }
    let deadline = Instant::now() + READ_DEADLINE;
    let mut bytes = Vec::new();
    let mut byte = [0u8; 1];
    while bytes.len() < MAX_LINE && bytes.last() != Some(&b'\n') {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            opusdm_ipc::err_log!(TAG, "done listener: client too slow, got {:?}", String::from_utf8_lossy(&bytes));
            return None;
        }
        if let Err(e) = stream.set_read_timeout(Some(left)) {
            opusdm_ipc::err_log!(TAG, "done listener: cannot set the read timeout: {e}");
            return None;
        }
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => bytes.push(byte[0]),
            Err(e) => {
                opusdm_ipc::err_log!(TAG, "done listener: read failed: {e}");
                return None;
            }
        }
    }
    let line = String::from_utf8_lossy(&bytes).into_owned();
    let pair = _parse_line(&line);
    if pair.is_none() { opusdm_ipc::err_log!(TAG, "done listener: malformed line {line:?}"); }
    pair
}

/// Parse `<id> <code>` (trailing newline allowed).
fn _parse_line(line: &str) -> Option<(u64, i32)> {
    let mut parts = line.trim_end().split(' ');
    let id = parts.next()?.parse().ok()?;
    let code = parts.next()?.parse().ok()?;
    if parts.next().is_some() { return None; }
    Some((id, code))
}

/// Tell the terminal listening on `socket` that command `id` ended with `code`.
pub fn send_done(socket: &Path, id: u64, code: i32) -> Result<(), String> {
    let mut stream = UnixStream::connect(socket).map_err(|e| format!("cannot connect to {}: {e}", socket.display()))?;
    stream.write_all(format!("{id} {code}\n").as_bytes()).map_err(|e| format!("cannot send to {}: {e}", socket.display()))?;
    stream.flush().map_err(|e| format!("cannot send to {}: {e}", socket.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    /// Create a socket file at `path` that never listened: a `connect()` to it
    /// is always refused, even while a child process forked by another test
    /// still holds a copy of the descriptor (a dropped `UnixListener` would
    /// still be listening in that window, which made the test flaky).
    fn _make_dead_socket(path: &Path) {
        let bytes = path.as_os_str().as_bytes();
        assert!(bytes.len() <= MAX_SOCKET_PATH, "test socket path too long");
        // SAFETY: plain libc calls on a descriptor owned by this function; the
        // address is a zeroed `sockaddr_un` filled with a path that fits.
        unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            assert!(fd >= 0, "socket() failed: {}", std::io::Error::last_os_error());
            let mut addr: libc::sockaddr_un = std::mem::zeroed();
            addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
            for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
                *dst = *src as libc::c_char;
            }
            let len = std::mem::size_of::<libc::sa_family_t>() + bytes.len() + 1;
            let rc = libc::bind(fd, &addr as *const libc::sockaddr_un as *const libc::sockaddr, len as libc::socklen_t);
            let err = std::io::Error::last_os_error();
            libc::close(fd);
            assert_eq!(rc, 0, "bind() failed: {err}");
        }
    }

    #[test]
    fn a_dead_socket_refuses_connections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        _make_dead_socket(&path);
        assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_socket());
        assert!(UnixStream::connect(&path).is_err());
    }

    #[test]
    fn socket_path_rejects_a_long_runtime_dir() {
        let long = PathBuf::from(format!("/{}", "a".repeat(120)));
        assert!(socket_path(&long, 1).is_err());
        let ok = socket_path(Path::new("/run/user/1000"), 42).unwrap();
        assert_eq!(ok, PathBuf::from("/run/user/1000/opusdm-terminal-42.sock"));
    }

    #[test]
    fn a_sent_done_is_received_with_id_and_code() {
        let dir = tempfile::tempdir().unwrap();
        let listener = DoneListener::bind(&dir.path().join("s.sock")).unwrap();
        send_done(&dir.path().join("s.sock"), 7, 3).unwrap();
        send_done(&dir.path().join("s.sock"), 8, -1).unwrap();
        let rx = listener.rx();
        assert_eq!(rx.recv_blocking().unwrap(), (7, 3));
        assert_eq!(rx.recv_blocking().unwrap(), (8, -1));
    }

    #[test]
    fn the_socket_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let _listener = DoneListener::bind(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_regular_file_at_the_path_is_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        std::fs::write(&path, "precious").unwrap();
        assert!(DoneListener::bind(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "precious");
    }

    #[test]
    fn a_dead_socket_file_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        _make_dead_socket(&path);
        assert!(path.exists());
        let listener = DoneListener::bind(&path).unwrap();
        send_done(&path, 1, 0).unwrap();
        assert_eq!(listener.rx().recv_blocking().unwrap(), (1, 0));
    }

    #[test]
    fn a_live_listener_is_not_stolen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let first = DoneListener::bind(&path).unwrap();
        assert!(DoneListener::bind(&path).is_err());
        send_done(&path, 2, 0).unwrap();
        assert_eq!(first.rx().recv_blocking().unwrap(), (2, 0));
    }

    #[test]
    fn a_symlink_at_the_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "x").unwrap();
        let path = dir.path().join("s.sock");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(DoneListener::bind(&path).is_err());
        assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
        assert!(target.exists());
    }

    #[test]
    fn drop_returns_when_the_socket_file_was_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let listener = DoneListener::bind(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(listener);
            let _ = done_tx.send(());
        });
        assert!(done_rx.recv_timeout(Duration::from_secs(5)).is_ok(), "Drop hung");
    }

    #[test]
    fn drop_leaves_a_file_that_is_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let listener = DoneListener::bind(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "other").unwrap();
        drop(listener);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "other");
    }

    #[test]
    fn a_slow_client_cannot_hold_the_loop_longer_than_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let listener = DoneListener::bind(&path).unwrap();
        let mut slow = UnixStream::connect(&path).unwrap();
        slow.write_all(b"1").unwrap();
        // Drop only once the thread took the slow client, or the test proves nothing.
        let deadline = Instant::now() + Duration::from_secs(5);
        while listener.accepted.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the slow client was never accepted");
            std::thread::sleep(Duration::from_millis(5));
        }
        let start = Instant::now();
        drop(listener);
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn dropping_the_listener_removes_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let listener = DoneListener::bind(&path).unwrap();
        assert!(path.exists());
        drop(listener);
        assert!(!path.exists());
    }

    #[test]
    fn dropping_the_listener_ends_the_accept_thread() {
        let dir = tempfile::tempdir().unwrap();
        let listener = DoneListener::bind(&dir.path().join("s.sock")).unwrap();
        let rx = listener.rx();
        // The thread holds the only sender: once it ended the channel is closed.
        drop(listener);
        assert!(rx.recv_blocking().is_err());
    }

    #[test]
    fn a_malformed_line_is_not_delivered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let listener = DoneListener::bind(&path).unwrap();
        for bad in ["garbage\n", "1\n", "x 2\n", "1 2 3\n", "-1 0\n"] {
            let mut s = UnixStream::connect(&path).unwrap();
            s.write_all(bad.as_bytes()).unwrap();
        }
        send_done(&path, 9, 0).unwrap();
        // Connections are handled in order: the first delivery is the good one.
        assert_eq!(listener.rx().recv_blocking().unwrap(), (9, 0));
        assert!(listener.rx().is_empty());
    }

    #[test]
    fn send_to_a_missing_socket_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(send_done(&dir.path().join("nope.sock"), 1, 0).is_err());
    }

    #[test]
    fn parse_line_accepts_only_id_and_code() {
        assert_eq!(_parse_line("12 0\n"), Some((12, 0)));
        assert_eq!(_parse_line("12\n"), None);
        assert_eq!(_parse_line("12 0 1\n"), None);
    }
}
