# TODO items

- [ ] Stop the desktop background video when a MAXIMIZED window hides it, not only a FULLSCREEN one

  Decided with the owner on 2026-11-25 while chasing the hub main-loop stalls (see CHANGES.md 2026-11-24 and the
  stall reports in `~/.local/state/opusdm/hub-stalls/`). `fullscreen_windows()` in `crates/hub/src/fullscreen.rs`
  only counts windows with `_NET_WM_STATE_FULLSCREEN`, so `_check_cover` in `crates/hub/src/background.rs` keeps the
  video playing (and the GTK GL renderer painting) under a window that is only MAXIMIZED, for example a maximized
  Lister, terminal or browser (`_NET_WM_STATE_MAXIMIZED_VERT` + `_NET_WM_STATE_MAXIMIZED_HORZ`). The video is
  invisible there, wastes GPU and keeps the hub's main thread in `gsk_renderer_render`, where every stall so far
  was blocked (Mesa DRI3 `loader_dri3_get_buffers` waiting for an X Present event). It does not fix that Mesa
  problem but should make it much less likely.
  Do: treat a window as hiding the desktop when it is FULLSCREEN, or MAXIMIZED (both axes) and not HIDDEN / minimized
  and on the current desktop (or all desktops), and `covers_all` its geometry over every monitor as today. Keep
  the Wayland path (`wayland_fullscreen_windows`) in step: there the compositor reports a maximized state too
  (`STATE_MAXIMIZED` in `crates/wayland/src/model.rs`). Unit test on the decision with a maximized window and with
  a maximized window on another desktop. Risk (CLAUDE.md rule 2 and 4): it changes when the background pauses and
  resumes; check in the real session that the video resumes when the maximized window is closed, moved to another
  desktop, restored or un-maximized, and on every monitor of a multi-monitor setup. One change, one commit.
