//! Headless backend: no window and no rendering, used by the integration tests.
//! Screen captures (wlr-screencopy) get a fixed pixel, `HEADLESS_CAPTURE_PIXEL`.
//! It has one output of `--size` at the origin, or the outputs of
//! `--outputs` (named `HEADLESS-1`, `HEADLESS-2`, ... in that order, the
//! first one primary); `debug/outputs` adds and removes outputs at run time.

use std::time::Duration;

use smithay::reexports::calloop::{
    timer::{TimeoutAction, Timer},
    LoopSignal,
};

use super::{announce, housekeeping, new_output, setup_common, stop_on_quit, LoopData};
use crate::args::{Args, OutputSpec};
use crate::geometry::Rect;
use crate::state::State;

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
pub fn run(args: &Args) -> Result<(), String> {
    let specs = args.outputs.clone().unwrap_or_else(|| vec![OutputSpec { size: args.size, position: (0, 0) }]);
    let mut specs = specs.into_iter().enumerate();
    let Some((_, first)) = specs.next() else { return Err("--outputs gave no output".to_string()) };
    let common = setup_common(_output(1, first))?;
    let mut event_loop = common.event_loop;
    let mut state = common.state;
    for (index, spec) in specs {
        state.add_output(_output(index + 1, spec), spec.position)?;
    }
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
    event_loop.run(None, &mut data, |_| {}).map_err(|e| format!("event loop: {e}"))?;
    Ok(())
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
    data.state.send_frames();
    housekeeping(data);
    TimeoutAction::ToDuration(TICK)
}

/// Answers every pending screen capture of a headless output with
/// `HEADLESS_CAPTURE_PIXEL` (a capture of an output that is gone fails).
fn _service_captures(state: &mut State) {
    for capture in state.take_pending_captures() {
        let pixels = if state.outputs.contains(&capture.output) {
            _capture_pixels(capture.region)
        } else {
            Err(format!("output {} is not a headless output", capture.output.name()))
        };
        state.complete_capture(capture, pixels);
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
