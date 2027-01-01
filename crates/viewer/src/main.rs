//! `opusdm-viewer`: shows the pictures, PDF files, comic books, EPUB books, Markdown texts, source texts and videos given on the
//! command line, files and whole folders. With `--sidecar` it follows the
//! paths a Lister writes on its standard input instead.
//! See `docs/superpowers/specs/2026-10-05-viewer-gallery-design.md`.

mod animation;
mod args;
mod comic;
mod continuous;
mod delete;
mod epub;
mod export;
mod font_scale;
mod gallery;
use opusdm_highlight as highlight;
mod image_view;
mod keys;
mod kind;
use opusdm_ui::line_numbers;
mod loader;
mod markdown_view;
mod page_layout;
mod page_wheel;
mod view_paintable;
mod pdf;
mod pdf_bar;
mod pdf_detail;
mod svg_detail;
mod pdf_links;
mod pdf_pages;
mod pdf_search;
mod pdf_text;
mod slideshow;
mod source_view;
mod strip;
mod text_decode;
mod text_doc;
mod video_view;
mod window;
mod zoom;

use gtk4 as gtk;
use gtk::gio;
use gtk::prelude::*;
use std::path::PathBuf;
use std::process::ExitCode;

/// Stage and strip look, on top of the shared OpusDM style.
const VIEWER_CSS: &str = ".viewer-stage, scrolledwindow.viewer-stage, scrolledwindow.viewer-stage viewport, picture.viewer-stage { background: black; } \
    .viewer-doc-dark, scrolledwindow.viewer-doc-dark, textview.viewer-doc-dark, textview.viewer-doc-dark text { background-color: #1e1f22; color: #e3e3e3; } \
    .viewer-doc-light, scrolledwindow.viewer-doc-light, textview.viewer-doc-light, textview.viewer-doc-light text { background-color: #ffffff; color: #1a1a1a; } \
    .viewer-error { color: #dddddd; padding: 24px; } \
    .viewer-info { padding: 4px 8px; } \
    .viewer-pdf-bar { padding: 4px 8px; } \
    .viewer-thumb-current { outline: 2px solid @opusdm_accent; outline-offset: -2px; }";

/// Load the shared OpusDM look (theme mode, fonts).
fn apply_theme() {
    opusdm_ui::install_app_css("opusdm-viewer", VIEWER_CSS);
}

/// Run an `--export-html` command line: no window, the path of the page on
/// stdout, the error on stderr and in the log.
fn _export(export: &args::Export) -> ExitCode {
    let input = std::path::Path::new(&export.input);
    let output = export.output.as_ref().map(PathBuf::from).unwrap_or_else(|| export::default_output(input));
    match export::export_file(input, &output) {
        Ok(index) => {
            println!("{}", index.display());
            ExitCode::SUCCESS
        }
        Err(msg) => {
            opusdm_ipc::err_log!("viewer", "{msg}");
            eprintln!("opusdm-viewer: {msg}");
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    let parsed = match args::parse(std::env::args().skip(1)).and_then(|a| a.targets.iter().try_for_each(|t| args::check_target(t)).map(|_| a)) {
        Ok(a) => a,
        Err(msg) => {
            opusdm_ipc::err_log!("viewer", "{msg}");
            return ExitCode::from(1);
        }
    };
    if let Some(export) = &parsed.export { return _export(export); }
    let sidecar = parsed.sidecar;
    let targets: Vec<PathBuf> = parsed.targets.iter().map(PathBuf::from).collect();
    // A Sidecar may start empty: the Lister sends what to show on stdin.
    let gallery = match gallery::Gallery::from_targets(&targets, sidecar) {
        Ok(g) => g,
        Err(_) if sidecar => gallery::Gallery::empty(),
        Err(e) => {
            opusdm_ipc::err_log!("viewer", "{e}");
            return ExitCode::from(1);
        }
    };
    // Each launch is its own process and window; the file is not a GApplication argument.
    let app = gtk::Application::builder().application_id("org.opusdm.Viewer").flags(gio::ApplicationFlags::NON_UNIQUE).build();
    let gallery = std::cell::RefCell::new(Some(gallery));
    app.connect_startup(|_| opusdm_ui::set_app_icon());
    opusdm_ui::set_app_window_icon(&app, "opusdm-viewer", include_bytes!("../../../assets/apps/icons/viewer.svg"));
    app.connect_activate(move |app| {
        let Some(gallery) = gallery.borrow_mut().take() else { return };
        apply_theme();
        window::open(app, gallery, sidecar);
    });
    app.run_with_args::<&str>(&[]);
    ExitCode::SUCCESS
}
