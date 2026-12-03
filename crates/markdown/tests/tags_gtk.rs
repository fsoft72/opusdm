//! `tags` on a real `gtk::TextBuffer`: GTK needs a display, so the test says
//! plainly that it is skipped when there is none. One test function, so GTK
//! stays on one thread.

use gtk4 as gtk;
use gtk::prelude::*;
use opusdm_markdown::tags::{create_markdown_tags, create_markdown_tags_with_margin, insert_runs, ImageMode, LinkRange, RenderOptions, INDENT_PX};
use opusdm_markdown::{parse, Run};
use std::cell::Cell;
use std::io::Write;

/// A text that uses every tag of the parser.
const SAMPLE: &str = "# One\n## Two\n### Three\n#### Four\n##### Five\n###### Six\n\n**b** *i* ~~s~~ `c` [web](https://example.org) and [x](a.md)\n\n```rust\nfn main() {}\n```\n\n> quote\n\n- a\n  - b\n    - c\n      - d\n        - e\n          - f\n            - g\n\n| a | b |\n|---|--:|\n| 1 | 2 |\n\n---\n\n![alt text](pic.png) after\n";

#[test]
fn tags_gtk_checks() {
    let display = std::env::var_os("DISPLAY").filter(|d| !d.is_empty());
    let wayland = std::env::var_os("WAYLAND_DISPLAY").filter(|d| !d.is_empty());
    if display.is_none() && wayland.is_none() {
        // Straight to stderr: libtest captures `eprintln!` of a passing
        // test, and a skip must be seen in a plain `cargo test` run.
        let _ = writeln!(std::io::stderr(), "SKIPPED: no display (DISPLAY and WAYLAND_DISPLAY unset), tags_gtk_checks did not run");
        return;
    }
    if let Err(e) = gtk::init() { panic!("gtk::init() failed although a display is set (DISPLAY={display:?}, WAYLAND_DISPLAY={wayland:?}): {e}"); }
    every_tag_of_the_parser_exists();
    alt_text_mode_writes_the_text_and_reports_the_links();
    a_hook_places_the_picture_or_falls_back_to_the_alt_text();
    the_margin_goes_into_the_indent_tags();
    dark_pages_get_the_dark_syntax_colours();
    an_unknown_tag_is_skipped();
}

/// A buffer with its own tag table and the Markdown tags.
fn _buffer(dark: bool) -> gtk::TextBuffer {
    let buffer = gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
    create_markdown_tags(&buffer, dark);
    buffer
}

/// Options that show only the alt text of the pictures.
fn _alt_text() -> RenderOptions<'static> {
    RenderOptions { images: ImageMode::AltText, log_tag: "markdown-test" }
}

fn every_tag_of_the_parser_exists() {
    let buffer = _buffer(false);
    for run in parse(SAMPLE) {
        for name in &run.tags {
            assert!(buffer.tag_table().lookup(name).is_some(), "tag {name} is missing");
        }
    }
}

fn alt_text_mode_writes_the_text_and_reports_the_links() {
    let buffer = _buffer(false);
    let runs = parse(SAMPLE);
    let links = insert_runs(&buffer, &runs, &_alt_text());
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string();
    let expected: String = runs.iter().map(|r| if r.image.is_some() { format!("[image: {}]", r.text) } else { r.text.clone() }).collect();
    assert_eq!(text, expected);
    assert!(text.contains("[image: alt text] after"), "{text}");
    let targets: Vec<&str> = links.iter().map(|l| l.url.as_str()).collect();
    assert_eq!(targets, ["https://example.org", "a.md"]);
    for LinkRange { start, end, url } in &links {
        let shown = buffer.text(&buffer.iter_at_offset(*start), &buffer.iter_at_offset(*end), true).to_string();
        let expected = if url == "a.md" { "x" } else { "web" };
        assert_eq!(shown, expected);
        let link = buffer.tag_table().lookup("link").unwrap();
        assert!(buffer.iter_at_offset(*start).has_tag(&link));
    }
    let bold = buffer.tag_table().lookup("bold").unwrap();
    let byte = text.find("b i").expect("bold text");
    let at = text[..byte].chars().count() as i32;
    assert!(buffer.iter_at_offset(at).has_tag(&bold));
    // Appending again goes after the text already there.
    let more = insert_runs(&buffer, &parse("[again](https://example.com)"), &_alt_text());
    assert_eq!(more[0].start, expected.chars().count() as i32);
}

fn a_hook_places_the_picture_or_falls_back_to_the_alt_text() {
    let runs = vec![Run { text: "pic".into(), tags: vec![], link: None, image: Some("a.png".into()), image_width: None }];
    let calls = Cell::new(0);
    let placed = |run: &Run, buffer: &gtk::TextBuffer, at: &mut gtk::TextIter| {
        calls.set(calls.get() + 1);
        assert_eq!(run.image.as_deref(), Some("a.png"));
        buffer.create_child_anchor(at);
        true
    };
    let buffer = _buffer(false);
    insert_runs(&buffer, &runs, &RenderOptions { images: ImageMode::Hook(&placed), log_tag: "markdown-test" });
    assert_eq!(calls.get(), 1);
    assert_eq!(buffer.char_count(), 1, "only the anchor");
    assert!(buffer.start_iter().child_anchor().is_some());
    let refused = |_: &Run, _: &gtk::TextBuffer, _: &mut gtk::TextIter| false;
    let buffer = _buffer(false);
    insert_runs(&buffer, &runs, &RenderOptions { images: ImageMode::Hook(&refused), log_tag: "markdown-test" });
    assert_eq!(buffer.text(&buffer.start_iter(), &buffer.end_iter(), true), "[image: pic]");
    // Plain text never reaches the hook.
    let buffer = _buffer(false);
    insert_runs(&buffer, &parse("just text"), &RenderOptions { images: ImageMode::Hook(&placed), log_tag: "markdown-test" });
    assert_eq!(calls.get(), 1);
}

fn the_margin_goes_into_the_indent_tags() {
    let left = |buffer: &gtk::TextBuffer, name: &str| buffer.tag_table().lookup(name).unwrap().property::<i32>("left-margin");
    let plain = _buffer(false);
    assert_eq!(left(&plain, "indent1"), INDENT_PX);
    assert_eq!(left(&plain, "indent6"), 6 * INDENT_PX);
    let page = gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
    create_markdown_tags_with_margin(&page, false, 24);
    assert_eq!(left(&page, "indent2"), 2 * INDENT_PX + 24);
    assert!(page.tag_table().lookup("indent7").is_none());
}

fn dark_pages_get_the_dark_syntax_colours() {
    let name = opusdm_highlight::Category::Keyword.tag_name();
    let color = |dark: bool| _buffer(dark).tag_table().lookup(name).unwrap().property::<gtk::gdk::RGBA>("foreground-rgba");
    let expected = |colors: &[(opusdm_highlight::Category, &str)]| {
        let (_, value) = colors.iter().find(|(c, _)| *c == opusdm_highlight::Category::Keyword).unwrap();
        gtk::gdk::RGBA::parse(*value).unwrap()
    };
    assert_eq!(color(false), expected(&opusdm_highlight::LIGHT_COLORS));
    assert_eq!(color(true), expected(&opusdm_highlight::DARK_COLORS));
}

fn an_unknown_tag_is_skipped() {
    let buffer = _buffer(false);
    let runs = vec![Run { text: "odd".into(), tags: vec!["no-such-tag".into(), "bold".into()], link: None, image: None, image_width: None }];
    insert_runs(&buffer, &runs, &_alt_text());
    let bold = buffer.tag_table().lookup("bold").unwrap();
    assert!(buffer.start_iter().has_tag(&bold), "the known tag is still applied");
}
