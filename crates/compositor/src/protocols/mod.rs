//! Extra Wayland protocols served by the compositor (beyond the Smithay
//! handlers of `shell`): wlr-foreign-toplevel-management for the panel and
//! ext-workspace for the pager, wlr-screencopy for `opusdm-shot`,
//! ext-foreign-toplevel-list and ext-image-copy-capture (with the output
//! sources of ext-image-capture-source) for the screen sharing portal
//! (xdg-desktop-portal-wlr).

pub mod foreign_toplevel;
pub mod foreign_toplevel_list;
pub mod image_capture;
pub mod screencopy;
pub mod workspace;
