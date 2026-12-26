//! `opusdm-terminal`: a VTE terminal emulator with tabs and Terminator-style
//! split panes, its own colour themes, link recognition, export of the
//! scrollback and drop of files from a Lister or the desktop.

mod actions;
mod agent;
mod cli;
mod config;
mod dropdown;
#[cfg(test)]
mod gtk_test;
mod layout;
mod links;
mod pane;
mod prefs;
mod quote;
mod shared;
mod theme;
mod theme_editor;
mod window;

use dropdown::DropDown;
use gtk4 as gtk;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Style of the panes (the focused one of a split tab gets an outline) and
/// of the agent sidebar.
const TERMINAL_CSS: &str = "
.term-pane { border: 1px solid transparent; }
.term-pane.focused { border-color: #3daee9; }
window.opusdm-terminal notebook > header tab { padding: 2px 6px; min-height: 0; }
window.opusdm-terminal notebook > header tab button { min-height: 0; min-width: 0; padding: 0; }
.agent-sidebar-handle { background: transparent; }
.agent-sidebar-handle:hover, .agent-sidebar-handle.dragging { background: alpha(#3daee9, 0.35); }
.agent-sidebar { border-left: 1px solid alpha(currentColor, 0.25); padding: 6px; }
.agent-sidebar .agent-conversation { padding: 4px; }
.agent-sidebar .agent-user { background: alpha(#3daee9, 0.15); border-radius: 4px; padding: 4px 6px; }
.agent-sidebar .agent-error { color: #e74c3c; }
.agent-sidebar .agent-waiting { font-style: italic; opacity: 0.8; }
.agent-sidebar .agent-permission { border: 1px solid alpha(#f39c12, 0.6); border-radius: 4px; padding: 4px 6px; }
.agent-sidebar .agent-input { padding: 4px; }
.agent-sidebar .agent-thought { opacity: 0.7; font-style: italic; }
.agent-sidebar .agent-note { opacity: 0.8; font-size: smaller; }
.agent-sidebar .agent-command, .agent-command { font-family: monospace; }
.agent-sidebar button.agent-command-button { min-height: 0; min-width: 0; padding: 0 4px; font-size: smaller; }
.agent-sidebar textview.agent-markdown, .agent-sidebar textview.agent-markdown > text { background: transparent; }
";

/// Load the shared OpusDM look (theme mode, fonts) plus the terminal style.
fn apply_theme() {
    opusdm_ui::install_app_css("opusdm-terminal", &format!("{TERMINAL_CSS}{}", dropdown::CSS));
}

/// Set the icons `app` needs, for a normal and for a drop-down launch.
fn set_icons(app: &gtk::Application) {
    app.connect_startup(|_| opusdm_ui::set_app_icon());
    opusdm_ui::set_app_window_icon(app, "opusdm-terminal", include_bytes!("../../../assets/apps/icons/terminal.svg"));
}

/// Create the drop-down on the first activation of `app` and toggle it on every
/// one. The activate closure, owned by `app`, owns it for the whole run.
fn toggle_on_activate(app: &gtk::Application) {
    let drop_down = RefCell::new(None::<Rc<DropDown>>);
    app.connect_activate(move |app| {
        let current = drop_down.borrow_mut().get_or_insert_with(|| {
            apply_theme();
            DropDown::new(&shared::Shared::new(app))
        }).clone();
        current.toggle();
    });
}

/// Leave the directory this process was started in for the home directory. The
/// hub starts the program in the folder of a Lister: the resident process would
/// keep a mounted disk busy until logout.
fn leave_launch_directory() {
    let home = gtk::glib::home_dir();
    if let Err(e) = std::env::set_current_dir(&home) {
        opusdm_ipc::err_log!("opusdm-terminal", "--drop-down: cannot go to {}, the launch directory stays in use: {e}", home.display());
    }
}

/// Run `--drop-down`: the first launch stays resident and owns the window,
/// every later one only activates it, which toggles the window, and exits.
fn run_drop_down() -> gtk::glib::ExitCode {
    leave_launch_directory();
    let app = gtk::Application::builder().application_id(dropdown::APP_ID).build();
    set_icons(&app);
    toggle_on_activate(&app);
    // Explicit, so that a failure is logged like every other one of ours.
    if let Err(e) = app.register(None::<&gtk::gio::Cancellable>) {
        opusdm_ipc::err_log!("opusdm-terminal", "--drop-down: cannot register {}: {e}", dropdown::APP_ID);
        return gtk::glib::ExitCode::FAILURE;
    }
    // GLib does not fail without a session bus: every press would then open
    // one more window.
    if app.dbus_connection().is_none() {
        opusdm_ipc::err_log!("opusdm-terminal", "--drop-down: no session bus, a running drop-down cannot be found");
        return gtk::glib::ExitCode::FAILURE;
    }
    app.run_with_args(&["opusdm-terminal"])
}

fn main() -> gtk::glib::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = cli::parse_args(&args);
    // First of all, so nothing said by a drop-down launch is lost: refused
    // arguments included.
    let drop_down = parsed.as_ref().map_or_else(|_| args.iter().any(|a| a == "--drop-down"), |o| o.drop_down);
    if drop_down { dropdown::log::keep_stderr(); }
    let options = match parsed {
        Ok(o) => o,
        Err(e) => {
            eprintln!("opusdm-terminal: {e}\n{}", cli::USAGE);
            return gtk::glib::ExitCode::FAILURE;
        }
    };
    if options.help {
        println!("{}", cli::USAGE);
        return gtk::glib::ExitCode::SUCCESS;
    }

    // The helper typed by the agent: no window, no GTK, just the socket.
    if let Some((id, socket, code)) = &options.agent_done {
        return match agent::done::send_done(socket, *id, *code) {
            Ok(()) => gtk::glib::ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("opusdm-terminal: {e}");
                gtk::glib::ExitCode::FAILURE
            }
        };
    }

    // The MCP server the agent's engine starts: no window, no GTK, JSON-RPC on
    // stdio and the private socket to the running terminal.
    if let Some(socket) = &options.agent_mcp {
        let token = match std::env::var(agent::mcp_helper::TOKEN_ENV) {
            Ok(token) if !token.is_empty() => token,
            _ => {
                opusdm_ipc::err_log!("opusdm-terminal", "--agent-mcp: {} is missing or empty", agent::mcp_helper::TOKEN_ENV);
                return gtk::glib::ExitCode::FAILURE;
            }
        };
        let relay = std::sync::Arc::new(agent::mcp_socket::SocketRelay { socket: socket.clone(), token });
        return match agent::mcp_helper::run_helper(relay) {
            Ok(()) => gtk::glib::ExitCode::SUCCESS,
            Err(e) => {
                opusdm_ipc::err_log!("opusdm-terminal", "--agent-mcp: {e}");
                gtk::glib::ExitCode::FAILURE
            }
        };
    }

    if options.drop_down { return run_drop_down(); }

    // Every launch is its own process with its own window, like the other
    // terminals started by `exec:` hotkeys.
    let app = gtk::Application::builder()
        .application_id("org.opusdm.Terminal")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    set_icons(&app);
    app.connect_activate(move |app| {
        apply_theme();
        let shared = shared::Shared::new(app);
        let cwd = options.working_directory.clone();
        window::open_window(&shared, cwd.as_deref(), options.command.as_deref());
    });
    // The arguments were parsed above; GApplication must not see them.
    app.run_with_args(&["opusdm-terminal"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Set in the test process that may change its working directory.
    const CHILD_ENV: &str = "OPUSDM_TEST_LEAVE_DIRECTORY";

    #[test]
    fn the_drop_down_leaves_the_directory_it_was_started_in() {
        // The working directory belongs to the whole process: only a second
        // run of this test, alone in its own process, changes it.
        if std::env::var_os(CHILD_ENV).is_some() {
            leave_launch_directory();
            assert_eq!(std::env::current_dir().unwrap(), gtk::glib::home_dir());
            return;
        }
        let dirs = tempfile::tempdir().unwrap();
        let root = dirs.path().canonicalize().unwrap();
        let (home, disk) = (root.join("home"), root.join("disk"));
        for dir in [&home, &disk] { std::fs::create_dir(dir).unwrap(); }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::the_drop_down_leaves_the_directory_it_was_started_in"])
            .env(CHILD_ENV, "1")
            .env("HOME", &home)
            .current_dir(&disk)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&child.stderr));
    }

    #[test]
    fn every_activation_toggles_the_same_drop_down() {
        let ran = gtk_test::run(|| {
            let _off = gtk_test::Animations::set(false);
            let app = gtk::Application::builder()
                .application_id("org.opusdm.Terminal.test.activation")
                .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gtk::gio::Cancellable>).expect("the test application registers");
            toggle_on_activate(&app);
            app.activate();
            let window = app.windows().into_iter().next().expect("the first activation creates the window");
            assert!(window.is_mapped(), "and shows it");
            for shown in [false, true, false] {
                // Longer than the time of a key repeat; an object nobody owns
                // would be gone by now.
                gtk_test::run_for(200);
                app.activate();
                assert_eq!(app.windows(), std::slice::from_ref(&window), "never a second window");
                assert_eq!(window.is_mapped(), shown);
            }
            gtk_test::run_for(200);
            app.activate();
            // Answered by a handler of the drop-down: it is still alive.
            window.close();
            assert_eq!((app.windows().len(), window.is_mapped()), (1, false));
            window.destroy();
        });
        if !ran { let _ = writeln!(std::io::stderr(), "SKIPPED: no display, the activation was not tested"); }
    }
}
