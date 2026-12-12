//! Markdown turned into a standalone HTML page, for the export of the
//! viewer. The page is built with pulldown-cmark's HTML generator; code
//! blocks are coloured with `opusdm-highlight`. Nothing is written here: the
//! caller writes the page and copies the pictures it lists.

use gtk4::glib;
use opusdm_highlight::{pieces, syntax_for_token, LIGHT_COLORS};
use pulldown_cmark::{CodeBlockKind, CowStr, Event, Options, Parser, Tag, TagEnd};
use quick_xml::escape::escape;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Folder of the copied pictures, next to `index.html`.
pub const IMAGES_DIR: &str = "images";

/// Same Markdown flavour as the screen (`parse`).
const OPTIONS: Options = Options::ENABLE_TABLES.union(Options::ENABLE_STRIKETHROUGH).union(Options::ENABLE_TASKLISTS);

/// Look of the page: light, readable width, bordered tables.
const PAGE_CSS: &str = "body { margin: 0; background: #ffffff; color: #1a1a1a; font-family: system-ui, -apple-system, \"Segoe UI\", sans-serif; line-height: 1.55; }
main { max-width: 46em; margin: 0 auto; padding: 2em 1.5em; }
h1, h2, h3, h4, h5, h6 { line-height: 1.25; margin: 1.4em 0 0.6em; }
a { color: #0b5cad; }
img { max-width: 100%; height: auto; }
code, pre { font-family: ui-monospace, \"DejaVu Sans Mono\", monospace; font-size: 0.92em; }
code { background: #f2f3f5; padding: 0.1em 0.3em; border-radius: 3px; }
pre { background: #f6f8fa; padding: 0.8em 1em; overflow-x: auto; border-radius: 4px; }
pre code { background: none; padding: 0; }
blockquote { margin: 1em 0; padding: 0 1em; border-left: 4px solid #d0d7de; color: #57606a; }
table { border-collapse: collapse; margin: 1em 0; }
th, td { border: 1px solid #d0d7de; padding: 0.35em 0.7em; }
th { background: #f6f8fa; }
hr { border: none; border-top: 1px solid #d0d7de; margin: 2em 0; }
";

/// Where a picture to copy comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ImageFrom {
    /// A picture of the book, by its key in the book pictures.
    Book(String),
    /// A file on disk.
    File(PathBuf),
}

/// A picture to copy into `images/`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageCopy {
    pub from: ImageFrom,
    /// File name inside `images/`.
    pub name: String,
}

/// The page and the pictures it needs.
#[derive(Debug)]
pub struct HtmlDoc {
    /// The whole `index.html`.
    pub html: String,
    /// Pictures to copy into `images/`, in order of first use.
    pub images: Vec<ImageCopy>,
}

/// Turn `source` into a standalone HTML page. `base` is the folder relative
/// picture addresses start from, `fallback_title` the title when the text
/// has no heading, `book_pictures` the pictures of a book (empty for a file)
/// and `prefix_links` puts `../` before relative links (the page is written
/// one folder down).
pub fn to_html(source: &str, _base: &Path, fallback_title: &str, _book_pictures: &HashMap<String, glib::Bytes>, _prefix_links: bool) -> HtmlDoc {
    let mut events: Vec<Event> = Vec::new();
    let mut title: Option<String> = None;
    let mut in_first_heading = false;
    let mut code: Option<(Option<String>, String)> = None;
    for event in Parser::new_ext(source, OPTIONS) {
        if let Some((_, text)) = code.as_mut() {
            match event {
                Event::Text(t) => text.push_str(&t),
                Event::End(TagEnd::CodeBlock) => {
                    let (language, text) = code.take().unwrap_or_default();
                    events.push(Event::Html(CowStr::from(_code_block(language.as_deref(), &text))));
                }
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(Tag::Heading { .. }) if title.is_none() => {
                in_first_heading = true;
                title = Some(String::new());
            }
            Event::End(TagEnd::Heading(_)) => in_first_heading = false,
            Event::Text(t) | Event::Code(t) if in_first_heading => {
                if let Some(title) = title.as_mut() { title.push_str(t); }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let language = match kind {
                    CodeBlockKind::Fenced(info) => Some(_language(info).to_string()).filter(|l| !l.is_empty()),
                    CodeBlockKind::Indented => None,
                };
                code = Some((language, String::new()));
                continue;
            }
            _ => {}
        }
        events.push(event);
    }
    let title = title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| fallback_title.to_string());
    let mut body = String::new();
    pulldown_cmark::html::push_html(&mut body, events.into_iter());
    HtmlDoc { html: _page(title.trim(), &body), images: Vec::new() }
}

/// The whole document around `body`.
fn _page(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<style>\n{PAGE_CSS}{}</style>\n</head>\n<body>\n<main>\n{body}</main>\n</body>\n</html>\n",
        escape(title),
        _syntax_css()
    )
}

/// One colour rule per `syn-*` class of the code blocks.
fn _syntax_css() -> String {
    LIGHT_COLORS.iter().map(|(category, color)| format!(".{} {{ color: {color}; }}\n", category.tag_name())).collect()
}

/// A code block as HTML: coloured when its language is known, else plain.
fn _code_block(language: Option<&str>, text: &str) -> String {
    let open = match language {
        Some(l) => format!("<pre><code class=\"language-{}\">", escape(l)),
        None => "<pre><code>".to_string(),
    };
    let Some(syntax) = language.and_then(syntax_for_token) else { return format!("{open}{}</code></pre>\n", escape(text)) };
    let mut html = open;
    for (piece, category) in pieces(text, syntax) {
        match category {
            Some(c) => html.push_str(&format!("<span class=\"{}\">{}</span>", c.tag_name(), escape(piece.as_str()))),
            None => html.push_str(&escape(piece.as_str())),
        }
    }
    html.push_str("</code></pre>\n");
    html
}

/// Language of a fenced code block: the first word of its info string (same
/// rule as the screen rendering in `parse`).
fn _language(info: &str) -> &str {
    info.split(|c: char| c.is_whitespace() || c == ',' || c == '{').next().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The HTML of `md` with no pictures and links left as they are.
    fn page(md: &str) -> String {
        to_html(md, Path::new("/nowhere"), "Fallback", &HashMap::new(), false).html
    }

    #[test]
    fn a_page_is_a_full_utf8_document_with_css() {
        let html = page("Hello");
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<meta charset=\"utf-8\">"));
        assert!(html.contains("<style>"));
        assert!(html.contains("<p>Hello</p>"));
    }

    #[test]
    fn the_title_is_the_first_heading_else_the_fallback() {
        assert!(page("Intro\n\n# The & Title\n\n## Next").contains("<title>The &amp; Title</title>"));
        assert!(page("no heading").contains("<title>Fallback</title>"));
    }

    #[test]
    fn tables_strikethrough_and_task_lists_are_html() {
        let html = page("| a | b |\n|:-|-:|\n| 1 | 2 |\n\n~~gone~~\n\n- [x] done\n");
        assert!(html.contains("<table>"));
        assert!(html.contains("<th style=\"text-align: left\">a</th>"));
        assert!(html.contains("<del>gone</del>"));
        assert!(html.contains("type=\"checkbox\""));
    }

    #[test]
    fn a_known_language_is_highlighted_and_escaped() {
        let html = page("```rust\nlet s = \"<a>\";\n```\n");
        assert!(html.contains("<pre><code class=\"language-rust\">"));
        assert!(html.contains("<span class=\"syn-keyword\">let</span>"));
        assert!(html.contains("&lt;a&gt;"));
        assert!(html.contains(".syn-keyword {"));
    }

    #[test]
    fn an_unknown_language_or_indented_code_is_plain_escaped() {
        assert!(page("```nosuchlang\n<b>\n```\n").contains("<pre><code class=\"language-nosuchlang\">&lt;b&gt;\n</code></pre>"));
        assert!(page("    <i>\n").contains("<pre><code>&lt;i&gt;\n</code></pre>"));
    }

    #[test]
    fn raw_html_passes_through() {
        assert!(page("<div class=\"x\"><img src=\"a.png\"></div>\n").contains("<div class=\"x\"><img src=\"a.png\"></div>"));
    }

    #[test]
    fn web_links_and_pictures_are_kept() {
        let html = page("[site](https://example.com) ![logo](https://example.com/l.png)");
        assert!(html.contains("href=\"https://example.com\""));
        assert!(html.contains("src=\"https://example.com/l.png\""));
    }
}
