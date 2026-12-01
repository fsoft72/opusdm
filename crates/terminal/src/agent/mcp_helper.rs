//! The stdio MCP server behind `opusdm-terminal --agent-mcp SOCKET`.
//!
//! The agent's engine starts this helper as an MCP server and speaks
//! newline-delimited JSON-RPC to it. The helper offers one tool,
//! `run_in_terminal`, and hands each call to a `Relay` (the Unix socket to the
//! running terminal, built elsewhere). This module is the protocol side only.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use serde_json::{json, Value};

/// Log tag of this module.
const TAG: &str = "opusdm-terminal";
/// Name this helper announces as MCP server.
pub const MCP_SERVER_NAME: &str = "opusdm-terminal";
/// Name of the one tool.
pub const MCP_TOOL_NAME: &str = "run_in_terminal";
/// Name of the tool as the agent's engine shows it.
pub const MCP_TOOL_FULL_NAME: &str = "mcp__opusdm-terminal__run_in_terminal";
/// Environment variable holding the session token (kept out of argv).
pub const TOKEN_ENV: &str = "OPUSDM_AGENT_MCP_TOKEN";

/// Protocol version answered when the client does not state one.
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
/// JSON-RPC: the line is not valid JSON.
const PARSE_ERROR: i64 = -32700;
/// JSON-RPC: the message is not a request object.
const INVALID_REQUEST: i64 = -32600;
/// JSON-RPC: unknown method.
const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC: bad parameters.
const INVALID_PARAMS: i64 = -32602;
/// Text of the tool description shown to the model.
const TOOL_DESCRIPTION: &str = "Run a shell command in the user's visible interactive terminal, in that shell's current directory. The call returns when the command ends, with its output and exit code. Nothing runs in the background: a command that never ends holds the call until the user stops it.";

/// Result of one command run by the terminal.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CallReply {
    /// Captured output (the end of it when truncated).
    pub output: String,
    /// Whether the start of the output was dropped.
    pub truncated: bool,
    /// Exit code of the command.
    pub exit_code: i32,
}

/// Lets a running call be cancelled from another thread.
#[derive(Clone, Default)]
pub struct CancelToken {
    inner: Arc<CancelInner>,
}

#[derive(Default)]
struct CancelInner {
    cancelled: AtomicBool,
    hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl CancelToken {
    /// A token that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancel the call: set the flag and run the hook, if any, once.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        let hook = _lock(&self.inner.hook).take();
        if let Some(hook) = hook { hook(); }
    }

    /// Whether the call was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Register what to do on cancel (the socket relay shuts its stream
    /// down). Runs at once when the token is already cancelled.
    pub fn on_cancel(&self, hook: Box<dyn FnOnce() + Send>) {
        *_lock(&self.inner.hook) = Some(hook);
        if self.is_cancelled() {
            let hook = _lock(&self.inner.hook).take();
            if let Some(hook) = hook { hook(); }
        }
    }
}

/// The way to the running terminal.
pub trait Relay: Send + Sync + 'static {
    /// Tell the terminal this helper started (carries the session token).
    fn hello(&self) -> Result<(), String>;
    /// Run `command` in the terminal and wait for its end.
    fn run(&self, command: &str, cancel: CancelToken) -> Result<CallReply, String>;
}

/// Lock a mutex, taking the data even when another thread panicked.
fn _lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Print a trace to stderr when `OPUSDM_DEBUG` is set.
fn _debug(text: &str) {
    if std::env::var_os("OPUSDM_DEBUG").is_some() { eprintln!("opusdm-terminal: mcp: {text}"); }
}

/// Text of a tool result: output, a note when truncated, the exit code.
pub fn tool_result_text(reply: &CallReply) -> String {
    let mut text = reply.output.clone();
    if !text.is_empty() && !text.ends_with('\n') { text.push('\n'); }
    if reply.truncated { text.push_str("[output truncated: the start was lost]\n"); }
    text.push_str(&format!("[exit code: {}]", reply.exit_code));
    text
}

/// Where the answers go: one JSON line each, under one lock.
#[derive(Clone)]
pub struct Output {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl Output {
    /// Wrap a writer (stdout in production).
    pub fn new(writer: Box<dyn Write + Send>) -> Self {
        Self { writer: Arc::new(Mutex::new(writer)) }
    }

    /// Write `message` as one line and flush. A failed write is logged.
    pub fn send(&self, message: &Value) {
        let mut writer = _lock(&self.writer);
        let line = format!("{message}\n");
        if let Err(e) = writer.write_all(line.as_bytes()).and_then(|_| writer.flush()) {
            opusdm_ipc::err_log!(TAG, "mcp: cannot write the answer: {e}");
        }
    }
}

/// The calls in flight: request id to cancel token, plus their threads.
#[derive(Default)]
pub struct CallTable {
    tokens: Mutex<HashMap<String, CancelToken>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl CallTable {
    /// Cancel the call of request `id`; false when it is not running.
    fn _cancel(&self, id: &Value) -> bool {
        let token = _lock(&self.tokens).get(&id.to_string()).cloned();
        match token {
            Some(token) => { token.cancel(); true }
            None => false,
        }
    }

    /// Cancel every running call.
    pub fn cancel_all(&self) {
        let tokens: Vec<CancelToken> = _lock(&self.tokens).values().cloned().collect();
        for token in tokens { token.cancel(); }
    }

    /// Wait until every call thread ended.
    pub fn wait_all(&self) {
        loop {
            let handle = _lock(&self.threads).pop();
            let Some(handle) = handle else { return };
            if handle.join().is_err() {
                opusdm_ipc::err_log!(TAG, "mcp: a call thread panicked");
            }
        }
    }
}

/// One MCP session: the relay, the hello outcome and the calls in flight.
pub struct Server {
    relay: Arc<dyn Relay>,
    hello_sent: AtomicBool,
    hello_error: Mutex<Option<String>>,
    calls: Arc<CallTable>,
    out: Output,
}

impl Server {
    /// A server answering on `out`. The hello is sent after the first
    /// `tools/list` answer; when it fails, every later call answers with its
    /// error.
    pub fn new(relay: Arc<dyn Relay>, out: Output) -> Self {
        Self { relay, hello_sent: AtomicBool::new(false), hello_error: Mutex::new(None), calls: Arc::new(CallTable::default()), out }
    }

    /// The calls in flight.
    pub fn calls(&self) -> &Arc<CallTable> {
        &self.calls
    }

    /// Handle one line of input. `tools/call` runs on its own thread.
    pub fn handle_line(&self, line: &str) {
        if line.trim().is_empty() { return; }
        let message: Value = match serde_json::from_str(line) {
            Ok(message) => message,
            Err(e) => return self.out.send(&_error(Value::Null, PARSE_ERROR, &format!("parse error: {e}"))),
        };
        let Some(object) = message.as_object() else {
            return self.out.send(&_error(Value::Null, INVALID_REQUEST, "the message is not an object"));
        };
        let method = object.get("method").and_then(Value::as_str);
        let id = object.get("id").cloned();
        let params = object.get("params").cloned().unwrap_or(Value::Null);
        match (method, id) {
            (None, _) => _debug("ignored a message without a method"),
            (Some(method), None) => self._notification(method, &params),
            (Some(method), Some(id)) => self._request(method, id, &params),
        }
    }

    /// Handle a notification: only `notifications/cancelled` does anything.
    fn _notification(&self, method: &str, params: &Value) {
        if method != "notifications/cancelled" { return _debug(&format!("notification {method}")); }
        let Some(id) = params.get("requestId") else {
            return opusdm_ipc::err_log!(TAG, "mcp: cancelled without a requestId");
        };
        if !self.calls._cancel(id) { _debug(&format!("cancelled {id}: not running")); }
    }

    /// Handle a request and answer it (a call answers from its thread).
    fn _request(&self, method: &str, id: Value, params: &Value) {
        match method {
            "initialize" => {
                let version = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(DEFAULT_PROTOCOL_VERSION);
                _debug(&format!("initialize, protocol {version}"));
                self.out.send(&_result(id, json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": MCP_SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
                })));
            }
            "ping" => self.out.send(&_result(id, json!({}))),
            "tools/list" => {
                self.out.send(&_result(id, json!({ "tools": [_tool()] })));
                self._hello_once();
            }
            "tools/call" => self._call(id, params),
            _ => self.out.send(&_error(id, METHOD_NOT_FOUND, &format!("method not found: {method}"))),
        }
    }

    /// Send the hello the first time only: the engine has accepted the tool
    /// once it asked for the list. A failure is logged and kept for the calls.
    fn _hello_once(&self) {
        if self.hello_sent.swap(true, Ordering::SeqCst) { return; }
        let Err(error) = self.relay.hello() else { return };
        opusdm_ipc::err_log!(TAG, "mcp: hello failed: {error}");
        *_lock(&self.hello_error) = Some(error);
    }

    /// Start a `tools/call` on its own thread.
    fn _call(&self, id: Value, params: &Value) {
        if params.get("name").and_then(Value::as_str) != Some(MCP_TOOL_NAME) {
            return self.out.send(&_error(id, INVALID_PARAMS, "unknown tool"));
        }
        let Some(command) = params.pointer("/arguments/command").and_then(Value::as_str) else {
            return self.out.send(&_error(id, INVALID_PARAMS, "the argument \"command\" must be a string"));
        };
        let command = command.to_string();
        let token = CancelToken::new();
        _lock(&self.calls.tokens).insert(id.to_string(), token.clone());
        let (relay, hello_error, calls, out) = (self.relay.clone(), _lock(&self.hello_error).clone(), self.calls.clone(), self.out.clone());
        let token_for_answer = token.clone();
        let handle = std::thread::spawn(move || {
            let outcome = match hello_error {
                Some(error) => Err(error),
                None => _run_guarded(relay.as_ref(), &command, token),
            };
            _lock(&calls.tokens).remove(&id.to_string());
            if token_for_answer.is_cancelled() { return _debug(&format!("call {id} was cancelled: no answer")); }
            out.send(&_result(id, _tool_result(outcome)));
        });
        let mut threads = _lock(&self.calls.threads);
        threads.retain(|thread| !thread.is_finished());
        threads.push(handle);
    }
}

/// Run the call on the relay; a panic becomes an error outcome, so the
/// request is always answered and its token removed.
fn _run_guarded(relay: &dyn Relay, command: &str, token: CancelToken) -> Result<CallReply, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| relay.run(command, token))) {
        Ok(outcome) => outcome,
        Err(_) => {
            opusdm_ipc::err_log!(TAG, "mcp: the relay panicked while running a call");
            Err("internal error: the terminal relay panicked".to_string())
        }
    }
}

/// The `tools/call` result for an outcome of the relay.
fn _tool_result(outcome: Result<CallReply, String>) -> Value {
    match outcome {
        Ok(reply) => json!({ "content": [{ "type": "text", "text": tool_result_text(&reply) }], "isError": false }),
        Err(error) => json!({ "content": [{ "type": "text", "text": error }], "isError": true }),
    }
}

/// The definition of the one tool.
fn _tool() -> Value {
    json!({
        "name": MCP_TOOL_NAME,
        "description": TOOL_DESCRIPTION,
        "inputSchema": {
            "type": "object",
            "properties": { "command": { "type": "string", "description": "The shell command to run." } },
            "required": ["command"],
        },
    })
}

/// A JSON-RPC success answer.
fn _result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// A JSON-RPC error answer.
fn _error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Serve `input` line by line, writing answers to `writer`, until `input`
/// ends; then cancel the calls still running and wait for their threads.
fn _serve<R: BufRead, W: Write + Send + 'static>(input: R, writer: W, relay: Arc<dyn Relay>) -> Result<(), String> {
    let server = Server::new(relay, Output::new(Box::new(writer)));
    let mut result = Ok(());
    for line in input.lines() {
        match line {
            Ok(line) => server.handle_line(&line),
            Err(e) => {
                opusdm_ipc::err_log!(TAG, "mcp: cannot read stdin: {e}");
                result = Err(format!("cannot read stdin: {e}"));
                break;
            }
        }
    }
    server.calls().cancel_all();
    server.calls().wait_all();
    result
}

/// Run the helper on stdin and stdout until stdin closes. The hello goes
/// out after the first `tools/list` answer (a failure is written to stderr
/// and answered by every call).
pub fn run_helper(relay: Arc<dyn Relay>) -> Result<(), String> {
    _serve(std::io::stdin().lock(), std::io::stdout(), relay)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Writer collecting what the server prints.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            _lock(&self.0).extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    impl Sink {
        fn lines(&self) -> Vec<Value> {
            let text = String::from_utf8(_lock(&self.0).clone()).unwrap();
            text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
        }
    }

    /// Relay answering with a fixed reply and recording what it saw.
    struct FakeRelay {
        reply: Result<CallReply, String>,
        commands: Mutex<Vec<String>>,
        tokens: Mutex<Vec<CancelToken>>,
        block: Option<Mutex<mpsc::Receiver<()>>>,
        started: Mutex<Option<mpsc::Sender<()>>>,
        hellos: std::sync::atomic::AtomicUsize,
        hello_result: Result<(), String>,
    }

    impl FakeRelay {
        fn new(reply: Result<CallReply, String>) -> Self {
            Self { reply, commands: Mutex::default(), tokens: Mutex::default(), block: None, started: Mutex::new(None), hellos: Default::default(), hello_result: Ok(()) }
        }
    }

    impl Relay for FakeRelay {
        fn hello(&self) -> Result<(), String> {
            self.hellos.fetch_add(1, Ordering::SeqCst);
            self.hello_result.clone()
        }
        fn run(&self, command: &str, cancel: CancelToken) -> Result<CallReply, String> {
            _lock(&self.commands).push(command.to_string());
            _lock(&self.tokens).push(cancel);
            if let Some(started) = _lock(&self.started).take() { started.send(()).unwrap(); }
            if let Some(block) = &self.block { _lock(block).recv_timeout(Duration::from_secs(5)).ok(); }
            self.reply.clone()
        }
    }

    fn reply(output: &str, truncated: bool, exit_code: i32) -> Result<CallReply, String> {
        Ok(CallReply { output: output.into(), truncated, exit_code })
    }

    fn server_with(relay: Arc<FakeRelay>) -> (Server, Sink) {
        let sink = Sink::default();
        (Server::new(relay, Output::new(Box::new(sink.clone()))), sink)
    }

    /// Send the lines, wait for the calls and return the answers.
    fn talk(relay: Arc<FakeRelay>, lines: &[&str]) -> Vec<Value> {
        let (server, sink) = server_with(relay);
        for line in lines { server.handle_line(line); }
        server.calls().wait_all();
        sink.lines()
    }

    fn call_line(id: u64, command: &str) -> String {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"run_in_terminal","arguments":{"command":command}}}).to_string()
    }

    #[test]
    fn initialize_echoes_the_protocol_version_and_offers_tools() {
        let line = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"c","version":"1"}}}"#;
        let answers = talk(Arc::new(FakeRelay::new(reply("", false, 0))), &[line]);
        let result = &answers[0]["result"];
        assert_eq!(answers[0]["id"], json!(1));
        assert_eq!(result["protocolVersion"], "2025-06-18");
        assert!(result["capabilities"]["tools"].is_object());
        assert_eq!(result["serverInfo"]["name"], "opusdm-terminal");
    }

    #[test]
    fn initialize_echoes_a_newer_version_and_a_string_id() {
        let line = r#"{"jsonrpc":"2.0","id":"abc","method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#;
        let answers = talk(Arc::new(FakeRelay::new(reply("", false, 0))), &[line]);
        assert_eq!(answers[0]["id"], json!("abc"));
        assert_eq!(answers[0]["result"]["protocolVersion"], "2025-11-25");
    }

    #[test]
    fn server_discover_is_method_not_found_with_its_string_id() {
        let line = r#"{"jsonrpc":"2.0","id":"server-discover-probe-1","method":"server/discover"}"#;
        let answers = talk(Arc::new(FakeRelay::new(reply("", false, 0))), &[line]);
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["id"], json!("server-discover-probe-1"));
        assert_eq!(answers[0]["error"]["code"], json!(-32601));
    }

    #[test]
    fn tools_list_has_one_tool_with_a_required_command() {
        let line = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let answers = talk(Arc::new(FakeRelay::new(reply("", false, 0))), &[line]);
        let tools = answers[0]["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "run_in_terminal");
        assert_eq!(tools[0]["inputSchema"]["required"], json!(["command"]));
        assert_eq!(tools[0]["inputSchema"]["properties"]["command"]["type"], "string");
        let description = tools[0]["description"].as_str().unwrap();
        assert!(description.contains("visible") && description.contains("background"));
    }

    #[test]
    fn a_call_runs_the_command_and_returns_output_and_exit_code() {
        let relay = Arc::new(FakeRelay::new(reply("hi", false, 3)));
        let answers = talk(relay.clone(), &[&call_line(5, "echo hi")]);
        assert_eq!(answers[0]["id"], json!(5));
        assert_eq!(answers[0]["result"]["content"][0]["text"], "hi\n[exit code: 3]");
        assert_eq!(answers[0]["result"]["isError"], json!(false));
        assert_eq!(*_lock(&relay.commands), vec!["echo hi".to_string()]);
    }

    #[test]
    fn a_multi_line_command_reaches_the_relay_unchanged() {
        let relay = Arc::new(FakeRelay::new(reply("", false, 0)));
        talk(relay.clone(), &[&call_line(1, "cat <<EOF\na\nEOF")]);
        assert_eq!(*_lock(&relay.commands), vec!["cat <<EOF\na\nEOF".to_string()]);
    }

    #[test]
    fn truncated_is_said() {
        let answers = talk(Arc::new(FakeRelay::new(reply("tail", true, 0))), &[&call_line(1, "x")]);
        let text = answers[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.ends_with("[output truncated: the start was lost]\n[exit code: 0]"), "{text}");
    }

    #[test]
    fn a_relay_error_is_an_error_result() {
        let answers = talk(Arc::new(FakeRelay::new(Err("no terminal".into()))), &[&call_line(1, "x")]);
        assert_eq!(answers[0]["result"]["isError"], json!(true));
        assert_eq!(answers[0]["result"]["content"][0]["text"], "no terminal");
    }

    const LIST_LINE: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;

    #[test]
    fn no_hello_is_sent_before_tools_list() {
        let relay = Arc::new(FakeRelay::new(reply("", false, 0)));
        let (server, _sink) = server_with(relay.clone());
        server.handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
        server.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        assert_eq!(relay.hellos.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn exactly_one_hello_follows_the_first_tools_list_and_it_is_answered_first() {
        let relay = Arc::new(FakeRelay::new(reply("", false, 0)));
        let (server, sink) = server_with(relay.clone());
        server.handle_line(LIST_LINE);
        assert_eq!(relay.hellos.load(Ordering::SeqCst), 1);
        assert_eq!(sink.lines().len(), 1);
        server.handle_line(LIST_LINE);
        assert_eq!(relay.hellos.load(Ordering::SeqCst), 1);
        assert_eq!(sink.lines().len(), 2);
    }

    #[test]
    fn a_hello_that_fails_after_tools_list_answers_every_call_with_an_error() {
        let mut relay = FakeRelay::new(reply("", false, 0));
        relay.hello_result = Err("bad token".into());
        let relay = Arc::new(relay);
        let (server, sink) = server_with(relay.clone());
        server.handle_line(LIST_LINE);
        server.handle_line(&call_line(1, "x"));
        server.calls().wait_all();
        let answers = sink.lines();
        assert_eq!(answers[1]["result"]["isError"], json!(true));
        assert_eq!(answers[1]["result"]["content"][0]["text"], "bad token");
        assert!(_lock(&relay.commands).is_empty());
    }

    #[test]
    fn a_missing_command_is_an_invalid_params_error() {
        let line = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"run_in_terminal","arguments":{}}}"#;
        let answers = talk(Arc::new(FakeRelay::new(reply("", false, 0))), &[line]);
        assert_eq!(answers[0]["error"]["code"], json!(-32602));
    }

    #[test]
    fn an_unknown_tool_is_an_invalid_params_error() {
        let line = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"other","arguments":{"command":"x"}}}"#;
        let answers = talk(Arc::new(FakeRelay::new(reply("", false, 0))), &[line]);
        assert_eq!(answers[0]["error"]["code"], json!(-32602));
    }

    #[test]
    fn an_unknown_method_is_method_not_found() {
        let line = r#"{"jsonrpc":"2.0","id":9,"method":"resources/list"}"#;
        let answers = talk(Arc::new(FakeRelay::new(reply("", false, 0))), &[line]);
        assert_eq!(answers[0]["error"]["code"], json!(-32601));
    }

    #[test]
    fn ping_answers_an_empty_result() {
        let answers = talk(Arc::new(FakeRelay::new(reply("", false, 0))), &[r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#]);
        assert_eq!(answers[0]["result"], json!({}));
    }

    #[test]
    fn notifications_never_get_an_answer() {
        let lines = [
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","method":"something/else","params":{}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":99}}"#,
        ];
        assert!(talk(Arc::new(FakeRelay::new(reply("", false, 0))), &lines).is_empty());
    }

    #[test]
    fn garbage_gets_a_parse_error_with_a_null_id() {
        let answers = talk(Arc::new(FakeRelay::new(reply("", false, 0))), &["{nope"]);
        assert_eq!(answers[0]["error"]["code"], json!(-32700));
        assert_eq!(answers[0]["id"], Value::Null);
    }

    #[test]
    fn cancelled_cancels_the_running_call() {
        let (release, block) = mpsc::channel();
        let (started_tx, started) = mpsc::channel();
        let mut relay = FakeRelay::new(reply("late", false, 0));
        relay.block = Some(Mutex::new(block));
        *_lock(&relay.started) = Some(started_tx);
        let relay = Arc::new(relay);
        let (server, sink) = server_with(relay.clone());
        server.handle_line(&call_line(7, "sleep 100"));
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        let token = _lock(&relay.tokens)[0].clone();
        assert!(!token.is_cancelled());
        server.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#);
        assert!(token.is_cancelled());
        release.send(()).unwrap();
        server.calls().wait_all();
        assert!(sink.lines().is_empty(), "a cancelled request must not be answered");
    }

    #[test]
    fn the_cancel_hook_runs_once_even_when_set_after_the_cancel() {
        let token = CancelToken::new();
        let count = Arc::new(Mutex::new(0));
        token.cancel();
        let c = count.clone();
        token.on_cancel(Box::new(move || *_lock(&c) += 1));
        token.cancel();
        assert_eq!(*_lock(&count), 1);
    }

    /// Relay whose call ends only when it is cancelled.
    struct BlockingRelay {
        started: Mutex<Option<mpsc::Sender<CancelToken>>>,
    }

    impl Relay for BlockingRelay {
        fn hello(&self) -> Result<(), String> { Ok(()) }
        fn run(&self, _command: &str, cancel: CancelToken) -> Result<CallReply, String> {
            let (wake, asleep) = mpsc::channel::<()>();
            cancel.on_cancel(Box::new(move || { wake.send(()).ok(); }));
            if let Some(started) = _lock(&self.started).take() { started.send(cancel.clone()).unwrap(); }
            asleep.recv_timeout(Duration::from_secs(5)).map_err(|_| "never cancelled".to_string())?;
            Err("cancelled".into())
        }
    }

    #[test]
    fn serve_ends_at_end_of_input_and_cancels_a_running_call() {
        let (started_tx, started) = mpsc::channel();
        let relay: Arc<dyn Relay> = Arc::new(BlockingRelay { started: Mutex::new(Some(started_tx)) });
        let input = std::io::Cursor::new(format!("{}\n", call_line(1, "sleep 100")).into_bytes());
        let sink = Sink::default();
        let thread = std::thread::spawn({
            let sink = sink.clone();
            move || _serve(input, sink, relay)
        });
        let token = started.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(thread.join().unwrap(), Ok(()));
        assert!(token.is_cancelled());
        assert!(sink.lines().is_empty(), "a cancelled call must not be answered");
    }

    /// Relay whose call panics.
    struct PanickingRelay;

    impl Relay for PanickingRelay {
        fn hello(&self) -> Result<(), String> { Ok(()) }
        fn run(&self, _command: &str, _cancel: CancelToken) -> Result<CallReply, String> {
            panic!("relay blew up");
        }
    }

    #[test]
    fn a_panic_in_the_relay_still_answers_with_an_error_and_forgets_the_call() {
        let sink = Sink::default();
        let server = Server::new(Arc::new(PanickingRelay), Output::new(Box::new(sink.clone())));
        server.handle_line(&call_line(3, "boom"));
        server.calls().wait_all();
        let answers = sink.lines();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["id"], json!(3));
        assert_eq!(answers[0]["result"]["isError"], json!(true));
        assert!(_lock(&server.calls().tokens).is_empty());
    }

    #[test]
    fn finished_call_threads_are_reaped_while_the_session_goes_on() {
        let relay = Arc::new(FakeRelay::new(reply("ok", false, 0)));
        let (server, sink) = server_with(relay);
        for id in 0..20u64 {
            server.handle_line(&call_line(id, "true"));
            while sink.lines().len() <= id as usize { std::thread::sleep(Duration::from_millis(2)); }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(_lock(&server.calls().threads).len() <= 2, "finished threads were kept");
        server.calls().wait_all();
    }
}
