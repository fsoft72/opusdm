//! The "done" channel of the agent: the helper (`opusdm-terminal --agent-done`)
//! typed after an agent command tells the running terminal, through a Unix
//! socket, that the command ended and with which exit code.
//!
//! Wire format: one text line `<id> <code>\n` per connection.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Longest socket path a `sockaddr_un` can hold (108 bytes with the NUL).
const MAX_SOCKET_PATH: usize = 107;
/// How long the listener waits for the line of a connected client.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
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
    /// Socket file, removed on drop.
    path: PathBuf,
    /// Receiving side of the delivered `(id, code)` pairs.
    rx: async_channel::Receiver<(u64, i32)>,
    /// Asks the accept thread to end.
    stop: Arc<AtomicBool>,
    /// The accept thread, joined on drop.
    thread: Option<JoinHandle<()>>,
}

impl DoneListener {
    /// Bind the socket at `path` (mode 0600, a stale file is replaced) and
    /// start the accept thread.
    pub fn bind(path: &Path) -> Result<Self, String> {
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| format!("cannot remove the stale socket {}: {e}", path.display()))?;
        }
        let listener = UnixListener::bind(path).map_err(|e| format!("cannot bind {}: {e}", path.display()))?;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(path);
            return Err(format!("cannot restrict {}: {e}", path.display()));
        }
        let (tx, rx) = async_channel::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("opusdm-agent-done".into())
                .spawn(move || _accept_loop(listener, tx, stop))
                .map_err(|e| {
                    let _ = std::fs::remove_file(path);
                    format!("cannot start the done listener thread: {e}")
                })?
        };
        Ok(Self { path: path.to_path_buf(), rx, stop, thread: Some(thread) })
    }

    /// A receiver of the `(id, code)` pairs sent by the helper.
    pub fn rx(&self) -> async_channel::Receiver<(u64, i32)> {
        self.rx.clone()
    }
}

impl Drop for DoneListener {
    /// End the accept thread (flag plus a wake-up connection) and remove the
    /// socket file.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // The accept call blocks: a connection wakes it so it sees the flag.
        if let Err(e) = UnixStream::connect(&self.path) {
            opusdm_ipc::err_log!(TAG, "done listener: cannot wake the accept thread: {e}");
        }
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                opusdm_ipc::err_log!(TAG, "done listener: the accept thread panicked");
            }
        }
        if let Err(e) = std::fs::remove_file(&self.path) {
            opusdm_ipc::err_log!(TAG, "done listener: cannot remove {}: {e}", self.path.display());
        }
    }
}

/// Accept connections until asked to stop or the channel is closed.
fn _accept_loop(listener: UnixListener, tx: async_channel::Sender<(u64, i32)>, stop: Arc<AtomicBool>) {
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) { return; }
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                opusdm_ipc::err_log!(TAG, "done listener: accept failed: {e}");
                continue;
            }
        };
        let Some(pair) = _read_line(stream) else { continue };
        if tx.send_blocking(pair).is_err() {
            opusdm_ipc::err_log!(TAG, "done listener: the receiver is gone, ending");
            return;
        }
    }
}

/// Read and parse the one line of a connection; failures are logged.
fn _read_line(stream: UnixStream) -> Option<(u64, i32)> {
    if let Err(e) = stream.set_read_timeout(Some(READ_TIMEOUT)) {
        opusdm_ipc::err_log!(TAG, "done listener: cannot set the read timeout: {e}");
    }
    let mut line = String::new();
    if let Err(e) = BufReader::new(stream).take(256).read_line(&mut line) {
        opusdm_ipc::err_log!(TAG, "done listener: read failed: {e}");
        return None;
    }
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
    fn a_stale_file_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        std::fs::write(&path, "stale").unwrap();
        let listener = DoneListener::bind(&path).unwrap();
        send_done(&path, 1, 0).unwrap();
        assert_eq!(listener.rx().recv_blocking().unwrap(), (1, 0));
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
