//! Markdown rendering shared by the viewer and the terminal: `parse` turns a
//! Markdown text into styled runs (no GTK), and `tags` creates the text tags
//! of those runs and fills a `gtk::TextBuffer` with them.

pub mod html;
pub mod parse;
pub mod tags;

pub use html::{to_html, HtmlDoc, ImageCopy, ImageFrom, IMAGES_DIR};
pub use parse::{indent_tag, parse, Run};
