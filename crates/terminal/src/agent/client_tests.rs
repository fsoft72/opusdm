//! Tests of the ACP client against the mock server
//! (`crates/terminal/examples/mock_acp_agent.rs`).

use super::*;
use crate::agent::config::{AgentProfile, AgentServer};
use crate::agent::options::ConfigOption;
use std::path::Path;
use std::sync::Once;
use std::time::{Duration, Instant};

/// Longest wait for one event; a bug fails the test instead of hanging it.
const EVENT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a test watches for events that must not come.
const QUIET_WINDOW: Duration = Duration::from_millis(1500);
/// How long a killed server may take to disappear.
const KILL_TIMEOUT: Duration = Duration::from_secs(5);

/// Builds the mock binary once when it is missing or older than its source
/// (`cargo test -p opusdm-terminal` builds examples itself, a filtered
/// `--bin` run does not).
static BUILD: Once = Once::new();

/// Target profile directory of the running test binary (`target/debug`).
fn _profile_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("test binary path");
    exe.parent().and_then(Path::parent).expect("target profile dir").to_path_buf()
}

/// True when `binary` exists and is newer than `source`.
fn _is_fresh(binary: &Path, source: &Path) -> bool {
    let modified = |path: &Path| std::fs::metadata(path).and_then(|meta| meta.modified()).ok();
    matches!((modified(binary), modified(source)), (Some(bin), Some(src)) if bin >= src)
}

/// Path of the mock agent binary, built on demand.
fn mock_path() -> PathBuf {
    let binary = _profile_dir().join("examples").join("mock_acp_agent");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/mock_acp_agent.rs");
    BUILD.call_once(|| {
        if _is_fresh(&binary, &source) { return; }
        let mut build = std::process::Command::new(env!("CARGO"));
        build.args(["build", "--example", "mock_acp_agent", "-p", "opusdm-terminal"]).current_dir(env!("CARGO_MANIFEST_DIR"));
        let profile = _profile_dir().file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
        if profile != "debug" { build.args(["--profile", &profile]); }
        let status = build.status().expect("cannot run cargo to build the mock agent");
        assert!(status.success(), "building the mock agent failed");
    });
    assert!(binary.exists(), "mock agent missing at {}", binary.display());
    binary
}

/// A config whose only profile is a `Custom` one running `command` with
/// `arguments`.
fn _custom_config(command: &str, arguments: Vec<String>) -> AgentConfig {
    AgentConfig::single(AgentProfile { name: "Test".into(), kind: AgentServer::Custom, command: command.into(), arguments })
}

/// A config whose only profile is of `kind` (its program is a placeholder:
/// the tests swap it for the mock).
fn _kind_config(kind: AgentServer) -> AgentConfig {
    AgentConfig::single(AgentProfile { name: "Test".into(), kind, command: "npx".into(), arguments: Vec::new() })
}

/// A `Custom` config running the mock with `args`.
fn mock_config(args: &[&str]) -> AgentConfig {
    _custom_config(&mock_path().to_string_lossy(), args.iter().map(|arg| arg.to_string()).collect())
}

/// Waits up to `timeout` for the next event.
fn try_next(handle: &AgentHandle, timeout: Duration) -> Option<AgentEvent> {
    let deadline = Instant::now() + timeout;
    loop {
        match handle.events.try_recv() {
            Ok(event) => return Some(event),
            Err(async_channel::TryRecvError::Closed) => return None,
            Err(async_channel::TryRecvError::Empty) => {}
        }
        if Instant::now() >= deadline { return None; }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Reads events until `pick` returns a value; panics after the timeout.
fn wait_for<T>(handle: &AgentHandle, what: &str, mut pick: impl FnMut(AgentEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + EVENT_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = try_next(handle, left).unwrap_or_else(|| panic!("timed out waiting for {what}"));
        if let Some(found) = pick(event) { return found; }
    }
}

/// Waits for `Status(Ready)`, failing on an error first.
fn wait_ready(handle: &AgentHandle) {
    wait_for(handle, "Ready", |event| match event {
        AgentEvent::Status(AgentStatus::Ready) => Some(()),
        AgentEvent::Error(message) => panic!("error before Ready: {message}"),
        _ => None,
    });
}

/// Waits for the next text chunk.
fn wait_text(handle: &AgentHandle) -> String {
    wait_for(handle, "a text chunk", |event| match event { AgentEvent::Text(text) => Some(text), _ => None })
}

/// Waits for the end of the turn and returns its stop reason.
fn wait_turn_end(handle: &AgentHandle) -> String {
    wait_for(handle, "the end of the turn", |event| match event { AgentEvent::TurnEnded(reason) => Some(reason), _ => None })
}

/// Sends a command, failing the test if the thread is gone.
fn send(handle: &AgentHandle, command: AgentCommand) {
    handle.commands.try_send(command).expect("the client thread is gone");
}

/// True when no process has `pid` any more (not even a zombie).
fn is_gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

/// Pids of the live (not zombie) processes of process group `pgid`.
fn group_members(pgid: u32) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .filter_map(|entry| {
            let pid: u32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            // Fields after the command name: state ppid pgrp ...
            let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
            (fields.first() != Some(&"Z") && fields.get(2)?.parse::<u32>().ok()? == pgid).then_some(pid)
        })
        .collect()
}

/// Polls `check` until it holds or `timeout` passes.
fn eventually(timeout: Duration, check: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() { return true; }
        std::thread::sleep(Duration::from_millis(20));
    }
    check()
}

/// A started session that is shut down and checked dead at the end.
struct Rig {
    handle: AgentHandle,
    cwd: tempfile::TempDir,
}

impl Rig {
    /// Starts the mock with `args` in a fresh temporary cwd and waits for Ready.
    fn ready(args: &[&str]) -> Self {
        let cwd = tempfile::tempdir().unwrap();
        let handle = start(&mock_config(args), cwd.path().to_path_buf());
        wait_ready(&handle);
        Rig { handle, cwd }
    }
}

impl Drop for Rig {
    /// Stops the server and makes sure it does not survive the test. While
    /// the test is already panicking a survivor is only reported: a second
    /// panic in Drop would abort the whole test binary.
    fn drop(&mut self) {
        let pid = self.handle.server_pid();
        let _ = self.handle.commands.try_send(AgentCommand::Shutdown);
        let Some(pid) = pid else { return };
        let gone = eventually(KILL_TIMEOUT, || is_gone(pid) && group_members(pid).is_empty());
        if gone { return; }
        if std::thread::panicking() {
            eprintln!("the mock server {pid} survived a failing test");
            return;
        }
        panic!("the mock server {pid} survived the test");
    }
}

#[test]
fn a_prompt_gets_a_streamed_answer() {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Prompt("hello there".into()));
    assert_eq!(wait_text(&rig.handle), "echo: hello there");
    assert_eq!(wait_turn_end(&rig.handle), "EndTurn");
}

#[test]
fn a_second_prompt_works_after_the_first() {
    let rig = Rig::ready(&[]);
    for word in ["one", "two"] {
        send(&rig.handle, AgentCommand::Prompt(word.into()));
        assert_eq!(wait_text(&rig.handle), format!("echo: {word}"));
        assert_eq!(wait_turn_end(&rig.handle), "EndTurn");
    }
}

#[test]
fn a_terminal_request_reaches_the_event_channel_and_the_reply_is_returned() {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Prompt("terminal echo it's here".into()));
    let reply = wait_for(&rig.handle, "terminal create", |event| match event {
        AgentEvent::Terminal(TerminalRequest::Create { command, cwd, reply, .. }) => {
            assert_eq!(command, r"echo 'it'\''s' here");
            assert_eq!(cwd, None);
            Some(reply)
        }
        _ => None,
    });
    reply.try_send(Ok(7)).unwrap();
    let reply = wait_for(&rig.handle, "wait for exit", |event| match event {
        AgentEvent::Terminal(TerminalRequest::WaitForExit { terminal_id, reply }) => Some((terminal_id, reply)),
        _ => None,
    });
    assert_eq!(reply.0, 7);
    reply.1.try_send(Ok(4)).unwrap();
    let reply = wait_for(&rig.handle, "output", |event| match event {
        AgentEvent::Terminal(TerminalRequest::Output { terminal_id, reply }) => Some((terminal_id, reply)),
        _ => None,
    });
    assert_eq!(reply.0, 7);
    reply.1.try_send(Ok(TerminalOutput { output: "it's here".into(), truncated: false, exit_code: Some(4) })).unwrap();
    let released = wait_for(&rig.handle, "release", |event| match event {
        AgentEvent::Terminal(TerminalRequest::Release { terminal_id }) => Some(terminal_id),
        _ => None,
    });
    assert_eq!(released, 7);
    assert_eq!(wait_text(&rig.handle), "exit 4: it's here");
    assert_eq!(wait_turn_end(&rig.handle), "EndTurn");
}

#[test]
fn a_failed_terminal_create_is_an_error_for_the_agent() {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Prompt("terminal-line ls -l | wc -l".into()));
    let reply = wait_for(&rig.handle, "terminal create", |event| match event {
        AgentEvent::Terminal(TerminalRequest::Create { command, reply, .. }) => {
            assert_eq!(command, "ls -l | wc -l");
            Some(reply)
        }
        _ => None,
    });
    reply.try_send(Err("no terminal in this window".into())).unwrap();
    let text = wait_text(&rig.handle);
    assert!(text.starts_with("refused:") && text.contains("no terminal in this window"), "{text}");
    assert_eq!(wait_turn_end(&rig.handle), "EndTurn");
}

/// Runs the `permission` prompt, answers with `option_id` and returns the
/// last tool status and the stop reason.
fn permission_turn(option_id: Option<&str>) -> (String, String) {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Prompt("permission".into()));
    let (id, title, options) = wait_for(&rig.handle, "the permission request", |event| match event {
        AgentEvent::Permission { id, title, options } => Some((id, title, options)),
        _ => None,
    });
    assert_eq!(title, "Run tool");
    let choice = |id: &str, label: &str, allow: bool| PermissionChoice { id: id.into(), label: label.into(), allow };
    assert_eq!(options, vec![choice("allow", "Allow", true), choice("always", "Always allow", true), choice("reject", "Reject", false)]);
    send(&rig.handle, AgentCommand::Permission { id, option_id: option_id.map(String::from) });
    let mut status = String::new();
    loop {
        match try_next(&rig.handle, EVENT_TIMEOUT).expect("timed out in the permission turn") {
            AgentEvent::ToolCall { id, status: new, .. } => {
                assert_eq!(id, "tool-1");
                status = new;
            }
            AgentEvent::TurnEnded(reason) => return (status, reason),
            _ => {}
        }
    }
}

#[test]
fn a_denied_permission_cancels_the_tool() {
    assert_eq!(permission_turn(None), ("failed".to_string(), "Cancelled".to_string()));
    assert_eq!(permission_turn(Some("reject")), ("failed".to_string(), "EndTurn".to_string()));
}

#[test]
fn an_allowed_permission_completes_the_tool() {
    assert_eq!(permission_turn(Some("allow")), ("completed".to_string(), "EndTurn".to_string()));
    assert_eq!(permission_turn(Some("always")), ("completed".to_string(), "EndTurn".to_string()));
}

#[test]
fn a_permission_option_is_an_allow_only_for_the_allow_kinds() {
    let kinds = [
        (PermissionOptionKind::AllowOnce, true),
        (PermissionOptionKind::AllowAlways, true),
        (PermissionOptionKind::RejectOnce, false),
        (PermissionOptionKind::RejectAlways, false),
    ];
    for (kind, allow) in kinds {
        let choice = _permission_choice(&PermissionOption::new("id-1", "Label", kind));
        assert_eq!(choice, PermissionChoice { id: "id-1".into(), label: "Label".into(), allow }, "{kind:?}");
    }
}

#[test]
fn cancel_ends_a_running_turn() {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Prompt("slow".into()));
    assert_eq!(wait_text(&rig.handle), "slow");
    send(&rig.handle, AgentCommand::Cancel);
    assert_eq!(wait_turn_end(&rig.handle), "Cancelled");
}

#[test]
fn shutdown_kills_the_server_process() {
    // `--linger` ignores the closed stdin and has a `sleep` child: only a
    // group kill ends both.
    let rig = Rig::ready(&["--linger"]);
    let pid = rig.handle.server_pid().expect("the server pid is known once Ready");
    assert!(eventually(KILL_TIMEOUT, || group_members(pid).len() >= 2), "the mock and its child should run: {:?}", group_members(pid));
    send(&rig.handle, AgentCommand::Shutdown);
    wait_for(&rig.handle, "Disconnected", |event| match event {
        AgentEvent::Status(AgentStatus::Disconnected) => Some(()),
        AgentEvent::Error(message) => panic!("a shutdown is not an error: {message}"),
        _ => None,
    });
    assert!(eventually(KILL_TIMEOUT, || is_gone(pid)), "the server {pid} survived Shutdown");
    assert!(eventually(KILL_TIMEOUT, || group_members(pid).is_empty()), "the server's group survived: {:?}", group_members(pid));
}

#[test]
fn dropping_the_handle_kills_the_server_process() {
    let cwd = tempfile::tempdir().unwrap();
    let handle = start(&mock_config(&["--linger"]), cwd.path().to_path_buf());
    wait_ready(&handle);
    let pid = handle.server_pid().expect("the server pid is known once Ready");
    assert!(eventually(KILL_TIMEOUT, || group_members(pid).len() >= 2), "the mock and its child should run");
    drop(handle);
    assert!(eventually(KILL_TIMEOUT, || is_gone(pid)), "the server {pid} survived the handle");
    assert!(eventually(KILL_TIMEOUT, || group_members(pid).is_empty()), "the server's group survived: {:?}", group_members(pid));
}

/// Waits for an error and then `Disconnected`; returns the error message.
fn wait_error_then_disconnected(handle: &AgentHandle) -> String {
    let message = wait_for(handle, "an error", |event| match event {
        AgentEvent::Error(message) => Some(message),
        AgentEvent::Status(AgentStatus::Ready) => panic!("Ready before the error"),
        _ => None,
    });
    wait_for(handle, "Disconnected", |event| match event { AgentEvent::Status(AgentStatus::Disconnected) => Some(()), _ => None });
    message
}

#[test]
fn a_server_that_cannot_start_reports_an_error_event() {
    let config = _custom_config("/nonexistent", Vec::new());
    let handle = start(&config, std::env::temp_dir());
    let message = wait_error_then_disconnected(&handle);
    assert!(message.contains("/nonexistent"), "{message}");
    assert_eq!(handle.server_pid(), None);
}

#[test]
fn a_server_that_fails_the_handshake_shows_its_stderr() {
    let cwd = tempfile::tempdir().unwrap();
    let handle = start(&mock_config(&["--exit-at-start"]), cwd.path().to_path_buf());
    let message = wait_error_then_disconnected(&handle);
    assert!(message.contains("refusing to start"), "{message}");
}

#[test]
fn a_server_that_dies_shows_its_stderr() {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Prompt("exit".into()));
    // Every error until Disconnected: exactly one, the exit with the stderr,
    // never the closed transport of the failed prompt.
    let mut errors = Vec::new();
    wait_for(&rig.handle, "Disconnected", |event| match event {
        AgentEvent::Error(message) => {
            errors.push(message);
            None
        }
        AgentEvent::Status(AgentStatus::Disconnected) => Some(()),
        _ => None,
    });
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("dying on request") && errors[0].contains("exited"), "{errors:?}");
}

#[test]
fn an_empty_custom_command_is_rejected_without_spawning() {
    for command in ["", "   "] {
        let config = _custom_config(command, vec!["x".into()]);
        let handle = start(&config, std::env::temp_dir());
        let message = wait_error_then_disconnected(&handle);
        assert!(message.contains("command"), "{message}");
        assert_eq!(handle.server_pid(), None);
        assert!(handle.commands.is_closed(), "no thread may be waiting for commands");
    }
}

#[test]
fn a_path_outside_the_cwd_is_refused_for_fs_requests() {
    let rig = Rig::ready(&[]);
    let inside = rig.cwd.path().join("note.txt");
    std::fs::write(&inside, "inside text").unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    let escape = rig.cwd.path().join("../escape.txt");
    for prompt in [format!("read {}", outside.path().display()), format!("read {}", escape.display()), format!("write {}", escape.display())] {
        send(&rig.handle, AgentCommand::Prompt(prompt.clone()));
        let text = wait_text(&rig.handle);
        assert!(text.starts_with("refused:") && text.contains("outside"), "{prompt}: {text}");
        wait_turn_end(&rig.handle);
    }
    assert!(!escape.exists());
    // A dangling link planted in the cwd must not carry a write outside.
    let pwned = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(pwned.path().join("pwned.txt"), rig.cwd.path().join("evil")).unwrap();
    send(&rig.handle, AgentCommand::Prompt(format!("write {}", rig.cwd.path().join("evil").display())));
    let text = wait_text(&rig.handle);
    assert!(text.starts_with("refused:") && text.contains("dangling"), "{text}");
    wait_turn_end(&rig.handle);
    assert!(!pwned.path().join("pwned.txt").exists());
    send(&rig.handle, AgentCommand::Prompt(format!("read {}", inside.display())));
    assert_eq!(wait_text(&rig.handle), "read: inside text");
    wait_turn_end(&rig.handle);
    let written = rig.cwd.path().join("new.txt");
    send(&rig.handle, AgentCommand::Prompt(format!("write {}", written.display())));
    assert_eq!(wait_text(&rig.handle), "written");
    wait_turn_end(&rig.handle);
    assert_eq!(std::fs::read_to_string(&written).unwrap(), "written by mock");
}

#[test]
fn a_fifo_or_an_oversized_file_is_refused_without_freezing_the_session() {
    let rig = Rig::ready(&[]);
    let pipe = rig.cwd.path().join("pipe");
    let c_path = std::ffi::CString::new(pipe.to_string_lossy().as_bytes()).unwrap();
    // SAFETY: `c_path` is a valid NUL-terminated path for the whole call.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo failed");
    let big = rig.cwd.path().join("big");
    std::fs::File::create(&big).unwrap().set_len(crate::agent::paths::MAX_READ_BYTES + 1).unwrap();
    let cases = [(format!("read {}", pipe.display()), "not a regular file"), (format!("write {}", pipe.display()), "not a regular file"), (format!("read {}", big.display()), "too large")];
    for (prompt, expected) in cases {
        send(&rig.handle, AgentCommand::Prompt(prompt.clone()));
        let text = wait_text(&rig.handle);
        assert!(text.starts_with("refused:") && text.contains(expected), "{prompt}: {text}");
        wait_turn_end(&rig.handle);
    }
    // The session still answers.
    send(&rig.handle, AgentCommand::Prompt("still there".into()));
    assert_eq!(wait_text(&rig.handle), "echo: still there");
    wait_turn_end(&rig.handle);
}

#[test]
fn a_replaced_session_stays_silent() {
    let mut rig = Rig::ready(&["--tag-old"]);
    let old_pid = rig.handle.server_pid().unwrap();
    send(&rig.handle, AgentCommand::Prompt("slow".into()));
    assert_eq!(wait_text(&rig.handle), "slow");
    rig.handle.restart(&mock_config(&["--tag-new"]), rig.cwd.path().to_path_buf(), true);
    wait_for(&rig.handle, "Starting", |event| match event {
        AgentEvent::Status(AgentStatus::Starting) => Some(()),
        other => panic!("the old session spoke after the restart: {other:?}"),
    });
    // The only event between the new Starting and Ready is nothing at all.
    wait_for(&rig.handle, "Ready", |event| match event {
        AgentEvent::Status(AgentStatus::Ready) => Some(()),
        other => panic!("unexpected event before the new Ready: {other:?}"),
    });
    assert!(eventually(KILL_TIMEOUT, || is_gone(old_pid)), "the replaced server {old_pid} survived");
    assert_ne!(rig.handle.server_pid(), Some(old_pid));
    if let Some(event) = try_next(&rig.handle, QUIET_WINDOW) { panic!("unexpected event after the restart: {event:?}"); }
    send(&rig.handle, AgentCommand::Prompt("after".into()));
    assert_eq!(wait_text(&rig.handle), "echo: after");
}

#[test]
fn the_terminal_command_quotes_the_arguments() {
    assert_eq!(_terminal_command("ls -l | wc -l", &[]), "ls -l | wc -l");
    assert_eq!(_terminal_command("echo", &["it's".into(), "a b".into(), "plain".into()]), r"echo 'it'\''s' 'a b' plain");
    assert_eq!(_terminal_command("my prog", &["x".into()]), "'my prog' x");
}

#[test]
fn a_permission_for_an_unknown_id_is_logged_not_fatal() {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Permission { id: 999, option_id: None });
    send(&rig.handle, AgentCommand::Prompt("still alive".into()));
    assert_eq!(wait_text(&rig.handle), "echo: still alive");
}

#[test]
fn a_prompt_during_a_turn_is_an_error_event() {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Prompt("slow".into()));
    assert_eq!(wait_text(&rig.handle), "slow");
    send(&rig.handle, AgentCommand::Prompt("too early".into()));
    let message = wait_for(&rig.handle, "the busy error", |event| match event { AgentEvent::Error(message) => Some(message), _ => None });
    assert!(message.contains("turn"), "{message}");
    send(&rig.handle, AgentCommand::Cancel);
    assert_eq!(wait_turn_end(&rig.handle), "Cancelled");
}

/// Starts the mock for `server` (its launch as `start` computes it, with
/// the program swapped for the mock: the real presets run `npx`) and waits
/// for Ready.
fn mock_for_server(server: AgentServer, cwd: &Path) -> AgentHandle {
    let mut launch = _launch(&_kind_config(server), false);
    launch.program = mock_path().to_string_lossy().to_string();
    launch.args = Vec::new();
    let handle = _start(launch, cwd.to_path_buf());
    wait_ready(&handle);
    handle
}

#[test]
fn the_session_request_carries_the_system_prompt_append() {
    use crate::agent::guard::{PromptContext, RULE_BLOCK_START, WORK_DIR_RULE};
    let cwd = tempfile::tempdir().unwrap();
    let handle = mock_for_server(AgentServer::ClaudeCode, cwd.path());
    send(&handle, AgentCommand::Prompt("show-meta".into()));
    let expected = serde_json::json!({ "systemPrompt": { "append": WORK_DIR_RULE } });
    assert_eq!(wait_text(&handle), format!("meta: {expected}"));
    wait_turn_end(&handle);
    // The Claude prompt carries the directory line only, never the rule.
    let mut context = PromptContext::new(AgentServer::ClaudeCode);
    let text = context.build("echo-prompt hi", Some(cwd.path()));
    send(&handle, AgentCommand::Prompt(text.clone()));
    let echoed = wait_text(&handle);
    assert_eq!(echoed, format!("prompt{{{{{{{text}}}}}}}"));
    assert!(!echoed.contains(RULE_BLOCK_START) && !echoed.contains(WORK_DIR_RULE), "{echoed}");
    wait_turn_end(&handle);
    drop(handle);
    for server in [AgentServer::Pi, AgentServer::Custom] {
        let handle = mock_for_server(server, cwd.path());
        send(&handle, AgentCommand::Prompt("show-meta".into()));
        assert_eq!(wait_text(&handle), "meta: null", "{server:?}");
        wait_turn_end(&handle);
    }
}

#[test]
fn the_mock_runs_its_behaviours_after_the_context_blocks() {
    use crate::agent::guard::PromptContext;
    let rig = Rig::ready(&[]);
    let mut context = PromptContext::new(AgentServer::Custom);
    send(&rig.handle, AgentCommand::Prompt(context.build("stream 2", Some(rig.cwd.path()))));
    assert_eq!(wait_text(&rig.handle), "w1 ");
    wait_turn_end(&rig.handle);
}

#[test]
fn a_failed_prompt_is_an_error_and_the_session_goes_on() {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Prompt("fail".into()));
    let message = wait_for(&rig.handle, "the prompt error", |event| match event { AgentEvent::Error(message) => Some(message), _ => None });
    assert!(message.contains("failing the prompt on request"), "{message}");
    assert_eq!(wait_turn_end(&rig.handle), "Error");
    send(&rig.handle, AgentCommand::Prompt("after".into()));
    assert_eq!(wait_text(&rig.handle), "echo: after");
}

#[test]
fn the_file_root_follows_the_active_directory() {
    let rig = Rig::ready(&[]);
    let old = rig.cwd.path().join("old.txt");
    std::fs::write(&old, "old text").unwrap();
    send(&rig.handle, AgentCommand::Prompt(format!("read {}", old.display())));
    assert_eq!(wait_text(&rig.handle), "read: old text");
    wait_turn_end(&rig.handle);
    let moved = tempfile::tempdir().unwrap();
    let new = moved.path().join("new.txt");
    std::fs::write(&new, "new text").unwrap();
    assert_eq!(rig.handle.file_root().follow(Some(moved.path())), Ok(true));
    send(&rig.handle, AgentCommand::Prompt(format!("read {}", old.display())));
    let text = wait_text(&rig.handle);
    assert!(text.starts_with("refused:") && text.contains("ask the user") && text.contains(&moved.path().display().to_string()), "{text}");
    wait_turn_end(&rig.handle);
    send(&rig.handle, AgentCommand::Prompt(format!("read {}", new.display())));
    assert_eq!(wait_text(&rig.handle), "read: new text");
    wait_turn_end(&rig.handle);
}

/// The tool call events of one turn: (id, title, status, command), in order.
fn tool_events(prompt: &str) -> Vec<(String, String, String, Option<ServerCommand>)> {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Prompt(prompt.into()));
    let mut events = Vec::new();
    loop {
        match try_next(&rig.handle, EVENT_TIMEOUT).expect("timed out in the tool call turn") {
            AgentEvent::ToolCall { id, title, status, command } => events.push((id, title, status, command)),
            AgentEvent::TurnEnded(_) => return events,
            _ => {}
        }
    }
}

/// A command of the kind the client reports: its text and where it came from.
fn found(text: &str, from_raw_input: bool) -> Option<ServerCommand> {
    Some(ServerCommand { text: text.into(), from_raw_input })
}

#[test]
fn claude_0_113_gives_the_command_on_the_update_that_has_no_kind() {
    let events = tool_events("claude-bash ls -la /tmp");
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0], ("srv-bash-1".into(), "Terminal".into(), "pending".into(), None));
    assert_eq!(events[1], ("srv-bash-1".into(), "ls -la /tmp".into(), String::new(), found("ls -la /tmp", true)));
    assert_eq!(events[2], ("srv-bash-1".into(), String::new(), "completed".into(), None));
}

#[test]
fn claude_0_73_gives_the_command_on_the_first_call() {
    let events = tool_events("claude-bash-v73 ls -la /tmp");
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0], ("srv-bash-1".into(), "ls -la /tmp".into(), "pending".into(), found("ls -la /tmp", true)));
    assert_eq!(events[1].3, None);
}

#[test]
fn pi_never_gives_bash_as_a_command_and_the_title_command_is_not_final() {
    let events = tool_events("pi-bash git status now");
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!(events[0], ("srv-bash-1".into(), "bash".into(), "pending".into(), None));
    assert_eq!(events[1].3, found("git sta", false));
    assert_eq!(events[2], ("srv-bash-1".into(), "git status now".into(), "in_progress".into(), found("git status now", false)));
    assert_eq!(events[3], ("srv-bash-1".into(), String::new(), "completed".into(), None));
}

#[test]
fn a_read_tool_call_has_no_command() {
    let events = tool_events("read-file /etc/hostname");
    assert_eq!(events, vec![("srv-read-/etc/hostname".into(), "Read /etc/hostname".into(), "completed".into(), None)]);
}

/// Waits for the next `ConfigOptions` event, failing on an `Error` first.
fn wait_options(handle: &AgentHandle) -> Vec<ConfigOption> {
    wait_for(handle, "the config options", |event| match event {
        AgentEvent::ConfigOptions(options) => Some(options),
        AgentEvent::Error(message) => panic!("error before the options: {message}"),
        _ => None,
    })
}

/// `(id, current)` of every option, in order.
fn currents(options: &[ConfigOption]) -> Vec<(String, String)> {
    options.iter().map(|o| (o.id.clone(), o.current.clone())).collect()
}

/// A `SetConfig` command.
fn set_config(config_id: &str, value: &str) -> AgentCommand {
    AgentCommand::SetConfig { config_id: config_id.into(), value: value.into() }
}

#[test]
fn the_options_of_session_new_reach_the_event_channel_after_ready() {
    let rig = Rig::ready(&["--config", "claude"]);
    let options = wait_options(&rig.handle);
    assert_eq!(currents(&options), [("model".to_string(), "default".to_string()), ("effort".to_string(), "default".to_string())]);
    assert_eq!(options[0].kind, crate::agent::options::OptionKind::Model);
    assert_eq!(options[0].choices.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(), ["default", "opus", "sonnet", "haiku"]);
    assert_eq!(options[1].choices.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(), ["default", "low", "medium", "high", "xhigh", "max"]);
    assert_eq!(options[1].choices[4].name, "Xhigh");
}

#[test]
fn the_claude_073_shape_gives_the_same_options() {
    let rig = Rig::ready(&["--config", "claude-073"]);
    let options = wait_options(&rig.handle);
    assert_eq!(currents(&options), [("model".to_string(), "default".to_string()), ("effort".to_string(), "default".to_string())]);
}

#[test]
fn set_config_answers_with_the_new_options() {
    let rig = Rig::ready(&["--config", "claude"]);
    wait_options(&rig.handle);
    send(&rig.handle, set_config("effort", "high"));
    assert_eq!(currents(&wait_options(&rig.handle))[1], ("effort".to_string(), "high".to_string()));
    // A model without effort levels: the effort option goes away.
    send(&rig.handle, set_config("model", "haiku"));
    assert_eq!(currents(&wait_options(&rig.handle)), [("model".to_string(), "haiku".to_string())]);
    send(&rig.handle, set_config("model", "opus"));
    assert_eq!(currents(&wait_options(&rig.handle)), [("model".to_string(), "opus".to_string()), ("effort".to_string(), "default".to_string())]);
    // The session still answers prompts.
    send(&rig.handle, AgentCommand::Prompt("after".into()));
    assert_eq!(wait_text(&rig.handle), "echo: after");
}

#[test]
fn a_refused_value_is_an_error_and_the_options_stay() {
    for shape in ["claude", "claude-073", "pi"] {
        let rig = Rig::ready(&["--config", shape]);
        let before = wait_options(&rig.handle);
        send(&rig.handle, set_config("model", "no-such-model"));
        let message = wait_for(&rig.handle, "the config error", |event| match event {
            AgentEvent::ConfigError(message) => Some(message),
            AgentEvent::ConfigOptions(options) => panic!("{shape}: options before the error: {options:?}"),
            AgentEvent::Error(message) => panic!("{shape}: a config error must not be a session error: {message}"),
            _ => None,
        });
        assert!(message.contains("no-such-model"), "{shape}: {message}");
        assert_eq!(wait_options(&rig.handle), before, "{shape}");
        send(&rig.handle, AgentCommand::Prompt("still there".into()));
        assert_eq!(wait_text(&rig.handle), "echo: still there", "{shape}");
    }
}

#[test]
fn a_listed_value_the_server_refuses_is_an_error_too() {
    let rig = Rig::ready(&["--config", "claude", "--refuse", "sonnet"]);
    let before = wait_options(&rig.handle);
    send(&rig.handle, set_config("model", "sonnet"));
    let message = wait_for(&rig.handle, "the config error", |event| match event { AgentEvent::ConfigError(message) => Some(message), _ => None });
    assert!(message.contains("refused on request"), "{message}");
    assert_eq!(wait_options(&rig.handle), before);
}

#[test]
fn a_config_option_update_replaces_the_options() {
    let rig = Rig::ready(&["--config", "claude"]);
    wait_options(&rig.handle);
    send(&rig.handle, AgentCommand::Prompt("config-update sonnet".into()));
    assert_eq!(currents(&wait_options(&rig.handle))[0], ("model".to_string(), "sonnet".to_string()));
    assert_eq!(wait_text(&rig.handle), "config updated");
    assert_eq!(wait_turn_end(&rig.handle), "EndTurn");
}

#[test]
fn pi_sends_the_update_and_the_answer() {
    let rig = Rig::ready(&["--config", "pi"]);
    let options = wait_options(&rig.handle);
    assert_eq!(currents(&options), [("model".to_string(), "anthropic/claude-sonnet-4-5".to_string()), ("thought_level".to_string(), "medium".to_string())]);
    send(&rig.handle, set_config("thought_level", "high"));
    // The config_option_update notification, then the answer: the same options.
    let first = wait_options(&rig.handle);
    let second = wait_options(&rig.handle);
    assert_eq!(first, second);
    assert_eq!(currents(&first)[1], ("thought_level".to_string(), "high".to_string()));
}

#[test]
fn grouped_models_are_flattened() {
    let rig = Rig::ready(&["--config", "grouped"]);
    let options = wait_options(&rig.handle);
    assert_eq!(options[0].choices.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(), ["anthropic/opus", "anthropic/sonnet", "openai/gpt-5"]);
    assert_eq!(options[0].choices[2].group.as_deref(), Some("OpenAI"));
}

#[test]
fn set_config_during_a_turn_is_refused_and_the_turn_goes_on() {
    let rig = Rig::ready(&["--config", "claude"]);
    let before = wait_options(&rig.handle);
    send(&rig.handle, AgentCommand::Prompt("slow".into()));
    assert_eq!(wait_text(&rig.handle), "slow");
    send(&rig.handle, set_config("effort", "max"));
    let message = wait_for(&rig.handle, "the busy error", |event| match event { AgentEvent::ConfigError(message) => Some(message), _ => None });
    assert!(message.contains("idle"), "{message}");
    assert_eq!(wait_options(&rig.handle), before);
    send(&rig.handle, AgentCommand::Cancel);
    assert_eq!(wait_turn_end(&rig.handle), "Cancelled");
}

#[test]
fn set_config_while_the_server_starts_is_refused() {
    let cwd = tempfile::tempdir().unwrap();
    let handle = start(&mock_config(&["--config", "claude", "--start-delay-ms", "1500"]), cwd.path().to_path_buf());
    send(&handle, set_config("effort", "max"));
    let message = wait_for(&handle, "the busy error", |event| match event {
        AgentEvent::ConfigError(message) => Some(message),
        AgentEvent::Status(AgentStatus::Ready) => panic!("Ready before the refusal"),
        _ => None,
    });
    assert!(message.contains("idle"), "{message}");
    wait_ready(&handle);
    assert_eq!(currents(&wait_options(&handle))[1], ("effort".to_string(), "default".to_string()));
}

#[test]
fn a_prompt_and_a_second_change_sent_while_a_change_waits_are_queued() {
    let rig = Rig::ready(&["--config", "claude", "--set-delay-ms", "800"]);
    wait_options(&rig.handle);
    send(&rig.handle, set_config("effort", "low"));
    send(&rig.handle, set_config("effort", "high"));
    send(&rig.handle, AgentCommand::Prompt("queued".into()));
    assert_eq!(currents(&wait_options(&rig.handle))[1], ("effort".to_string(), "low".to_string()));
    assert_eq!(currents(&wait_options(&rig.handle))[1], ("effort".to_string(), "high".to_string()));
    assert_eq!(wait_text(&rig.handle), "echo: queued");
    assert_eq!(wait_turn_end(&rig.handle), "EndTurn");
}

#[test]
fn a_cancel_while_a_change_waits_drops_the_queued_prompt() {
    let rig = Rig::ready(&["--config", "claude", "--set-delay-ms", "800"]);
    wait_options(&rig.handle);
    send(&rig.handle, set_config("effort", "low"));
    send(&rig.handle, AgentCommand::Prompt("never".into()));
    send(&rig.handle, AgentCommand::Cancel);
    assert_eq!(wait_turn_end(&rig.handle), "Cancelled");
    assert_eq!(currents(&wait_options(&rig.handle))[1], ("effort".to_string(), "low".to_string()));
    if let Some(event) = try_next(&rig.handle, QUIET_WINDOW) { panic!("the dropped prompt ran: {event:?}"); }
}

#[test]
fn a_server_without_options_sends_none() {
    let rig = Rig::ready(&[]);
    send(&rig.handle, AgentCommand::Prompt("hi".into()));
    wait_for(&rig.handle, "the end of the turn", |event| match event {
        AgentEvent::ConfigOptions(options) => panic!("options from a server that offers none: {options:?}"),
        AgentEvent::TurnEnded(_) => Some(()),
        _ => None,
    });
}

#[test]
fn the_options_of_a_replaced_session_are_never_seen() {
    let mut rig = Rig::ready(&["--config", "claude", "--set-delay-ms", "1500"]);
    wait_options(&rig.handle);
    send(&rig.handle, set_config("effort", "max"));
    rig.handle.restart(&mock_config(&["--config", "pi"]), rig.cwd.path().to_path_buf(), true);
    wait_for(&rig.handle, "Starting", |event| match event {
        AgentEvent::Status(AgentStatus::Starting) => Some(()),
        other => panic!("the old session spoke after the restart: {other:?}"),
    });
    wait_ready(&rig.handle);
    assert_eq!(currents(&wait_options(&rig.handle))[1], ("thought_level".to_string(), "medium".to_string()));
    if let Some(event) = try_next(&rig.handle, QUIET_WINDOW) { panic!("unexpected event after the restart: {event:?}"); }
}

/// Builds the terminal binary once: it is the MCP helper the mock spawns
/// (`/proc/<pid>/exe` of the test process is the test harness, not the
/// terminal, and cargo sets `CARGO_BIN_EXE_<name>` only for integration
/// tests). Like [`mock_path`], this runs a nested `cargo build` (of
/// `--bin opusdm-terminal`, in the profile of the test binary) from inside
/// the test run: cargo does nothing when it is fresh, and the first build
/// only compiles the bin itself (the dependencies are shared with the test).
static BUILD_TERMINAL: Once = Once::new();

/// How long the MCP tests wait for the helper's hello.
const TEST_HELLO_TIMEOUT: Duration = Duration::from_secs(2);

/// Path of the `opusdm-terminal` binary, built on demand.
fn terminal_path() -> PathBuf {
    let binary = _profile_dir().join("opusdm-terminal");
    BUILD_TERMINAL.call_once(|| {
        let mut build = std::process::Command::new(env!("CARGO"));
        build.args(["build", "--bin", "opusdm-terminal", "-p", "opusdm-terminal"]).current_dir(env!("CARGO_MANIFEST_DIR"));
        let profile = _profile_dir().file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
        if profile != "debug" { build.args(["--profile", &profile]); }
        let status = build.status().expect("cannot run cargo to build the terminal");
        assert!(status.success(), "building the terminal failed");
    });
    assert!(binary.exists(), "terminal binary missing at {}", binary.display());
    binary
}

/// A short private runtime directory (the socket path must stay under 108
/// bytes; never the owner's `$XDG_RUNTIME_DIR`).
fn runtime_dir() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("rt").tempdir_in("/tmp").unwrap()
}

/// The Claude Code launch with MCP on, the mock as the server (with
/// `args`) and `runtime_dir` as the runtime directory.
fn mcp_launch(args: &[&str], runtime_dir: Option<PathBuf>) -> ServerLaunch {
    let mut launch = _launch(&_kind_config(AgentServer::ClaudeCode), false);
    launch.program = mock_path().to_string_lossy().to_string();
    launch.args = args.iter().map(|arg| arg.to_string()).collect();
    launch.mcp = true;
    launch.runtime_dir = runtime_dir;
    launch.helper_program = terminal_path().to_string_lossy().to_string();
    launch.hello_timeout = TEST_HELLO_TIMEOUT;
    launch
}

/// A session with MCP on, checked dead at the end like [`Rig`].
struct McpRig {
    rig: Rig,
    /// The runtime directory of the socket (removed after the rig).
    _runtime: tempfile::TempDir,
    /// The events read before Ready.
    early: Vec<AgentEvent>,
}

impl Drop for McpRig {
    /// Ends the session and waits until its listener removed the socket,
    /// before the runtime directory goes (so the removal is the session's).
    fn drop(&mut self) {
        let _ = self.rig.handle.commands.try_send(AgentCommand::Shutdown);
        let has_socket = || std::fs::read_dir(self._runtime.path()).map(|entries| entries.flatten().any(|e| e.path().extension().is_some_and(|x| x == "sock"))).unwrap_or(false);
        if eventually(KILL_TIMEOUT, || !has_socket()) { return; }
        if std::thread::panicking() {
            eprintln!("the MCP socket survived a failing test");
            return;
        }
        panic!("the MCP socket survived the session");
    }
}

/// Reads the events up to `Ready` (an `Error` fails the test) and returns
/// those before it.
fn events_until_ready(handle: &AgentHandle) -> Vec<AgentEvent> {
    let mut early = Vec::new();
    wait_for(handle, "Ready", |event| match event {
        AgentEvent::Status(AgentStatus::Ready) => Some(()),
        AgentEvent::Error(message) => panic!("error before Ready: {message}"),
        other => {
            early.push(other);
            None
        }
    });
    early
}

/// Starts the mock with MCP on and waits for Ready.
fn mcp_ready(args: &[&str]) -> McpRig {
    let runtime = runtime_dir();
    let cwd = tempfile::tempdir().unwrap();
    let handle = _start(mcp_launch(args, Some(runtime.path().to_path_buf())), cwd.path().to_path_buf());
    let early = events_until_ready(&handle);
    McpRig { rig: Rig { handle, cwd }, _runtime: runtime, early }
}

/// The `session/new` params the mock received, as JSON.
fn session_new(handle: &AgentHandle) -> serde_json::Value {
    send(handle, AgentCommand::Prompt("show-session-new".into()));
    let text = wait_text(handle);
    wait_turn_end(handle);
    let json = text.strip_prefix("session-new: ").unwrap_or_else(|| panic!("not a session/new record: {text}"));
    serde_json::from_str(json).unwrap()
}

/// The next terminal request, skipping the other events.
fn next_terminal(handle: &AgentHandle) -> TerminalRequest {
    wait_for(handle, "a terminal request", |event| match event { AgentEvent::Terminal(request) => Some(request), _ => None })
}

/// True for an `McpUnavailable` event.
fn is_mcp_unavailable(event: &AgentEvent) -> bool {
    matches!(event, AgentEvent::McpUnavailable { .. })
}

#[test]
fn claude_code_session_new_carries_the_mcp_server_and_disallows_bash() {
    use crate::agent::guard::{RUN_IN_TERMINAL_RULE, WORK_DIR_RULE};
    let entry = McpEntry { program: "/proc/42/exe".into(), socket: PathBuf::from("/run/user/1000/opusdm-terminal-mcp-42-0.sock"), token: "abc".into() };
    let append = _system_prompt_text(Some(WORK_DIR_RULE), true).unwrap();
    let request = serde_json::to_value(_new_session_request(PathBuf::from("/w"), Some(&append), Some(&entry))).unwrap();
    let server = &request["mcpServers"][0];
    assert_eq!(server["name"], "opusdm-terminal");
    assert_eq!(server["command"], "/proc/42/exe");
    assert_eq!(server["args"], serde_json::json!(["--agent-mcp", "/run/user/1000/opusdm-terminal-mcp-42-0.sock"]));
    assert_eq!(server["env"], serde_json::json!([{ "name": "OPUSDM_AGENT_MCP_TOKEN", "value": "abc" }]));
    assert_eq!(request["_meta"]["claudeCode"]["options"]["disallowedTools"], serde_json::json!(["Bash"]));
    let text = request["_meta"]["systemPrompt"]["append"].as_str().unwrap();
    assert_eq!(text, format!("{WORK_DIR_RULE} {RUN_IN_TERMINAL_RULE}"));
    // Without MCP the append is the rule alone, as today.
    assert_eq!(_system_prompt_text(Some(WORK_DIR_RULE), false).as_deref(), Some(WORK_DIR_RULE));
    assert_eq!(_system_prompt_text(None, false), None);
}

#[test]
fn pi_and_custom_session_new_is_unchanged() {
    for server in [AgentServer::Pi, AgentServer::Custom] {
        let launch = _launch(&_kind_config(server), true);
        assert!(!launch.mcp, "{server:?}");
        let request = serde_json::to_value(_new_session_request(PathBuf::from("/w"), launch.system_prompt_append, None)).unwrap();
        assert_eq!(request, serde_json::to_value(NewSessionRequest::new(PathBuf::from("/w"))).unwrap(), "{server:?}");
    }
    assert!(_launch(&_kind_config(AgentServer::ClaudeCode), true).mcp);
    assert!(!_launch(&_kind_config(AgentServer::ClaudeCode), false).mcp);
}

#[test]
fn the_mcp_session_new_names_the_helper_and_the_socket() {
    let mcp = mcp_ready(&[]);
    let request = session_new(&mcp.rig.handle);
    let server = &request["mcpServers"][0];
    assert_eq!(server["name"], "opusdm-terminal");
    assert_eq!(server["args"][0], "--agent-mcp");
    let socket = PathBuf::from(server["args"][1].as_str().unwrap());
    assert!(socket.starts_with(mcp._runtime.path()), "{}", socket.display());
    assert_eq!(request["_meta"]["claudeCode"]["options"]["disallowedTools"], serde_json::json!(["Bash"]));
    assert!(request["_meta"]["systemPrompt"]["append"].as_str().unwrap().ends_with(crate::agent::guard::RUN_IN_TERMINAL_RULE));
    assert!(!mcp.early.iter().any(is_mcp_unavailable), "{:?}", mcp.early);
}

#[test]
fn an_mcp_run_goes_through_create_wait_output_release() {
    let mcp = mcp_ready(&[]);
    let handle = &mcp.rig.handle;
    send(handle, AgentCommand::Prompt("mcp-run echo hi".into()));
    match next_terminal(handle) {
        TerminalRequest::Create { command, cwd, output_byte_limit, reply } => {
            assert_eq!(command, "echo hi");
            assert_eq!(cwd, None);
            assert_eq!(output_byte_limit, Some(30_000));
            reply.try_send(Ok(5)).unwrap();
        }
        other => panic!("expected Create, got {other:?}"),
    }
    match next_terminal(handle) {
        TerminalRequest::WaitForExit { terminal_id: 5, reply } => reply.try_send(Ok(0)).unwrap(),
        other => panic!("expected WaitForExit 5, got {other:?}"),
    }
    match next_terminal(handle) {
        TerminalRequest::Output { terminal_id: 5, reply } => reply.try_send(Ok(TerminalOutput { output: "hi".into(), truncated: false, exit_code: Some(0) })).unwrap(),
        other => panic!("expected Output 5, got {other:?}"),
    }
    match next_terminal(handle) {
        TerminalRequest::Release { terminal_id: 5 } => {}
        other => panic!("expected Release 5, got {other:?}"),
    }
    let text = wait_text(handle);
    assert!(text.contains("hi") && text.contains("[exit code: 0]"), "{text}");
    assert_eq!(wait_turn_end(handle), "EndTurn");
}

#[test]
fn two_parallel_calls_get_their_own_answers() {
    let mcp = mcp_ready(&[]);
    let handle = &mcp.rig.handle;
    send(handle, AgentCommand::Prompt("mcp-run2 echo a ;; echo b".into()));
    let mut creates = Vec::new();
    while creates.len() < 2 {
        match next_terminal(handle) {
            TerminalRequest::Create { command, reply, .. } => creates.push((command, reply)),
            other => panic!("expected Create, got {other:?}"),
        }
    }
    // Answered in reverse order: "echo a" is 11, "echo b" is 12.
    for (command, reply) in creates.into_iter().rev() {
        let id = if command == "echo a" { 11 } else { 12 };
        reply.try_send(Ok(id)).unwrap();
    }
    let mut released = Vec::new();
    while released.len() < 2 {
        match next_terminal(handle) {
            TerminalRequest::WaitForExit { terminal_id, reply } => reply.try_send(Ok(terminal_id as i32 - 10)).unwrap(),
            TerminalRequest::Output { terminal_id, reply } => {
                let output = if terminal_id == 11 { "out-a" } else { "out-b" };
                reply.try_send(Ok(TerminalOutput { output: output.into(), truncated: false, exit_code: Some(terminal_id as i32 - 10) })).unwrap();
            }
            TerminalRequest::Release { terminal_id } => released.push(terminal_id),
            other => panic!("unexpected request {other:?}"),
        }
    }
    released.sort();
    assert_eq!(released, [11, 12]);
    let mut texts = vec![wait_text(handle), wait_text(handle)];
    texts.sort();
    assert_eq!(texts, ["mcp echo a: out-a\n[exit code: 1]", "mcp echo b: out-b\n[exit code: 2]"]);
    assert_eq!(wait_turn_end(handle), "EndTurn");
}

#[test]
fn a_huge_output_is_cut_to_the_limit() {
    let mcp = mcp_ready(&[]);
    let handle = &mcp.rig.handle;
    send(handle, AgentCommand::Prompt("mcp-run cat big".into()));
    match next_terminal(handle) {
        TerminalRequest::Create { output_byte_limit, reply, .. } => {
            assert_eq!(output_byte_limit, Some(MCP_OUTPUT_LIMIT));
            reply.try_send(Ok(3)).unwrap();
        }
        other => panic!("expected Create, got {other:?}"),
    }
    match next_terminal(handle) {
        TerminalRequest::WaitForExit { reply, .. } => reply.try_send(Ok(0)).unwrap(),
        other => panic!("expected WaitForExit, got {other:?}"),
    }
    match next_terminal(handle) {
        TerminalRequest::Output { reply, .. } => reply.try_send(Ok(TerminalOutput { output: "x".repeat(100_000), truncated: false, exit_code: Some(0) })).unwrap(),
        other => panic!("expected Output, got {other:?}"),
    }
    let text = wait_text(handle);
    let tool_text = text.strip_prefix("mcp: ").unwrap_or_else(|| panic!("not a tool result: {}", &text[..80.min(text.len())]));
    assert!(tool_text.len() <= MCP_OUTPUT_LIMIT as usize + 100, "{} bytes", tool_text.len());
    assert!(tool_text.contains("[output truncated"), "the cut is not said");
    assert_eq!(wait_turn_end(handle), "EndTurn");
}

#[test]
fn a_cancelled_call_kills_and_releases_its_terminal() {
    let mcp = mcp_ready(&[]);
    let handle = &mcp.rig.handle;
    send(handle, AgentCommand::Prompt("mcp-cancel sleep 9".into()));
    match next_terminal(handle) {
        TerminalRequest::Create { command, reply, .. } => {
            assert_eq!(command, "sleep 9");
            reply.try_send(Ok(6)).unwrap();
        }
        other => panic!("expected Create, got {other:?}"),
    }
    // Never answered: the command runs until the cancel.
    let _wait = match next_terminal(handle) {
        TerminalRequest::WaitForExit { terminal_id: 6, reply } => reply,
        other => panic!("expected WaitForExit 6, got {other:?}"),
    };
    match next_terminal(handle) {
        TerminalRequest::Kill { terminal_id: 6 } => {}
        other => panic!("expected Kill 6, got {other:?}"),
    }
    match next_terminal(handle) {
        TerminalRequest::Release { terminal_id: 6 } => {}
        other => panic!("expected Release 6, got {other:?}"),
    }
    let text = wait_text(handle);
    assert!(text.starts_with("mcp cancelled"), "{text}");
    assert_eq!(wait_turn_end(handle), "EndTurn");
}

#[test]
fn no_hello_restarts_without_mcp_once() {
    let started = Instant::now();
    let mcp = mcp_ready(&["--mcp-ignore"]);
    let handle = &mcp.rig.handle;
    assert!(!mcp.early.iter().any(is_mcp_unavailable), "{:?}", mcp.early);
    let (message, restart) = wait_for(handle, "McpUnavailable", |event| match event {
        AgentEvent::McpUnavailable { message, restart } => Some((message, restart)),
        _ => None,
    });
    assert!(restart, "{message}");
    assert!(!message.is_empty());
    assert!(started.elapsed() < TEST_HELLO_TIMEOUT + Duration::from_secs(5), "{:?}", started.elapsed());
    let deadline = Instant::now() + QUIET_WINDOW;
    while let Some(event) = try_next(handle, deadline.saturating_duration_since(Instant::now())) {
        assert!(!is_mcp_unavailable(&event), "a second McpUnavailable: {event:?}");
    }
}

#[test]
fn a_hello_in_time_sends_no_mcp_unavailable() {
    let mcp = mcp_ready(&[]);
    let deadline = Instant::now() + TEST_HELLO_TIMEOUT + QUIET_WINDOW;
    while let Some(event) = try_next(&mcp.rig.handle, deadline.saturating_duration_since(Instant::now())) {
        assert!(!is_mcp_unavailable(&event), "the hello came, yet: {event:?}");
    }
}

#[test]
fn the_socket_is_removed_when_the_session_ends() {
    let mcp = mcp_ready(&[]);
    let request = session_new(&mcp.rig.handle);
    let socket = PathBuf::from(request["mcpServers"][0]["args"][1].as_str().unwrap());
    assert!(socket.exists(), "{}", socket.display());
    drop(mcp);
    assert!(eventually(KILL_TIMEOUT, || !socket.exists()), "the socket {} survived the session", socket.display());
}

#[test]
fn a_bind_failure_falls_back_without_mcp() {
    let runtime = runtime_dir();
    let long = runtime.path().join("d".repeat(120));
    let cwd = tempfile::tempdir().unwrap();
    let handle = _start(mcp_launch(&[], Some(long)), cwd.path().to_path_buf());
    let early = events_until_ready(&handle);
    let unavailable: Vec<_> = early.iter().filter_map(|event| match event { AgentEvent::McpUnavailable { restart, .. } => Some(*restart), _ => None }).collect();
    assert_eq!(unavailable, [false], "{early:?}");
    let rig = Rig { handle, cwd };
    let request = session_new(&rig.handle);
    assert_eq!(request["mcpServers"], serde_json::json!([]));
    assert_eq!(request["_meta"], serde_json::json!({ "systemPrompt": { "append": crate::agent::guard::WORK_DIR_RULE } }));
}

#[test]
fn no_runtime_dir_falls_back_without_mcp() {
    let cwd = tempfile::tempdir().unwrap();
    let handle = _start(mcp_launch(&[], None), cwd.path().to_path_buf());
    let early = events_until_ready(&handle);
    assert!(early.iter().any(|event| matches!(event, AgentEvent::McpUnavailable { restart: false, .. })), "{early:?}");
    let rig = Rig { handle, cwd };
    assert_eq!(session_new(&rig.handle)["mcpServers"], serde_json::json!([]));
}

#[test]
fn a_call_blocked_when_the_session_ends_gets_an_error() {
    use crate::agent::mcp_helper::CancelToken;
    let mcp = mcp_ready(&[]);
    let request = session_new(&mcp.rig.handle);
    let socket = PathBuf::from(request["mcpServers"][0]["args"][1].as_str().unwrap());
    let token = request["mcpServers"][0]["env"][0]["value"].as_str().unwrap().to_string();
    // The test is the helper here: a call straight on the socket.
    let call = std::thread::spawn(move || crate::agent::mcp_socket::run_call(&socket, &token, "sleep 9", &CancelToken::new()));
    match next_terminal(&mcp.rig.handle) {
        TerminalRequest::Create { reply, .. } => reply.try_send(Ok(7)).unwrap(),
        other => panic!("expected Create, got {other:?}"),
    }
    // Never answered: the call blocks until the session ends.
    let _wait = match next_terminal(&mcp.rig.handle) {
        TerminalRequest::WaitForExit { terminal_id: 7, reply } => reply,
        other => panic!("expected WaitForExit 7, got {other:?}"),
    };
    send(&mcp.rig.handle, AgentCommand::Shutdown);
    let deadline = Instant::now() + KILL_TIMEOUT;
    while !call.is_finished() {
        assert!(Instant::now() < deadline, "the call outlived its session");
        std::thread::sleep(Duration::from_millis(20));
    }
    let error = call.join().unwrap().unwrap_err();
    assert!(error.contains("the agent session ended"), "{error}");
}

#[test]
fn a_truncated_flag_from_the_sidebar_reaches_the_tool_text() {
    let mcp = mcp_ready(&[]);
    let handle = &mcp.rig.handle;
    send(handle, AgentCommand::Prompt("mcp-run tail log".into()));
    match next_terminal(handle) {
        TerminalRequest::Create { reply, .. } => reply.try_send(Ok(4)).unwrap(),
        other => panic!("expected Create, got {other:?}"),
    }
    match next_terminal(handle) {
        TerminalRequest::WaitForExit { reply, .. } => reply.try_send(Ok(0)).unwrap(),
        other => panic!("expected WaitForExit, got {other:?}"),
    }
    match next_terminal(handle) {
        TerminalRequest::Output { reply, .. } => reply.try_send(Ok(TerminalOutput { output: "last line".into(), truncated: true, exit_code: Some(0) })).unwrap(),
        other => panic!("expected Output, got {other:?}"),
    }
    assert_eq!(wait_text(handle), "mcp: last line\n[output truncated: the start was lost]\n[exit code: 0]");
    assert_eq!(wait_turn_end(handle), "EndTurn");
}

#[test]
fn nothing_of_the_mcp_side_follows_disconnected() {
    use crate::agent::mcp_helper::CancelToken;
    let mcp = mcp_ready(&[]);
    let request = session_new(&mcp.rig.handle);
    let socket = PathBuf::from(request["mcpServers"][0]["args"][1].as_str().unwrap());
    let token = request["mcpServers"][0]["env"][0]["value"].as_str().unwrap().to_string();
    // Helper calls keep arriving during the whole teardown.
    let stop = Arc::new(AtomicBool::new(false));
    let callers: Vec<_> = (0..4).map(|_| {
        let (socket, token, stop) = (socket.clone(), token.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                if crate::agent::mcp_socket::run_call(&socket, &token, "true", &CancelToken::new()).is_err() {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        })
    }).collect();
    // Hold the replies so the calls block in the handler meanwhile.
    let mut held = Vec::new();
    for _ in 0..2 {
        match next_terminal(&mcp.rig.handle) {
            TerminalRequest::Create { reply, .. } => held.push(reply),
            other => panic!("expected Create, got {other:?}"),
        }
    }
    send(&mcp.rig.handle, AgentCommand::Shutdown);
    wait_for(&mcp.rig.handle, "Disconnected", |event| match event {
        AgentEvent::Status(AgentStatus::Disconnected) => Some(()),
        _ => None,
    });
    // The socket is gone before Disconnected is sent.
    assert!(!socket.exists(), "the socket outlived Disconnected");
    if let Some(event) = try_next(&mcp.rig.handle, QUIET_WINDOW) { panic!("an event after Disconnected: {event:?}"); }
    stop.store(true, Ordering::SeqCst);
    // Join through a channel so a stuck caller fails the test instead of hanging it.
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    for caller in callers {
        let done_tx = done_tx.clone();
        std::thread::spawn(move || { done_tx.send(caller.join().is_ok()).ok(); });
    }
    for _ in 0..4 {
        let joined = done_rx.recv_timeout(Duration::from_secs(10)).expect("a caller thread did not end within 10 s");
        assert!(joined, "a caller thread panicked");
    }
}

#[test]
fn an_absolute_program_adds_its_directory_at_the_end_of_path() {
    let path = |text: &str| Some(std::ffi::OsString::from(text));
    assert_eq!(_child_path("/opt/node/bin/npx", path("/usr/bin:/bin")), Some("/usr/bin:/bin:/opt/node/bin".to_string()));
    assert_eq!(_child_path("/opt/node/bin/npx", None), Some("/opt/node/bin".to_string()));
    assert_eq!(_child_path("/opt/node/bin/npx", path("")), Some("/opt/node/bin".to_string()));
    assert_eq!(_child_path("/opt/node/bin/npx", path("/usr/bin:/opt/node/bin/")), None, "already listed");
    assert_eq!(_child_path("npx", path("/usr/bin")), None, "a relative program keeps PATH");
    assert_eq!(_child_path("bin/npx", path("/usr/bin")), None, "a relative program keeps PATH");
}

#[test]
fn an_absolute_program_finds_an_interpreter_next_to_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, body: &str| {
        let file = dir.path().join(name);
        std::fs::write(&file, body).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        file
    };
    // A fake `node` next to the program: it runs the mock agent, as
    // `#!/usr/bin/env node` makes the real npx run node.
    write("opusdm-test-interp", &format!("#!/bin/sh\nexec {} \"$@\"\n", mock_path().display()));
    let program = write("launcher", "#!/usr/bin/env opusdm-test-interp\n");
    let handle = start(&_custom_config(&program.to_string_lossy(), Vec::new()), std::env::temp_dir());
    wait_ready(&handle);
}
