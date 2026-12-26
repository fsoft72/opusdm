//! Compositor state: the Smithay protocol states, the windows and the seat.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Child;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::{
    backend::{allocator::dmabuf::Dmabuf, renderer::utils::with_renderer_surface_state},
    delegate_fractional_scale, delegate_output, delegate_seat, delegate_viewporter,
    desktop::{layer_map_for_output, utils::send_frames_surface_tree, PopupManager, Space, Window},
    input::{
        keyboard::{KeyboardHandle, Keycode},
        pointer::CursorImageStatus,
        Seat, SeatHandler, SeatState,
    },
    output::Output,
    reexports::wayland_server::{
        backend::{ClientData, ClientId, DisconnectReason},
        protocol::wl_surface::WlSurface,
        DisplayHandle, Resource,
    },
    utils::{IsAlive, Logical, Point, Serial, SERIAL_COUNTER},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        compositor::with_states,
        dmabuf::{DmabufState, ImportNotifier},
        fractional_scale::{with_fractional_scale, FractionalScaleHandler, FractionalScaleManagerState},
        foreign_toplevel_list::ForeignToplevelHandle,
        output::{OutputHandler, OutputManagerState},
        selection::{data_device::DataDeviceState, primary_selection::PrimarySelectionState},
        shell::{
            wlr_layer::WlrLayerShellState,
            xdg::{decoration::XdgDecorationState, XdgShellState},
        },
        shm::ShmState,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
        xwayland_shell::XWaylandShellState,
    },
};

use opusdm_ipc::desktop::DesktopSettings;

use crate::config::CompositorConfig;
use crate::decor::geometry::TitleLayout;
use crate::decor::theme::DecorTheme;
use crate::geometry::Rect;
use crate::grabs::ResizeTrack;
use crate::hotkeys::HotkeyTable;
use crate::input::FramePointer;
use crate::ipc::IpcServer;
use crate::menu::theme::MenuTheme;
use crate::menu::WindowMenu;
use crate::outputs::OutputSet;
use crate::protocols::foreign_toplevel::ForeignToplevels;
use crate::protocols::foreign_toplevel_list::ForeignToplevelList;
use crate::protocols::image_capture::ImageCapture;
use crate::protocols::screencopy::Screencopy;
use crate::protocols::workspace::Workspaces;
use crate::selection::Drag;
use crate::shell::layer::HiddenLayer;
use crate::snap::SnapZone;
use crate::switcher::WindowSwitcher;
use crate::wm::desktops::Desktops;
use crate::wm::settings::WmSettings;
use crate::wm::{WindowId, HIDDEN_FRAME_INTERVAL};
use crate::xwayland::{is_override_redirect, window_wl, XWaylandState};

/// Log tag of the compositor.
pub const LOG_TAG: &str = "opusdm-compositor";

/// Name of the seat advertised to clients.
const SEAT_NAME: &str = "seat0";

/// Why `session_paused` closes the window menu, the switcher and the drag.
const SESSION_PAUSED: &str = "the session was paused";

/// Makes a virtual output named `name` of `size` (headless `debug/outputs`).
pub type VirtualOutput = fn(&str, (i32, i32)) -> Output;

/// A reason to hold the screen captures (`State::set_capture_hold`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureHold {
    /// The seat session is paused (a VT switched away on DRM,
    /// `debug/session` on headless).
    Session,
    /// The lock mode is on (`lock.rs`): nothing new of the desktop may reach
    /// a screen share while locked.
    Lock,
    /// The outputs are powered off (`outputs/power {"on": false}`): the
    /// DRM backend draws nothing, so the captures wait for the power on.
    OutputsOff,
}

/// The reasons that hold the screen captures now; plain flags owned by
/// `State` for the whole run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureHolds {
    /// `CaptureHold::Session` is on.
    session: bool,
    /// `CaptureHold::Lock` is on.
    lock: bool,
    /// `CaptureHold::OutputsOff` is on.
    outputs_off: bool,
}

impl CaptureHolds {
    /// True when at least one reason holds the captures.
    pub fn any(&self) -> bool {
        self.session || self.lock || self.outputs_off
    }

    /// Turns `reason` on or off; true when that changed something.
    pub fn set(&mut self, reason: CaptureHold, on: bool) -> bool {
        let flag = match reason {
            CaptureHold::Session => &mut self.session,
            CaptureHold::Lock => &mut self.lock,
            CaptureHold::OutputsOff => &mut self.outputs_off,
        };
        let changed = *flag != on;
        *flag = on;
        changed
    }

    /// The reasons on, for the log lines (`"none"` when none is).
    pub fn names(&self) -> String {
        let names: Vec<&str> = [(self.session, "session paused"), (self.lock, "locked"), (self.outputs_off, "outputs off")].iter().filter(|(on, _)| *on).map(|(_, n)| *n).collect();
        if names.is_empty() { "none".to_string() } else { names.join(", ") }
    }
}

/// What switches the virtual terminal: the seat session of the DRM backend
/// (libseat). The nested and headless backends have none.
pub trait VtSwitch {
    /// Asks the seat to switch to the virtual terminal `vt`; the error says why it could not.
    fn change_vt(&mut self, vt: i32) -> Result<(), String>;
}

/// What the compositor keeps about a toplevel: its `Window` and the state
/// of the window manager.
#[derive(Debug, Clone)]
pub struct WindowInfo {
    /// Stable id of the window, never reused in a run.
    pub id: WindowId,
    /// The Smithay window, kept here for the whole life of the toplevel
    /// (the space holds only the shown windows).
    pub window: Window,
    /// 0-based index of the desktop the window is on.
    pub desktop: u32,
    /// True while the window is minimized (hidden until it is activated).
    pub minimized: bool,
    /// Geometry before maximize / fullscreen / an edge snap, to restore it.
    pub restore: Option<Rect>,
    /// The half of the usable area the window was snapped to (`snap.rs`);
    /// `None` when it is not snapped (a `Top` snap is a maximize).
    pub snapped: Option<SnapZone>,
    /// Opacity in percent set by IPC `window/set-opacity`: it wins over the
    /// active / inactive opacity of `desktop.json` (`opacity.rs`).
    pub opacity_override: Option<u8>,
    /// True while the window is maximized (it fills the usable area of its output).
    pub maximized: bool,
    /// True when the client asked for server side decorations
    /// (`zxdg_toplevel_decoration_v1.set_mode(server_side)`): the window
    /// manager places its frame, the client sits inside it by the insets
    /// (`decor`). False for client side, no mode or no decoration object.
    pub decorated: bool,
    /// True while the window is fullscreen (it fills the whole output and is
    /// shown above the TOP layer when it is the topmost window).
    pub fullscreen: bool,
    /// Position the window had when it left the space (unmapped by a null
    /// buffer, minimized or left on another desktop); it maps there again
    /// instead of taking a new cascade position.
    pub last_position: Option<(i32, i32)>,
    /// Interactive resize in progress, followed by the commits of the window.
    pub resize: ResizeTrack,
    /// Pid of the client process, read once from the socket credentials
    /// when the toplevel is created (`None` when unknown or 0).
    pub pid: Option<u32>,
    /// An xdg-activation request came while the toplevel was not mapped:
    /// it is activated when it maps (the flag goes away with the window).
    pub pending_activation: bool,
    /// An xdg-activation request for this mapped window was refused by the
    /// strict policy (`activation.rs`): it asks for attention instead of
    /// taking the focus. Cleared when the window becomes active
    /// (`remember_active`).
    pub urgent: bool,
    /// The ext-foreign-toplevel-list handle of the window while it is
    /// listed (`protocols/foreign_toplevel_list.rs`): its identifier is the
    /// `foreign_id` of the IPC. `None` before the window maps and after it
    /// is unmapped (the handle is closed then).
    pub foreign: Option<ForeignToplevelHandle>,
    /// Name of the output an `xdg_toplevel.set_fullscreen` asked for before
    /// the window mapped: until it maps, the window's output
    /// (`output_of_window`) is that one, so its first fullscreen configure
    /// and its map are there (also after a null-buffer unmap, over its old
    /// place). Set only while the window is unmapped; cleared when it maps,
    /// leaves fullscreen or asks for fullscreen with no output.
    pub fullscreen_output: Option<String>,
}

impl WindowInfo {
    /// Info of a new toplevel `window` with the id `id`, on the desktop `desktop`.
    pub fn new(id: WindowId, window: Window, desktop: u32) -> WindowInfo {
        WindowInfo {
            id,
            window,
            desktop,
            minimized: false,
            restore: None,
            snapped: None,
            opacity_override: None,
            maximized: false,
            decorated: false,
            fullscreen: false,
            last_position: None,
            resize: ResizeTrack::default(),
            pid: None,
            pending_activation: false,
            urgent: false,
            foreign: None,
            fullscreen_output: None,
        }
    }
}

/// Per-client data handed to Smithay when a client connects.
#[derive(Default)]
pub struct ClientState {
    /// Smithay's per-client compositor state.
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    /// Nothing to do when the client is set up.
    fn initialized(&self, _client_id: ClientId) {}

    /// Traces the disconnect; its windows go away through `toplevel_destroyed`.
    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        opusdm_ipc::debug_log!(LOG_TAG, "client {client_id:?} disconnected: {reason:?}");
    }
}

/// The whole compositor state, owned by the event loop of the backend.
// Some protocol states are only held to keep their globals alive.
#[allow(dead_code)]
pub struct State {
    pub display_handle: DisplayHandle,
    /// Shown windows, in stacking order (last = top): minimized windows and
    /// windows of other desktops are out of the space (see `sync_space`).
    pub space: Space<Window>,
    /// Every toplevel, mapped or not, shown or hidden, keyed by its
    /// `wl_surface`: the owner of the `Window` of every toplevel.
    pub windows: HashMap<WlSurface, WindowInfo>,
    /// Stacking order of every toplevel (last = top), shown or not.
    pub stack: Vec<WindowId>,
    /// The active toplevel: the last toplevel that took the keyboard, the
    /// only one with the `Activated` state. A layer surface taking the
    /// keyboard (a panel click, an exclusive layer) leaves it as it is; it
    /// changes only when another toplevel gets the keyboard, and is cleared
    /// when its window is hidden, unmapped or destroyed.
    pub active_window: Option<WindowId>,
    /// The virtual desktops.
    pub desktops: Desktops,
    /// Id the next toplevel gets (ids start at 1, never reused).
    pub next_window_id: u32,
    /// When the hidden windows got their last frame callbacks.
    pub last_hidden_frame: Instant,
    /// Toplevels created but not mapped yet (no buffer committed).
    pub unmapped: Vec<Window>,
    /// The xdg popups of every client (parents are toplevels or layer surfaces).
    pub popups: PopupManager,
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub layer_shell_state: WlrLayerShellState,
    /// `xdg_activation_v1`: the activation tokens (see `activation.rs`).
    pub xdg_activation_state: XdgActivationState,
    /// `zxdg_decoration_manager_v1`: server side decorations (see `decor`).
    pub xdg_decoration_state: XdgDecorationState,
    /// The `wp_viewporter` global (crop and scale of a client buffer; the
    /// renderer reads the viewport of every surface). Owned for the whole run.
    pub viewporter_state: ViewporterState,
    /// The `wp_fractional_scale_manager_v1` global. Owned for the whole run;
    /// the preferred scale of a surface is stored in the surface itself.
    pub fractional_scale_state: FractionalScaleManagerState,
    /// Colours and metrics of the frame of the decorated windows, read once
    /// at startup from OpusDMTheme (`DecorTheme::load`).
    pub decor_theme: DecorTheme,
    /// The title bar buttons of the decorated windows, parsed from
    /// `config.title_layout` (startup and IPC `reload`).
    pub title_layout: TitleLayout,
    /// What the pointer does on the frames: hovered and pressed title bar
    /// button, last title press (double click), frame cursor.
    pub frame_pointer: FramePointer,
    /// Mapped TOP / OVERLAY layer surface with exclusive keyboard
    /// interactivity: it keeps the keyboard while it is mapped.
    pub exclusive_layer: Option<WlSurface>,
    /// Layer surfaces hidden by a null buffer (their role kept), with the
    /// output they were on: out of its layer map until their next commit,
    /// which maps them there again.
    pub hidden_layers: Vec<HiddenLayer>,
    pub shm_state: ShmState,
    pub seat_state: SeatState<State>,
    /// `wl_data_device_manager`: clipboard and drag and drop (`selection`).
    pub data_device_state: DataDeviceState,
    /// `zwp_primary_selection_device_manager_v1`: the primary selection
    /// (middle click paste, `selection`).
    pub primary_selection_state: PrimarySelectionState,
    /// The client drag in progress, between `ClientDndGrabHandler::started`
    /// and `dropped` (`selection`); its icon is drawn at the pointer.
    pub drag: Option<Drag>,
    pub output_manager_state: OutputManagerState,
    pub seat: Seat<State>,
    /// Every output and its global, owned here for the whole run; never
    /// empty (see `outputs.rs`).
    pub outputs: OutputSet,
    /// How the backend makes a virtual output named `name` of `size` for
    /// `debug/outputs {"add": ..}`: set by the headless backend only
    /// (`None` on nested and DRM, where `add` is refused).
    pub virtual_output: Option<VirtualOutput>,
    /// The connected monitors, the layout set now (`screens.json`, IPC
    /// `outputs/*`) and the backend that sets modes (see `layout.rs`).
    pub screens: crate::layout::Screens,
    /// The `--startup` command while it runs.
    pub startup: Option<Child>,
    /// Index of the next window in the cascade.
    pub cascade_index: usize,
    /// Set by SIGTERM / SIGINT; the loop ends when it is true.
    pub quit: Arc<AtomicBool>,
    pub start_time: Instant,
    /// True once `refresh` has logged that the seat has no keyboard.
    pub no_keyboard_logged: bool,
    /// Cursor image asked by the client with the pointer focus (drawn by
    /// the nested backend; the headless backend ignores it).
    pub cursor_status: CursorImageStatus,
    /// `linux-dmabuf` state; its global exists only in the nested backend.
    pub dmabuf_state: DmabufState,
    /// Dmabufs imported by clients and not yet checked by the renderer:
    /// the nested backend answers each notifier on its next frame.
    pub pending_dmabufs: Vec<(Dmabuf, ImportNotifier)>,
    /// The private IPC server (unbound until the backend binds it).
    pub ipc: IpcServer,
    /// True when the IPC accepts synthetic input (`debug/key`): only with
    /// `--headless`, the test backend.
    pub test_input: bool,
    /// The `zwlr_foreign_toplevel_manager_v1` global, its managers and handles.
    pub foreign_toplevels: ForeignToplevels,
    /// The `ext_foreign_toplevel_list_v1` global and the handles given out
    /// (each window holds its own in `WindowInfo::foreign`).
    pub foreign_toplevel_list: ForeignToplevelList,
    /// The `ext_workspace_manager_v1` global and its managers.
    pub workspaces: Workspaces,
    /// The `zwlr_screencopy_manager_v1` global and the copies waiting for
    /// the backend (serviced once per loop iteration, see `screencopy`).
    pub screencopy: Screencopy,
    /// The ext-image-copy-capture globals (copy capture manager, output
    /// source manager), the live sessions and the frames waiting for the
    /// backend (serviced once per frame tick, see `image_capture`).
    pub image_capture: ImageCapture,
    /// `compositor.json` as last read (startup or IPC `reload`).
    pub config: CompositorConfig,
    /// The window manager part of `desktop.json` as last read (startup or
    /// IPC `reload`); the opacity is read from here at draw time.
    pub wm: WmSettings,
    /// Built-in bindings (`compositor.json`) and the hotkeys of the hub,
    /// matched by `keyboard_key` before the focused client.
    pub hotkeys: HotkeyTable,
    /// Keys whose press matched a binding: their release (and any repeat
    /// press) is swallowed too, so the client never sees half a key.
    pub swallowed_keys: HashSet<Keycode>,
    /// The open window menu (Alt+Space), owned here only; it names its
    /// window by id and is closed when the window goes (see `menu`).
    pub menu: Option<WindowMenu>,
    /// Colours of the window menu, read once at startup from OpusDMTheme.
    pub menu_theme: MenuTheme,
    /// Pointer buttons whose press the window menu took: their release is
    /// swallowed too, so no client sees half a click.
    pub swallowed_buttons: HashSet<u32>,
    /// Pointer buttons pressed and not released yet (`pointer_button`): a
    /// session pause releases them (`session_paused`).
    pub held_buttons: HashSet<u32>,
    /// False between `session_paused` and `session_resumed` (a VT switched
    /// away on DRM, `debug/session` on headless): the DRM backend drops the
    /// input that still comes while it is false.
    pub session_active: bool,
    /// Why the screen captures are held now (`set_capture_hold`): the DRM
    /// session is paused (or `debug/session` on headless), the lock mode is
    /// on (`lock.rs`). While any reason holds them, the pending captures of
    /// every capture protocol stay queued and are answered on the first
    /// frame after the last reason goes, never failed for the hold.
    capture_holds: CaptureHolds,
    /// The seat session that switches the virtual terminal (Ctrl+Alt+Fn):
    /// the DRM backend sets it to a clone of its libseat session for the
    /// whole run; `None` on the nested and headless backends (a VT key is
    /// then only logged).
    pub vt: Option<Box<dyn VtSwitch>>,
    /// Show-desktop mode (`Super+d`): the ids of the windows it minimized,
    /// restored by the next toggle when still alive; `None` when the mode
    /// is off. Only ids: a closed window is simply skipped.
    pub show_desktop: Option<Vec<WindowId>>,
    /// Focus history for the window switcher: the ids of the windows that
    /// were the active window, most recent first (`remember_active`);
    /// pruned of dead windows by `refresh`.
    pub mru: Vec<WindowId>,
    /// The open window switcher (Alt+Tab), owned here only; it names its
    /// windows by id and drops the entries of the windows that go (see
    /// `switcher`).
    pub switcher: Option<WindowSwitcher>,
    /// The snap zone rectangle under the pointer while a move grab drags a
    /// window (`MoveGrab`); the nested backend draws it as a translucent
    /// preview. `None` when no grab is in a zone.
    pub snap_preview: Option<Rect>,
    /// Name of the output the last `snap_zone_at` looked at (the output
    /// under the dragged pointer): the preview and the snap of that zone
    /// use its usable area. A `Cell` because `snap_zone_at` runs inside the
    /// move grab with `&State`, where the pointer (locked by its grab)
    /// cannot be asked for its position.
    pub snap_output: std::cell::Cell<Option<String>>,
    /// Serial of the last input event sent to each client: key press,
    /// keyboard enter, pointer button press (`note_client_input`). The
    /// strict xdg-activation policy compares token serials with it. Owned
    /// here for the whole run; the entry of a client that disconnected is
    /// dropped by the next `refresh`.
    pub last_input: HashMap<ClientId, Serial>,
    /// The activation grace opened by the last forwarded hub hotkey
    /// (`activation.rs`): `None` before the first one and once a request
    /// consumed it. Plain data owned here for the whole run.
    pub hub_hotkey_grace: Option<crate::activation::HubHotkeyGrace>,
    /// The input settings applied last and the libinput devices of the DRM
    /// backend (`input_config.rs`), owned here for the whole run.
    pub input: crate::input_config::InputConfig,
    /// `xwayland_shell_v1`: Xwayland tells which `wl_surface` is which X11
    /// window (`xwayland.rs`).
    pub xwayland_shell_state: XWaylandShellState,
    /// XWayland: its event source token, the X11 window manager, the focus
    /// connection and the X11 windows not in the table yet (`xwayland.rs`,
    /// which says who owns what); empty when XWayland is not running.
    pub xwayland: XWaylandState,
    /// ext-idle-notify and idle-inhibit: the globals, the notifications and
    /// the inhibitor surfaces (`idle.rs`, which says who owns what).
    pub idle: crate::idle::Idle,
    /// The lock mode (`lock.rs`, which says who owns what): off until the
    /// hub sends `lock/enter`.
    pub lock: crate::lock::LockState,
    /// True while the outputs are powered off (`outputs/power`,
    /// `State::outputs_power`); plain flag owned here for the whole run.
    pub outputs_off: bool,
}

impl State {
    /// Creates the protocol globals, the seat (without devices), `desktops`
    /// virtual desktops (clamped) and maps `output`, the first (primary)
    /// output, in the space at its location (the origin for every backend).
    pub fn new(display: &DisplayHandle, output: Output, desktops: u32) -> State {
        let compositor_state = CompositorState::new::<State>(display);
        let xdg_shell_state = XdgShellState::new::<State>(display);
        let layer_shell_state = WlrLayerShellState::new::<State>(display);
        let xdg_activation_state = XdgActivationState::new::<State>(display);
        let xdg_decoration_state = XdgDecorationState::new::<State>(display);
        let viewporter_state = ViewporterState::new::<State>(display);
        let fractional_scale_state = FractionalScaleManagerState::new::<State>(display);
        let shm_state = ShmState::new::<State>(display, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<State>(display);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<State>(display);
        let primary_selection_state = PrimarySelectionState::new::<State>(display);
        let seat = seat_state.new_wl_seat(display, SEAT_NAME);
        let global = output.create_global::<State>(display);
        let foreign_toplevels = ForeignToplevels::new(display);
        let foreign_toplevel_list = ForeignToplevelList::new(display);
        let workspaces = Workspaces::new(display);
        let screencopy = Screencopy::new(display);
        let image_capture = ImageCapture::new(display);
        let xwayland_shell_state = XWaylandShellState::new::<State>(display);
        let idle = crate::idle::Idle::new(display);
        let mut space = Space::default();
        space.map_output(&output, output.current_location());
        State {
            display_handle: display.clone(),
            space,
            windows: HashMap::new(),
            stack: Vec::new(),
            active_window: None,
            desktops: Desktops::new(desktops),
            next_window_id: 1,
            last_hidden_frame: Instant::now(),
            unmapped: Vec::new(),
            popups: PopupManager::default(),
            compositor_state,
            xdg_shell_state,
            layer_shell_state,
            xdg_activation_state,
            xdg_decoration_state,
            viewporter_state,
            fractional_scale_state,
            decor_theme: DecorTheme::load(),
            title_layout: TitleLayout::parse(&CompositorConfig::default().title_layout),
            frame_pointer: FramePointer::default(),
            exclusive_layer: None,
            hidden_layers: Vec::new(),
            shm_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            drag: None,
            output_manager_state,
            seat,
            outputs: OutputSet::new(output, global),
            virtual_output: None,
            screens: crate::layout::Screens::default(),
            startup: None,
            cascade_index: 0,
            quit: Arc::new(AtomicBool::new(false)),
            start_time: Instant::now(),
            no_keyboard_logged: false,
            cursor_status: CursorImageStatus::default_named(),
            dmabuf_state: DmabufState::new(),
            pending_dmabufs: Vec::new(),
            ipc: IpcServer::default(),
            test_input: false,
            foreign_toplevels,
            foreign_toplevel_list,
            workspaces,
            screencopy,
            image_capture,
            config: CompositorConfig::default(),
            wm: WmSettings::default(),
            hotkeys: HotkeyTable::new(&CompositorConfig::default()),
            swallowed_keys: HashSet::new(),
            menu: None,
            menu_theme: MenuTheme::load(),
            swallowed_buttons: HashSet::new(),
            held_buttons: HashSet::new(),
            session_active: true,
            capture_holds: CaptureHolds::default(),
            vt: None,
            show_desktop: None,
            mru: Vec::new(),
            switcher: None,
            snap_preview: None,
            snap_output: std::cell::Cell::new(None),
            last_input: HashMap::new(),
            hub_hotkey_grace: None,
            input: crate::input_config::InputConfig::default(),
            xwayland_shell_state,
            xwayland: XWaylandState::default(),
            idle,
            lock: crate::lock::LockState::default(),
            outputs_off: false,
        }
    }

    /// The IPC `reload`: reads `compositor.json` and `desktop.json` again
    /// (read only), stores them in `config` and `wm`, applies the desktop
    /// count with `set_desktop_count`, parses the title bar layout and
    /// rebuilds the built-in bindings, keeping the hotkeys of the hub; then
    /// reads `screens.json` again and sets the profile saved for the
    /// connected monitors (`reload_screens`, read only, its problems
    /// included).
    /// Returns the problems (each also logged): those of `compositor.json`
    /// (the title layout's unknown or repeated buttons included), the hub
    /// hotkeys a built-in now takes, and a `desktop.json` that exists but cannot be read or parsed
    /// (then the desktop count and `wm` are kept as they are). A missing
    /// file is not a problem: it gives the defaults, as at startup.
    pub fn reload(&mut self) -> Vec<String> {
        let (config, mut errors) = CompositorConfig::load_with_errors();
        errors.extend(self.hotkeys.rebuild_builtins(&config));
        let (title_layout, layout_errors) = TitleLayout::parse_with_errors(&config.title_layout);
        errors.extend(layout_errors);
        self.title_layout = title_layout;
        self.config = config;
        match read_desktop_settings(&opusdm_ipc::settings::desktop_settings_path()) {
            Ok(desktop) => {
                self.wm = WmSettings::from_desktop(&desktop);
                self.set_desktop_count(desktop.virtual_screens);
            }
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "reload: {e}");
                errors.push(e);
            }
        }
        errors.extend(self.reload_screens());
        opusdm_ipc::debug_log!(LOG_TAG, "reload: {:?}, {} errors", self.wm, errors.len());
        errors
    }

    /// A safety binding asked for the virtual terminal `vt`: the seat
    /// session switches (the DRM backend then gets a session pause); with no
    /// session (nested, headless) it is only logged.
    pub fn switch_vt(&mut self, vt: i32) {
        let Some(session) = self.vt.as_mut() else {
            opusdm_ipc::debug_log!(LOG_TAG, "VT switch to {vt}: no seat session (nested or headless backend), nothing done");
            return;
        };
        opusdm_ipc::debug_log!(LOG_TAG, "VT switch to {vt}");
        if let Err(e) = session.change_vt(vt) {
            opusdm_ipc::err_log!(LOG_TAG, "VT switch to {vt} failed: {e}");
        }
    }

    /// The session was paused (VT switched away on DRM, `debug/session
    /// {"active": false}` on headless): the window menu and the switcher
    /// close with no action (so the releases below activate nothing), a
    /// drag ends without a drop, a pressed title bar button is disarmed,
    /// every held button and key is released to the clients (they never
    /// see the releases made while the VT is away), and the grabs left (a
    /// client menu's popup grab, any pointer grab) end. Then input is
    /// ignored by the DRM backend until `session_resumed`.
    pub fn session_paused(&mut self) {
        if !self.session_active {
            opusdm_ipc::debug_log!(LOG_TAG, "session pause: already paused, nothing to release");
            return;
        }
        self.session_active = false;
        self.close_window_menu(SESSION_PAUSED);
        self.close_switcher(SESSION_PAUSED);
        self.end_drag(SESSION_PAUSED);
        let time = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
        self._release_held_input(time);
        self.end_grabs(time, "session paused");
        opusdm_ipc::debug_log!(LOG_TAG, "session paused: held keys and buttons released, menu, switcher and grabs ended");
    }

    /// The session is active again (VT switched back): input is taken
    /// again; the DRM backend redraws the whole output. The return counts
    /// as user activity (`idle_activity`): idle notifications resume. While
    /// the session was paused the idle timers kept running (each
    /// notification idles at most once, no input reached it).
    pub fn session_resumed(&mut self) {
        if self.session_active {
            opusdm_ipc::debug_log!(LOG_TAG, "session resume: already active");
            return;
        }
        self.session_active = true;
        self.idle_activity();
        opusdm_ipc::debug_log!(LOG_TAG, "session resumed: counted as idle activity");
    }

    /// True while the screen captures are held, for any reason
    /// (`set_capture_hold`).
    pub fn captures_paused(&self) -> bool {
        self.capture_holds.any()
    }

    /// Holds (`true`) or releases (`false`) the screen captures for the
    /// session pause: set by the DRM backend on a session pause / resume and
    /// by `debug/session` on headless (`set_capture_hold` with
    /// `CaptureHold::Session`).
    pub fn set_captures_paused(&mut self, paused: bool) {
        self.set_capture_hold(CaptureHold::Session, paused);
    }

    /// Adds (`on`) or removes the reason `reason` for holding the screen
    /// captures of every capture protocol: while any reason holds them,
    /// `take_pending_captures` hands nothing to the backend and the queue
    /// keeps the frames (a frame or client that goes meanwhile still leaves
    /// it); once the last reason goes the backend answers them on its next
    /// frame, with a fresh render. Independent of the `debug/screencopy`
    /// hold. One debug line per change, with the number of captures held
    /// (screencopy copies and ext-image-copy-capture frames): "captures
    /// paused" / "captures resumed" when the hold as a whole starts or ends,
    /// a line naming the reasons when only the set of reasons changes.
    pub fn set_capture_hold(&mut self, reason: CaptureHold, on: bool) {
        let held = self.screencopy.pending_count() + self.image_capture.pending_count();
        let before = self.capture_holds.any();
        if !self.capture_holds.set(reason, on) {
            opusdm_ipc::debug_log!(LOG_TAG, "captures paused {on} ({reason:?}): no change ({held} held)");
            return;
        }
        let reasons = self.capture_holds.names();
        match (before, self.capture_holds.any()) {
            (false, true) => opusdm_ipc::debug_log!(LOG_TAG, "captures paused: {held} held until the resume ({reasons})"),
            (true, false) => opusdm_ipc::debug_log!(LOG_TAG, "captures resumed: {held} held answered on the next frame"),
            _ => opusdm_ipc::debug_log!(LOG_TAG, "captures still held ({reasons}): {reason:?} {}", if on { "added" } else { "removed" }),
        }
    }

    /// `outputs/power {"on"}` from the hub, or any input while the outputs
    /// are off (`idle_activity`, `why` for the log): powers every output
    /// off or on through the output backend (DRM: the CRTCs cleared, then
    /// a full redraw at power on; nested and headless: a logged no-op) and
    /// holds the screen captures while off (`CaptureHold::OutputsOff`).
    /// Nothing when the outputs already are in that state (traced). An
    /// error when the backend refused: the outputs stay as they were.
    pub fn outputs_power(&mut self, on: bool, why: &str) -> Result<(), String> {
        if self.outputs_off != on {
            opusdm_ipc::debug_log!(LOG_TAG, "outputs: power {} ({why}): already so", if on { "on" } else { "off" });
            return Ok(());
        }
        match self.screens.backend.as_mut() {
            Some(backend) => backend.set_power(on)?,
            None => opusdm_ipc::debug_log!(LOG_TAG, "outputs: power {on} ({why}): no output backend (unit test), state only"),
        }
        self.outputs_off = !on;
        self.set_capture_hold(CaptureHold::OutputsOff, !on);
        opusdm_ipc::debug_log!(LOG_TAG, "outputs: powered {} ({why})", if on { "on" } else { "off" });
        Ok(())
    }

    /// Releases, at `time`, every held pointer button and key through
    /// `pointer_button` / `keyboard_key` (so a grab ends on its button, a
    /// swallowed key stays swallowed, the xkb state follows); a pressed
    /// title bar button is disarmed first, so its release runs nothing.
    fn _release_held_input(&mut self, time: u32) {
        if let Some((id, button)) = self.frame_pointer.pressed.take() {
            opusdm_ipc::debug_log!(LOG_TAG, "session paused: title button {button:?} of window {} disarmed", id.0);
        }
        let mut buttons: Vec<u32> = self.held_buttons.drain().collect();
        buttons.sort_unstable();
        for button in buttons {
            opusdm_ipc::debug_log!(LOG_TAG, "session paused: releasing button {button:#x}");
            self.pointer_button(button, false, time);
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            opusdm_ipc::err_log!(LOG_TAG, "session paused: the seat has no keyboard, keys not released");
            return;
        };
        let mut keys: Vec<Keycode> = keyboard.pressed_keys().into_iter().collect();
        keys.sort_unstable_by_key(|k| k.raw());
        for key in keys {
            opusdm_ipc::debug_log!(LOG_TAG, "session paused: releasing key {}", key.raw());
            self.keyboard_key(key, false, time);
        }
    }

    /// Sends the frame callbacks of every shown window (for the first
    /// output it is on) and layer surface (for its output), with their
    /// popups, and every `HIDDEN_FRAME_INTERVAL` those of the hidden windows
    /// that have a buffer (minimized or on another desktop, for the primary
    /// output), so their clients do not stall.
    pub fn send_frames(&mut self) {
        let time = self.start_time.elapsed();
        let primary = self.outputs.primary().clone();
        for window in self.space.elements() {
            let output = self.space.outputs_for_element(window).into_iter().next().unwrap_or_else(|| primary.clone());
            window.send_frame(&output, time, Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
        if self.last_hidden_frame.elapsed() >= HIDDEN_FRAME_INTERVAL {
            self.last_hidden_frame = Instant::now();
            let hidden = self.windows.values().filter(|i| self.space.element_location(&i.window).is_none() && has_buffer(&i.window));
            for info in hidden {
                info.window.send_frame(&primary, time, Some(Duration::ZERO), |_, _| Some(primary.clone()));
            }
        }
        for output in self.outputs.iter() {
            let map = layer_map_for_output(output);
            for layer in map.layers() {
                layer.send_frame(output, time, Some(Duration::ZERO), |_, _| Some(output.clone()));
            }
        }
        if let Some((icon, _)) = self.drag_icon() {
            let output = self.pointer_output();
            send_frames_surface_tree(&icon, &output, time, Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
    }

    /// Ends, at `time`, the grabs still active (a popup grab: its popups get
    /// `popup_done` and the keyboard goes back to their root; then any
    /// pointer or keyboard grab left), logging `why`.
    pub fn end_grabs(&mut self, time: u32, why: &str) {
        let root = self.seat.get_keyboard().and_then(|k| k.grab_start_data()).and_then(|d| d.focus);
        if let Some(root) = root {
            opusdm_ipc::debug_log!(LOG_TAG, "{why}: ending the popup grab rooted at {}", root.id());
            self.dismiss_popups_and_grabs(&root);
        }
        match self.seat.get_pointer() {
            Some(pointer) if pointer.is_grabbed() => {
                opusdm_ipc::debug_log!(LOG_TAG, "{why}: ending the pointer grab");
                pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
            }
            Some(_) => {}
            None => opusdm_ipc::err_log!(LOG_TAG, "{why}: the seat has no pointer, pointer grab not checked"),
        }
        match self.seat.get_keyboard() {
            Some(keyboard) if keyboard.is_grabbed() => {
                opusdm_ipc::debug_log!(LOG_TAG, "{why}: ending the keyboard grab");
                keyboard.unset_grab(self);
            }
            Some(_) => {}
            None => opusdm_ipc::err_log!(LOG_TAG, "{why}: the seat has no keyboard, keyboard grab not checked"),
        }
    }

    /// Moves the mapped `window` to `loc` without changing the stacking
    /// order (Smithay's `map_element` raises the element it maps).
    pub fn move_window(&mut self, window: &Window, loc: (i32, i32)) {
        let target: Point<i32, Logical> = loc.into();
        let order: Vec<(Window, Point<i32, Logical>)> = self
            .space
            .elements()
            .filter_map(|w| self.space.element_location(w).map(|p| (w.clone(), if w == window { target } else { p })))
            .collect();
        for (w, p) in order {
            self.space.map_element(w, p, false);
        }
    }

    /// Raises `window`, gives it the keyboard and the `Activated` state;
    /// `None` takes the focus away from every window. While an exclusive
    /// keyboard layer is mapped the window is only raised: the layer keeps
    /// the keyboard. An X11 window is raised in X too; an override-redirect
    /// X11 window (a menu) is never focused nor raised (nothing changes);
    /// the shown override-redirect windows stay on top.
    /// While locked only a locker window gets the keyboard
    /// (`lock_focus_window`): any other request leaves it with the locker.
    pub fn focus_window(&mut self, window: Option<Window>) {
        if self.locked() {
            self.lock_focus_window(window);
            return;
        }
        if window.as_ref().is_some_and(is_override_redirect) {
            opusdm_ipc::debug_log!(LOG_TAG, "focus: an override-redirect X11 window never takes the focus");
            return;
        }
        if let Some(w) = &window {
            self.x11_raise(w);
        }
        if let Some(layer) = self.exclusive_layer.clone() {
            if let Some(w) = &window {
                self.raise_in_stack(w);
                self.space.raise_element(w, false);
                self.x11_raise_transients(w);
                self.raise_override_redirect();
            }
            opusdm_ipc::debug_log!(LOG_TAG, "focus: exclusive layer {} keeps the keyboard", layer.id());
            // A window mapped meanwhile may have been activated by `map_element`: undo it.
            self.focus_layer(&layer);
            return;
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            opusdm_ipc::err_log!(LOG_TAG, "focus: the seat has no keyboard");
            return;
        };
        if let Some(w) = &window {
            self.raise_in_stack(w);
        }
        match &window {
            Some(w) => {
                self.space.raise_element(w, true);
                self.x11_raise_transients(w);
                self.raise_override_redirect();
                self.active_window = _window_id_of(&self.windows, w);
                match self.active_window {
                    Some(id) => self.remember_active(id),
                    None => opusdm_ipc::err_log!(LOG_TAG, "focus: the focused window is not in the table, no active window"),
                }
            }
            None => {
                self.active_window = None;
                self.space.elements().for_each(|w| {
                    w.set_activated(false);
                });
            }
        }
        let target = window.as_ref().and_then(window_wl);
        if let Some(target) = &target {
            self._end_foreign_popup_grab(&keyboard, target);
        }
        let to_nothing = target.is_none();
        keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        // Smithay's `focus_changed` does not run when the keyboard goes to nothing.
        self.update_selection_focus();
        if to_nothing {
            self.x11_focus_changed(None);
        }
        for toplevel in self.space.elements().filter_map(|w| w.toplevel()) {
            toplevel.send_pending_configure();
        }
    }

    /// Ends the popup grab (an open menu) rooted at a surface other than
    /// `target` before `target` takes the keyboard: Smithay's popup
    /// keyboard grab ignores focus changes while it is active and gives the
    /// keyboard back to its root when it ends, so the keyboard would stay
    /// with the menu while `target` is shown active. The popups of the root
    /// get `popup_done`. A grab rooted at `target` itself (its own menu) is
    /// left alone; no grab: nothing.
    fn _end_foreign_popup_grab(&mut self, keyboard: &KeyboardHandle<State>, target: &WlSurface) {
        let Some(root) = keyboard.grab_start_data().and_then(|d| d.focus).filter(|r| r != target) else { return };
        opusdm_ipc::debug_log!(LOG_TAG, "focus: {} ends the popup grab rooted at {}", target.id(), root.id());
        self.dismiss_popups_and_grabs(&root);
    }

    /// Gives the focus to the exclusive keyboard layer when one is mapped,
    /// else to the topmost mapped window (none when the space is empty).
    pub fn focus_topmost(&mut self) {
        if let Some(layer) = self.exclusive_layer.clone() {
            self.focus_layer(&layer);
            return;
        }
        let top = self.space.elements().rev().find(|w| !is_override_redirect(w)).cloned();
        self.focus_window(top);
    }

    /// Gives the keyboard to the layer surface `surface`. The active window
    /// keeps the `Activated` state (a layer never becomes the active window);
    /// every other window loses it (`map_element` may have given it to a
    /// window mapped under an exclusive layer). While locked a layer
    /// surface that is not the locker's is refused (debug line) and the
    /// locker keeps the keyboard (`focus_locker`).
    pub fn focus_layer(&mut self, surface: &WlSurface) {
        if self.locked() && !self.is_locker_surface(surface) {
            opusdm_ipc::debug_log!(LOG_TAG, "lock: keyboard focus of layer {} refused", surface.id());
            self.focus_locker();
            return;
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            opusdm_ipc::err_log!(LOG_TAG, "focus: the seat has no keyboard");
            return;
        };
        self.apply_active_window();
        keyboard.set_focus(self, Some(surface.clone()), SERIAL_COUNTER.next_serial());
        for toplevel in self.space.elements().filter_map(|w| w.toplevel()) {
            toplevel.send_pending_configure();
        }
    }

    /// Gives the `Activated` state to the active window (`active_window`)
    /// and takes it away from every other window of the space; the caller
    /// sends the configures.
    pub fn apply_active_window(&self) {
        for window in self.space.elements() {
            let id = _window_id_of(&self.windows, window);
            window.set_activated(id.is_some() && id == self.active_window);
        }
    }

    /// Clears `active_window` when it is `id` (its window was hidden,
    /// unmapped or destroyed).
    pub fn forget_active_window(&mut self, id: WindowId) {
        if self.active_window != Some(id) { return; }
        self.active_window = None;
        opusdm_ipc::debug_log!(LOG_TAG, "window {} is no longer the active window", id.0);
    }

    /// True when the keyboard focus is `surface`, a dead surface or nothing.
    pub fn focus_is_gone_or(&self, surface: &WlSurface) -> bool {
        let Some(keyboard) = self.seat.get_keyboard() else { return true };
        keyboard.current_focus().is_none_or(|f| &f == surface || !f.alive())
    }

    /// Drops dead windows and layer surfaces from the space, the layer maps and
    /// the tables (a safety net for `toplevel_destroyed` / `layer_destroyed`),
    /// destroys the globals of outputs removed a while ago,
    /// closes a window menu whose window is gone or hidden, drops the
    /// input serials of disconnected clients (`prune_last_input`), drops
    /// the switcher entries of the windows that are gone (closing it under an
    /// exclusive keyboard layer) and moves a dead keyboard focus to the top
    /// window, or to the layer whose menu it was
    /// (`menu_owner_with_keyboard`). Shown X11 windows moved in the space are
    /// configured in X (`x11_sync_geometry`). The idle timers and the inhibit
    /// state are checked (`idle_tick`), and the lock mode (`lock_tick`).
    pub fn refresh(&mut self) {
        self.space.refresh();
        self.x11_sync_geometry();
        self.windows.retain(|surface, _| surface.alive());
        let windows = &self.windows;
        self.stack.retain(|id| windows.values().any(|i| i.id == *id));
        self.mru.retain(|id| windows.values().any(|i| i.id == *id));
        if let Some(id) = self.active_window.filter(|id| !windows.values().any(|i| i.id == *id)) {
            opusdm_ipc::debug_log!(LOG_TAG, "active window {} is dead, cleared", id.0);
            self.active_window = None;
        }
        self.unmapped.retain(|w| w.alive());
        self.prune_last_input();
        self.popups.cleanup();
        let before = self.usable_areas();
        for output in self.outputs.iter() {
            layer_map_for_output(output).cleanup();
        }
        self.usable_area_changed(&before);
        self.drop_retired_output_globals();
        self.refresh_preferred_scales();
        let hidden = self.hidden_layers.len();
        self.hidden_layers.retain(|h| h.layer.alive());
        if self.hidden_layers.len() != hidden {
            opusdm_ipc::debug_log!(LOG_TAG, "{} dead hidden layer surface(s) dropped", hidden - self.hidden_layers.len());
        }
        if self.exclusive_layer.as_ref().is_some_and(|l| !l.alive()) {
            opusdm_ipc::debug_log!(LOG_TAG, "exclusive keyboard layer is dead, released");
            self.exclusive_layer = None;
        }
        self.idle_tick();
        self.lock_tick();
        self.check_window_menu();
        self.check_switcher();
        self.cancel_dead_drag();
        let Some(keyboard) = self.seat.get_keyboard() else {
            if !self.no_keyboard_logged {
                opusdm_ipc::err_log!(LOG_TAG, "refresh: the seat has no keyboard, focus is not checked");
                self.no_keyboard_logged = true;
            }
            return;
        };
        if keyboard.current_focus().is_some_and(|f| !f.alive()) {
            opusdm_ipc::debug_log!(LOG_TAG, "keyboard focus on a dead surface, refocusing");
            match crate::shell::layer::menu_owner_with_keyboard(self) {
                Some(layer) => self.focus_layer(&layer),
                None => self.focus_topmost(),
            }
        }
    }
}

/// The `DesktopSettings` of the file `path`, sanitized: the defaults when
/// the file does not exist; an error naming the file when it exists but
/// cannot be read or parsed (nothing is written, no backup is made).
pub fn read_desktop_settings(path: &Path) -> Result<DesktopSettings, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            opusdm_ipc::debug_log!(LOG_TAG, "{} not found, default desktop settings", path.display());
            return Ok(DesktopSettings::default().sanitized());
        }
        Err(e) => return Err(format!("{} not read, desktops and window settings kept: {e}", path.display())),
    };
    match serde_json::from_str::<DesktopSettings>(&text) {
        Ok(settings) => Ok(settings.sanitized()),
        Err(e) => Err(format!("{} is not valid, desktops and window settings kept: {e}", path.display())),
    }
}

/// Id of the toplevel `window` in `windows`, when it is in the table.
fn _window_id_of(windows: &HashMap<WlSurface, WindowInfo>, window: &Window) -> Option<WindowId> {
    windows.get(&window_wl(window)?).map(|info| info.id)
}

/// Pid of the client that owns `surface`, from its socket credentials;
/// `None` (logged) when the client or its credentials are gone, or the pid
/// is not positive (a client in another pid namespace reads 0).
pub fn client_pid(dh: &DisplayHandle, surface: &WlSurface) -> Option<u32> {
    let client = match dh.get_client(surface.id()) {
        Ok(client) => client,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "pid of {}: no client: {e}", surface.id());
            return None;
        }
    };
    let credentials = match client.get_credentials(dh) {
        Ok(credentials) => credentials,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "pid of {}: no credentials: {e}", surface.id());
            return None;
        }
    };
    match u32::try_from(credentials.pid) {
        Ok(pid) if pid > 0 => Some(pid),
        _ => {
            opusdm_ipc::err_log!(LOG_TAG, "pid of {}: credentials give pid {}, shown as unknown", surface.id(), credentials.pid);
            None
        }
    }
}

/// True when the surface of `window` (xdg toplevel, or the `wl_surface`
/// Xwayland associated with an X11 window) has a buffer attached.
pub fn has_buffer(window: &Window) -> bool {
    let Some(surface) = window_wl(window) else { return false };
    with_renderer_surface_state(&surface, |s| s.buffer().is_some()).unwrap_or(false)
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    /// The seat state.
    fn seat_state(&mut self) -> &mut SeatState<State> {
        &mut self.seat_state
    }

    /// The one choke point of every keyboard focus change to a surface:
    /// the clipboard and primary selection focus follow it, and the
    /// keyboard enter just sent counts as input of the focused client
    /// (`note_client_input`, for the strict xdg-activation policy), an
    /// X11 window gets the X input focus (`x11_focus_changed`), and a window
    /// created after a hub hotkey closes its activation grace
    /// (`close_grace_on_focus`).
    fn focus_changed(&mut self, _seat: &Seat<Self>, focused: Option<&WlSurface>) {
        self.set_selection_focus(focused);
        self.x11_focus_changed(focused);
        let Some(surface) = focused else { return };
        self.note_keyboard_enter(surface);
        self.close_grace_on_focus(surface);
    }

    /// Stores the cursor image the focused client asked for.
    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
    }
}

delegate_seat!(State);

impl OutputHandler for State {
    /// A client bound a `wl_output` (a new output, or a client that binds
    /// late): its workspace groups and foreign-toplevel handles enter it.
    fn output_bound(&mut self, output: Output, _wl_output: smithay::reexports::wayland_server::protocol::wl_output::WlOutput) {
        opusdm_ipc::debug_log!(LOG_TAG, "a client bound output {}", output.name());
        self.workspaces_update();
        self.foreign_toplevels_sync();
    }
}

delegate_output!(State);
delegate_viewporter!(State);

impl FractionalScaleHandler for State {
    /// A client asked for the fractional scale of `surface`: it gets the
    /// scale of the primary output at once (the compositor sets scale 1 on
    /// every output for now, so this is 1.0). The surface keeps the value,
    /// so nothing is lost when the client's object is created late.
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self.outputs.primary().current_scale().fractional_scale();
        opusdm_ipc::debug_log!(LOG_TAG, "fractional scale: surface gets preferred scale {scale}");
        with_states(&surface, |states| with_fractional_scale(states, |fractional| fractional.set_preferred_scale(scale)));
    }
}

delegate_fractional_scale!(State);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_captures_are_held_while_any_reason_holds_them() {
        let mut holds = CaptureHolds::default();
        assert!(!holds.any());
        assert!(holds.set(CaptureHold::Session, true));
        assert!(holds.set(CaptureHold::Lock, true));
        assert!(!holds.set(CaptureHold::Lock, true), "no change");
        assert_eq!(holds.names(), "session paused, locked");
        assert!(holds.set(CaptureHold::Session, false));
        assert!(holds.any(), "the lock still holds them");
        assert!(holds.set(CaptureHold::Lock, false));
        assert!(!holds.any());
        assert_eq!(holds.names(), "none");
    }

    #[test]
    fn outputs_off_is_a_hold_reason_of_its_own() {
        let mut holds = CaptureHolds::default();
        assert!(holds.set(CaptureHold::OutputsOff, true));
        assert!(holds.any());
        assert!(holds.set(CaptureHold::Lock, true));
        assert_eq!(holds.names(), "locked, outputs off");
        assert!(holds.set(CaptureHold::OutputsOff, false));
        assert!(holds.any(), "the lock still holds them");
    }
}
