//! Tests of the ACP client against the mock server
//! (`crates/terminal/examples/mock_acp_agent.rs`).

use super::*;
use crate::agent::config::AgentServer;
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

/// A `Custom` config running the mock with `args`.
fn mock_config(args: &[&str]) -> AgentConfig {
    AgentConfig { server: AgentServer::Custom, command: mock_path().to_string_lossy().to_string(), arguments: args.iter().map(|arg| arg.to_string()).collect(), ..Default::default() }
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
    let config = AgentConfig { server: AgentServer::Custom, command: "/nonexistent".into(), arguments: Vec::new(), ..Default::default() };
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
        let config = AgentConfig { server: AgentServer::Custom, command: command.into(), arguments: vec!["x".into()], ..Default::default() };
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
    rig.handle.restart(&mock_config(&["--tag-new"]), rig.cwd.path().to_path_buf());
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
    let mut launch = _launch(&AgentConfig { server, ..Default::default() });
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
    rig.handle.restart(&mock_config(&["--config", "pi"]), rig.cwd.path().to_path_buf());
    wait_for(&rig.handle, "Starting", |event| match event {
        AgentEvent::Status(AgentStatus::Starting) => Some(()),
        other => panic!("the old session spoke after the restart: {other:?}"),
    });
    wait_ready(&rig.handle);
    assert_eq!(currents(&wait_options(&rig.handle))[1], ("thought_level".to_string(), "medium".to_string()));
    if let Some(event) = try_next(&rig.handle, QUIET_WINDOW) { panic!("unexpected event after the restart: {event:?}"); }
}
