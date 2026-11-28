//! Extra Wayland protocols served by the compositor (beyond the Smithay
//! handlers of `shell`): wlr-foreign-toplevel-management for the panel and
//! ext-workspace for the pager, wlr-screencopy for `opusdm-shot`,
//! ext-foreign-toplevel-list for the screen sharing portal (xdg-desktop-portal-wlr).

pub mod foreign_toplevel;
pub mod foreign_toplevel_list;
pub mod screencopy;
pub mod workspace;
