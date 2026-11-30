//! The GTK side of the Markdown rendering: the text tags of `Run` and the
//! filling of a `gtk::TextBuffer` from runs. What is specific to a view
//! (loading pictures, search marks, the page look) stays in that view and
//! plugs in through `RenderOptions` or with tags of its own created after
//! these ones.

use crate::parse::{indent_tag, Run};
use gtk4 as gtk;
use gtk::pango;
use gtk::prelude::*;
use opusdm_highlight::{Category, DARK_COLORS, LIGHT_COLORS};

/// Pixels of left margin per indent level.
pub const INDENT_PX: i32 = 24;
/// Text scale of the headings `h1`..`h6`.
pub const HEADING_SCALES: [f64; 6] = [2.0, 1.6, 1.35, 1.15, 1.0, 0.9];
/// Shade behind code, whatever the theme.
pub const CODE_BG: &str = "rgba(128,128,128,0.22)";
/// Colour of the text of a link.
pub const LINK_COLOR: &str = "#4a90ff";
/// Colour of a horizontal rule and of the text of a quote.
pub const RULE_COLOR: &str = "#888888";
/// Deepest indent tag created (matches `crate::parse::indent_tag`).
const MAX_INDENT: usize = crate::parse::MAX_INDENT;

/// A link of the text: character range and target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRange {
    /// Character offset of the first character of the link.
    pub start: i32,
    /// Character offset just after the link.
    pub end: i32,
    /// Target of the link, as written in the text.
    pub url: String,
}

/// How a picture run (one with `Run::image`) goes into the buffer.
pub enum ImageMode<'a> {
    /// Only its alt text, as `[image: alt]`: nothing is loaded or fetched.
    AltText,
    /// `hook(run, buffer, at)` puts the picture at `at` (at the end of the
    /// buffer) and returns true; false shows the alt text instead.
    Hook(&'a dyn Fn(&Run, &gtk::TextBuffer, &mut gtk::TextIter) -> bool),
}

/// What `insert_runs` needs from the view it fills.
pub struct RenderOptions<'a> {
    /// What to do with the pictures.
    pub images: ImageMode<'a>,
    /// Tag of the log lines written by `insert_runs`, such as `viewer`.
    pub log_tag: &'a str,
}

/// Create the tags of `Run` in the tag table of `buffer` (headings, styles,
/// code, quote, link, table, rule, indents and the `syn-*` colours of
/// `dark` or light pages), for a view without a left margin. Call once per
/// tag table.
pub fn create_markdown_tags(buffer: &gtk::TextBuffer, dark: bool) {
    create_markdown_tags_with_margin(buffer, dark, 0);
}

/// Like `create_markdown_tags`, for a view whose left margin is
/// `left_margin` pixels: an indent tag sets the whole left margin, so it
/// adds its steps to that margin. Tags a view adds afterwards (such as
/// search marks) win over these ones.
pub fn create_markdown_tags_with_margin(buffer: &gtk::TextBuffer, dark: bool, left_margin: i32) {
    for (i, scale) in HEADING_SCALES.iter().enumerate() {
        buffer.create_tag(Some(&format!("h{}", i + 1)), &[("weight", &700), ("scale", scale)]);
    }
    buffer.create_tag(Some("bold"), &[("weight", &700)]);
    buffer.create_tag(Some("italic"), &[("style", &pango::Style::Italic)]);
    buffer.create_tag(Some("strike"), &[("strikethrough", &true)]);
    buffer.create_tag(Some("code"), &[("family", &"monospace"), ("background", &CODE_BG)]);
    buffer.create_tag(Some("codeblock"), &[("family", &"monospace"), ("background", &CODE_BG), ("wrap-mode", &gtk::WrapMode::None)]);
    buffer.create_tag(Some("quote"), &[("style", &pango::Style::Italic), ("foreground", &RULE_COLOR)]);
    buffer.create_tag(Some("link"), &[("foreground", &LINK_COLOR), ("underline", &pango::Underline::Single)]);
    buffer.create_tag(Some("table"), &[("family", &"monospace"), ("wrap-mode", &gtk::WrapMode::None)]);
    buffer.create_tag(Some("rule"), &[("foreground", &RULE_COLOR)]);
    for level in 1..=MAX_INDENT {
        buffer.create_tag(Some(&indent_tag(level)), &[("left-margin", &indent_margin(level, left_margin))]);
    }
    create_syntax_tags(buffer);
    if dark { color_syntax_tags(buffer, true); }
}

/// Create the `syn-*` tags of every `Category`, light coloured. Call before
/// `create_match_tags`, so the search marks win over the colours.
pub fn create_syntax_tags(buffer: &gtk::TextBuffer) {
    for category in Category::ALL {
        buffer.create_tag(Some(category.tag_name()), &[]);
    }
    color_syntax_tags(buffer, false);
}

/// Give the `syn-*` tags the colours of a dark or a light page.
pub fn color_syntax_tags(buffer: &gtk::TextBuffer, dark: bool) {
    let colors = if dark { &DARK_COLORS } else { &LIGHT_COLORS };
    let table = buffer.tag_table();
    for (category, color) in colors {
        let Some(tag) = table.lookup(category.tag_name()) else { continue };
        tag.set_foreground(Some(color));
    }
}

/// Append `runs` at the end of `buffer` with their tags; returns the links
/// written, in order. A tag name missing from the tag table is logged and
/// skipped.
pub fn insert_runs(buffer: &gtk::TextBuffer, runs: &[Run], options: &RenderOptions) -> Vec<LinkRange> {
    let mut links = Vec::new();
    for run in runs {
        let start = buffer.end_iter().offset();
        let mut at = buffer.end_iter();
        let placed = run.image.is_some() && match &options.images {
            ImageMode::AltText => false,
            ImageMode::Hook(place) => place(run, buffer, &mut at),
        };
        match &run.image {
            _ if placed => {}
            Some(_) => buffer.insert(&mut at, &image_alt_text(&run.text)),
            None => buffer.insert(&mut at, &run.text),
        }
        let (from, to) = (buffer.iter_at_offset(start), buffer.end_iter());
        for name in &run.tags {
            if buffer.tag_table().lookup(name).is_none() { opusdm_ipc::err_log!(options.log_tag, "unknown Markdown tag {name}"); continue; }
            buffer.apply_tag_by_name(name, &from, &to);
        }
        if let Some(url) = &run.link { links.push(LinkRange { start, end: to.offset(), url: url.clone() }); }
    }
    links
}

/// Left margin, in pixels, of the indent tag of `level` in a view whose own
/// left margin is `left_margin`.
pub fn indent_margin(level: usize, left_margin: i32) -> i32 {
    INDENT_PX * level as i32 + left_margin
}

/// The text shown for a picture that is not drawn: `[image: alt]`.
pub fn image_alt_text(alt: &str) -> String {
    format!("[image: {alt}]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indent_steps_add_to_the_view_margin() {
        assert_eq!(indent_margin(1, 0), 24);
        assert_eq!(indent_margin(3, 0), 72);
        assert_eq!(indent_margin(1, 24), 48);
        assert_eq!(indent_margin(MAX_INDENT, 24), 168);
    }

    #[test]
    fn the_values_of_the_viewer_are_kept() {
        assert_eq!(INDENT_PX, 24);
        assert_eq!(HEADING_SCALES, [2.0, 1.6, 1.35, 1.15, 1.0, 0.9]);
        assert_eq!(CODE_BG, "rgba(128,128,128,0.22)");
        assert_eq!(LINK_COLOR, "#4a90ff");
        assert_eq!(RULE_COLOR, "#888888");
        assert_eq!(MAX_INDENT, 6);
    }

    #[test]
    fn every_indent_tag_of_the_parser_is_created() {
        assert_eq!(indent_tag(MAX_INDENT + 3), indent_tag(MAX_INDENT));
    }

    #[test]
    fn a_picture_not_drawn_is_its_alt_text() {
        assert_eq!(image_alt_text("a cat"), "[image: a cat]");
        assert_eq!(image_alt_text(""), "[image: ]");
    }
}
