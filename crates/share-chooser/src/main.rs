//! `opusdm-share-chooser`: the `chooser_type=dmenu` chooser of
//! xdg-desktop-portal-wlr. It reads the offers (`Monitor: ...`, `Window: ...`)
//! on stdin, lets the user pick one and prints the chosen line on stdout
//! (exit 0). Cancel, close, no offers, no display or the timeout print
//! nothing and exit 1. All logs go to stderr. The window never grabs or
//! shares anything by itself: portal-wlr does that with the printed line.

mod last_choice;
mod lines;
mod ui;

use gtk4 as gtk;
use gtk::gio;
use gtk::prelude::*;
use std::io::{Read, Write};
use std::process::ExitCode;

/// Tag of every log line of this program.
const LOG_TAG: &str = "opusdm-share-chooser";

/// What the compositor's IPC told about the offers; `None` when it is not
/// reachable.
pub struct Enrichment {
    /// The `outputs/list` reply, when it answered.
    pub outputs: Option<serde_json::Value>,
    /// The windows of `windows/list`, when it answered.
    pub windows: Option<Vec<lines::WindowInfo>>,
}

/// Ask the compositor for monitors and windows. A failure is logged once and
/// leaves the list with the plain lines.
fn enrich() -> Option<Enrichment> {
    let Some(path) = lines::chooser_socket(&|k| std::env::var(k).ok()) else {
        opusdm_ipc::err_log!(LOG_TAG, "no compositor socket (OPUSDM_COMPOSITOR_SOCKET, or XDG_RUNTIME_DIR and WAYLAND_DISPLAY): plain list");
        return None;
    };
    let mut client = match opusdm_wayland::native::Client::connect_at(&path) {
        Ok(client) => client,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "compositor IPC unavailable, plain list: {e}");
            return None;
        }
    };
    let outputs = client.request("outputs/list", serde_json::json!({}))
        .map_err(|e| opusdm_ipc::err_log!(LOG_TAG, "outputs/list failed, no monitor sizes: {e}")).ok();
    let windows = client.request("windows/list", serde_json::json!({}))
        .map_err(|e| opusdm_ipc::err_log!(LOG_TAG, "windows/list failed, no window details: {e}")).ok()
        .map(|reply| lines::parse_windows(&reply));
    Some(Enrichment { outputs, windows })
}

fn main() -> ExitCode {
    let mut stdin = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut stdin) {
        opusdm_ipc::err_log!(LOG_TAG, "cannot read the offers on stdin: {e}");
        return ExitCode::from(1);
    }
    let (offers, unparsable) = lines::parse_offers(&stdin);
    for line in &unparsable {
        opusdm_ipc::err_log!(LOG_TAG, "ignored an offer line that is not a monitor or a window: {line:?}");
    }
    if offers.is_empty() {
        opusdm_ipc::err_log!(LOG_TAG, "no offers on stdin: nothing to choose, exit 1");
        return ExitCode::from(1);
    }
    opusdm_ipc::debug_log!(LOG_TAG, "{} offers, showing the chooser", offers.len());
    let enrichment = enrich();
    if let Err(e) = gtk::init() {
        opusdm_ipc::err_log!(LOG_TAG, "cannot start GTK (no display?): {e}");
        return ExitCode::from(1);
    }
    opusdm_ui::install_app_css("opusdm-share-chooser", ui::CHOOSER_CSS);

    let app = gtk::Application::builder().application_id("org.opusdm.ShareChooser").flags(gio::ApplicationFlags::NON_UNIQUE).build();
    let chosen = std::rc::Rc::new(std::cell::RefCell::new(None::<String>));
    {
        let chosen = chosen.clone();
        let remembered = last_choice::load(&|k| std::env::var(k).ok(), &offers).and_then(|i| offers.get(i)).map(|o| o.line().to_string());
        app.connect_activate(move |app| ui::open(app, offers.clone(), enrichment.as_ref(), chosen.clone(), remembered.as_deref()));
    }
    // Arguments belong to portal-wlr's shell line, not to GTK.
    app.run_with_args::<&str>(&[]);
    let line = chosen.borrow_mut().take();
    match line {
        Some(line) => {
            // Not println!: it panics on a closed stdout.
            let mut out = std::io::stdout().lock();
            if let Err(e) = writeln!(out, "{line}").and_then(|_| out.flush()) {
                opusdm_ipc::err_log!(LOG_TAG, "cannot write the chosen line to stdout: {e}");
                return ExitCode::from(1);
            }
            opusdm_ipc::debug_log!(LOG_TAG, "chosen: {line}");
            last_choice::save(&|k| std::env::var(k).ok(), &line);
            ExitCode::SUCCESS
        }
        None => {
            opusdm_ipc::err_log!(LOG_TAG, "cancelled, closed or timed out: nothing chosen, exit 1");
            ExitCode::from(1)
        }
    }
}
