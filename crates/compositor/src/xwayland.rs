//! XWayland: X11 windows on screen.
//!
//! `start` spawns the `Xwayland` server (Smithay's `XWayland`) on every
//! backend unless `--no-xwayland` is given. Its display number is exported
//! as `DISPLAY` to the children (the `--startup` command, so the hub and
//! everything it starts) from the spawn on: an X11 client that connects
//! before the server is ready waits in the socket backlog. On
//! `XWaylandEvent::Ready` the X11 window manager (`X11Wm`) starts and a
//! private X11 connection (`XFocus`) is opened for the input focus and
//! `KillClient`, and another one (`XEvents`) listens on the root window for
//! the client messages Smithay 0.7.0 does not hand to the window manager
//! (`_NET_ACTIVE_WINDOW`, which goes through the strict activation policy).
//! The clipboard and the primary selection are bridged both ways through
//! Smithay's X11 selection support (`selection.rs`, `XwmHandler` below).
//!
//! X11 windows live in the same `Space` and `State::windows` table as the
//! xdg toplevels (one `WindowId` space), keyed by the `wl_surface` Xwayland
//! associates with them. A map request places the window (cascade, inside
//! the usable area of the output under the pointer), maps it in X and
//! keeps it in `pending` until its surface has a buffer; then it enters
//! the table, the stack and the space and takes the keyboard (the same
//! rule as an xdg toplevel). Xwayland destroys the `wl_surface` on every X
//! unmap, so a window its client unmaps and maps again comes back as a new
//! window with a new id. Override-redirect windows (menus, tooltips) go in
//! the space where they ask, above every toplevel, never in the table and
//! never focused.
//!
//! Ownership (rule 2): `State::xwayland` owns, for the whole run, the
//! registration token of the `XWayland` event source (calloop owns the
//! source itself, which owns the Xwayland process handle, its X11 lock and
//! sockets), the `X11Wm`, the `XFocus` connection and the registration
//! token of the `XEvents` source (calloop owns that source, which owns the
//! `XEvents` connection). `stop_xwayland`, run by every backend when its
//! loop ends, removes both sources (Smithay kills the Xwayland client,
//! Xwayland exits, the lock and sockets are removed; the `XEvents`
//! connection drops) and drops the `XFocus` connection. When the `XEvents`
//! connection breaks on its own, its source logs it with `err_log!` and
//! removes itself: `_NET_ACTIVE_WINDOW` requests are no longer seen, the
//! rest of X11 goes on. When Xwayland dies during the run
//! (`XwmHandler::disconnected`, or `XWaylandEvent::Error` at startup) it is
//! logged with `err_log!`, the `XEvents` source is removed, every X11
//! window leaves the table and the space,
//! `DISPLAY` is no longer exported to new children and the compositor goes
//! on without X11; X11 is not restarted. The `X11Wm` itself is kept until
//! the state drops: Smithay asks for it by id (`XwmHandler::xwm_state`)
//! from the X11 event source and from the commit hook of Xwayland's
//! surfaces, and that call has no way to answer "gone".

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::Stdio;

use smithay::{
    delegate_xwayland_shell,
    desktop::Window,
    input::pointer::GrabStartData,
    reexports::{
        calloop::{
            generic::{Generic, NoIoDrop},
            Interest, LoopHandle, Mode, PostAction, RegistrationToken,
        },
        wayland_server::{backend::DisconnectReason, protocol::wl_surface::WlSurface, Client, Resource},
        x11rb::{
            self,
            connection::Connection as _,
            protocol::{
                xproto::{Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask, InputFocus},
                Event,
            },
            rust_connection::RustConnection,
        },
    },
    utils::{Logical, Rectangle, SERIAL_COUNTER},
    wayland::{
        seat::WaylandFocus,
        selection::{
            data_device::{clear_data_device_selection, current_data_device_selection_userdata, request_data_device_client_selection, set_data_device_selection},
            primary_selection::{clear_primary_selection, current_primary_selection_userdata, request_primary_client_selection, set_primary_selection},
            SelectionTarget,
        },
        shell::xdg::XdgToplevelSurfaceData,
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        xwm::{Reorder, ResizeEdge, WmWindowProperty, XwmId},
        X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler,
    },
};

use crate::backend::LoopData;
use crate::decor::geometry::{client_rect, frame_rect, insets};
use crate::geometry::{cascade_position, Edges, Rect};
use crate::state::{has_buffer, State, WindowInfo, LOG_TAG};

/// Which area an X11 window fills (`State::x11_set_fill`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum X11Fill {
    /// The usable area of its output.
    Maximized,
    /// The whole output.
    Fullscreen,
}

/// An X11 window mapped in X whose surface has no buffer yet.
struct Pending {
    /// The window (made once, kept when it enters the space).
    window: Window,
    /// True when it gets the server side frame (the client did not ask for
    /// no decorations through `_MOTIF_WM_HINTS`).
    decorated: bool,
}

/// What the compositor keeps about XWayland (see the module comment for
/// who owns what).
#[derive(Default)]
pub struct XWaylandState {
    /// The display number while it is exported as `DISPLAY` (from the spawn
    /// until Xwayland fails or dies).
    display: Option<u32>,
    /// A handle of the event loop: starts the `X11Wm`, removes the source.
    handle: Option<LoopHandle<'static, LoopData>>,
    /// The `XWayland` event source in the loop.
    token: Option<RegistrationToken>,
    /// The Wayland client of Xwayland.
    client: Option<Client>,
    /// The X11 window manager, from `Ready` until the state drops.
    wm: Option<X11Wm>,
    /// The private X11 connection for the input focus and `KillClient`,
    /// from `Ready` until Xwayland dies or `stop_xwayland`.
    focus: Option<XFocus>,
    /// X11 windows mapped in X, waiting for the first buffer of their surface.
    pending: Vec<Pending>,
    /// Override-redirect windows shown in the space, bottom to top.
    overrides: Vec<Window>,
    /// The X11 window the X input focus was given to (`None`: no X11 window).
    focused: Option<u32>,
    /// The `XEvents` source in the loop, from `Ready` until Xwayland dies,
    /// `stop_xwayland` or its connection breaks.
    events: Option<RegistrationToken>,
    /// The resource id mask of the X server: two windows whose ids agree
    /// outside it belong to the same X client.
    id_mask: u32,
}

impl XWaylandState {
    /// The display number to export as `DISPLAY`, while XWayland runs.
    pub fn display(&self) -> Option<u32> {
        self.display
    }
}

/// The private X11 connection of the compositor to its XWayland: input
/// focus (`SetInputFocus` / `WM_TAKE_FOCUS`, as Smithay's
/// `X11Surface::enter`) and `KillClient`. Every request is checked and its
/// error returned.
struct XFocus {
    /// The connection.
    conn: RustConnection,
    /// `WM_PROTOCOLS`.
    wm_protocols: Atom,
    /// `WM_TAKE_FOCUS`.
    wm_take_focus: Atom,
    /// `WM_DELETE_WINDOW`.
    wm_delete_window: Atom,
}

impl XFocus {
    /// Connects to the X display `display` and interns the atoms.
    fn connect(display: u32) -> Result<XFocus, String> {
        let name = format!(":{display}");
        let (conn, _) = RustConnection::connect(Some(&name)).map_err(|e| format!("connect to {name}: {e}"))?;
        let intern = |atom: &str| -> Result<Atom, String> {
            let cookie = conn.intern_atom(false, atom.as_bytes()).map_err(|e| format!("intern {atom}: {e}"))?;
            cookie.reply().map(|r| r.atom).map_err(|e| format!("intern {atom}: {e}"))
        };
        let wm_protocols = intern("WM_PROTOCOLS")?;
        let wm_take_focus = intern("WM_TAKE_FOCUS")?;
        let wm_delete_window = intern("WM_DELETE_WINDOW")?;
        Ok(XFocus { conn, wm_protocols, wm_take_focus, wm_delete_window })
    }

    /// The `WM_PROTOCOLS` atoms of `window`.
    fn protocols(&self, window: u32) -> Result<Vec<Atom>, String> {
        let cookie = self
            .conn
            .get_property(false, window, self.wm_protocols, AtomEnum::ATOM, 0, 64)
            .map_err(|e| format!("WM_PROTOCOLS of {window:#x}: {e}"))?;
        let reply = cookie.reply().map_err(|e| format!("WM_PROTOCOLS of {window:#x}: {e}"))?;
        Ok(reply.value32().map(|v| v.collect()).unwrap_or_default())
    }

    /// Gives the X input focus to `x11` by its input mode (ICCCM, as
    /// Smithay's `X11Surface::enter`): `SetInputFocus` unless its
    /// `WM_HINTS` input is false, `WM_TAKE_FOCUS` when it lists it; a
    /// window that takes neither gets nothing (`Ok(false)`).
    fn focus(&self, x11: &X11Surface) -> Result<bool, String> {
        let window = x11.window_id();
        let input = x11.hints().and_then(|h| h.input).unwrap_or(true);
        let take_focus = self.protocols(window)?.contains(&self.wm_take_focus);
        if !input && !take_focus { return Ok(false); }
        if input {
            self.conn
                .set_input_focus(InputFocus::NONE, window, x11rb::CURRENT_TIME)
                .map_err(|e| format!("SetInputFocus {window:#x}: {e}"))?
                .check()
                .map_err(|e| format!("SetInputFocus {window:#x}: {e}"))?;
        }
        if take_focus {
            let event = ClientMessageEvent::new(32, window, self.wm_protocols, [self.wm_take_focus, x11rb::CURRENT_TIME, 0, 0, 0]);
            self.conn
                .send_event(false, window, EventMask::NO_EVENT, event)
                .map_err(|e| format!("WM_TAKE_FOCUS {window:#x}: {e}"))?
                .check()
                .map_err(|e| format!("WM_TAKE_FOCUS {window:#x}: {e}"))?;
        }
        Ok(true)
    }

    /// Takes the X input focus away from every window (focus `None`).
    fn unfocus(&self) -> Result<(), String> {
        self.conn
            .set_input_focus(InputFocus::NONE, x11rb::NONE, x11rb::CURRENT_TIME)
            .map_err(|e| format!("SetInputFocus None: {e}"))?
            .check()
            .map_err(|e| format!("SetInputFocus None: {e}"))
    }

    /// Kills the X11 client that owns `window` (`KillClient`).
    fn kill(&self, window: u32) -> Result<(), String> {
        self.conn
            .kill_client(window)
            .map_err(|e| format!("KillClient {window:#x}: {e}"))?
            .check()
            .map_err(|e| format!("KillClient {window:#x}: {e}"))
    }
}

/// The private X11 connection that sees the client messages a client
/// sends to the root window (`SubstructureNotify` on the root; only the
/// window manager may select `SubstructureRedirect`, and Smithay 0.7.0
/// drops `_NET_ACTIVE_WINDOW` there). Owned by its calloop source
/// (`XWaylandState::events`); it sends no request after the setup, so a
/// readable socket is the only way events arrive.
struct XEvents {
    /// The connection.
    conn: RustConnection,
    /// `_NET_ACTIVE_WINDOW`.
    net_active_window: Atom,
}

impl AsFd for XEvents {
    /// The socket of the connection, polled by calloop.
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.conn.stream().as_fd()
    }
}

impl XEvents {
    /// Connects to the X display `display`, interns `_NET_ACTIVE_WINDOW`
    /// and selects `SubstructureNotify` on the root window.
    fn connect(display: u32) -> Result<XEvents, String> {
        let name = format!(":{display}");
        let (conn, screen) = RustConnection::connect(Some(&name)).map_err(|e| format!("connect to {name}: {e}"))?;
        let root = conn.setup().roots.get(screen).map(|s| s.root).ok_or_else(|| format!("{name} has no screen {screen}"))?;
        let net_active_window = conn
            .intern_atom(false, b"_NET_ACTIVE_WINDOW")
            .map_err(|e| format!("intern _NET_ACTIVE_WINDOW: {e}"))?
            .reply()
            .map_err(|e| format!("intern _NET_ACTIVE_WINDOW: {e}"))?
            .atom;
        conn.change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY))
            .map_err(|e| format!("select SubstructureNotify on the root: {e}"))?
            .check()
            .map_err(|e| format!("select SubstructureNotify on the root: {e}"))?;
        Ok(XEvents { conn, net_active_window })
    }

    /// Reads every event that arrived and returns the `_NET_ACTIVE_WINDOW`
    /// requests among them as `(window, source indication)`; the other
    /// events (the root's substructure) are dropped. An error when the
    /// connection broke.
    fn drain(&self) -> Result<Vec<(u32, u32)>, String> {
        let mut requests = Vec::new();
        while let Some(event) = self.conn.poll_for_event().map_err(|e| e.to_string())? {
            let Event::ClientMessage(msg) = event else { continue };
            if msg.type_ != self.net_active_window { continue; }
            let source = msg.data.as_data32().first().copied().unwrap_or_default();
            requests.push((msg.window, source));
        }
        Ok(requests)
    }
}

/// Highest X display number tried (Smithay's own search stops there too).
const LAST_DISPLAY: u32 = 32;

/// Where the X lock files and the `.X11-unix` socket folder are.
const X11_TMP: &str = "/tmp";

/// True when the display `number` looks taken (`_display_taken_in` under
/// `X11_TMP`). Smithay, asked to choose, removes the socket file of a
/// display whose lock it could take (a server without a lock file, or one
/// in another `/tmp` namespace): the compositor chooses itself and never
/// hands Smithay a display whose socket exists, so a live X server's socket
/// is never removed.
fn _display_taken(number: u32) -> bool {
    _display_taken_in(std::path::Path::new(X11_TMP), number)
}

/// True when the display `number` looks taken under `root`: its lock file
/// `.X{N}-lock` or its socket `.X11-unix/X{N}` is there (a dangling symlink
/// counts), or either cannot be checked (any error but "not found").
fn _display_taken_in(root: &std::path::Path, number: u32) -> bool {
    let present = |path: std::path::PathBuf| match std::fs::symlink_metadata(&path) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: {} cannot be checked ({e}): display :{number} skipped", path.display());
            true
        }
    };
    present(root.join(format!(".X{number}-lock"))) || present(root.join(".X11-unix").join(format!("X{number}")))
}

/// `size` kept inside the X11 size hints `min` / `max` (`WM_NORMAL_HINTS`;
/// a missing or non-positive bound is no bound).
pub fn x11_size_in_hints(size: (i32, i32), min: Option<(i32, i32)>, max: Option<(i32, i32)>) -> (i32, i32) {
    let (mut w, mut h) = size;
    if let Some((mw, mh)) = max {
        if mw > 0 { w = w.min(mw); }
        if mh > 0 { h = h.min(mh); }
    }
    if let Some((mw, mh)) = min {
        if mw > 0 { w = w.max(mw); }
        if mh > 0 { h = h.max(mh); }
    }
    (w, h)
}

/// Spawns Xwayland on the first free display (`_display_taken`; one whose
/// abstract socket is in use is skipped too) with its stderr in the
/// compositor's log, and inserts its event source in the loop of `handle`;
/// `DISPLAY` is exported to the children from now on. A missing or failing
/// `Xwayland`, or no free display, is logged and the compositor goes on
/// without X11 (no `DISPLAY`).
pub fn start(handle: &LoopHandle<'static, LoopData>, state: &mut State) {
    let mut spawned = Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, format!("no free X display in 0..={LAST_DISPLAY}")));
    for number in (0..=LAST_DISPLAY).filter(|n| !_display_taken(*n)) {
        spawned = XWayland::spawn(&state.display_handle, number, std::iter::empty::<(String, String)>(), true, Stdio::null(), Stdio::inherit(), |_| ());
        match &spawned {
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                opusdm_ipc::debug_log!(LOG_TAG, "xwayland: display :{number} is in use ({e}), trying the next one");
            }
            _ => break,
        }
    }
    let (xwayland, client) = match spawned {
        Ok(spawned) => spawned,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: cannot start Xwayland ({e}): no X11 windows, DISPLAY not exported");
            return;
        }
    };
    let display = xwayland.display_number();
    let wm_handle = handle.clone();
    let wm_client = client.clone();
    let inserted = handle.insert_source(xwayland, move |event, _, data: &mut LoopData| match event {
        XWaylandEvent::Ready { x11_socket, display_number } => _ready(&wm_handle, &mut data.state, x11_socket, display_number, &wm_client),
        XWaylandEvent::Error => {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: Xwayland exited during startup: no X11 windows, DISPLAY no longer exported");
            data.state.xwayland.display = None;
        }
    });
    match inserted {
        Ok(token) => {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: spawned on DISPLAY=:{display}, waiting for it");
            state.xwayland = XWaylandState { display: Some(display), handle: Some(handle.clone()), token: Some(token), client: Some(client), ..XWaylandState::default() };
        }
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: event source refused ({}): Xwayland stopped, DISPLAY not exported", e.error);
            state.display_handle.backend_handle().kill_client(client.id(), DisconnectReason::ConnectionClosed);
        }
    }
}

/// Xwayland is ready on `display`: starts the window manager on
/// `x11_socket` and opens the private focus connection. A window manager
/// that cannot start leaves X11 unusable: Xwayland is stopped (its client
/// killed) and `DISPLAY` is no longer exported, logged.
fn _ready(handle: &LoopHandle<'static, LoopData>, state: &mut State, x11_socket: UnixStream, display: u32, client: &Client) {
    let wm = match X11Wm::start_wm(handle.clone(), x11_socket, client.clone()) {
        Ok(wm) => wm,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: the X11 window manager did not start ({e}): Xwayland stopped, DISPLAY no longer exported");
            state.xwayland.display = None;
            state.display_handle.backend_handle().kill_client(client.id(), DisconnectReason::ConnectionClosed);
            return;
        }
    };
    state.xwayland.wm = Some(wm);
    match XFocus::connect(display) {
        Ok(focus) => state.xwayland.focus = Some(focus),
        Err(e) => opusdm_ipc::err_log!(LOG_TAG, "xwayland: no focus connection ({e}): X11 windows get no input focus and cannot be killed"),
    }
    _start_events(handle, state, display);
    opusdm_ipc::debug_log!(LOG_TAG, "xwayland: ready on DISPLAY=:{display}");
}

/// Opens the `XEvents` connection to `display` and inserts it in the loop
/// of `handle`; its `_NET_ACTIVE_WINDOW` requests go to
/// `State::x11_request_activation`. A failure is logged: X11 windows work,
/// their activation requests are not seen.
fn _start_events(handle: &LoopHandle<'static, LoopData>, state: &mut State, display: u32) {
    let events = match XEvents::connect(display) {
        Ok(events) => events,
        Err(e) => {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: no event connection ({e}): _NET_ACTIVE_WINDOW requests are not seen");
            return;
        }
    };
    state.xwayland.id_mask = events.conn.setup().resource_id_mask;
    let source = Generic::new(events, Interest::READ, Mode::Level);
    let inserted = handle.insert_source(source, |_, events: &mut NoIoDrop<XEvents>, data: &mut LoopData| {
        match events.drain() {
            Ok(requests) => {
                for (window, source) in requests {
                    data.state.x11_request_activation(window, source);
                }
                Ok(PostAction::Continue)
            }
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "xwayland: the event connection broke ({e}): _NET_ACTIVE_WINDOW requests are no longer seen");
                data.state.xwayland.events = None;
                Ok(PostAction::Remove)
            }
        }
    });
    match inserted {
        Ok(token) => state.xwayland.events = Some(token),
        Err(e) => opusdm_ipc::err_log!(LOG_TAG, "xwayland: event source refused ({}): _NET_ACTIVE_WINDOW requests are not seen", e.error),
    }
}

/// The `wl_surface` of `window` (the toplevel surface of an xdg window,
/// the associated surface of an X11 one; `None` before Xwayland associated it).
pub fn window_wl(window: &Window) -> Option<WlSurface> {
    window.wl_surface().map(|s| s.into_owned())
}

/// True when `window` is an override-redirect X11 window (a menu, a tooltip).
pub fn is_override_redirect(window: &Window) -> bool {
    window.x11_surface().is_some_and(|x| x.is_override_redirect())
}

/// True when `window` has the active state: xdg `Activated`, X11
/// `_NET_WM_STATE_FOCUSED`.
pub fn window_activated(window: &Window) -> bool {
    if let Some(x11) = window.x11_surface() { return x11.is_activated(); }
    window.toplevel().is_some_and(|t| t.with_pending_state(|s| s.states.contains(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Activated)))
}

/// `(app_id, title)` of the window `window` with the surface `wl`: the
/// xdg app id and title, or the X11 `WM_CLASS` class and title (empty when
/// unset; a poisoned xdg lock is logged).
pub fn window_names(window: &Window, wl: &WlSurface) -> (String, String) {
    if let Some(x11) = window.x11_surface() { return (x11.class(), x11.title()); }
    smithay::wayland::compositor::with_states(wl, |states| {
        let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>() else { return (String::new(), String::new()) };
        match data.lock() {
            Ok(attrs) => (attrs.app_id.clone().unwrap_or_default(), attrs.title.clone().unwrap_or_default()),
            Err(_) => {
                opusdm_ipc::err_log!(LOG_TAG, "toplevel {}: data lock poisoned, no title", wl.id());
                (String::new(), String::new())
            }
        }
    })
}

/// Sets (`hidden`) or clears `_NET_WM_STATE_HIDDEN` on the X11 window of
/// `window` (minimized or on another desktop: it stays mapped in X, since
/// an X unmap would destroy its surface); logged when X refuses it. Not an
/// X11 window: nothing.
pub fn set_x11_hidden(window: &Window, hidden: bool) {
    let Some(x11) = window.x11_surface() else { return };
    if let Err(e) = x11.set_suspended(hidden) {
        opusdm_ipc::err_log!(LOG_TAG, "xwayland: _NET_WM_STATE_HIDDEN {hidden} of {:#x}: {e}", x11.window_id());
    }
}

/// Configures the X11 window `x11` to `rect` (its client rectangle in the
/// space), logged when X refuses it.
pub fn configure_x11(x11: &X11Surface, rect: Rect) {
    let target: Rectangle<i32, Logical> = Rectangle::new((rect.x, rect.y).into(), (rect.w.max(1), rect.h.max(1)).into());
    if let Err(e) = x11.configure(target) {
        opusdm_ipc::err_log!(LOG_TAG, "xwayland: configure of X11 window {:#x} to {rect:?} failed: {e}", x11.window_id());
    }
}

/// The client size of a window of `size` that has a frame of `insets`
/// (`left + right`, `top + bottom`) inside `area`: at most the area minus
/// the frame, at least 1x1.
pub fn fit_size(size: (i32, i32), frame: (i32, i32), area: Rect) -> (i32, i32) {
    let max_w = area.w.saturating_sub(frame.0).max(1);
    let max_h = area.h.saturating_sub(frame.1).max(1);
    (size.0.clamp(1, max_w), size.1.clamp(1, max_h))
}

/// `frame` moved (and shrunk when it is bigger) so it lies inside `area`.
pub fn clamp_frame(frame: Rect, area: Rect) -> Rect {
    let w = frame.w.min(area.w).max(1);
    let h = frame.h.min(area.h).max(1);
    let max_x = area.x.saturating_add(area.w).saturating_sub(w);
    let max_y = area.y.saturating_add(area.h).saturating_sub(h);
    Rect { x: frame.x.clamp(area.x, max_x.max(area.x)), y: frame.y.clamp(area.y, max_y.max(area.y)), w, h }
}

/// The origin of a frame of `size` centred on the frame `parent`, kept
/// inside `area` (a transient window on its parent).
fn _centred_on(parent: Rect, size: (i32, i32), area: Rect) -> (i32, i32) {
    let x = parent.x.saturating_add(parent.w.saturating_sub(size.0) / 2);
    let y = parent.y.saturating_add(parent.h.saturating_sub(size.1) / 2);
    let inside = clamp_frame(Rect { x, y, w: size.0, h: size.1 }, area);
    (inside.x, inside.y)
}

/// The edges of an X11 `_NET_WM_MOVERESIZE` resize.
fn _edges_of(edge: ResizeEdge) -> Edges {
    let top = matches!(edge, ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight);
    let bottom = matches!(edge, ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight);
    let left = matches!(edge, ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft);
    let right = matches!(edge, ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight);
    Edges { top, bottom, left, right }
}

/// True when `a` and `b` are the same X11 window (by id: `X11Surface`'s
/// `PartialEq` is false once one of them is destroyed).
fn _same(a: &X11Surface, b: &X11Surface) -> bool {
    a.window_id() == b.window_id()
}

/// Commit of `surface`: an X11 window waiting for its first buffer enters
/// the space (`_map_pending`). True when `surface` belongs to an X11
/// window (pending or in the table): the xdg null-buffer unmap does not
/// apply to it (an X11 window is unmapped by X, `unmapped_window`).
pub fn handle_commit(state: &mut State, surface: &WlSurface) -> bool {
    if state.xwayland.wm.is_none() { return false; }
    if state.windows.get(surface).is_some_and(|i| i.window.is_x11()) { return true; }
    let pending = state.xwayland.pending.iter().any(|p| p.window.x11_surface().and_then(|x| x.wl_surface()).as_ref() == Some(surface));
    let shown_override = state.xwayland.overrides.iter().any(|w| window_wl(w).as_ref() == Some(surface));
    if pending {
        state._map_pending(surface);
    }
    pending || shown_override
}

impl State {
    /// A Wayland client set the `selection` offering `mime_types` (`None`:
    /// cleared it): the window manager takes (or gives up) the X selection,
    /// so X clients can read it. Nothing while XWayland is not running; an
    /// X failure is logged.
    pub fn x11_wayland_selection(&mut self, selection: SelectionTarget, mime_types: Option<Vec<String>>) {
        // No XWayland (`--no-xwayland`, or its death was already logged): nothing to tell.
        if self.xwayland.display.is_none() { return; }
        let Some(wm) = self.xwayland.wm.as_mut() else {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: Wayland {selection:?} not given to X: the window manager is not ready");
            return;
        };
        let set = mime_types.is_some();
        match wm.new_selection(selection, mime_types) {
            Ok(()) => opusdm_ipc::debug_log!(LOG_TAG, "xwayland: Wayland {selection:?} {} in X", if set { "owned" } else { "dropped" }),
            Err(e) => opusdm_ipc::err_log!(LOG_TAG, "xwayland: Wayland {selection:?} not given to X: {e}"),
        }
    }

    /// A Wayland client reads the X `selection` as `mime_type`: the window
    /// manager converts it from its X owner and writes it into `fd` (a
    /// Smithay transfer in the event loop). A failure is logged and `fd` is
    /// closed, so the Wayland side reads nothing.
    pub fn x11_send_selection(&mut self, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        let (Some(wm), Some(handle)) = (self.xwayland.wm.as_mut(), self.xwayland.handle.clone()) else {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: X {selection:?} as {mime_type} not read: XWayland is not running");
            return;
        };
        match wm.send_selection(selection, mime_type.clone(), fd, handle) {
            Ok(()) => opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X {selection:?} read as {mime_type} for Wayland"),
            Err(e) => opusdm_ipc::err_log!(LOG_TAG, "xwayland: X {selection:?} as {mime_type} not read: {e}"),
        }
    }

    /// Stops XWayland at the end of the run, while the clients are still
    /// connected: removes its event source (Smithay kills the Xwayland
    /// client, Xwayland exits, its lock and sockets go) and drops the focus
    /// connection. The `X11Wm` drops with the state. Nothing when XWayland
    /// was not started.
    pub fn stop_xwayland(&mut self) {
        let x = &mut self.xwayland;
        x.display = None;
        x.focus = None;
        if let (Some(handle), Some(events)) = (x.handle.as_ref(), x.events.take()) {
            handle.remove(events);
        }
        let (Some(handle), Some(token)) = (x.handle.take(), x.token.take()) else {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: exit: not running, nothing to stop");
            return;
        };
        handle.remove(token);
        x.client = None;
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: exit: Xwayland stopped");
    }

    /// The keyboard focus moved to `focused` (`SeatHandler::focus_changed`):
    /// an X11 window gets the X input focus (`XFocus::focus`); when the
    /// keyboard leaves the X11 windows the X focus goes to `None`.
    /// Failures are logged; a window whose focus failed is not recorded as
    /// focused, so the next focus change to it tries again.
    pub fn x11_focus_changed(&mut self, focused: Option<&WlSurface>) {
        let target = focused.and_then(|wl| self.windows.get(wl)).and_then(|i| i.window.x11_surface().cloned());
        let Some(focus) = self.xwayland.focus.as_ref() else { return };
        match target {
            Some(x11) => {
                if self.xwayland.focused == Some(x11.window_id()) { return; }
                match focus.focus(&x11) {
                    Ok(true) => opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X input focus on {:#x}", x11.window_id()),
                    Ok(false) => opusdm_ipc::debug_log!(LOG_TAG, "xwayland: {:#x} takes no input focus (input hint false, no WM_TAKE_FOCUS)", x11.window_id()),
                    Err(e) => {
                        opusdm_ipc::err_log!(LOG_TAG, "xwayland: focus of {:#x}: {e}", x11.window_id());
                        return;
                    }
                }
                self.xwayland.focused = Some(x11.window_id());
            }
            None => {
                if self.xwayland.focused.take().is_none() { return; }
                match focus.unfocus() {
                    Ok(()) => opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X input focus cleared"),
                    Err(e) => opusdm_ipc::err_log!(LOG_TAG, "xwayland: clearing the X focus: {e}"),
                }
            }
        }
    }

    /// Raises the X11 window `window` in the X stacking order (Smithay's
    /// `X11Wm::raise_window`) and keeps the override-redirect windows on top
    /// of the space. Not an X11 window: nothing.
    pub fn x11_raise(&mut self, window: &Window) {
        let Some(x11) = window.x11_surface() else { return };
        match self.xwayland.wm.as_mut() {
            Some(wm) => {
                if let Err(e) = wm.raise_window(x11) {
                    opusdm_ipc::err_log!(LOG_TAG, "xwayland: raise of {:#x}: {e}", x11.window_id());
                }
            }
            None => opusdm_ipc::err_log!(LOG_TAG, "xwayland: raise of {:#x}: no window manager", x11.window_id()),
        }
    }

    /// Raises every shown override-redirect window to the top of the space
    /// (in its own order), so menus and tooltips stay above the toplevels.
    pub fn raise_override_redirect(&mut self) {
        for window in self.xwayland.overrides.clone() {
            self.space.raise_element(&window, false);
        }
    }

    /// Configures every shown X11 toplevel whose X position differs from
    /// its place in the space (moved by `move_window`: a grab, a snap, a
    /// desktop switch), so X agrees with what is drawn. Run by `refresh`.
    pub fn x11_sync_geometry(&self) {
        for window in self.space.elements() {
            let Some(x11) = window.x11_surface() else { continue };
            if x11.is_override_redirect() { continue; }
            let Some(loc) = self.space.element_location(window) else { continue };
            let geo = x11.geometry();
            if geo.loc == loc { continue; }
            configure_x11(x11, Rect { x: loc.x, y: loc.y, w: geo.size.w, h: geo.size.h });
        }
    }

    /// Asks the X11 window `window` to close: `WM_DELETE_WINDOW` when it
    /// lists it, else its client is killed (`KillClient`). An error when
    /// XWayland is gone or X refuses.
    pub fn x11_close(&self, window: &Window) -> Result<(), String> {
        let x11 = window.x11_surface().ok_or("close: not an X11 window")?;
        let focus = self.xwayland.focus.as_ref().ok_or("close: XWayland is not running")?;
        let id = x11.window_id();
        if focus.protocols(id)?.contains(&focus.wm_delete_window) {
            x11.close().map_err(|e| format!("close: WM_DELETE_WINDOW to {id:#x}: {e}"))?;
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: WM_DELETE_WINDOW sent to {id:#x}");
            return Ok(());
        }
        focus.kill(id)?;
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: {id:#x} has no WM_DELETE_WINDOW, its client was killed");
        Ok(())
    }

    /// `refill_window` for the X11 window with the surface `wl`: it is
    /// configured to the client rectangle of `area` (`client_rect_in`) and
    /// moved there when it is shown (a hidden one shows there); `what`
    /// names the fill (or snap, rehome) state in the logs.
    pub fn x11_refill(&mut self, wl: &WlSurface, area: Rect, what: &str) {
        let target = self.client_rect_in(wl, area);
        let Some(info) = self.windows.get_mut(wl) else {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: {what} refill of {}: not in the window table", wl.id());
            return;
        };
        let window = info.window.clone();
        let Some(x11) = window.x11_surface() else {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: {what} refill of {}: not an X11 window", wl.id());
            return;
        };
        configure_x11(x11, target);
        if self.space.element_location(&window).is_some() {
            self.move_window(&window, (target.x, target.y));
        } else {
            info.last_position = Some((target.x, target.y));
        }
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: {what} X11 window {:#x} refilled to {target:?}", x11.window_id());
    }

    /// Puts the X11 window with the surface `wl` in (`on`) or out of the
    /// `fill` state, as `fill_window` / `unfill_window` do for xdg: the
    /// first fill stores the geometry to restore; it is configured to the
    /// client rectangle of its fill area (fullscreen wins over maximized)
    /// or, out of both, back to the stored geometry (none stored: it keeps
    /// its size and place); `_NET_WM_STATE` follows. Unknown or not X11:
    /// logged.
    pub fn x11_set_fill(&mut self, wl: &WlSurface, fill: X11Fill, on: bool) {
        let Some(info) = self.windows.get(wl) else {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: {fill:?} {on} of {}: not in the window table", wl.id());
            return;
        };
        let window = info.window.clone();
        let Some(x11) = window.x11_surface().cloned() else {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: {fill:?} {on} of {}: not an X11 window", wl.id());
            return;
        };
        let size = window.geometry().size;
        let loc = self.space.element_location(&window).map(|p| (p.x, p.y)).or(info.last_position);
        let normal = loc.map(|(x, y)| Rect { x, y, w: size.w, h: size.h });
        let Some(info) = self.windows.get_mut(wl) else { return };
        if on && !info.maximized && !info.fullscreen && info.snapped.is_none() {
            info.restore = normal;
        }
        match fill {
            X11Fill::Maximized => info.maximized = on,
            X11Fill::Fullscreen => info.fullscreen = on,
        }
        let (maximized, fullscreen) = (info.maximized, info.fullscreen);
        if !maximized && !fullscreen {
            info.snapped = None;
        }
        let target = if fullscreen {
            Some(self.client_rect_in(wl, self.output_rect(&self.output_of_window(wl))))
        } else if maximized {
            Some(self.client_rect_in(wl, self.usable_area_for(wl)))
        } else {
            self.windows.get_mut(wl).and_then(|i| i.restore.take())
        };
        if let Err(e) = x11.set_maximized(maximized) {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: _NET_WM_STATE maximized of {:#x}: {e}", x11.window_id());
        }
        if let Err(e) = x11.set_fullscreen(fullscreen) {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: _NET_WM_STATE fullscreen of {:#x}: {e}", x11.window_id());
        }
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: {:#x} {fill:?} {on}, to {target:?}", x11.window_id());
        if let Some(r) = target {
            configure_x11(&x11, r);
            if self.space.element_location(&window).is_some() {
                self.move_window(&window, (r.x, r.y));
            } else if let Some(info) = self.windows.get_mut(wl) {
                info.last_position = Some((r.x, r.y));
            }
        }
        self.foreign_toplevels_sync();
        self.notify_watchers();
    }

    /// The `wl_surface` key of the X11 window whose X id is `window` in the
    /// window table.
    pub fn x11_key_of_id(&self, window: u32) -> Option<WlSurface> {
        self.windows.iter().find(|(_, i)| i.window.x11_surface().is_some_and(|x| x.window_id() == window)).map(|(wl, _)| wl.clone())
    }

    /// True when the X11 window `window` waits for its first buffer (mapped
    /// in X, not in the table yet).
    pub fn x11_is_pending(&self, window: u32) -> bool {
        self.xwayland.pending.iter().any(|p| p.window.x11_surface().is_some_and(|x| x.window_id() == window))
    }

    /// The X ids of the X11 windows that hold the keyboard or the pointer
    /// focus right now (a toplevel of the table, or a shown
    /// override-redirect window under the pointer).
    pub fn x11_input_holders(&self) -> Vec<u32> {
        let keyboard = self.seat.get_keyboard().and_then(|k| k.current_focus());
        let pointer = self.seat.get_pointer().and_then(|p| p.current_focus());
        let x11_of = |surface: &WlSurface| -> Option<u32> {
            if let Some(info) = self.windows.get(surface) {
                return info.window.x11_surface().map(X11Surface::window_id);
            }
            let shown = self.xwayland.overrides.iter().find(|w| window_wl(w).as_ref() == Some(surface))?;
            shown.x11_surface().map(X11Surface::window_id)
        };
        [keyboard, pointer].iter().flatten().filter_map(x11_of).collect()
    }

    /// The resource id mask of the X server (0 before XWayland is ready).
    pub fn x11_id_mask(&self) -> u32 {
        self.xwayland.id_mask
    }

    /// The frame rectangle of the X11 window whose X id is `window` when it
    /// is in the table and shown (`None` otherwise).
    fn _x11_shown_frame(&self, window: u32) -> Option<Rect> {
        let wl = self.x11_key_of_id(window)?;
        let info = self.windows.get(&wl)?;
        let loc = self.space.element_location(&info.window)?;
        let size = info.window.geometry().size;
        Some(self.frame_rect_of(&wl, Rect { x: loc.x, y: loc.y, w: size.w, h: size.h }))
    }

    /// Raises the X11 windows transient for `parent` (and theirs) above it,
    /// in the stack, the space (when shown) and the X stacking order, so a
    /// dialog stays above its parent when the parent is raised. Not an X11
    /// window, or none transient for it: nothing.
    pub fn x11_raise_transients(&mut self, parent: &Window) {
        let Some(x11) = parent.x11_surface() else { return };
        let mut parents = vec![x11.window_id()];
        let mut raised: Vec<u32> = Vec::new();
        while let Some(p) = parents.pop() {
            let children: Vec<Window> = self
                .windows
                .values()
                .filter(|i| i.window.x11_surface().is_some_and(|x| x.is_transient_for() == Some(p) && !raised.contains(&x.window_id())))
                .map(|i| i.window.clone())
                .collect();
            for child in children {
                let Some(id) = child.x11_surface().map(X11Surface::window_id) else { continue };
                raised.push(id);
                parents.push(id);
                self.raise_in_stack(&child);
                if self.space.element_location(&child).is_some() {
                    self.space.raise_element(&child, false);
                }
                self.x11_raise(&child);
                opusdm_ipc::debug_log!(LOG_TAG, "xwayland: transient {id:#x} kept above {p:#x}");
            }
        }
    }

    /// The `wl_surface` key of the X11 window `x11` in the window table.
    fn _x11_key(&self, x11: &X11Surface) -> Option<WlSurface> {
        self.windows.iter().find(|(_, i)| i.window.x11_surface().is_some_and(|x| _same(x, x11))).map(|(wl, _)| wl.clone())
    }

    /// Maps the pending X11 window whose surface is `surface` once it has a
    /// buffer: an override-redirect one goes in the space where it asks,
    /// on top; a toplevel enters the table (new id, current desktop, its
    /// pid), the stack and the space at its place and takes the keyboard.
    fn _map_pending(&mut self, surface: &WlSurface) {
        let Some(index) = self.xwayland.pending.iter().position(|p| p.window.x11_surface().and_then(|x| x.wl_surface()).as_ref() == Some(surface)) else { return };
        let Some(window) = self.xwayland.pending.get(index).map(|p| p.window.clone()) else { return };
        if !has_buffer(&window) { return; }
        let pending = self.xwayland.pending.remove(index);
        let Some(x11) = window.x11_surface().cloned() else {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: pending window of {} is not X11, dropped", surface.id());
            return;
        };
        let geo = x11.geometry();
        if x11.is_override_redirect() {
            self.space.map_element(window.clone(), geo.loc, false);
            self.xwayland.overrides.push(window);
            self.raise_override_redirect();
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: override-redirect window {:#x} shown at {},{}", x11.window_id(), geo.loc.x, geo.loc.y);
            return;
        }
        let id = self.new_window_id();
        let mut info = WindowInfo::new(id, window.clone(), self.desktops.current());
        info.decorated = pending.decorated;
        info.pid = x11.pid().or_else(|| match x11.get_client_pid() {
            Ok(0) => None,
            Ok(pid) => Some(pid),
            Err(e) => {
                opusdm_ipc::err_log!(LOG_TAG, "xwayland: pid of {:#x}: {e}, shown as unknown", x11.window_id());
                None
            }
        });
        self.windows.insert(surface.clone(), info);
        self.stack.push(id);
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X11 window {:#x} '{}' is window {} at {},{} {}x{}", x11.window_id(), x11.title(), id.0, geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
        self.leave_show_desktop("a window was mapped");
        self.space.map_element(window.clone(), geo.loc, true);
        self.focus_window(Some(window));
        self.foreign_list_sync();
        self.foreign_toplevels_sync();
        self.notify_watchers();
    }

    /// Takes the X11 window `x11` out of everything (pending, the shown
    /// override-redirect windows, the table, the stack, the space): it was
    /// unmapped or destroyed in X (`why`). The keyboard goes to the
    /// topmost window when it had it.
    fn _x11_forget(&mut self, x11: &X11Surface, why: &str) {
        self.xwayland.pending.retain(|p| !p.window.x11_surface().is_some_and(|x| _same(x, x11)));
        let overrides: Vec<Window> = self.xwayland.overrides.iter().filter(|w| w.x11_surface().is_some_and(|x| _same(x, x11))).cloned().collect();
        self.xwayland.overrides.retain(|w| !overrides.contains(w));
        for window in &overrides {
            self.space.unmap_elem(window);
        }
        if self.xwayland.focused == Some(x11.window_id()) {
            self.xwayland.focused = None;
        }
        let Some(wl) = self._x11_key(x11) else {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X11 window {:#x} {why} (not in the window table)", x11.window_id());
            return;
        };
        let Some(info) = self.windows.remove(&wl) else { return };
        self.stack.retain(|id| *id != info.id);
        self.forget_active_window(info.id);
        if self.menu.as_ref().is_some_and(|m| m.window == info.id) {
            self.close_window_menu("its window was unmapped");
        }
        self.space.unmap_elem(&info.window);
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X11 window {:#x} (window {}) {why}, {} left", x11.window_id(), info.id.0, self.windows.len());
        if self.focus_is_gone_or(&wl) {
            self.focus_topmost();
        }
        self.foreign_list_sync();
        self.foreign_toplevels_sync();
        self.notify_watchers();
    }

    /// The pointer grab a client `_NET_WM_MOVERESIZE` (`what`) of `x11`
    /// refers to: a button held with the press on its surface. `None`,
    /// logged, otherwise.
    fn _x11_grab_start(&self, x11: &X11Surface, what: &str) -> Option<GrabStartData<State>> {
        let id = x11.window_id();
        let Some(pointer) = self.seat.get_pointer() else {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: {what} of {id:#x} refused: the seat has no pointer");
            return None;
        };
        let Some(start) = pointer.grab_start_data() else {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: {what} of {id:#x} refused: no button is held");
            return None;
        };
        let on_window = start.focus.as_ref().is_some_and(|(f, _)| Some(f) == x11.wl_surface().as_ref());
        if !on_window {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: {what} of {id:#x} refused: the held button was not pressed on it");
            return None;
        }
        Some(start)
    }
}

impl XWaylandShellHandler for State {
    /// The xwayland-shell state.
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    /// Xwayland associated `surface` with an X11 window: a pending window
    /// that already has a buffer is mapped now (else on its first buffer).
    fn surface_associated(&mut self, _xwm: XwmId, surface: WlSurface, window: X11Surface) {
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X11 window {:#x} has surface {}", window.window_id(), surface.id());
        self._map_pending(&surface);
    }
}

delegate_xwayland_shell!(State);

impl XwmHandler for State {
    /// The window manager. It is set at `Ready`, before any X11 event or
    /// Xwayland surface can name it, and kept until the state drops (see
    /// the module comment), so the missing branch cannot run. The trait
    /// gives no way to answer "gone": this is the one documented panic of
    /// the compositor (anvil unwraps here too).
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        match self.xwayland.wm.as_mut() {
            Some(wm) => wm,
            None => {
                opusdm_ipc::err_log!(LOG_TAG, "xwayland: Smithay asked for the window manager before it started");
                panic!("xwayland: no X11 window manager (it is set at Ready and kept until the state drops)");
            }
        }
    }

    /// A new X11 window (not mapped yet): traced.
    fn new_window(&mut self, _xwm: XwmId, window: X11Surface) {
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: new X11 window {:#x}", window.window_id());
    }

    /// A new override-redirect X11 window (not mapped yet): traced.
    fn new_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: new override-redirect X11 window {:#x}", window.window_id());
    }

    /// An X11 toplevel asks to be mapped: it keeps the size it asked for
    /// (inside the usable area of the output under the pointer, minus its
    /// frame), takes the next cascade position (of its frame), is mapped
    /// and configured in X and waits for its first buffer (`_map_pending`).
    /// It gets the server side frame unless `_MOTIF_WM_HINTS` asks for none.
    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let id = window.window_id();
        let decorated = !window.is_decorated();
        let frame_insets = insets(decorated, false, &self.decor_theme);
        let frame = (frame_insets.left.saturating_add(frame_insets.right), frame_insets.top.saturating_add(frame_insets.bottom));
        let parent = window.is_transient_for().and_then(|p| self._x11_shown_frame(p));
        let usable = match parent {
            Some(p) => self.usable_area_of(&self.output_at((p.x.saturating_add(p.w / 2), p.y.saturating_add(p.h / 2)).into())),
            None => self.usable_area_of(&self.pointer_output()),
        };
        let geo = window.geometry();
        let (w, h) = fit_size((geo.size.w, geo.size.h), frame, usable);
        let outer = frame_rect(Rect { x: 0, y: 0, w, h }, frame_insets);
        let (fx, fy) = match parent {
            Some(p) => _centred_on(p, (outer.w, outer.h), usable),
            None => {
                let at = cascade_position(usable, (outer.w, outer.h), self.cascade_index);
                self.cascade_index = self.cascade_index.wrapping_add(1);
                at
            }
        };
        let client = client_rect(Rect { x: fx, y: fy, w: outer.w, h: outer.h }, frame_insets);
        if let Err(e) = window.set_mapped(true) {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: map of X11 window {id:#x} refused by X: {e}");
            return;
        }
        configure_x11(&window, client);
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X11 window {id:#x} '{}' mapped in X at {client:?}, decorated {decorated}", window.title());
        self.xwayland.pending.retain(|p| !p.window.x11_surface().is_some_and(|x| _same(x, &window)));
        self.xwayland.pending.push(Pending { window: Window::new_x11_window(window.clone()), decorated });
        if let Some(wl) = window.wl_surface() {
            self._map_pending(&wl);
        }
    }

    /// An override-redirect X11 window was mapped in X: it waits for its
    /// first buffer (`_map_pending`), then shows where it asked.
    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: override-redirect X11 window {:#x} mapped in X", window.window_id());
        self.xwayland.pending.retain(|p| !p.window.x11_surface().is_some_and(|x| _same(x, &window)));
        self.xwayland.pending.push(Pending { window: Window::new_x11_window(window.clone()), decorated: false });
        if let Some(wl) = window.wl_surface() {
            self._map_pending(&wl);
        }
    }

    /// An X11 window was unmapped in X: a toplevel is withdrawn (`WM_STATE`,
    /// `set_mapped(false)`) and the window leaves the table and the space.
    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if !window.is_override_redirect() {
            if let Err(e) = window.set_mapped(false) {
                opusdm_ipc::err_log!(LOG_TAG, "xwayland: withdraw of X11 window {:#x}: {e}", window.window_id());
            }
        }
        self._x11_forget(&window, "unmapped");
    }

    /// An X11 window was destroyed: it leaves the table and the space.
    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self._x11_forget(&window, "destroyed");
    }

    /// An X11 toplevel asks for another position or size. Not shown yet
    /// (unmapped, or waiting for its first buffer): granted as asked. Shown
    /// or hidden by the window manager: granted, its frame kept inside its
    /// output; refused while it is maximized or fullscreen (Smithay sends
    /// the synthetic configure of the current geometry). A restack request
    /// is ignored (traced).
    fn configure_request(&mut self, _xwm: XwmId, window: X11Surface, x: Option<i32>, y: Option<i32>, w: Option<u32>, h: Option<u32>, reorder: Option<Reorder>) {
        if let Some(reorder) = reorder {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: restack {reorder:?} of {:#x} ignored", window.window_id());
        }
        let geo = window.geometry();
        let width = w.and_then(|v| i32::try_from(v).ok()).unwrap_or(geo.size.w);
        let height = h.and_then(|v| i32::try_from(v).ok()).unwrap_or(geo.size.h);
        let Some(wl) = self._x11_key(&window) else {
            let asked = Rect { x: x.unwrap_or(geo.loc.x), y: y.unwrap_or(geo.loc.y), w: width, h: height };
            configure_x11(&window, asked);
            return;
        };
        let Some(info) = self.windows.get(&wl) else { return };
        if info.maximized || info.fullscreen {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: configure request of {:#x} refused: maximized or fullscreen", window.window_id());
            return;
        }
        let shown = self.space.element_location(&info.window);
        let (cx, cy) = shown.map(|p| (p.x, p.y)).or(info.last_position).unwrap_or((geo.loc.x, geo.loc.y));
        let asked = Rect { x: x.unwrap_or(cx), y: y.unwrap_or(cy), w: width, h: height };
        let frame_insets = self.insets_of(&wl);
        let frame = frame_rect(asked, frame_insets);
        let centre = (frame.x.saturating_add(frame.w / 2), frame.y.saturating_add(frame.h / 2));
        let area = self.output_rect(&self.output_at(centre.into()));
        let target = client_rect(clamp_frame(frame, area), frame_insets);
        configure_x11(&window, target);
        let window_elem = info.window.clone();
        if shown.is_some() {
            self.move_window(&window_elem, (target.x, target.y));
        } else if let Some(info) = self.windows.get_mut(&wl) {
            info.last_position = Some((target.x, target.y));
        }
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: configure request of {:#x}: {asked:?} granted as {target:?}", window.window_id());
        self.notify_watchers();
    }

    /// An X11 window was reconfigured: a shown override-redirect window
    /// follows its new position (and stays on top).
    fn configure_notify(&mut self, _xwm: XwmId, window: X11Surface, geometry: Rectangle<i32, Logical>, _above: Option<u32>) {
        if !window.is_override_redirect() { return; }
        let Some(elem) = self.xwayland.overrides.iter().find(|w| w.x11_surface().is_some_and(|x| _same(x, &window))).cloned() else { return };
        if self.space.element_location(&elem) == Some(geometry.loc) { return; }
        self.space.map_element(elem, geometry.loc, false);
        self.raise_override_redirect();
    }

    /// A property changed: a new title or class goes to the
    /// foreign-toplevel handles and the IPC watchers; a new `_NET_WM_PID`
    /// becomes the window's pid; new `_MOTIF_WM_HINTS` add or remove the
    /// frame (`x11_set_decorated`; a window still waiting for its buffer
    /// keeps the new choice for when it shows).
    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if property == WmWindowProperty::MotifHints {
            let decorated = !window.is_decorated();
            for p in self.xwayland.pending.iter_mut().filter(|p| p.window.x11_surface().is_some_and(|x| _same(x, &window))) {
                p.decorated = decorated;
            }
            if let Some(wl) = self._x11_key(&window) {
                self.x11_set_decorated(&wl, decorated);
            }
            return;
        }
        if property == WmWindowProperty::Pid {
            let Some(info) = self._x11_key(&window).and_then(|wl| self.windows.get_mut(&wl)) else { return };
            if let Some(pid) = window.pid() {
                info.pid = Some(pid);
                self.notify_watchers();
            }
            return;
        }
        if !matches!(property, WmWindowProperty::Title | WmWindowProperty::Class) { return; }
        let Some(id) = self._x11_key(&window).and_then(|wl| self.windows.get(&wl).map(|i| i.id)) else { return };
        self.foreign_list_sync();
        self.foreign_toplevel_update(id);
        self.notify_watchers();
    }

    /// Maximize asked by the client (`_NET_WM_STATE`).
    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self._x11_fill_request(&window, X11Fill::Maximized, true);
    }

    /// Unmaximize asked by the client.
    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self._x11_fill_request(&window, X11Fill::Maximized, false);
    }

    /// Fullscreen asked by the client.
    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self._x11_fill_request(&window, X11Fill::Fullscreen, true);
    }

    /// Unfullscreen asked by the client.
    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self._x11_fill_request(&window, X11Fill::Fullscreen, false);
    }

    /// Minimize asked by the client (`WM_CHANGE_STATE` iconic).
    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let Some(id) = self._x11_key(&window).and_then(|wl| self.windows.get(&wl).map(|i| i.id)) else {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: minimize of {:#x} ignored: not shown yet", window.window_id());
            return;
        };
        if let Err(e) = self.set_minimized(id, true) {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: minimize of {:#x}: {e}", window.window_id());
        }
    }

    /// Unminimize asked by the client: the window is activated.
    fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let Some(id) = self._x11_key(&window).and_then(|wl| self.windows.get(&wl).map(|i| i.id)) else {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: unminimize of {:#x} ignored: not shown yet", window.window_id());
            return;
        };
        if let Err(e) = self.activate_window(id) {
            opusdm_ipc::err_log!(LOG_TAG, "xwayland: unminimize of {:#x}: {e}", window.window_id());
        }
    }

    /// Interactive resize asked by the client (`_NET_WM_MOVERESIZE`) while
    /// a button pressed on it is held: a `ResizeGrab` on `edge`.
    fn resize_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32, edge: ResizeEdge) {
        let Some(start) = self._x11_grab_start(&window, "resize") else { return };
        let Some(elem) = self._x11_key(&window).and_then(|wl| self.windows.get(&wl).map(|i| i.window.clone())) else {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: resize of {:#x} refused: not shown", window.window_id());
            return;
        };
        self.start_resize_grab(elem, _edges_of(edge), start, SERIAL_COUNTER.next_serial());
    }

    /// Interactive move asked by the client while a button pressed on it is
    /// held: a `MoveGrab`.
    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        let Some(start) = self._x11_grab_start(&window, "move") else { return };
        let Some(elem) = self._x11_key(&window).and_then(|wl| self.windows.get(&wl).map(|i| i.window.clone())) else {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: move of {:#x} refused: not shown", window.window_id());
            return;
        };
        self.start_move_grab(elem, start, SERIAL_COUNTER.next_serial());
    }

    /// An X client asks for the `selection` the window manager owns (a
    /// Wayland client's): allowed only while an X11 window has the
    /// keyboard, as a Wayland client only gets the selection while it has
    /// it. A refusal is a debug line.
    fn allow_selection_access(&mut self, _xwm: XwmId, selection: SelectionTarget) -> bool {
        let focus = self.seat.get_keyboard().and_then(|k| k.current_focus());
        let allowed = focus.as_ref().and_then(|f| self.windows.get(f)).is_some_and(|i| i.window.is_x11());
        if !allowed {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: {selection:?} read by an X client refused: no X11 window has the keyboard");
        }
        allowed
    }

    /// An X client reads the Wayland `selection` as `mime_type`: the
    /// Wayland source writes it into `fd` (Smithay hands it to X). A
    /// failure (no selection, a mime type it does not offer) is logged and
    /// `fd` is closed, so the X side reads nothing.
    fn send_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        let result = match selection {
            SelectionTarget::Clipboard => request_data_device_client_selection(&self.seat, mime_type.clone(), fd).map_err(|e| e.to_string()),
            SelectionTarget::Primary => request_primary_client_selection(&self.seat, mime_type.clone(), fd).map_err(|e| e.to_string()),
        };
        match result {
            Ok(()) => opusdm_ipc::debug_log!(LOG_TAG, "xwayland: Wayland {selection:?} sent to X as {mime_type}"),
            Err(e) => opusdm_ipc::err_log!(LOG_TAG, "xwayland: Wayland {selection:?} as {mime_type} not sent to X: {e}"),
        }
    }

    /// An X client owns `selection` now, offering `mime_types`: it becomes
    /// the compositor's Wayland selection, so the focused Wayland client
    /// gets an offer.
    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X {selection:?} set, offered to Wayland as {mime_types:?}");
        match selection {
            SelectionTarget::Clipboard => set_data_device_selection(&self.display_handle, &self.seat, mime_types, ()),
            SelectionTarget::Primary => set_primary_selection(&self.display_handle, &self.seat, mime_types, ()),
        }
    }

    /// The X client that owned `selection` dropped it: the compositor's
    /// Wayland selection (the X one) is cleared; a selection a Wayland
    /// client set since is left alone.
    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        let ours = match selection {
            SelectionTarget::Clipboard => current_data_device_selection_userdata(&self.seat).is_some(),
            SelectionTarget::Primary => current_primary_selection_userdata(&self.seat).is_some(),
        };
        if !ours {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X {selection:?} cleared, the Wayland one is a client's: kept");
            return;
        }
        match selection {
            SelectionTarget::Clipboard => clear_data_device_selection(&self.display_handle, &self.seat),
            SelectionTarget::Primary => clear_primary_selection(&self.display_handle, &self.seat),
        }
        opusdm_ipc::debug_log!(LOG_TAG, "xwayland: X {selection:?} cleared, Wayland selection cleared");
    }

    /// The window manager lost Xwayland: logged; every X11 window leaves,
    /// the focus connection goes, `DISPLAY` is no longer exported (see the
    /// module comment: X11 is not restarted).
    fn disconnected(&mut self, _xwm: XwmId) {
        opusdm_ipc::err_log!(LOG_TAG, "xwayland: the connection to Xwayland is lost: X11 windows removed, DISPLAY no longer exported");
        self.xwayland.display = None;
        self.xwayland.focus = None;
        self.xwayland.focused = None;
        if let (Some(handle), Some(events)) = (self.xwayland.handle.as_ref(), self.xwayland.events.take()) {
            handle.remove(events);
        }
        self.xwayland.pending.clear();
        for window in std::mem::take(&mut self.xwayland.overrides) {
            self.space.unmap_elem(&window);
        }
        let gone: Vec<X11Surface> = self.windows.values().filter_map(|i| i.window.x11_surface().cloned()).collect();
        for x11 in gone {
            self._x11_forget(&x11, "gone with Xwayland");
        }
    }
}

impl State {
    /// A fill request of the client of `x11` (`_NET_WM_STATE`): applied when
    /// it is in the table, traced otherwise.
    fn _x11_fill_request(&mut self, x11: &X11Surface, fill: X11Fill, on: bool) {
        let Some(wl) = self._x11_key(x11) else {
            opusdm_ipc::debug_log!(LOG_TAG, "xwayland: {fill:?} {on} of {:#x} ignored: not shown yet", x11.window_id());
            return;
        };
        self.x11_set_fill(&wl, fill, on);
    }
}

/// `X11Wm::start_wm` runs its X11 event source with the loop data: the
/// handler calls go to the state.
impl XwmHandler for LoopData {
    /// See `State::xwm_state`.
    fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm {
        self.state.xwm_state(xwm)
    }

    /// See `State::new_window`.
    fn new_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.new_window(xwm, window);
    }

    /// See `State::new_override_redirect_window`.
    fn new_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.new_override_redirect_window(xwm, window);
    }

    /// See `State::map_window_request`.
    fn map_window_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.map_window_request(xwm, window);
    }

    /// See `State::mapped_override_redirect_window`.
    fn mapped_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.mapped_override_redirect_window(xwm, window);
    }

    /// See `State::unmapped_window`.
    fn unmapped_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.unmapped_window(xwm, window);
    }

    /// See `State::destroyed_window`.
    fn destroyed_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.destroyed_window(xwm, window);
    }

    /// See `State::configure_request`.
    fn configure_request(&mut self, xwm: XwmId, window: X11Surface, x: Option<i32>, y: Option<i32>, w: Option<u32>, h: Option<u32>, reorder: Option<Reorder>) {
        self.state.configure_request(xwm, window, x, y, w, h, reorder);
    }

    /// See `State::configure_notify`.
    fn configure_notify(&mut self, xwm: XwmId, window: X11Surface, geometry: Rectangle<i32, Logical>, above: Option<u32>) {
        self.state.configure_notify(xwm, window, geometry, above);
    }

    /// See `State::property_notify`.
    fn property_notify(&mut self, xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        self.state.property_notify(xwm, window, property);
    }

    /// See `State::maximize_request`.
    fn maximize_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.maximize_request(xwm, window);
    }

    /// See `State::unmaximize_request`.
    fn unmaximize_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.unmaximize_request(xwm, window);
    }

    /// See `State::fullscreen_request`.
    fn fullscreen_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.fullscreen_request(xwm, window);
    }

    /// See `State::unfullscreen_request`.
    fn unfullscreen_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.unfullscreen_request(xwm, window);
    }

    /// See `State::minimize_request`.
    fn minimize_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.minimize_request(xwm, window);
    }

    /// See `State::unminimize_request`.
    fn unminimize_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.state.unminimize_request(xwm, window);
    }

    /// See `State::resize_request`.
    fn resize_request(&mut self, xwm: XwmId, window: X11Surface, button: u32, resize_edge: ResizeEdge) {
        self.state.resize_request(xwm, window, button, resize_edge);
    }

    /// See `State::move_request`.
    fn move_request(&mut self, xwm: XwmId, window: X11Surface, button: u32) {
        self.state.move_request(xwm, window, button);
    }

    /// See `State::allow_selection_access`.
    fn allow_selection_access(&mut self, xwm: XwmId, selection: SelectionTarget) -> bool {
        self.state.allow_selection_access(xwm, selection)
    }

    /// See `State::send_selection`.
    fn send_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        XwmHandler::send_selection(&mut self.state, xwm, selection, mime_type, fd);
    }

    /// See `State::new_selection`.
    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        XwmHandler::new_selection(&mut self.state, xwm, selection, mime_types);
    }

    /// See `State::cleared_selection`.
    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        self.state.cleared_selection(xwm, selection);
    }

    /// See `State::disconnected`.
    fn disconnected(&mut self, xwm: XwmId) {
        self.state.disconnected(xwm);
    }
}

/// `X11Wm::start_wm` asks the loop data for the xwayland-shell handler too.
impl XWaylandShellHandler for LoopData {
    /// See `State::xwayland_shell_state`.
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.state.xwayland_shell_state
    }

    /// See `State::surface_associated`.
    fn surface_associated(&mut self, xwm: XwmId, surface: WlSurface, window: X11Surface) {
        self.state.surface_associated(xwm, surface, window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { x: 0, y: 40, w: 1920, h: 1040 };

    #[test]
    fn a_window_that_fits_keeps_its_size_and_a_big_one_is_cut_to_the_area() {
        assert_eq!(fit_size((400, 300), (2, 26), AREA), (400, 300));
        assert_eq!(fit_size((3000, 2000), (2, 26), AREA), (1918, 1014));
        assert_eq!(fit_size((0, -5), (2, 26), AREA), (1, 1));
    }

    #[test]
    fn a_frame_is_kept_inside_the_area() {
        let inside = Rect { x: 100, y: 100, w: 400, h: 300 };
        assert_eq!(clamp_frame(inside, AREA), inside);
        assert_eq!(clamp_frame(Rect { x: -50, y: 0, w: 400, h: 300 }, AREA), Rect { x: 0, y: 40, w: 400, h: 300 });
        assert_eq!(clamp_frame(Rect { x: 1800, y: 1000, w: 400, h: 300 }, AREA), Rect { x: 1520, y: 780, w: 400, h: 300 });
        assert_eq!(clamp_frame(Rect { x: 10, y: 10, w: 4000, h: 3000 }, AREA), Rect { x: 0, y: 40, w: 1920, h: 1040 });
    }

    #[test]
    fn a_display_is_free_only_when_neither_its_lock_nor_its_socket_is_there() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".X11-unix")).unwrap();
        assert!(!_display_taken_in(root.path(), 3));
        std::fs::write(root.path().join(".X3-lock"), "").unwrap();
        assert!(_display_taken_in(root.path(), 3));
        std::fs::write(root.path().join(".X11-unix").join("X4"), "").unwrap();
        assert!(_display_taken_in(root.path(), 4));
        std::os::unix::fs::symlink(root.path().join("nowhere"), root.path().join(".X11-unix").join("X5")).unwrap();
        assert!(_display_taken_in(root.path(), 5), "a dangling symlink counts as taken");
        std::os::unix::fs::symlink(root.path().join("nowhere"), root.path().join(".X6-lock")).unwrap();
        assert!(_display_taken_in(root.path(), 6));
    }

    #[test]
    fn a_size_is_kept_inside_the_x11_size_hints() {
        assert_eq!(x11_size_in_hints((500, 400), None, None), (500, 400));
        assert_eq!(x11_size_in_hints((100, 50), Some((200, 120)), None), (200, 120));
        assert_eq!(x11_size_in_hints((900, 900), None, Some((640, 480))), (640, 480));
        assert_eq!(x11_size_in_hints((900, 10), Some((0, 20)), Some((0, 0))), (900, 20), "zero bounds are no bounds");
    }

    #[test]
    fn a_transient_is_centred_on_its_parent_inside_the_area() {
        let parent = Rect { x: 100, y: 100, w: 800, h: 600 };
        assert_eq!(_centred_on(parent, (200, 100), AREA), (400, 350));
        assert_eq!(_centred_on(Rect { x: -300, y: 40, w: 400, h: 300 }, (300, 200), AREA), (0, 90), "kept inside the area");
        assert_eq!(_centred_on(parent, (1000, 800), AREA), (0, 40), "bigger than its parent");
    }

    #[test]
    fn x11_resize_edges_map_to_the_frame_edges() {
        assert_eq!(_edges_of(ResizeEdge::TopLeft), Edges { top: true, bottom: false, left: true, right: false });
        assert_eq!(_edges_of(ResizeEdge::Right), Edges { top: false, bottom: false, left: false, right: true });
        assert_eq!(_edges_of(ResizeEdge::BottomRight), Edges { top: false, bottom: true, left: false, right: true });
    }
}
