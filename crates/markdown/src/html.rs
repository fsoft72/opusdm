//! Markdown turned into a standalone HTML page, for the export of the
//! viewer. The page is built with pulldown-cmark's HTML generator; code
//! blocks are coloured with `opusdm-highlight`. Nothing is written here: the
//! caller writes the page and copies the pictures it lists.

use gtk4::glib;
use opusdm_highlight::{pieces, syntax_for_token, LIGHT_COLORS};
use pulldown_cmark::{CodeBlockKind, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};
use quick_xml::escape::escape;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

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
pub fn to_html(source: &str, base: &Path, fallback_title: &str, book_pictures: &HashMap<String, glib::Bytes>, prefix_links: bool) -> HtmlDoc {
    let mut events: Vec<Event> = Vec::new();
    let mut namer = Namer::default();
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
        let event = match event {
            Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
                let dest_url = match _picture_source(&dest_url, base, book_pictures) {
                    Some(from) => CowStr::from(format!("{IMAGES_DIR}/{}", namer.name(from))),
                    None => dest_url,
                };
                Event::Start(Tag::Image { link_type, dest_url, title, id })
            }
            Event::Start(Tag::Link { link_type, dest_url, title, id }) if prefix_links && !matches!(link_type, LinkType::Email | LinkType::Autolink) && _is_relative_link(&dest_url) => {
                Event::Start(Tag::Link { link_type, dest_url: CowStr::from(format!("../{dest_url}")), title, id })
            }
            other => other,
        };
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
    HtmlDoc { html: _page(title.trim(), &body), images: namer.images }
}

/// Names of the pictures inside `images/`: one per source, never two alike.
#[derive(Default)]
struct Namer {
    by_source: HashMap<ImageFrom, String>,
    used: HashSet<String>,
    images: Vec<ImageCopy>,
}

impl Namer {
    /// The name of the picture from `from`, given the first time it is seen.
    fn name(&mut self, from: ImageFrom) -> String {
        if let Some(name) = self.by_source.get(&from) { return name.clone(); }
        let wanted = match &from {
            ImageFrom::Book(key) => _safe_name(key.rsplit('/').next().unwrap_or(key)),
            ImageFrom::File(path) => _safe_name(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        };
        let name = self._unique(&wanted);
        self.used.insert(name.clone());
        self.by_source.insert(from.clone(), name.clone());
        self.images.push(ImageCopy { from, name: name.clone() });
        name
    }

    /// `wanted`, or `stem-2.ext`, `stem-3.ext`... when it is taken.
    fn _unique(&self, wanted: &str) -> String {
        if !self.used.contains(wanted) { return wanted.to_string(); }
        let (stem, ext) = match wanted.rfind('.') {
            Some(dot) if dot > 0 => (&wanted[..dot], &wanted[dot..]),
            _ => (wanted, ""),
        };
        (2..).map(|n| format!("{stem}-{n}{ext}")).find(|n| !self.used.contains(n)).unwrap_or_default()
    }
}

/// `name` with every character other than ASCII letters, digits, `.`, `-`
/// and `_` turned into `_`; `image` when empty.
fn _safe_name(name: &str) -> String {
    if name.is_empty() { return "image".to_string(); }
    name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect()
}

/// True when `url` starts with a scheme (`https:`, `mailto:`, `data:`...):
/// a `:` before the first `/`.
fn _has_scheme(url: &str) -> bool {
    let Some(colon) = url.find(':') else { return false };
    url.find('/').is_none_or(|slash| colon < slash)
}

/// True for a link to a file next to the document: not empty, not an
/// anchor, not an absolute path, no scheme.
fn _is_relative_link(url: &str) -> bool {
    if url.is_empty() || url.starts_with('#') || url.starts_with('/') { return false; }
    !_has_scheme(url)
}

/// Where the picture at `url` comes from: a book picture first, else a file
/// from `base`; `None` (address kept) for a web or `data:` address and for a
/// picture that cannot be found, which is logged.
fn _picture_source(url: &str, base: &Path, book: &HashMap<String, glib::Bytes>) -> Option<ImageFrom> {
    if url.is_empty() || _has_scheme(url) { return None; }
    let name = glib::Uri::unescape_string(url, None::<&str>).map(|n| n.to_string()).unwrap_or_else(|| url.to_string());
    if book.contains_key(&name) { return Some(ImageFrom::Book(name)); }
    let path = _normalize(&base.join(&name));
    if path.is_file() { return Some(ImageFrom::File(path)); }
    opusdm_ipc::err_log!("markdown", "picture {} not found, its address is kept", path.display());
    None
}

/// `path` with its `.` and `..` steps resolved by name (no file system
/// access), so one file has one path.
fn _normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => { out.pop(); }
            other => out.push(other),
        }
    }
    out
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

    /// The page of `md` read from `base`, with `book` pictures.
    fn doc(md: &str, base: &Path, book: &HashMap<String, glib::Bytes>, prefix: bool) -> HtmlDoc {
        to_html(md, base, "t", book, prefix)
    }

    #[test]
    fn a_local_picture_is_listed_with_a_safe_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("my pic.png"), b"PNG").unwrap();
        let d = doc("![a](my%20pic.png)", dir.path(), &HashMap::new(), true);
        assert!(d.html.contains("src=\"images/my_pic.png\""));
        assert_eq!(d.images, vec![ImageCopy { from: ImageFrom::File(dir.path().join("my pic.png")), name: "my_pic.png".into() }]);
    }

    #[test]
    fn same_name_from_two_folders_gets_a_suffix_and_a_reused_picture_is_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["a", "b"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
            std::fs::write(dir.path().join(sub).join("x.png"), b"P").unwrap();
        }
        let d = doc("![1](a/x.png) ![2](b/x.png) ![3](a/x.png)", dir.path(), &HashMap::new(), true);
        let names: Vec<&str> = d.images.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["x.png", "x-2.png"]);
        assert_eq!(d.html.matches("src=\"images/x.png\"").count(), 2);
        assert!(d.html.contains("src=\"images/x-2.png\""));
    }

    #[test]
    fn a_picture_in_a_parent_folder_or_absolute_is_listed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("doc")).unwrap();
        std::fs::write(dir.path().join("b.svg"), b"<svg/>").unwrap();
        let abs = dir.path().join("b.svg");
        let d = doc(&format!("![b](../b.svg) ![c]({})", abs.display()), &dir.path().join("doc"), &HashMap::new(), true);
        assert_eq!(d.images.len(), 1);
        assert_eq!(d.html.matches("src=\"images/b.svg\"").count(), 2);
    }

    #[test]
    fn a_book_picture_comes_from_memory_first() {
        let mut book = HashMap::new();
        book.insert("OEBPS/img/cover.jpg".to_string(), glib::Bytes::from_static(b"JPG"));
        let d = doc("![c](OEBPS/img/cover.jpg)", Path::new("/nowhere"), &book, false);
        assert_eq!(d.images, vec![ImageCopy { from: ImageFrom::Book("OEBPS/img/cover.jpg".into()), name: "cover.jpg".into() }]);
        assert!(d.html.contains("src=\"images/cover.jpg\""));
    }

    #[test]
    fn missing_web_and_data_pictures_keep_their_address() {
        let d = doc("![m](missing.png) ![w](http://x/y.png) ![d](data:image/png;base64,AA==)", Path::new("/nowhere"), &HashMap::new(), true);
        assert!(d.images.is_empty());
        assert!(d.html.contains("src=\"missing.png\""));
        assert!(d.html.contains("src=\"http://x/y.png\""));
        assert!(d.html.contains("src=\"data:image/png;base64,AA==\""));
    }

    #[test]
    fn relative_links_get_a_parent_step_only_when_asked() {
        let md = "[a](other.md#part) [b](docs/a%20b.pdf) [c](#top) [d](mailto:x@y) [e](/etc/x) [f](https://e.com)";
        let d = doc(md, Path::new("/nowhere"), &HashMap::new(), true);
        for href in ["../other.md#part", "../docs/a%20b.pdf", "#top", "mailto:x@y", "/etc/x", "https://e.com"] {
            assert!(d.html.contains(&format!("href=\"{href}\"")), "{href}");
        }
        assert!(doc(md, Path::new("/nowhere"), &HashMap::new(), false).html.contains("href=\"other.md#part\""));
    }

    #[test]
    fn email_and_auto_links_never_get_a_parent_step() {
        let d = doc("<me@x.org> <https://e.com/a>", Path::new("/nowhere"), &HashMap::new(), true);
        assert!(d.html.contains("href=\"mailto:me@x.org\""), "{}", d.html);
        assert!(d.html.contains("href=\"https://e.com/a\""));
    }
}
