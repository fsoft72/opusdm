//! Library of `opusdm-input-config`: the settings model, the parsers for the
//! X tools, the commands that apply a change, the live / revert session and
//! the worker thread that runs it, and the GTK tabs (`ui`), which the Input
//! window and the Advanced tab of `opusdm-settings` share. Only `ui` and
//! `worker` need GTK (feature `gtk`, on by default); the rest is what the hub
//! reuses to reapply the saved values. The session backends (`labwc`,
//! `wayfire`, the native compositor, `backend::for_session`) need
//! opusdm-wayland (feature `native`, on by default and turned on by `gtk`):
//! opusdm-compositor uses the model and the store without it.

pub mod apply;
pub mod backend;
pub mod change;
pub mod commands;
pub mod error;
pub mod fake;
#[cfg(feature = "native")]
pub mod labwc;
pub mod model;
pub mod parse;
pub mod session;
pub mod store;
#[cfg(feature = "gtk")]
pub mod ui;
#[cfg(feature = "native")]
pub mod wayfire;
#[cfg(feature = "gtk")]
pub mod worker;

pub use error::InputError;
pub use model::*;
