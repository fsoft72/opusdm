//! Headless backend: no window and no rendering, used by the integration tests.
//! Screen captures (wlr-screencopy, ext-image-copy-capture of an output or
//! a window, at its size) get a fixed pixel, `HEADLESS_CAPTURE_PIXEL` (no
//! pointer is drawn: `paint_cursors` changes only when a frame is answered).
//! It has one output of `--size` at the origin, or the outputs of
//! `--outputs` (named `HEADLESS-1`, `HEADLESS-2`, ... in that order, the
//! first one primary); `debug/outputs` adds and removes outputs at run time.
//! The outputs of `--outputs` are its monitors (`HeadlessScreens`: one
//! mode each, no EDID, so their EDID id is their name): at startup the
//! profile `screens.json` saves for them is set (`State::reload_screens`),
//! and `outputs/apply` turns them on and off and moves them. The outputs
//! `debug/outputs` adds are not monitors: layouts leave them alone.

use std::time::Duration;

use smithay::reexports::calloop::{
    timer::{TimeoutAction, Timer},
    LoopSignal,
};

use opusdm_screen::{Layout, Monitor, MonitorConfig};
use smithay::output::{Mode as OutputMode, Output};

use super::{announce, housekeeping, new_output, setup_common, stop_on_quit, LoopData, REFRESH_MHZ};
use crate::args::{Args, OutputSpec};
use crate::geometry::Rect;
use crate::layout::{monitor_from_connector, startup_config, OutputBackend};
use crate::protocols::image_capture::CaptureSource;
use crate::state::{State, LOG_TAG};

/// Prefix of the names of the headless outputs (`HEADLESS-1`, ...).
const OUTPUT_PREFIX: &str = "HEADLESS-";

/// Model of the headless outputs.
const OUTPUT_MODEL: &str = "Headless";

/// Period of the frame / housekeeping timer.
const TICK: Duration = Duration::from_millis(16);

/// Every pixel of a screen capture of the headless output (B, G, R, X:
/// `Xrgb8888` in memory): there is no renderer to read back.
pub const HEADLESS_CAPTURE_PIXEL: [u8; 4] = [0x20, 0x20, 0x20, 0xff];

/// Runs the headless compositor until SIGTERM or SIGINT.
pub fn run(args: &Args, xwayland: bool) -> Result<(), String> {
    let specs = args.outputs.clone().unwrap_or_else(|| vec![OutputSpec { size: args.size, position: (0, 0) }]);
    let (monitors, layout) = _monitors_and_layout(&specs);
    let mut specs = specs.into_iter().enumerate();
    let Some((_, first)) = specs.next() else { return Err("--outputs gave no output".to_string()) };
    let common = setup_common(_output(1, first), xwayland)?;
    let mut event_loop = common.event_loop;
    let mut state = common.state;
    for (index, spec) in specs {
        state.add_output(_output(index + 1, spec), spec.position)?;
    }
    state.set_output_backend(Box::new(HeadlessScreens { monitors }), layout);
    // Its problems are logged; the outputs of `--outputs` stay as they are then.
    state.reload_screens();
    let signal = event_loop.get_signal();
    event_loop
        .handle()
        .insert_source(Timer::from_duration(TICK), move |_, _, data| _tick(data, &signal))
        .map_err(|e| format!("frame timer: {e}"))?;
    // Only the test backend takes synthetic input from the IPC (`debug/key`)
    // and adds virtual outputs (`debug/outputs`).
    state.test_input = true;
    state.virtual_output = Some(new_headless_output);
    announce(&mut state, args, &common.socket_name, false)?;
    let mut data = LoopData { state, display: common.display };
    let result = event_loop.run(None, &mut data, |_| {}).map_err(|e| format!("event loop: {e}"));
    // Xwayland goes while the clients are still connected (`stop_xwayland`).
    data.state.stop_xwayland();
    result
}

/// The monitors of the headless outputs of `specs` (`HEADLESS-1`, ...: one
/// mode at 60 Hz, preferred, no EDID) and the layout they have at startup
/// (their positions, the first one primary).
fn _monitors_and_layout(specs: &[OutputSpec]) -> (Vec<Monitor>, Layout) {
    let mut monitors = Vec::new();
    let mut layout = Layout::default();
    for (index, spec) in specs.iter().enumerate() {
        let name = format!("{OUTPUT_PREFIX}{}", index + 1);
        let size = (u32::try_from(spec.size.0).unwrap_or(0), u32::try_from(spec.size.1).unwrap_or(0));
        let monitor = monitor_from_connector(&name, None, &[(size.0, size.1, f64::from(REFRESH_MHZ) / 1000.0)], Some(size));
        layout.monitors.push(startup_config(&name, &monitor.edid_id, size, spec.position, index == 0));
        monitors.push(monitor);
    }
    (monitors, layout)
}

/// The monitors of the headless backend: the outputs of `--outputs`,
/// always connected. Turning one on makes a new headless output at the
/// mode asked (the monitor lists only its own), turning it off has nothing
/// to release.
struct HeadlessScreens {
    /// The monitors, `HEADLESS-1` first.
    monitors: Vec<Monitor>,
}

impl OutputBackend for HeadlessScreens {
    /// The monitors of `--outputs` (nothing to probe).
    fn monitors(&mut self, _probe: bool) -> Result<Vec<Monitor>, String> {
        Ok(self.monitors.clone())
    }

    /// A headless output for the monitor `name`, at its default size.
    fn new_output(&mut self, name: &str) -> Result<Output, String> {
        let monitor = self.monitors.iter().find(|m| m.name == name).ok_or_else(|| format!("no headless monitor named {name}"))?;
        let (w, h) = monitor.default_size().ok_or_else(|| format!("headless monitor {name} has no mode"))?;
        let size = (i32::try_from(w).map_err(|e| e.to_string())?, i32::try_from(h).map_err(|e| e.to_string())?);
        Ok(new_output(name, OUTPUT_MODEL, size))
    }

    /// The mode of `config` at 60 Hz (a mode the monitor does not list is
    /// refused: the layout was sanitised against the monitors).
    fn enable(&mut self, _output: &Output, config: &mut MonitorConfig) -> Result<(OutputMode, Option<String>), String> {
        let monitor = self.monitors.iter().find(|m| m.name == config.name).ok_or_else(|| format!("no headless monitor named {}", config.name))?;
        if monitor.mode(config.mode).is_none() { return Err(format!("no {}x{} mode", config.mode.0, config.mode.1)); }
        let size = (i32::try_from(config.mode.0).map_err(|e| e.to_string())?, i32::try_from(config.mode.1).map_err(|e| e.to_string())?);
        Ok((OutputMode { size: size.into(), refresh: REFRESH_MHZ }, None))
    }

    /// Nothing to release for a headless output (traced).
    fn disable(&mut self, name: &str) {
        opusdm_ipc::debug_log!(LOG_TAG, "headless monitor {name} turned off");
    }

    /// Nothing to power on a headless output: a logged no-op.
    fn set_power(&mut self, on: bool) -> Result<(), String> {
        opusdm_ipc::debug_log!(LOG_TAG, "headless: outputs power {}: no-op (no monitor)", if on { "on" } else { "off" });
        Ok(())
    }
}

/// The headless output number `number` (from 1) of `spec`, at its position.
fn _output(number: usize, spec: OutputSpec) -> smithay::output::Output {
    let output = new_output(&format!("{OUTPUT_PREFIX}{number}"), OUTPUT_MODEL, spec.size);
    output.change_current_state(None, None, None, Some(spec.position.into()));
    output
}

/// A headless output named `name` of `size` (for `debug/outputs`), not
/// placed yet: `State::add_output` puts it in the space.
fn new_headless_output(name: &str, size: (i32, i32)) -> smithay::output::Output {
    new_output(name, OUTPUT_MODEL, size)
}

/// One timer tick: stops the loop on a quit signal, else answers the
/// pending screen captures, sends the frame callbacks, reaps the startup
/// command, drops dead windows and flushes.
fn _tick(data: &mut LoopData, signal: &LoopSignal) -> TimeoutAction {
    if stop_on_quit(data, signal) { return TimeoutAction::Drop; }
    _service_captures(&mut data.state);
    // Headless has no screen: each tick counts as a drawn frame of every
    // output (the scene is what `debug/scene` reports), except while the
    // session is paused or the outputs are off, where DRM draws nothing.
    let drawable = data.state.session_active && !data.state.outputs_off;
    let outputs: Vec<_> = if drawable { data.state.outputs.iter().cloned().collect() } else { Vec::new() };
    for output in &outputs { data.state.lock_frame_drawn(output); }
    data.state.send_frames();
    housekeeping(data);
    TimeoutAction::ToDuration(TICK)
}

/// Answers every pending screen capture of a headless output with
/// `HEADLESS_CAPTURE_PIXEL` (a capture of an output that is gone fails),
/// then the ext-image-copy-capture frames the same way (whole output, or
/// the frame size of a window).
fn _service_captures(state: &mut State) {
    for capture in state.take_pending_captures() {
        let pixels = if state.outputs.contains(&capture.output) {
            _capture_pixels(capture.region)
        } else {
            Err(format!("output {} is not a headless output", capture.output.name()))
        };
        state.complete_capture(capture, pixels);
    }
    for capture in state.take_pending_image_captures() {
        let pixels = match &capture.source {
            CaptureSource::Output(output) if state.outputs.contains(output) => {
                let area = state.output_rect(output);
                _capture_pixels(Rect { x: 0, y: 0, w: area.w, h: area.h })
            }
            CaptureSource::Output(output) => Err(format!("output {} is not a headless output", output.name())),
            CaptureSource::Toplevel(_) => state.image_capture_source_size(&capture.source).and_then(|(w, h)| _capture_pixels(Rect { x: 0, y: 0, w, h })),
        };
        state.complete_image_capture(capture, pixels);
    }
}

/// The pixels of a capture of `region`: `HEADLESS_CAPTURE_PIXEL` repeated.
fn _capture_pixels(region: Rect) -> Result<Vec<u8>, String> {
    let w = usize::try_from(region.w).map_err(|_| format!("negative capture width {}", region.w))?;
    let h = usize::try_from(region.h).map_err(|_| format!("negative capture height {}", region.h))?;
    Ok(HEADLESS_CAPTURE_PIXEL.repeat(w * h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_is_the_fixed_pixel_repeated() {
        let pixels = _capture_pixels(Rect { x: 5, y: 5, w: 3, h: 2 }).unwrap();
        assert_eq!(pixels.len(), 3 * 2 * 4);
        assert!(pixels.as_chunks::<4>().0.iter().all(|p| *p == HEADLESS_CAPTURE_PIXEL));
        assert!(_capture_pixels(Rect { x: 0, y: 0, w: -1, h: 2 }).is_err());
    }
}
