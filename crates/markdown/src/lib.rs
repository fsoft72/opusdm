//! Markdown rendering shared by the viewer and the terminal: `parse` turns a
//! Markdown text into styled runs (no GTK), which a view turns into a text
//! buffer.

pub mod parse;

pub use parse::{indent_tag, parse, Run};
