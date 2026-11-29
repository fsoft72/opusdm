//! Captures every output of the compositor of `WAYLAND_DISPLAY` through
//! `zwlr_screencopy_manager_v1` (`opusdm_wayland::screencopy`) and writes
//! one binary PPM (`P6`) per output, `capture-<output>-<HHMMSS>.ppm`, into
//! the folder given as the only argument (the current folder without one).
//! Used by `scripts/native-vt-check.sh` on the DRM backend, where no other
//! screenshot tool runs (`opusdm-shot` has no command line mode).
//!
//! Usage: `cargo run -p opusdm-compositor --example capture -- [FOLDER]`
//! Exit code 0 when every output was written, 1 otherwise (the reason on
//! stderr).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use opusdm_wayland::screencopy::{capture_outputs, OutputImage};

/// Log tag of the messages on stderr.
const TAG: &str = "capture";

/// Captures every output and writes the PPM files into the folder of the
/// first argument (or the current folder).
fn main() -> ExitCode {
    let folder = std::env::args_os().nth(1).map_or_else(|| PathBuf::from("."), PathBuf::from);
    if !folder.is_dir() {
        eprintln!("{TAG}: {} is not a folder", folder.display());
        return ExitCode::FAILURE;
    }
    let images = match capture_outputs() {
        Ok(images) => images,
        Err(e) => {
            eprintln!("{TAG}: {e}");
            return ExitCode::FAILURE;
        }
    };
    if images.is_empty() {
        eprintln!("{TAG}: the compositor has no output");
        return ExitCode::FAILURE;
    }
    let stamp = _time_stamp();
    let mut ok = true;
    for image in &images {
        let path = folder.join(format!("capture-{}-{stamp}.ppm", _file_safe(&image.name)));
        match _write_ppm(&path, image) {
            Ok(()) => println!("{}", path.display()),
            Err(e) => {
                eprintln!("{TAG}: {}: {e}", path.display());
                ok = false;
            }
        }
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Writes `image` (opaque RGBA) to `path` as a binary PPM: the `P6` header,
/// then the RGB bytes of every pixel, top row first.
fn _write_ppm(path: &Path, image: &OutputImage) -> Result<(), String> {
    let pixels = usize::try_from(u64::from(image.width) * u64::from(image.height)).map_err(|e| format!("image too large: {e}"))?;
    if image.rgba.len() != pixels * 4 {
        return Err(format!("{} bytes for {}x{} pixels", image.rgba.len(), image.width, image.height));
    }
    let mut data = format!("P6\n{} {}\n255\n", image.width, image.height).into_bytes();
    data.reserve(pixels * 3);
    for [r, g, b, _] in image.rgba.as_chunks::<4>().0 {
        data.extend_from_slice(&[*r, *g, *b]);
    }
    let mut file = std::fs::File::create(path).map_err(|e| format!("cannot create: {e}"))?;
    file.write_all(&data).map_err(|e| format!("cannot write: {e}"))
}

/// `name` with every character other than an ASCII letter, digit, `-` or
/// `_` replaced by `_`, for a file name.
fn _file_safe(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

/// The local time as `HHMMSS`; `000000` (logged) when it cannot be read.
fn _time_stamp() -> String {
    // SAFETY: time(NULL) and localtime_r with a zeroed `tm` owned here; no
    // pointer outlives the calls.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            eprintln!("{TAG}: local time not read, file names use 000000");
            return "000000".to_string();
        }
        tm
    };
    format!("{:02}{:02}{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}
