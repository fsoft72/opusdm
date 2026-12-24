//! GPU temperature for the CPU monitor graphs: NVIDIA through NVML, AMD
//! through the `amdgpu` hwmon sensor. Runs on the `/proc` worker thread.
//!
//! Reading a laptop GPU that may power itself off would keep it awake and
//! drain the battery. So a GPU is read only while it is powered AND it cannot
//! sleep anyway (a display is connected to it, or runtime power management is
//! off) or the CPU details are open. A suspended GPU is never woken.

use libloading::Library;
use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const VENDOR_NVIDIA: &str = "0x10de";
const VENDOR_AMD: &str = "0x1002";
/// PCI class prefix of display controllers.
const DISPLAY_CLASS: &str = "0x03";
const LIBNVML: &str = "libnvidia-ml.so.1";
/// `NVML_SUCCESS`.
const NVML_SUCCESS: c_int = 0;
/// `NVML_TEMPERATURE_GPU`.
const NVML_TEMPERATURE_GPU: c_int = 0;

/// The NVML session, kept only while the NVIDIA GPU is being read.
static NVML: Mutex<Option<Nvml>> = Mutex::new(None);
/// Whether an NVML failure was already logged.
static NVML_FAILURE_LOGGED: AtomicBool = AtomicBool::new(false);

/// A GPU that may be read now.
#[derive(Debug, PartialEq)]
struct Gpu {
    dir: PathBuf,
    nvidia: bool,
}

/// The trimmed text of a `/sys` file, empty when unreadable.
fn _text(path: &Path) -> String {
    std::fs::read_to_string(path).map(|t| t.trim().to_string()).unwrap_or_default()
}

/// The paths inside `dir`; empty when unreadable.
fn _entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}

/// Whether a display is connected to the GPU at `dir`.
fn _drives_a_display(dir: &Path) -> bool {
    _entries(&dir.join("drm")).iter().flat_map(|card| _entries(card)).any(|connector| _text(&connector.join("status")) == "connected")
}

/// The NVIDIA and AMD GPUs under `sys` that may be read (see the module doc).
fn _readable_gpus(sys: &Path, details_open: bool) -> Vec<Gpu> {
    _entries(&sys.join("bus/pci/devices"))
        .into_iter()
        .filter_map(|dir| {
            if !_text(&dir.join("class")).starts_with(DISPLAY_CLASS) { return None; }
            let vendor = _text(&dir.join("vendor"));
            if vendor != VENDOR_NVIDIA && vendor != VENDOR_AMD { return None; }
            if matches!(_text(&dir.join("power/runtime_status")).as_str(), "suspended" | "suspending") { return None; }
            let awake_anyway = _text(&dir.join("power/control")) == "on" || _drives_a_display(&dir);
            if !details_open && !awake_anyway { return None; }
            Some(Gpu { nvidia: vendor == VENDOR_NVIDIA, dir })
        })
        .collect()
}

/// The `amdgpu` sensor of the GPU at `dir`, in degrees Celsius.
fn _amd_temp(dir: &Path) -> Option<f64> {
    _entries(&dir.join("hwmon")).iter().find_map(|hwmon| _text(&hwmon.join("temp1_input")).parse::<f64>().ok()).map(|milli| milli / 1000.0)
}

/// An initialised NVML library; shut down when dropped, which releases the
/// GPU.
struct Nvml {
    lib: Library,
}

impl Nvml {
    /// Load and initialise NVML.
    fn new() -> Result<Self, String> {
        // SAFETY: NVML is the NVIDIA driver's own library; loading it runs
        // only its initialisers.
        let lib = unsafe { Library::new(LIBNVML) }.map_err(|e| format!("cannot load {LIBNVML}: {e}"))?;
        // SAFETY: the signature is the one of `nvml.h`.
        let code = unsafe {
            let init = lib.get::<unsafe extern "C" fn() -> c_int>(b"nvmlInit_v2\0").map_err(|e| e.to_string())?;
            init()
        };
        if code != NVML_SUCCESS { return Err(format!("nvmlInit failed with code {code}")); }
        Ok(Nvml { lib })
    }

    /// The temperature of the GPU with PCI address `bus_id`.
    fn temperature(&self, bus_id: &str) -> Result<f64, String> {
        type ByBusId = unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> c_int;
        type Temperature = unsafe extern "C" fn(*mut c_void, c_int, *mut c_uint) -> c_int;
        let id = CString::new(bus_id).map_err(|e| e.to_string())?;
        let mut device: *mut c_void = std::ptr::null_mut();
        let mut degrees: c_uint = 0;
        // SAFETY: the signatures are the ones of `nvml.h`; the pointers are
        // valid for the calls and `device` is used only after success.
        unsafe {
            let by_bus_id = self.lib.get::<ByBusId>(b"nvmlDeviceGetHandleByPciBusId_v2\0").map_err(|e| e.to_string())?;
            let code = by_bus_id(id.as_ptr(), &mut device);
            if code != NVML_SUCCESS { return Err(format!("no NVML handle for {bus_id}, code {code}")); }
            let temperature = self.lib.get::<Temperature>(b"nvmlDeviceGetTemperature\0").map_err(|e| e.to_string())?;
            let code = temperature(device, NVML_TEMPERATURE_GPU, &mut degrees);
            if code != NVML_SUCCESS { return Err(format!("no temperature for {bus_id}, code {code}")); }
        }
        Ok(f64::from(degrees))
    }
}

impl Drop for Nvml {
    /// Release the driver.
    fn drop(&mut self) {
        // SAFETY: the signature is the one of `nvml.h`; this pairs the
        // successful `nvmlInit_v2` of `new`.
        unsafe {
            if let Ok(shutdown) = self.lib.get::<unsafe extern "C" fn() -> c_int>(b"nvmlShutdown\0") {
                shutdown();
            }
        }
    }
}

/// The temperature of the NVIDIA GPU at `dir`, opening the session if needed.
fn _nvidia_temp(session: &mut Option<Nvml>, dir: &Path) -> Result<f64, String> {
    if session.is_none() { *session = Some(Nvml::new()?); }
    let bus_id = dir.file_name().and_then(|n| n.to_str()).ok_or("GPU without a PCI address")?;
    session.as_ref().ok_or("NVML is not open")?.temperature(bus_id)
}

/// The temperature of the hottest readable GPU in degrees Celsius, `sys`
/// being `/sys`; `None` when no GPU may be read or has a sensor. A failure of
/// NVML is logged once.
pub fn read_gpu_temp(sys: &Path, details_open: bool) -> Option<f64> {
    let gpus = _readable_gpus(sys, details_open);
    let mut session = NVML.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // No NVIDIA GPU to read now: close the session, so the GPU can sleep.
    if !gpus.iter().any(|gpu| gpu.nvidia) { *session = None; }
    gpus.iter()
        .filter_map(|gpu| {
            if !gpu.nvidia { return _amd_temp(&gpu.dir); }
            _nvidia_temp(&mut session, &gpu.dir)
                .map_err(|e| {
                    if !NVML_FAILURE_LOGGED.swap(true, Ordering::Relaxed) {
                        opusdm_ipc::err_log!("opusdm-panel", "sysmon: GPU temperature not available: {e}");
                    }
                })
                .ok()
        })
        .reduce(f64::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The GPUs readable in a fake `/sys` with one NVIDIA GPU in `status`,
    /// power `control` and, when given, a connector in state `connector`.
    fn readable(name: &str, status: &str, control: &str, connector: Option<&str>, details_open: bool) -> usize {
        let root = std::env::temp_dir().join(format!("opusdm-gpu-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let gpu = root.join("bus/pci/devices/0000:01:00.0");
        std::fs::create_dir_all(gpu.join("power")).unwrap();
        for (file, text) in [("class", "0x030000"), ("vendor", VENDOR_NVIDIA), ("power/runtime_status", status), ("power/control", control)] {
            std::fs::write(gpu.join(file), format!("{text}\n")).unwrap();
        }
        if let Some(state) = connector {
            let dir = gpu.join("drm/card0/card0-HDMI-A-1");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("status"), format!("{state}\n")).unwrap();
        }
        let count = _readable_gpus(&root, details_open).len();
        let _ = std::fs::remove_dir_all(&root);
        count
    }

    #[test]
    fn a_gpu_that_may_sleep_is_read_only_with_the_details_open() {
        assert_eq!(readable("idle", "active", "auto", Some("disconnected"), false), 0);
        assert_eq!(readable("open", "active", "auto", None, true), 1);
    }

    #[test]
    fn a_gpu_that_cannot_sleep_is_always_read() {
        assert_eq!(readable("display", "active", "auto", Some("connected"), false), 1);
        assert_eq!(readable("forced", "active", "on", None, false), 1);
    }

    #[test]
    fn a_suspended_gpu_is_never_woken() {
        assert_eq!(readable("asleep", "suspended", "auto", Some("connected"), true), 0);
    }
}
