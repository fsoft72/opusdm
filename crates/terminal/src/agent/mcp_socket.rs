//! The private socket that carries the MCP helper's calls to the terminal.
//!
//! Wire format, one JSON line each way per connection. Helper to terminal:
//! `{"token":"<hex>","hello":true}` or `{"token":"<hex>","run":"<command>"}`.
//! Terminal to helper: `{"ok":true}` (hello), `{"output":"..","truncated":false,
//! "exit_code":0}` or `{"error":".."}`. A connection closed by the helper
//! before the answer is a cancel.

use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub use super::mcp_helper::CallReply;
use super::done::MAX_SOCKET_PATH;
use super::mcp_helper::{CancelToken, Relay};

/// Total time a connected client has to send its first line.
const READ_DEADLINE: Duration = Duration::from_secs(2);
/// Pause after a failed accept so an error cannot spin the thread.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(50);
/// Longest request line accepted from a helper (a long command fits).
const MAX_LINE: usize = 1 << 20;
/// Time the helper gives the terminal to take a hello and to take a request.
const HELPER_IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Bytes of random data in a token (32 hex characters).
const TOKEN_BYTES: usize = 16;
/// Log tag of this module.
const TAG: &str = "opusdm-terminal";

/// What the terminal does with the calls that come through the socket.
// Used by the session wiring of Task 4 (the terminal side of the socket).
#[allow(dead_code)]
pub trait CallHandler: Send + Sync + 'static {
    /// The helper started and said hello with the right token.
    fn hello(&self);
    /// Run `command`; blocks the connection thread. `cancelled` gets a message
    /// or closes when the helper closed the connection.
    fn run(&self, command: String, cancelled: async_channel::Receiver<()>) -> Result<CallReply, String>;
}

/// Socket path for the terminal `pid` and the session `generation` under
/// `runtime_dir`. Fails when the path would not fit a Unix socket address.
// Used by the session wiring of Task 4.
#[allow(dead_code)]
pub fn mcp_socket_path(runtime_dir: &Path, pid: u32, generation: u64) -> Result<PathBuf, String> {
    let path = runtime_dir.join(format!("opusdm-terminal-mcp-{pid}-{generation}.sock"));
    let len = path.as_os_str().len();
    if len > MAX_SOCKET_PATH {
        return Err(format!("socket path is too long ({len} bytes, the limit is {MAX_SOCKET_PATH}): {}", path.display()));
    }
    Ok(path)
}

/// A new session token: 32 hex characters read from `/dev/urandom`. There is
/// no fallback: when the random source cannot be read this is an error.
// Used by the session wiring of Task 4.
#[allow(dead_code)]
pub fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; TOKEN_BYTES];
    let mut file = std::fs::File::open("/dev/urandom").map_err(|e| format!("cannot open /dev/urandom: {e}"))?;
    file.read_exact(&mut bytes).map_err(|e| format!("cannot read /dev/urandom: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Compare two strings in time that does not depend on where they differ.
fn _same_token(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= (a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0)) as usize;
    }
    diff == 0
}

/// The listening end, owned by whoever holds it. Dropping it ends the accept
/// thread and removes the socket file if it is still the one created here.
/// Connection threads already running are detached: each owns only its stream
/// and an `Arc` of the handler.
// Used by the session wiring of Task 4.
#[allow(dead_code)]
pub struct McpListener {
    /// Socket file, removed on drop if it is still the one created at bind.
    path: PathBuf,
    /// Token a helper must send.
    token: String,
    /// Inode of the socket file created at bind.
    inode: u64,
    /// Asks the accept thread to end.
    stop: Arc<AtomicBool>,
    /// The accept thread, joined on drop.
    thread: Option<JoinHandle<()>>,
}

#[allow(dead_code)] // Task 4 builds the listener.
impl McpListener {
    /// Bind the socket at `path` (mode 0600, a stale file is replaced) and
    /// start the accept thread; calls are checked against `token` and given
    /// to `handler`.
    pub fn bind(path: PathBuf, token: String, handler: Arc<dyn CallHandler>) -> Result<McpListener, String> {
        let (listener, inode) = super::done::bind_private(&path)?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (stop, token) = (stop.clone(), token.clone());
            std::thread::Builder::new()
                .name("opusdm-agent-mcp".into())
                .spawn(move || _accept_loop(listener, token, handler, stop))
                .map_err(|e| {
                    let _ = std::fs::remove_file(&path);
                    format!("cannot start the MCP listener thread: {e}")
                })?
        };
        Ok(McpListener { path, token, inode, stop, thread: Some(thread) })
    }

    /// Socket path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Session token.
    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for McpListener {
    /// End the accept thread (it sees the flag within one poll) and remove
    /// the socket file when it is still the one created at bind.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                opusdm_ipc::err_log!(TAG, "mcp listener: the accept thread panicked");
            }
        }
        match std::fs::symlink_metadata(&self.path) {
            Ok(m) if m.file_type().is_socket() && m.ino() == self.inode => {
                if let Err(e) = std::fs::remove_file(&self.path) {
                    opusdm_ipc::err_log!(TAG, "mcp listener: cannot remove {}: {e}", self.path.display());
                }
            }
            Ok(_) => opusdm_ipc::err_log!(TAG, "mcp listener: {} is not ours any more, left in place", self.path.display()),
            Err(e) => opusdm_ipc::err_log!(TAG, "mcp listener: socket file {} is gone: {e}", self.path.display()),
        }
    }
}

/// Accept connections until asked to stop; each one gets its own thread.
fn _accept_loop(listener: UnixListener, token: String, handler: Arc<dyn CallHandler>, stop: Arc<AtomicBool>) {
    loop {
        if stop.load(Ordering::SeqCst) { return; }
        let stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                super::done::wait_readable(&listener);
                continue;
            }
            Err(e) => {
                opusdm_ipc::err_log!(TAG, "mcp listener: accept failed: {e}");
                std::thread::sleep(ACCEPT_ERROR_PAUSE);
                continue;
            }
        };
        let (token, handler) = (token.clone(), handler.clone());
        let spawned = std::thread::Builder::new()
            .name("opusdm-agent-mcp-call".into())
            .spawn(move || _serve_connection(stream, &token, handler.as_ref()));
        if let Err(e) = spawned { opusdm_ipc::err_log!(TAG, "mcp listener: cannot start a connection thread: {e}"); }
    }
}

/// Read one line (without the newline) within `READ_DEADLINE`.
fn _read_request(stream: &mut UnixStream) -> Result<String, String> {
    let deadline = Instant::now() + READ_DEADLINE;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    while !bytes.contains(&b'\n') {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err("client too slow".into()); }
        stream.set_read_timeout(Some(left)).map_err(|e| format!("cannot set the read timeout: {e}"))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Err("connection closed before the request".into()),
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e) => return Err(format!("read failed: {e}")),
        }
        if bytes.len() > MAX_LINE { return Err("request too long".into()); }
    }
    let end = bytes.iter().position(|b| *b == b'\n').unwrap_or(bytes.len());
    String::from_utf8(bytes[..end].to_vec()).map_err(|e| format!("request is not UTF-8: {e}"))
}

/// Write one JSON line to the helper; a failure (the helper left) is logged.
fn _answer(stream: &mut UnixStream, value: &Value) {
    let line = format!("{value}\n");
    if let Err(e) = stream.write_all(line.as_bytes()).and_then(|_| stream.flush()) {
        opusdm_ipc::err_log!(TAG, "mcp listener: cannot answer the helper: {e}");
    }
}

/// Handle one connection: check the token, then do the hello or the run.
fn _serve_connection(mut stream: UnixStream, token: &str, handler: &dyn CallHandler) {
    if let Err(e) = stream.set_nonblocking(false) {
        return opusdm_ipc::err_log!(TAG, "mcp listener: cannot make the client blocking: {e}");
    }
    let line = match _read_request(&mut stream) {
        Ok(line) => line,
        Err(e) => return opusdm_ipc::err_log!(TAG, "mcp listener: {e}"),
    };
    let request: Value = match serde_json::from_str(&line) {
        Ok(request) => request,
        Err(e) => {
            opusdm_ipc::err_log!(TAG, "mcp listener: malformed request: {e}");
            return _answer(&mut stream, &json!({ "error": "malformed request" }));
        }
    };
    if !_same_token(request.get("token").and_then(Value::as_str).unwrap_or(""), token) {
        opusdm_ipc::err_log!(TAG, "mcp listener: a call with a bad token was refused");
        return _answer(&mut stream, &json!({ "error": "bad token" }));
    }
    if request.get("hello").and_then(Value::as_bool) == Some(true) {
        handler.hello();
        return _answer(&mut stream, &json!({ "ok": true }));
    }
    let Some(command) = request.get("run").and_then(Value::as_str) else {
        opusdm_ipc::err_log!(TAG, "mcp listener: a request with neither hello nor run");
        return _answer(&mut stream, &json!({ "error": "unknown request" }));
    };
    _serve_run(stream, command.to_string(), handler);
}

/// Run a command for the helper. A watcher thread reads the connection: when
/// the helper closes it, the handler's `cancelled` channel wakes up.
fn _serve_run(mut stream: UnixStream, command: String, handler: &dyn CallHandler) {
    let (tx, rx) = async_channel::bounded::<()>(1);
    let mut watched = match stream.try_clone() {
        Ok(watched) => watched,
        Err(e) => {
            opusdm_ipc::err_log!(TAG, "mcp listener: cannot watch the connection: {e}");
            return _answer(&mut stream, &json!({ "error": "cannot watch the connection" }));
        }
    };
    if let Err(e) = watched.set_read_timeout(None) {
        opusdm_ipc::err_log!(TAG, "mcp listener: cannot clear the read timeout: {e}");
    }
    let gone = Arc::new(AtomicBool::new(false));
    let gone_flag = gone.clone();
    let watcher = std::thread::Builder::new().name("opusdm-agent-mcp-watch".into()).spawn(move || {
        let mut byte = [0u8; 64];
        // The helper sends nothing after its request: any end (EOF or error)
        // means it is gone.
        loop {
            match watched.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    opusdm_ipc::err_log!(TAG, "mcp listener: watching the helper failed, treated as a cancel: {e}");
                    break;
                }
            }
        }
        gone_flag.store(true, Ordering::SeqCst);
        let _ = tx.try_send(());
    });
    let watcher = match watcher {
        Ok(watcher) => watcher,
        Err(e) => {
            opusdm_ipc::err_log!(TAG, "mcp listener: cannot start the watcher thread: {e}");
            return _answer(&mut stream, &json!({ "error": "cannot watch the connection" }));
        }
    };
    let outcome = handler.run(command, rx);
    // The helper already left (a normal cancel): nobody reads an answer.
    if gone.load(Ordering::SeqCst) {
        opusdm_ipc::debug_log!(TAG, "mcp listener: the helper left before the answer, none sent");
        let _ = stream.shutdown(std::net::Shutdown::Both);
        if watcher.join().is_err() { opusdm_ipc::err_log!(TAG, "mcp listener: the watcher thread panicked"); }
        return;
    }
    match outcome {
        Ok(reply) => match serde_json::to_value(&reply) {
            Ok(value) => _answer(&mut stream, &value),
            Err(e) => {
                opusdm_ipc::err_log!(TAG, "mcp listener: cannot encode the reply: {e}");
                _answer(&mut stream, &json!({ "error": "cannot encode the reply" }));
            }
        },
        Err(error) => _answer(&mut stream, &json!({ "error": error })),
    }
    // Ends the watcher's blocking read, then wait for it.
    let _ = stream.shutdown(std::net::Shutdown::Both);
    if watcher.join().is_err() { opusdm_ipc::err_log!(TAG, "mcp listener: the watcher thread panicked"); }
}

/// Connect to the terminal's socket with the hello bounds applied.
fn _connect(socket: &Path) -> Result<UnixStream, String> {
    let stream = UnixStream::connect(socket).map_err(|e| format!("cannot connect to {}: {e}", socket.display()))?;
    stream.set_write_timeout(Some(HELPER_IO_TIMEOUT)).map_err(|e| format!("cannot set the write timeout on {}: {e}", socket.display()))?;
    Ok(stream)
}

/// Send `request` as one line.
fn _send_request(stream: &mut UnixStream, socket: &Path, request: &Value) -> Result<(), String> {
    let line = format!("{request}\n");
    stream.write_all(line.as_bytes()).and_then(|_| stream.flush()).map_err(|e| format!("cannot send to {}: {e}", socket.display()))
}

/// Read the answer line of the terminal and parse it as JSON.
fn _read_answer(stream: &mut UnixStream, socket: &Path) -> Result<Value, String> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    while !bytes.contains(&b'\n') {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e) => return Err(format!("cannot read the answer from {}: {e}", socket.display())),
        }
    }
    if bytes.is_empty() { return Err(format!("{} closed the connection without an answer", socket.display())); }
    let value: Value = serde_json::from_slice(&bytes).map_err(|e| format!("bad answer from {}: {e}", socket.display()))?;
    match value.get("error").and_then(Value::as_str) {
        Some(error) => Err(error.to_string()),
        None => Ok(value),
    }
}

/// Helper side: say hello to the terminal. Bounded by `HELPER_IO_TIMEOUT` for the
/// write and for the answer.
pub fn send_hello(socket: &Path, token: &str) -> Result<(), String> {
    let mut stream = _connect(socket)?;
    stream.set_read_timeout(Some(HELPER_IO_TIMEOUT)).map_err(|e| format!("cannot set the read timeout on {}: {e}", socket.display()))?;
    _send_request(&mut stream, socket, &json!({ "token": token, "hello": true }))?;
    let answer = _read_answer(&mut stream, socket)?;
    if answer.get("ok").and_then(Value::as_bool) == Some(true) { return Ok(()); }
    Err(format!("unexpected hello answer from {}: {answer}", socket.display()))
}

/// Helper side: run `command` in the terminal and wait for its end, however
/// long it takes. When `cancel` fires the connection is shut down, which the
/// terminal reads as a cancel, and this returns at once with an error.
pub fn run_call(socket: &Path, token: &str, command: &str, cancel: &CancelToken) -> Result<CallReply, String> {
    let outcome = _run_call(socket, token, command, cancel);
    if cancel.is_cancelled() { return Err("the call was cancelled".to_string()); }
    if let Err(e) = &outcome { opusdm_ipc::err_log!(TAG, "mcp call failed: {e}"); }
    outcome
}

/// The work of `run_call`, without the logging.
fn _run_call(socket: &Path, token: &str, command: &str, cancel: &CancelToken) -> Result<CallReply, String> {
    let mut stream = _connect(socket)?;
    let for_cancel = stream.try_clone().map_err(|e| format!("cannot clone the connection to {}: {e}", socket.display()))?;
    cancel.on_cancel(Box::new(move || {
        let _ = for_cancel.shutdown(std::net::Shutdown::Both);
    }));
    _send_request(&mut stream, socket, &json!({ "token": token, "run": command }))?;
    let answer = _read_answer(&mut stream, socket)?;
    serde_json::from_value(answer).map_err(|e| format!("bad reply from {}: {e}", socket.display()))
}

/// The relay of the helper process: talks to the terminal's socket.
pub struct SocketRelay {
    /// Socket of the terminal.
    pub socket: PathBuf,
    /// Session token.
    pub token: String,
}

impl Relay for SocketRelay {
    /// Say hello to the terminal.
    fn hello(&self) -> Result<(), String> {
        send_hello(&self.socket, &self.token)
    }

    /// Run `command` in the terminal.
    fn run(&self, command: &str, cancel: CancelToken) -> Result<CallReply, String> {
        run_call(&self.socket, &self.token, command, &cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Handler that counts hellos and answers runs as told.
    #[derive(Default)]
    struct Fake {
        hellos: AtomicUsize,
        runs: AtomicUsize,
        /// When true, `run` blocks until cancelled and records the wake time.
        block: bool,
        woke: Mutex<Option<Instant>>,
    }

    impl CallHandler for Fake {
        fn hello(&self) {
            self.hellos.fetch_add(1, Ordering::SeqCst);
        }
        fn run(&self, command: String, cancelled: async_channel::Receiver<()>) -> Result<CallReply, String> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            if self.block {
                let _ = cancelled.recv_blocking();
                *self.woke.lock().unwrap() = Some(Instant::now());
                return Err("cancelled".into());
            }
            if command == "fail" { return Err("handler failed".into()); }
            let exit_code = if command == "two" { 2 } else { 0 };
            Ok(CallReply { output: format!("out:{command}"), truncated: false, exit_code })
        }
    }

    fn setup(handler: Arc<Fake>) -> (tempfile::TempDir, McpListener) {
        let dir = tempfile::tempdir().unwrap();
        let path = mcp_socket_path(dir.path(), 1, 1).unwrap();
        let listener = McpListener::bind(path, "t".repeat(32), handler).unwrap();
        (dir, listener)
    }

    #[test]
    fn hello_with_the_right_token_reaches_the_handler() {
        let fake = Arc::new(Fake::default());
        let (_dir, listener) = setup(fake.clone());
        send_hello(listener.path(), listener.token()).unwrap();
        assert_eq!(fake.hellos.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_bad_token_is_refused_and_never_reaches_the_handler() {
        let fake = Arc::new(Fake::default());
        let (_dir, listener) = setup(fake.clone());
        let hello = send_hello(listener.path(), "wrong");
        assert!(hello.unwrap_err().contains("bad token"));
        let run = run_call(listener.path(), "wrong", "x", &CancelToken::new());
        assert!(run.unwrap_err().contains("bad token"));
        assert_eq!(fake.hellos.load(Ordering::SeqCst), 0);
        assert_eq!(fake.runs.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_run_returns_the_handler_reply() {
        let (_dir, listener) = setup(Arc::new(Fake::default()));
        let reply = run_call(listener.path(), listener.token(), "two", &CancelToken::new()).unwrap();
        assert_eq!(reply, CallReply { output: "out:two".into(), truncated: false, exit_code: 2 });
    }

    #[test]
    fn a_handler_error_is_an_error_for_the_caller() {
        let (_dir, listener) = setup(Arc::new(Fake::default()));
        let error = run_call(listener.path(), listener.token(), "fail", &CancelToken::new()).unwrap_err();
        assert!(error.contains("handler failed"), "{error}");
    }

    #[test]
    fn a_multi_line_command_arrives_unchanged() {
        let (_dir, listener) = setup(Arc::new(Fake::default()));
        let reply = run_call(listener.path(), listener.token(), "a\nb \"q\"", &CancelToken::new()).unwrap();
        assert_eq!(reply.output, "out:a\nb \"q\"");
    }

    #[test]
    fn closing_the_helper_side_signals_cancel() {
        let fake = Arc::new(Fake { block: true, ..Default::default() });
        let (_dir, listener) = setup(fake.clone());
        let cancel = CancelToken::new();
        let path = listener.path().to_path_buf();
        let token = listener.token().to_string();
        let thread = {
            let cancel = cancel.clone();
            std::thread::spawn(move || run_call(&path, &token, "sleep", &cancel))
        };
        let start = Instant::now();
        while fake.runs.load(Ordering::SeqCst) == 0 {
            assert!(start.elapsed() < Duration::from_secs(5), "the call never started");
            std::thread::sleep(Duration::from_millis(10));
        }
        let cancelled_at = Instant::now();
        cancel.cancel();
        // The helper side returns at once, with no answer to wait for.
        assert!(thread.join().unwrap().is_err());
        while fake.woke.lock().unwrap().is_none() {
            assert!(cancelled_at.elapsed() < Duration::from_secs(1), "the handler was not woken");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_call_cancelled_before_it_starts_returns_an_error() {
        // The handler would block forever: the call must return without an answer.
        let (_dir, listener) = setup(Arc::new(Fake { block: true, ..Default::default() }));
        let cancel = CancelToken::new();
        cancel.cancel();
        let start = Instant::now();
        assert!(run_call(listener.path(), listener.token(), "x", &cancel).is_err());
        assert!(start.elapsed() < Duration::from_secs(1), "the call waited for an answer");
    }

    #[test]
    fn dropping_the_listener_removes_the_socket_and_answers_new_calls_with_an_error() {
        let (_dir, listener) = setup(Arc::new(Fake::default()));
        let path = listener.path().to_path_buf();
        let token = listener.token().to_string();
        drop(listener);
        assert!(!path.exists());
        let error = run_call(&path, &token, "x", &CancelToken::new()).unwrap_err();
        assert!(error.contains(&path.display().to_string()), "{error}");
    }

    #[test]
    fn two_calls_at_once_get_their_own_replies() {
        let (_dir, listener) = setup(Arc::new(Fake::default()));
        let threads: Vec<_> = ["one", "three"].into_iter().map(|c| {
            let path = listener.path().to_path_buf();
            let token = listener.token().to_string();
            std::thread::spawn(move || run_call(&path, &token, c, &CancelToken::new()).unwrap())
        }).collect();
        let outputs: Vec<String> = threads.into_iter().map(|t| t.join().unwrap().output).collect();
        assert_eq!(outputs, vec!["out:one".to_string(), "out:three".to_string()]);
    }

    #[test]
    fn the_socket_is_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, listener) = setup(Arc::new(Fake::default()));
        let mode = std::fs::metadata(listener.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_hello_to_a_silent_terminal_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let _silent = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let start = Instant::now();
        assert!(send_hello(&path, "t").is_err());
        assert!(start.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn the_token_is_32_hex_chars_and_two_tokens_differ() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn a_too_long_socket_path_is_refused() {
        let long = PathBuf::from(format!("/tmp/{}", "d".repeat(120)));
        assert!(mcp_socket_path(&long, 1, 1).is_err());
        let ok = mcp_socket_path(Path::new("/run/user/1000"), 4242, 3).unwrap();
        assert_eq!(ok, PathBuf::from("/run/user/1000/opusdm-terminal-mcp-4242-3.sock"));
    }
}
