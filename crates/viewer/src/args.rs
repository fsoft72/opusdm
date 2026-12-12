//! Command line of `opusdm-viewer`.

use opusdm_ipc::sidecar::SIDECAR_FLAG;

/// Usage text, shown on a bad command line.
pub const USAGE: &str = "usage: opusdm-viewer <file or folder>...\n       opusdm-viewer --sidecar [file or folder]...  (follow the paths written on stdin)\n       opusdm-viewer --export-html <file.md|book.epub> [-o folder]  (write folder/index.html and folder/images/)";

/// Turn a Markdown file or an EPUB book into an HTML folder, no window.
pub const EXPORT_FLAG: &str = "--export-html";
/// Output folder of the export.
const OUTPUT_FLAG: &str = "-o";

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
pub struct Args {
    /// Follow the updates a Lister writes on stdin.
    pub sidecar: bool,
    /// Files and folders to show first.
    pub targets: Vec<String>,
    /// Export to HTML instead of showing.
    pub export: Option<Export>,
}

/// An export asked on the command line.
#[derive(Debug, PartialEq, Eq)]
pub struct Export {
    /// The Markdown file or EPUB book.
    pub input: String,
    /// The output folder; `None` for the default one.
    pub output: Option<String>,
}

/// Parse the arguments after the program name: one or more files and folders,
/// `--sidecar` with any number of them, or `--export-html` with one file and
/// an optional `-o` folder.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Args, String> {
    let mut parsed = Args { sidecar: false, targets: Vec::new(), export: None };
    let (mut export, mut output) = (false, None);
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == SIDECAR_FLAG { parsed.sidecar = true; continue; }
        if arg == EXPORT_FLAG { export = true; continue; }
        if arg == OUTPUT_FLAG {
            output = Some(args.next().ok_or_else(|| format!("{OUTPUT_FLAG} needs a folder\n{USAGE}"))?);
            continue;
        }
        if arg.starts_with("--") { return Err(format!("unknown option {arg}\n{USAGE}")); }
        parsed.targets.push(arg);
    }
    if output.is_some() && !export { return Err(format!("{OUTPUT_FLAG} only goes with {EXPORT_FLAG}\n{USAGE}")); }
    if export { return _export_args(parsed, output); }
    if parsed.targets.is_empty() && !parsed.sidecar { return Err(USAGE.to_string()); }
    Ok(parsed)
}

/// Check an export command line: one input, no `--sidecar`.
fn _export_args(mut parsed: Args, output: Option<String>) -> Result<Args, String> {
    if parsed.sidecar { return Err(format!("{EXPORT_FLAG} does not go with {SIDECAR_FLAG}\n{USAGE}")); }
    if parsed.targets.len() != 1 { return Err(format!("{EXPORT_FLAG} needs exactly one file\n{USAGE}")); }
    let input = parsed.targets.remove(0);
    parsed.export = Some(Export { input, output });
    Ok(parsed)
}

/// Fail early with a clear message when `target` is neither a regular file nor a folder.
pub fn check_target(target: &str) -> Result<(), String> {
    let path = std::path::Path::new(target);
    if !path.exists() { return Err(format!("{target}: no such file or folder")); }
    if !path.is_file() && !path.is_dir() { return Err(format!("{target}: not a regular file or a folder")); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Args, String> {
        parse(a.iter().map(|s| s.to_string()))
    }

    #[test]
    fn files_and_folders_in_order() {
        assert_eq!(p(&["a.png"]).unwrap().targets, ["a.png"]);
        assert_eq!(p(&["b.png", "/pics", "a.pdf"]).unwrap().targets, ["b.png", "/pics", "a.pdf"]);
        assert!(!p(&["a.png"]).unwrap().sidecar);
    }

    #[test]
    fn errors_carry_the_usage() {
        assert_eq!(p(&[]).unwrap_err(), USAGE);
        assert!(p(&["--x", "a"]).unwrap_err().contains("unknown option --x"));
    }

    #[test]
    fn a_sidecar_needs_no_target() {
        assert_eq!(p(&["--sidecar"]).unwrap(), Args { sidecar: true, targets: Vec::new(), export: None });
        assert_eq!(p(&["a.png", "--sidecar"]).unwrap(), Args { sidecar: true, targets: vec!["a.png".to_string()], export: None });
    }

    #[test]
    fn export_takes_one_input_and_an_optional_output() {
        assert_eq!(p(&["--export-html", "a.md"]).unwrap().export, Some(Export { input: "a.md".into(), output: None }));
        assert_eq!(p(&["--export-html", "a.md", "-o", "out"]).unwrap().export, Some(Export { input: "a.md".into(), output: Some("out".into()) }));
        assert!(p(&["--export-html"]).is_err());
        assert!(p(&["--export-html", "a.md", "b.md"]).is_err());
        assert!(p(&["--export-html", "a.md", "-o"]).is_err());
        assert!(p(&["a.md", "-o", "out"]).is_err());
        assert!(p(&["--export-html", "a.md", "--sidecar"]).is_err());
    }

    #[test]
    fn target_must_be_a_file_or_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.png");
        std::fs::write(&file, b"x").unwrap();
        assert!(check_target(file.to_str().unwrap()).is_ok());
        assert!(check_target(dir.path().to_str().unwrap()).is_ok());
        assert!(check_target(dir.path().join("nope").to_str().unwrap()).unwrap_err().contains("no such file"));
        assert!(check_target("/dev/null").unwrap_err().contains("not a regular file"));
    }
}
