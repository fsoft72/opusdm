//! Command line arguments of `opusdm-compositor`.

/// Default size of the output.
pub const DEFAULT_SIZE: (i32, i32) = (1920, 1080);

/// Which backend drives the compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    /// A window on the host session (sandbox).
    Nested,
    /// No window, used by tests.
    Headless,
    /// The real session: DRM / KMS on a VT, libinput, libseat.
    Drm,
}

/// One headless output of `--outputs`: its size and its position in the
/// global space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputSpec {
    /// Width and height.
    pub size: (i32, i32),
    /// Top-left corner in the global space.
    pub position: (i32, i32),
}

/// Parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub backend: BackendKind,
    pub size: (i32, i32),
    pub startup: Option<String>,
    /// The headless outputs (`--outputs`); `None`: one output of `size` at
    /// the origin.
    pub outputs: Option<Vec<OutputSpec>>,
}

/// Parses `--outputs WxH[+X+Y][,WxH[+X+Y]...]`: an output with no position
/// is put right of the previous one (the first one at the origin); outputs
/// that overlap are refused.
fn _parse_outputs(text: &str) -> Result<Vec<OutputSpec>, String> {
    let mut specs: Vec<OutputSpec> = Vec::new();
    for part in text.split(',') {
        let bad = || format!("bad --outputs entry '{part}', expected WxH or WxH+X+Y");
        let mut fields = part.split('+');
        let size = _parse_size(fields.next().ok_or_else(bad)?).map_err(|_| bad())?;
        let position = match (fields.next(), fields.next(), fields.next()) {
            (None, _, _) => specs.last().map_or((0, 0), |p| (p.position.0.saturating_add(p.size.0), p.position.1)),
            (Some(x), Some(y), None) => (x.parse::<i32>().map_err(|_| bad())?, y.parse::<i32>().map_err(|_| bad())?),
            _ => return Err(bad()),
        };
        if position.0 < 0 || position.1 < 0 { return Err(bad()); }
        let spec = OutputSpec { size, position };
        if let Some(other) = specs.iter().find(|o| _overlap(o, &spec)) {
            return Err(format!("--outputs: '{part}' overlaps the output at {:?}", other.position));
        }
        specs.push(spec);
    }
    Ok(specs)
}

/// True when the outputs `a` and `b` share at least one pixel.
fn _overlap(a: &OutputSpec, b: &OutputSpec) -> bool {
    let (ax, ay, aw, ah) = (a.position.0, a.position.1, a.size.0, a.size.1);
    let (bx, by, bw, bh) = (b.position.0, b.position.1, b.size.0, b.size.1);
    ax < bx.saturating_add(bw) && bx < ax.saturating_add(aw) && ay < by.saturating_add(bh) && by < ay.saturating_add(ah)
}

/// Parses `WxH` into two positive integers.
fn _parse_size(text: &str) -> Result<(i32, i32), String> {
    let bad = || format!("bad --size '{text}', expected WxH with positive numbers");
    let (w, h) = text.split_once('x').ok_or_else(bad)?;
    let w: i32 = w.parse().map_err(|_| bad())?;
    let h: i32 = h.parse().map_err(|_| bad())?;
    if w <= 0 || h <= 0 {
        return Err(bad());
    }
    Ok((w, h))
}

/// Parses the arguments (without the program name).
///
/// Exactly one of `--nested`, `--headless` or `--drm` is required;
/// `--size WxH` (not with `--drm`: the monitors give the size),
/// `--outputs WxH[+X+Y],...` (only with `--headless`, not with `--size`)
/// and `--startup COMMAND` are optional.
pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut backend: Option<BackendKind> = None;
    let mut size: Option<(i32, i32)> = None;
    let mut startup: Option<String> = None;
    let mut outputs: Option<Vec<OutputSpec>> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let kind = match arg.as_str() {
            "--nested" => Some(BackendKind::Nested),
            "--headless" => Some(BackendKind::Headless),
            "--drm" => Some(BackendKind::Drm),
            _ => None,
        };
        if let Some(kind) = kind {
            if backend.is_some() {
                return Err("only one of --nested, --headless or --drm is allowed".into());
            }
            backend = Some(kind);
            continue;
        }
        match arg.as_str() {
            "--size" => size = Some(_parse_size(it.next().ok_or("--size needs a value")?)?),
            "--startup" => startup = Some(it.next().ok_or("--startup needs a value")?.clone()),
            "--outputs" => outputs = Some(_parse_outputs(it.next().ok_or("--outputs needs a value")?)?),
            other => return Err(format!("unknown argument '{other}'")),
        }
    }
    let backend = backend.ok_or("one of --nested, --headless or --drm is required")?;
    if backend == BackendKind::Drm && size.is_some() {
        return Err("--size is not allowed with --drm (the monitors give the size)".into());
    }
    if outputs.is_some() && backend != BackendKind::Headless {
        return Err("--outputs is only allowed with --headless".into());
    }
    if outputs.is_some() && size.is_some() {
        return Err("--outputs and --size are exclusive (--outputs gives the sizes)".into());
    }
    Ok(Args { backend, size: size.unwrap_or(DEFAULT_SIZE), startup, outputs })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn nested_with_size_and_startup() {
        let a = parse_args(&s(&["--nested", "--size", "1280x800", "--startup", "sh /tmp/x"])).unwrap();
        assert_eq!(a.backend, BackendKind::Nested);
        assert_eq!(a.size, (1280, 800));
        assert_eq!(a.startup.as_deref(), Some("sh /tmp/x"));
    }

    #[test]
    fn headless_takes_the_default_size() {
        let a = parse_args(&s(&["--headless"])).unwrap();
        assert_eq!((a.backend, a.size, a.startup), (BackendKind::Headless, DEFAULT_SIZE, None));
    }

    #[test]
    fn a_backend_is_required_and_bad_values_fail() {
        assert!(parse_args(&s(&[])).unwrap_err().contains("--nested, --headless or --drm"));
        assert!(parse_args(&s(&["--nested", "--size", "big"])).is_err());
        assert!(parse_args(&s(&["--nested", "--size", "0x600"])).is_err());
        assert!(parse_args(&s(&["--nested", "--startup"])).is_err());
        assert!(parse_args(&s(&["--nested", "--headless"])).is_err());
        assert!(parse_args(&s(&["--nested", "--bogus"])).is_err());
    }

    #[test]
    fn drm_selects_the_drm_backend() {
        let a = parse_args(&s(&["--drm"])).unwrap();
        assert_eq!((a.backend, a.startup), (BackendKind::Drm, None));
    }

    #[test]
    fn drm_refuses_a_size() {
        let e = parse_args(&s(&["--drm", "--size", "800x600"])).unwrap_err();
        assert!(e.contains("--size"), "{e}");
        let e = parse_args(&s(&["--size", "800x600", "--drm"])).unwrap_err();
        assert!(e.contains("--size"), "{e}");
    }

    #[test]
    fn drm_is_exclusive_with_the_other_backends() {
        assert!(parse_args(&s(&["--drm", "--nested"])).is_err());
        assert!(parse_args(&s(&["--headless", "--drm"])).is_err());
    }

    #[test]
    fn headless_takes_several_outputs() {
        let a = parse_args(&s(&["--headless", "--outputs", "1920x1080+0+0,1280x1024+1920+0"])).unwrap();
        let specs = a.outputs.unwrap();
        assert_eq!(specs, vec![
            OutputSpec { size: (1920, 1080), position: (0, 0) },
            OutputSpec { size: (1280, 1024), position: (1920, 0) },
        ]);
    }

    #[test]
    fn an_output_with_no_position_goes_right_of_the_previous_one() {
        let a = parse_args(&s(&["--headless", "--outputs", "800x600,1024x768"])).unwrap();
        let positions: Vec<(i32, i32)> = a.outputs.unwrap().iter().map(|o| o.position).collect();
        assert_eq!(positions, vec![(0, 0), (800, 0)]);
        assert_eq!(parse_args(&s(&["--headless"])).unwrap().outputs, None);
    }

    #[test]
    fn bad_outputs_are_refused() {
        for bad in ["", "800x600+0", "800x600+a+0", "0x600", "800x600+0+0+0", "800x600+-5+0", "800x600+0+0,800x600+100+0"] {
            assert!(parse_args(&s(&["--headless", "--outputs", bad])).is_err(), "{bad}");
        }
        assert!(parse_args(&s(&["--nested", "--outputs", "800x600"])).unwrap_err().contains("--headless"));
        assert!(parse_args(&s(&["--headless", "--size", "800x600", "--outputs", "800x600"])).unwrap_err().contains("exclusive"));
        assert!(parse_args(&s(&["--headless", "--outputs"])).is_err());
    }

    #[test]
    fn drm_takes_a_startup_command() {
        let a = parse_args(&s(&["--drm", "--startup", "sh /tmp/x"])).unwrap();
        assert_eq!((a.backend, a.startup.as_deref()), (BackendKind::Drm, Some("sh /tmp/x")));
    }
}
