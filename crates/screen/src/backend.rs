//! The boundary to the system tools. `ScreenBackend` is what the session
//! and the hub use; `XrandrBackend` (X11, `xrandr`), `WlrRandrBackend`
//! (Wayland, `wlr-randr`) and `NativeBackend` (opusdm-compositor, its IPC)
//! are the real ones, [`for_session`] picks one.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::commands::{xrandr_args, XRANDR};
use crate::parse::{parse_query, Parsed};
use crate::{Layout, ScreenError};

/// Longest wait for `xrandr` or `wlr-randr`: a display server that does not
/// answer must not hang the window or the hub.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// How often a running command is checked for its exit.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The outcome of an apply that took effect. `warning` and `actual` are only
/// set by a backend that adjusts the layout it is given (the native
/// compositor): `warning` says what it changed, `actual` is what the
/// system has now.
#[derive(Clone, Debug, Default)]
pub struct Applied {
    /// What the backend adjusted or could not do, when anything.
    pub warning: Option<String>,
    /// The monitors and layout read back after an adjusted apply.
    pub actual: Option<Parsed>,
}

/// What reads and changes the monitors of the system.
pub trait ScreenBackend {
    /// The connected monitors and how they are set now.
    fn query(&self) -> Result<Parsed, ScreenError>;
    /// Set the monitors as `layout` says, in one step.
    fn apply(&self, layout: &Layout) -> Result<(), ScreenError>;
    /// `apply`, also telling what the backend adjusted. A backend that
    /// never adjusts keeps this default.
    fn apply_reporting(&self, layout: &Layout) -> Result<Applied, ScreenError> {
        self.apply(layout).map(|()| Applied::default())
    }
}

impl<T: ScreenBackend + ?Sized> ScreenBackend for Box<T> {
    /// Ask the boxed backend.
    fn query(&self) -> Result<Parsed, ScreenError> {
        (**self).query()
    }

    /// Ask the boxed backend.
    fn apply(&self, layout: &Layout) -> Result<(), ScreenError> {
        (**self).apply(layout)
    }

    /// Ask the boxed backend.
    fn apply_reporting(&self, layout: &Layout) -> Result<Applied, ScreenError> {
        (**self).apply_reporting(layout)
    }
}

/// A backend that can be cloned and used from any thread (one call at a
/// time), so the window can run `xrandr` on a worker thread.
#[derive(Clone)]
pub struct SharedBackend(Arc<Mutex<Box<dyn ScreenBackend + Send>>>);

impl SharedBackend {
    /// Share `backend`.
    pub fn new(backend: Box<dyn ScreenBackend + Send>) -> Self {
        Self(Arc::new(Mutex::new(backend)))
    }

    /// Run `call` on the backend while holding the lock.
    fn with<T>(&self, call: impl FnOnce(&dyn ScreenBackend) -> Result<T, ScreenError>) -> Result<T, ScreenError> {
        let backend = self.0.lock().map_err(|_| ScreenError::Session("the screen backend failed earlier".to_string()))?;
        call(backend.as_ref())
    }
}

impl ScreenBackend for SharedBackend {
    /// Ask the shared backend.
    fn query(&self) -> Result<Parsed, ScreenError> {
        self.with(|b| b.query())
    }

    /// Ask the shared backend.
    fn apply(&self, layout: &Layout) -> Result<(), ScreenError> {
        self.with(|b| b.apply(layout))
    }

    /// Ask the shared backend.
    fn apply_reporting(&self, layout: &Layout) -> Result<Applied, ScreenError> {
        self.with(|b| b.apply_reporting(layout))
    }
}

/// Why the session cannot be configured, or `None`.
pub fn session_problem_from(window_system: opusdm_ipc::session::WindowSystem) -> Option<String> {
    match window_system {
        opusdm_ipc::session::WindowSystem::None => Some("No display: run opusdm-screen inside the OpusDM session.".to_string()),
        _ => None,
    }
}

/// `session_problem_from` for the current environment.
pub fn session_problem() -> Option<String> {
    session_problem_from(opusdm_ipc::session::current())
}

/// Which real backend a session uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// opusdm-compositor, through its IPC.
    Native,
    /// `wlr-randr`.
    WlrRandr,
    /// `xrandr`.
    Xrandr,
}

/// The backend kind for a session: the native compositor first (when this
/// build has it), then `wlr-randr` on Wayland, `xrandr` otherwise.
fn _kind(native: bool, wayland: bool) -> Kind {
    if cfg!(feature = "native") && native { Kind::Native } else if wayland { Kind::WlrRandr } else { Kind::Xrandr }
}

/// The real backend of this session: the compositor's own IPC under
/// opusdm-compositor, `wlr-randr` on other Wayland compositors, `xrandr`
/// otherwise.
pub fn for_session() -> Box<dyn ScreenBackend + Send> {
    #[cfg(feature = "native")]
    let native = opusdm_wayland::native::under_native();
    #[cfg(not(feature = "native"))]
    let native = false;
    match _kind(native, opusdm_ipc::session::is_wayland()) {
        #[cfg(feature = "native")]
        Kind::Native => Box::new(NativeBackend),
        #[cfg(not(feature = "native"))]
        Kind::Native => Box::new(WlrRandrBackend),
        Kind::WlrRandr => Box::new(WlrRandrBackend),
        Kind::Xrandr => Box::new(XrandrBackend),
    }
}

/// Read all of `pipe` on a helper thread.
fn read_on_thread(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<std::io::Result<String>> {
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut pipe) = pipe {
            pipe.read_to_string(&mut text)?;
        }
        Ok(text)
    })
}

/// Read the output of `child` and wait for it, at most `timeout`; a child
/// still running then is killed and a `TimedOut` error returned. The wait
/// goes through `opusdm_ipc::reaped`, because the hub's SIGCHLD reaper can
/// collect the child first (a plain wait would then fail with `ECHILD`).
fn collect(mut child: Child, timeout: Duration) -> std::io::Result<(ExitStatus, String, String)> {
    let stdout_reader = read_on_thread(child.stdout.take());
    let stderr_reader = read_on_thread(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let mut lost_since = None;
    let status = loop {
        if let Some(status) = opusdm_ipc::reaped::poll_exit(&mut child, &mut lost_since)? { break status; }
        if Instant::now() >= deadline {
            child.kill()?;
            opusdm_ipc::reaped::wait(&mut child)?;
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, format!("did not answer within {} s", timeout.as_secs_f32())));
        }
        std::thread::sleep(POLL_INTERVAL);
    };
    let stdout = stdout_reader.join().map_err(|_| std::io::Error::other("the stdout reader failed"))??;
    let stderr = stderr_reader.join().unwrap_or(Ok(String::new())).unwrap_or_default();
    Ok((status, stdout, stderr))
}

/// Run `argv` and return its stdout.
fn run(argv: &[String]) -> Result<String, ScreenError> {
    run_with_timeout(argv, COMMAND_TIMEOUT)
}

/// Run `argv` and return its stdout; give up after `timeout`.
fn run_with_timeout(argv: &[String], timeout: Duration) -> Result<String, ScreenError> {
    let Some(program) = argv.first() else { return Err(ScreenError::Session("empty command".to_string())) };
    let failed = |reason: String| ScreenError::CommandFailed { command: argv.join(" "), stderr: reason };
    let child = Command::new(program).args(&argv[1..]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            let package = if program == crate::wlr::WLR_RANDR { "wlr-randr" } else { "x11-xserver-utils" };
            ScreenError::MissingTool { tool: program.clone(), package: package.to_string() }
        } else {
            failed(e.to_string())
        }
    })?;
    let (status, stdout, stderr) = collect(child, timeout).map_err(|e| failed(e.to_string()))?;
    if !status.success() { return Err(failed(stderr.trim().to_string())); }
    Ok(stdout)
}

/// The real backend: `xrandr`.
#[derive(Clone, Copy, Debug, Default)]
pub struct XrandrBackend;

impl XrandrBackend {
    /// A backend for the current X display.
    pub fn new() -> Self {
        Self
    }
}

impl ScreenBackend for XrandrBackend {
    /// Run `xrandr --query --props` and parse it.
    fn query(&self) -> Result<Parsed, ScreenError> {
        let args = [XRANDR, "--query", "--props"].map(String::from);
        Ok(parse_query(&run(&args)?))
    }

    /// Run the one `xrandr` call that sets the whole layout.
    fn apply(&self, layout: &Layout) -> Result<(), ScreenError> {
        let current = self.query()?.layout;
        run(&xrandr_args(layout, &current)).map(|_| ())
    }
}

/// The Wayland backend: `wlr-randr` (wlroots compositors).
#[derive(Clone, Copy, Debug, Default)]
pub struct WlrRandrBackend;

impl ScreenBackend for WlrRandrBackend {
    /// Run `wlr-randr --json` and parse it.
    fn query(&self) -> Result<Parsed, ScreenError> {
        let args = [crate::wlr::WLR_RANDR, "--json"].map(String::from);
        crate::wlr::parse_json(&run(&args)?)
    }

    /// Run the one `wlr-randr` call that sets the whole layout.
    fn apply(&self, layout: &Layout) -> Result<(), ScreenError> {
        run(&crate::wlr::wlr_randr_args(layout)).map(|_| ())
    }
}

/// The backend of opusdm-compositor: the monitors and the layout come from
/// and go to its IPC (`outputs/list`, `outputs/apply`). It does not write
/// `screens.json`; the caller saves profiles as it does for every backend.
#[cfg(feature = "native")]
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeBackend;

#[cfg(feature = "native")]
impl ScreenBackend for NativeBackend {
    /// Ask the compositor for its monitors and layout.
    fn query(&self) -> Result<Parsed, ScreenError> {
        let reply = opusdm_wayland::native::outputs_list().map_err(ScreenError::Session)?;
        parse_outputs_list(&reply)
    }

    /// Hand the layout to the compositor. It sanitises the layout and sets
    /// it anyway, so what it reports is not a failure: it is logged here.
    fn apply(&self, layout: &Layout) -> Result<(), ScreenError> {
        let applied = self.apply_reporting(layout)?;
        if let Some(warning) = applied.warning { opusdm_ipc::err_log!("opusdm-screen", "the compositor adjusted the layout: {warning}"); }
        Ok(())
    }

    /// Hand the layout to the compositor; when it reports problems (it set
    /// a sanitised layout), read the monitors again so the caller sees what
    /// the screen really has.
    fn apply_reporting(&self, layout: &Layout) -> Result<Applied, ScreenError> {
        let value = serde_json::to_value(layout).map_err(|e| ScreenError::Session(format!("the layout cannot be written as JSON: {e}")))?;
        let errors = opusdm_wayland::native::outputs_apply(value).map_err(ScreenError::Session)?;
        if errors.is_empty() { return Ok(Applied::default()); }
        let actual = self.query().map_err(|e| opusdm_ipc::err_log!("opusdm-screen", "cannot read the monitors after an adjusted apply: {e}")).ok();
        Ok(Applied { warning: Some(errors.join("; ")), actual })
    }
}

/// Read an `outputs/list` reply: `monitors` (name, edid_id, modes with
/// rates, preferred size or null) and `layout` (as `screens.json`).
pub fn parse_outputs_list(reply: &serde_json::Value) -> Result<Parsed, ScreenError> {
    let bad = |what: &str| ScreenError::Session(format!("outputs/list: {what} in {reply}"));
    let list = reply.get("monitors").and_then(|v| v.as_array()).ok_or_else(|| bad("no 'monitors' array"))?;
    let layout = reply.get("layout").ok_or_else(|| bad("no 'layout'"))?;
    let layout: Layout = serde_json::from_value(layout.clone()).map_err(|e| bad(&format!("bad 'layout' ({e})")))?;
    let monitors = list.iter().map(|m| _parse_monitor(m).ok_or_else(|| bad("bad monitor entry"))).collect::<Result<Vec<_>, _>>()?;
    Ok(Parsed { monitors, layout })
}

/// One monitor entry of `outputs/list`; `None` when a field is missing.
fn _parse_monitor(v: &serde_json::Value) -> Option<crate::Monitor> {
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let number = |x: &serde_json::Value| x.as_u64().and_then(|n| u32::try_from(n).ok());
    let modes = v.get("modes")?.as_array()?.iter().map(|m| {
        let rates = m.get("rates")?.as_array()?.iter().map(|r| r.as_f64()).collect::<Option<Vec<f64>>>()?;
        Some(crate::Mode { width: number(m.get("width")?)?, height: number(m.get("height")?)?, rates })
    }).collect::<Option<Vec<_>>>()?;
    let preferred = match v.get("preferred")? {
        p if p.is_null() => None,
        p => { let size = p.as_array()?; Some((number(size.first()?)?, number(size.get(1)?)?)) }
    };
    Some(crate::Monitor { name: text("name")?, edid_id: text("edid_id")?, modes, preferred })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply of the compositor with one monitor, as `tests/ipc.rs` of the
    /// compositor shows it.
    fn recorded_reply() -> serde_json::Value {
        serde_json::json!({"ok": true,
            "monitors": [{"name": "HEADLESS-1", "edid_id": "HEADLESS-1",
                "modes": [{"width": 1920, "height": 1080, "rates": [60.0]}], "preferred": [1920, 1080]}],
            "layout": {"monitors": [{"name": "HEADLESS-1", "edid_id": "HEADLESS-1", "enabled": true, "mode": [1920, 1080],
                "rate": 60.0, "pos": [0, 0], "rotation": "normal", "scale": 1.0, "primary": true}]}})
    }

    #[test]
    fn an_outputs_list_reply_becomes_monitors_and_a_layout() {
        let parsed = parse_outputs_list(&recorded_reply()).unwrap();
        let monitor = crate::Monitor {
            name: "HEADLESS-1".to_string(),
            edid_id: "HEADLESS-1".to_string(),
            modes: vec![crate::Mode { width: 1920, height: 1080, rates: vec![60.0] }],
            preferred: Some((1920, 1080)),
        };
        assert_eq!(parsed.monitors, vec![monitor]);
        let config = parsed.layout.get("HEADLESS-1").unwrap();
        assert_eq!((config.enabled, config.mode, config.rate, config.pos, config.primary), (true, (1920, 1080), Some(60.0), (0, 0), true));
    }

    #[test]
    fn a_monitor_without_a_preferred_size_has_none() {
        let mut reply = recorded_reply();
        reply["monitors"][0]["preferred"] = serde_json::Value::Null;
        assert_eq!(parse_outputs_list(&reply).unwrap().monitors[0].preferred, None);
    }

    #[test]
    fn a_broken_outputs_list_reply_is_an_error() {
        assert!(parse_outputs_list(&serde_json::json!({"ok": true})).is_err());
        let mut no_name = recorded_reply();
        no_name["monitors"][0].as_object_mut().unwrap().remove("name");
        assert!(parse_outputs_list(&no_name).is_err());
        let mut no_layout = recorded_reply();
        no_layout.as_object_mut().unwrap().remove("layout");
        assert!(parse_outputs_list(&no_layout).is_err());
    }

    #[test]
    fn the_native_backend_is_chosen_only_under_the_native_compositor() {
        assert_eq!(_kind(true, true), if cfg!(feature = "native") { Kind::Native } else { Kind::WlrRandr });
        assert_eq!(_kind(false, true), Kind::WlrRandr);
        assert_eq!(_kind(false, false), Kind::Xrandr);
        assert_eq!(_kind(true, false), if cfg!(feature = "native") { Kind::Native } else { Kind::Xrandr });
    }

    #[test]
    fn only_no_display_at_all_is_a_problem() {
        use opusdm_ipc::session::WindowSystem;
        assert!(session_problem_from(WindowSystem::None).is_some());
        assert_eq!(session_problem_from(WindowSystem::X11), None);
        assert_eq!(session_problem_from(WindowSystem::Wayland), None);
    }

    #[test]
    fn a_missing_program_is_reported_with_its_package() {
        let err = run(&["opusdm-no-such-tool".to_string()]).unwrap_err();
        assert!(matches!(err, ScreenError::MissingTool { .. }), "{err}");
    }

    #[test]
    fn a_failing_program_reports_its_command_and_stderr() {
        let err = run(&["sh".to_string(), "-c".to_string(), "echo boom >&2; exit 3".to_string()]).unwrap_err();
        assert_eq!(err, ScreenError::CommandFailed { command: "sh -c echo boom >&2; exit 3".to_string(), stderr: "boom".to_string() });
    }

    #[test]
    fn a_program_that_hangs_is_stopped_after_the_timeout() {
        let started = std::time::Instant::now();
        let err = run_with_timeout(&["sleep".to_string(), "5".to_string()], std::time::Duration::from_millis(200)).unwrap_err();
        assert!(started.elapsed() < std::time::Duration::from_secs(3), "waited {:?}", started.elapsed());
        assert!(matches!(&err, ScreenError::CommandFailed { stderr, .. } if stderr.contains("did not answer")), "{err}");
    }

    #[test]
    fn a_shared_backend_reaches_the_same_backend_from_another_thread() {
        let shared = SharedBackend::new(Box::new(crate::fake::FakeBackend::new(crate::fake::two_monitor_system())));
        let other = shared.clone();
        let layout = shared.query().unwrap().layout;
        std::thread::spawn(move || other.apply(&layout).unwrap()).join().unwrap();
        assert_eq!(shared.query().unwrap().layout, crate::fake::two_monitor_system().layout);
    }

    #[test]
    fn a_working_program_gives_its_output() {
        assert_eq!(run(&["echo".to_string(), "hi".to_string()]).unwrap(), "hi\n");
    }
}
