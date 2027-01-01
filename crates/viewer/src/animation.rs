//! Playback of animated GIF and WebP pictures. A worker thread decodes a few
//! frames ahead and a future on the main thread shows each one at its time.
//! The window owns the [`Animation`]; dropping it stops both.

use crate::loader::RawImage;
use gtk4::glib;
use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::metadata::Orientation;
use image::{AnimationDecoder, DynamicImage, Frame, Frames, ImageDecoder, ImageFormat, ImageResult};
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Decoded frames waiting to be shown; the worker stops while they are this many.
const FRAMES_AHEAD: usize = 2;
/// Delays up to this one are not meant literally (the browsers do the same)...
const SHORTEST_DELAY: Duration = Duration::from_millis(10);
/// ...and become this one.
const DEFAULT_DELAY: Duration = Duration::from_millis(100);
/// Bytes read to recognize the file format.
const MAGIC_BYTES: u64 = 16;

/// One frame, or why there are no more.
type Answer = Result<AnimationFrame, String>;

/// A whole picture of the animation and how long it stays on screen.
struct AnimationFrame {
    raw: RawImage,
    delay: Duration,
}

/// A running animation; dropping it stops the player, which closes the
/// channel, which ends the worker.
pub struct Animation {
    player: glib::JoinHandle<()>,
}

impl Drop for Animation {
    fn drop(&mut self) {
        self.player.abort();
    }
}

/// Play the animation in `path`, giving each frame to `show` on the main
/// thread, forever. A picture with one frame never calls `show`.
pub fn play(path: &Path, show: impl Fn(RawImage) + 'static) -> Animation {
    let (tx, rx) = async_channel::bounded(FRAMES_AHEAD);
    let source = path.to_path_buf();
    std::thread::spawn(move || _decode(&source, &tx));
    Animation { player: glib::spawn_future_local(_show_frames(path.to_path_buf(), rx, show)) }
}

/// Show the frames of `rx` at their time, until they end or one fails.
async fn _show_frames(path: PathBuf, rx: async_channel::Receiver<Answer>, show: impl Fn(RawImage)) {
    let mut due = Instant::now();
    while let Ok(answer) = rx.recv().await {
        let frame = match answer {
            Ok(frame) => frame,
            Err(e) => return opusdm_ipc::err_log!("viewer", "the animation of {} stopped: {e}", path.display()),
        };
        let now = Instant::now();
        if due > now { glib::timeout_future(due - now).await; }
        show(frame.raw);
        // A late frame moves the next ones: they are not rushed to catch up.
        due = due.max(now) + frame.delay;
    }
}

/// Worker: send the frames of `path` round after round, until the receiver is
/// gone, the file turns out not to be animated or an error is sent.
fn _decode(path: &Path, tx: &async_channel::Sender<Answer>) {
    loop {
        match _decode_round(path, tx) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                // A closed channel means that the picture is no longer on screen.
                let _ = tx.send_blocking(Err(e.to_string()));
                return;
            }
        }
    }
}

/// Send every frame of `path` once; `false` when there is nothing more to do.
fn _decode_round(path: &Path, tx: &async_channel::Sender<Answer>) -> ImageResult<bool> {
    let Some((mut frames, orientation)) = _open(path)? else { return Ok(false) };
    let (Some(first), Some(second)) = (frames.next(), frames.next()) else { return Ok(false) };
    for frame in [first, second].into_iter().chain(frames) {
        if tx.send_blocking(Ok(_frame(frame?, orientation))).is_err() { return Ok(false); }
    }
    Ok(true)
}

/// The frames of a GIF or an animated WebP, told by the content and not by
/// the extension, and its EXIF orientation; `None` for any other file.
fn _open(path: &Path) -> ImageResult<Option<(Frames<'static>, Orientation)>> {
    let mut file = File::open(path)?;
    let mut magic = Vec::new();
    file.by_ref().take(MAGIC_BYTES).read_to_end(&mut magic)?;
    file.rewind()?;
    let reader = BufReader::new(file);
    match image::guess_format(&magic) {
        Ok(ImageFormat::Gif) => Ok(Some((GifDecoder::new(reader)?.into_frames(), Orientation::NoTransforms))),
        Ok(ImageFormat::WebP) => {
            let mut decoder = WebPDecoder::new(reader)?;
            if !decoder.has_animation() { return Ok(None); }
            let orientation = decoder.orientation()?;
            Ok(Some((decoder.into_frames(), orientation)))
        }
        // Other formats are not animated; an unknown one (SVG) is not an error.
        _ => Ok(None),
    }
}

/// A decoded frame, turned as `orientation` says, as the window wants it.
fn _frame(frame: Frame, orientation: Orientation) -> AnimationFrame {
    let delay = _shown_for(frame.delay().into());
    let mut picture = DynamicImage::ImageRgba8(frame.into_buffer());
    picture.apply_orientation(orientation);
    let pixels = picture.into_rgba8();
    let (width, height) = pixels.dimensions();
    let raw = RawImage { width, height, rowstride: width as i32 * 4, has_alpha: true, bytes: pixels.into_raw() };
    AnimationFrame { raw, delay }
}

/// How long a frame with `delay` in the file stays on screen.
fn _shown_for(delay: Duration) -> Duration {
    if delay <= SHORTEST_DELAY { DEFAULT_DELAY } else { delay }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Rgba, RgbaImage};
    use std::cell::RefCell;
    use std::rc::Rc;

    const ANIMATED_WEBP: &[u8] = include_bytes!("../tests/data/animated.webp");
    const STILL_WEBP: &[u8] = include_bytes!("../tests/data/still.webp");
    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];

    /// A GIF with one 8x4 frame of 20 ms per colour.
    fn gif(colors: &[[u8; 4]]) -> Vec<u8> {
        let mut out = Vec::new();
        let frames = colors.iter().map(|c| Frame::from_parts(RgbaImage::from_pixel(8, 4, Rgba(*c)), 0, 0, Delay::from_numer_denom_ms(20, 1)));
        GifEncoder::new(&mut out).encode_frames(frames).unwrap();
        out
    }

    /// Write `data` in a new folder; the extension says nothing on purpose.
    fn file(data: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("picture.bin");
        std::fs::write(&path, data).unwrap();
        (dir, path)
    }

    /// The first `count` answers of a worker on `path`, then the receiver goes.
    fn answers(path: &Path, count: usize) -> Vec<Answer> {
        let (tx, rx) = async_channel::bounded(FRAMES_AHEAD);
        let source = path.to_path_buf();
        let worker = std::thread::spawn(move || _decode(&source, &tx));
        let got = (0..count).map_while(|_| rx.recv_blocking().ok()).collect();
        drop(rx);
        worker.join().unwrap();
        got
    }

    /// Top-left pixel and milliseconds of each frame.
    fn summary(answers: Vec<Answer>) -> Vec<([u8; 4], u128)> {
        answers.into_iter().map(|a| a.unwrap()).map(|f| {
            assert_eq!((f.raw.width, f.raw.height, f.raw.rowstride), (8, 4, 32));
            (f.raw.bytes[..4].try_into().unwrap(), f.delay.as_millis())
        }).collect()
    }

    #[test]
    fn a_gif_loops_and_the_worker_ends_with_its_receiver() {
        let (_dir, path) = file(&gif(&[RED, GREEN]));
        assert_eq!(summary(answers(&path, 5)), [(RED, 20), (GREEN, 20), (RED, 20), (GREEN, 20), (RED, 20)]);
    }

    #[test]
    fn a_webp_loops_with_its_delays_and_transparency() {
        let (_dir, path) = file(ANIMATED_WEBP);
        let got = summary(answers(&path, 4));
        assert_eq!(got[..2], [(RED, 50), (GREEN, 70)]);
        assert_eq!((got[2].0[3], got[2].1), (0, 90));
        assert_eq!(got[3], (RED, 50));
    }

    #[test]
    fn still_pictures_and_other_files_send_nothing() {
        for data in [gif(&[RED]).as_slice(), STILL_WEBP, b"<svg/>", b""] {
            let (_dir, path) = file(data);
            assert!(answers(&path, 1).is_empty());
        }
    }

    #[test]
    fn a_broken_or_missing_file_sends_the_error_and_ends() {
        let whole = gif(&[RED, GREEN]);
        // The cut is inside the second frame.
        let (dir, path) = file(&whole[..whole.len() - 5]);
        assert!(answers(&path, 9).last().unwrap().is_err());
        assert!(answers(&dir.path().join("missing.gif"), 9).last().unwrap().is_err());
    }

    #[test]
    fn very_short_delays_become_the_default() {
        assert_eq!(_shown_for(Duration::ZERO), DEFAULT_DELAY);
        assert_eq!(_shown_for(Duration::from_millis(10)), DEFAULT_DELAY);
        assert_eq!(_shown_for(Duration::from_millis(20)), Duration::from_millis(20));
    }

    #[test]
    fn the_player_goes_on_until_the_animation_is_dropped() {
        let (_dir, path) = file(&gif(&[RED, GREEN]));
        let context = glib::MainContext::new();
        context.with_thread_default(|| {
            let shown = Rc::new(RefCell::new(Vec::new()));
            let log = shown.clone();
            let animation = play(&path, move |raw| log.borrow_mut().push(raw.bytes[0]));
            context.block_on(glib::timeout_future(Duration::from_millis(400)));
            // More than two rounds: the animation survives the end of the file.
            assert!(shown.borrow().len() > 4, "{:?}", shown.borrow());
            assert_eq!(shown.borrow()[..4], [255, 0, 255, 0]);
            drop(animation);
            let stopped_at = shown.borrow().len();
            context.block_on(glib::timeout_future(Duration::from_millis(100)));
            assert_eq!(shown.borrow().len(), stopped_at);
            // The player is gone with everything it held.
            assert_eq!(Rc::strong_count(&shown), 1);
        }).unwrap();
    }
}
