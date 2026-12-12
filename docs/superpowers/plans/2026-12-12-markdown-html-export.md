# Markdown/EPUB to HTML export Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The viewer saves the Markdown file or EPUB book on screen as one standalone HTML file (`Ctrl+S`), and `opusdm-viewer --export-html` does the same from the command line without a window.

**Architecture:** A new pure module `crates/markdown/src/html.rs` turns Markdown text into a full HTML page with pulldown-cmark's HTML generator: code blocks are replaced by highlighted HTML, pictures are embedded as `data:` URIs (book pictures from memory, others from disk). The viewer gets an `export` module used both by the CLI (before GTK starts) and by `Ctrl+S` in the window (save dialog, work off the GTK thread). The screen rendering (`parse.rs`, `tags.rs`, `MarkdownView::_fill`) is not changed.

**Tech Stack:** Rust, pulldown-cmark 0.13 (`html` feature), `opusdm-highlight`, GTK4 (`gtk::FileDialog`, `gio::spawn_blocking`, `glib::base64_encode`).

**Spec:** `docs/superpowers/specs/2026-12-12-markdown-html-export-design.md`

## Global Constraints

- The on-screen Markdown rendering must not change: no edits to `crates/markdown/src/parse.rs`, `crates/markdown/src/tags.rs` or the rendering path of `MarkdownView`.
- Same Markdown options as the screen: `Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS`.
- One self-contained file: CSS inside, local and book pictures as `data:` URIs, web pictures (`http://`, `https://`) and links left as they are.
- Light theme only. Code colours: `opusdm_highlight::LIGHT_COLORS`, classes `Category::tag_name()` (`syn-*`).
- Every failure is logged with `opusdm_ipc::err_log!("viewer", ...)` (or `"markdown"` inside the markdown crate) and shown to the user: a requester in the window, stderr plus exit code 1 in the CLI. No silent return.
- CLI: `opusdm-viewer --export-html <file.md|book.epub> [-o <out.html>]`; default output is the input path with the extension replaced by `.html`; an existing output is overwritten; on success the output path is printed on stdout.
- `Ctrl+S` acts only when the current file is `MediaKind::Markdown` or `MediaKind::Ebook` and the `markdown` page of the stack is visible.
- No PDF, no export of source files, no Markdown -> EPUB, no Lister change.
- Code rules of the repo: comments on every function, exit conditions first as one-liners, private helpers start with `_`, constants UPPERCASE, no long dash character, `CHANGES.md` updated in every task, commit + `git push` after every commit.

## Review Focus

- A picture whose address is percent-escaped (`my%20pic.png`) or sits in a parent folder (`../img/a.png`) must be embedded, as the viewer shows it; covered by a test in Task 2.
- A missing or too big picture must not abort the export: it keeps its original address and is logged; covered in Task 2.
- Raw HTML in the Markdown (including `<img src=...>`) passes through unchanged; its pictures are NOT embedded (known limit, written in `CHANGES.md`); pinned by a test in Task 1.
- The CLI on a missing input, a folder, or an unwritable output must exit 1 with a message and write nothing; covered in Task 3.
- `Ctrl+S` while the search entry or the PDF page entry has the focus, or on an image/PDF/source file, must do nothing new (the old behaviour stays); checked by hand in Task 4.

---

### Task 1: HTML page from Markdown (`opusdm_markdown::html`)

**Files:**
- Modify: `crates/markdown/Cargo.toml` (`pulldown-cmark = { version = "0.13", default-features = false, features = ["html"] }`)
- Create: `crates/markdown/src/html.rs`
- Modify: `crates/markdown/src/lib.rs` (`pub mod html;` and `pub use html::to_html;`)
- Modify: `CHANGES.md`

**Interfaces:**
- Produces: `pub fn to_html(source: &str, base: &Path, fallback_title: &str, pictures: &HashMap<String, glib::Bytes>) -> String` in `crates/markdown/src/html.rs` (`glib` is `gtk4::glib`). In this task pictures are passed through untouched (`src` unchanged); Task 2 fills in the embedding.

- [ ] **Step 1: Write the failing tests** in `html.rs` `mod tests` (helper `fn page(md: &str) -> String { to_html(md, Path::new("/nowhere"), "Fallback", &HashMap::new()) }`):

```rust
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
```

- [ ] **Step 2: Run the tests, they fail**

Run: `cargo test -p opusdm-markdown html::`
Expected: FAIL to compile (`to_html` not defined).

- [ ] **Step 3: Implement `to_html`**

- Collect the events of `Parser::new_ext(source, OPTIONS)` (same three options as `parse`, as a constant `OPTIONS` in `html.rs`; do not touch `parse.rs`).
- Title: the text events between the first `Tag::Heading` start and its end, else `fallback_title`; escaped with `pulldown_cmark_escape`-equivalent (`quick_xml::escape::escape`).
- Code blocks: from `Start(Tag::CodeBlock(kind))` to `End(TagEnd::CodeBlock)`, gather the `Text` events and emit one `Event::Html` with `<pre><code class="language-X">` (fenced with a language token) or `<pre><code>`, then the body: with `opusdm_highlight::syntax_for_token(token)` known, each piece of `opusdm_highlight::pieces` escaped and wrapped in `<span class="{category.tag_name()}">` (plain pieces bare); else the whole text escaped. Language token: first word of the info string before any `,` or `{` (same rule as `_language` in `parse.rs`; copy the small helper, do not make it public).
- Everything else goes through `pulldown_cmark::html::push_html`.
- Page: `<!DOCTYPE html>\n<html>\n<head>\n<meta charset="utf-8">\n<meta name="viewport" content="width=device-width, initial-scale=1">\n<title>…</title>\n<style>…</style>\n</head>\n<body>\n<main>` + body + `</main>\n</body>\n</html>\n`.
- CSS: constant `PAGE_CSS` (readable width about 46em centred, system sans-serif font, `pre` with a light grey background and horizontal scroll, `code` monospace, tables collapsed with 1px borders and cell padding, `img { max-width: 100% }`, blockquote with a left border) followed by one `.syn-x { color: … }` rule per entry of `LIGHT_COLORS`, built once with a `fn _syntax_css() -> String`.

- [ ] **Step 4: Run the tests, they pass**

Run: `cargo test -p opusdm-markdown`
Expected: all tests PASS (old `parse` tests included, unchanged).

- [ ] **Step 5: Clippy and commit**

Run: `cargo clippy -p opusdm-markdown --all-targets -- -D warnings` (expected: no warnings).
Add an `Unreleased` entry to `CHANGES.md`: "markdown: `to_html` builds a standalone HTML page (tables, task lists, highlighted code); raw HTML passes through, its pictures are not embedded".

```bash
git add crates/markdown/Cargo.toml crates/markdown/src/html.rs crates/markdown/src/lib.rs Cargo.lock CHANGES.md
git commit -m "markdown: build a standalone HTML page from Markdown"
git push
```

---

### Task 2: Embedded pictures

**Files:**
- Modify: `crates/markdown/src/html.rs`
- Modify: `CHANGES.md`

**Interfaces:**
- Consumes: `to_html` from Task 1.
- Produces: same signature; `Event::Start(Tag::Image { dest_url, .. })` gets `dest_url` replaced by a `data:` URI when the picture can be had.

- [ ] **Step 1: Write the failing tests** (pictures written to a `tempfile::tempdir()`; add `tempfile.workspace = true` to `[dev-dependencies]` of `crates/markdown/Cargo.toml`):

```rust
#[test]
fn a_local_picture_is_embedded_with_its_mime_type() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("my pic.png"), b"PNG").unwrap();
    let html = to_html("![a](my%20pic.png)", dir.path(), "t", &HashMap::new());
    assert!(html.contains("src=\"data:image/png;base64,UE5H\""));
}

#[test]
fn a_picture_in_a_parent_folder_or_absolute_is_embedded() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("doc")).unwrap();
    std::fs::write(dir.path().join("b.svg"), b"<svg/>").unwrap();
    let abs = dir.path().join("b.svg");
    let html = to_html(&format!("![b](../b.svg) ![c]({})", abs.display()), &dir.path().join("doc"), "t", &HashMap::new());
    assert_eq!(html.matches("src=\"data:image/svg+xml;base64,PHN2Zy8+\"").count(), 2);
}

#[test]
fn a_book_picture_comes_from_memory_first() {
    let mut pictures = HashMap::new();
    pictures.insert("OEBPS/img/cover.jpg".to_string(), glib::Bytes::from_static(b"JPG"));
    let html = to_html("![c](OEBPS/img/cover.jpg)", Path::new("/nowhere"), "t", &pictures);
    assert!(html.contains("src=\"data:image/jpeg;base64,SlBH\""));
}

#[test]
fn a_missing_or_too_big_picture_keeps_its_address() {
    let html = to_html("![m](missing.png)", Path::new("/nowhere"), "t", &HashMap::new());
    assert!(html.contains("src=\"missing.png\""));
    assert!(_embeddable_size(MAX_EMBED_BYTES));
    assert!(!_embeddable_size(MAX_EMBED_BYTES + 1));
}

#[test]
fn data_and_web_addresses_are_not_touched() {
    let html = to_html("![d](data:image/png;base64,AA==) ![w](http://x/y.png)", Path::new("/"), "t", &HashMap::new());
    assert!(html.contains("src=\"data:image/png;base64,AA==\""));
    assert!(html.contains("src=\"http://x/y.png\""));
}
```

- [ ] **Step 2: Run the tests, they fail**

Run: `cargo test -p opusdm-markdown html::`
Expected: the five new tests FAIL (addresses unchanged).

- [ ] **Step 3: Implement**

- `const MAX_EMBED_BYTES: u64 = 32 * 1024 * 1024;` and `fn _embeddable_size(bytes: u64) -> bool` (`bytes <= MAX_EMBED_BYTES`).
- `fn _picture_uri(url: &str, base: &Path, pictures: &HashMap<String, glib::Bytes>) -> Option<String>`: `None` for an address with `://` or starting with `data:`; name = `glib::Uri::unescape_string(url, None)` (this matches how `MarkdownView::_picture` looks up book pictures); bytes from `pictures.get(name)` else `std::fs::read(base.join(name))` after a metadata size check; on read failure or size over the limit: `err_log!("markdown", "cannot embed picture {}: {e}", …)` and `None`.
- `fn _mime(name: &str) -> &'static str` by lowercase extension: png, jpg/jpeg -> image/jpeg, gif, webp, svg -> image/svg+xml, avif, bmp, ico -> image/vnd.microsoft.icon; else `application/octet-stream`.
- URI: `format!("data:{mime};base64,{}", glib::base64_encode(&bytes))`.

- [ ] **Step 4: Run the tests, they pass**

Run: `cargo test -p opusdm-markdown`
Expected: PASS.

- [ ] **Step 5: Clippy and commit**

Run: `cargo clippy -p opusdm-markdown --all-targets -- -D warnings`.
`CHANGES.md`: "markdown: HTML export embeds local and book pictures (up to 32 MiB each); a missing one keeps its address and is logged".

```bash
git add crates/markdown/Cargo.toml crates/markdown/src/html.rs Cargo.lock CHANGES.md
git commit -m "markdown: embed pictures in the HTML export"
git push
```

---

### Task 3: `--export-html` on the command line

**Files:**
- Create: `crates/viewer/src/export.rs`
- Modify: `crates/viewer/src/args.rs`, `crates/viewer/src/main.rs` (`mod export;` and the early branch)
- Modify: `CHANGES.md`

**Interfaces:**
- Consumes: `opusdm_markdown::to_html`; `crate::epub::open(path) -> Result<Book, String>` (`Book { markdown, pictures }`); test helper `crate::epub::tests::sample_epub(dir) -> PathBuf`.
- Produces:
  - `args::Args` gains `pub export: Option<Export>`; `#[derive(Debug, PartialEq, Eq)] pub struct Export { pub input: String, pub output: Option<String> }`; constant `EXPORT_FLAG: &str = "--export-html"`; `-o <path>` only valid with it.
  - `export::default_output(input: &Path) -> PathBuf` (extension replaced by `html`).
  - `export::html_of(markdown: &str, base: &Path, name: &str, pictures: &HashMap<String, glib::Bytes>) -> String` (thin wrapper, title fallback = file stem of `name`).
  - `export::export_file(input: &Path, output: &Path) -> Result<(), String>`: blocking; `.epub` (case-insensitive) through `epub::open`, else the file read and decoded with `crate::text_decode::decode_text` with the same `MAX_BYTES` limit as `MarkdownView::show` (make that constant `pub(crate)`); writes the HTML to `output`.
  - `export::write_html(output: &Path, html: &str) -> Result<(), String>` used by Task 4 too.

- [ ] **Step 1: Write the failing tests**

In `args.rs`:

```rust
#[test]
fn export_takes_one_input_and_an_optional_output() {
    assert_eq!(p(&["--export-html", "a.md"]).unwrap().export, Some(Export { input: "a.md".into(), output: None }));
    assert_eq!(p(&["--export-html", "a.md", "-o", "b.html"]).unwrap().export, Some(Export { input: "a.md".into(), output: Some("b.html".into()) }));
    assert!(p(&["--export-html"]).is_err());
    assert!(p(&["--export-html", "a.md", "b.md"]).is_err());
    assert!(p(&["--export-html", "a.md", "-o"]).is_err());
    assert!(p(&["a.md", "-o", "b.html"]).is_err());
    assert!(p(&["--export-html", "a.md", "--sidecar"]).is_err());
}
```

In `export.rs` (`tempfile` is already a dev-dependency of the viewer):

```rust
#[test]
fn the_default_output_is_the_input_with_html() {
    assert_eq!(default_output(Path::new("/d/notes.md")), PathBuf::from("/d/notes.html"));
    assert_eq!(default_output(Path::new("/d/book.EPUB")), PathBuf::from("/d/book.html"));
}

#[test]
fn a_markdown_file_becomes_a_page() {
    let dir = tempfile::tempdir().unwrap();
    let (md, out) = (dir.path().join("n.md"), dir.path().join("n.html"));
    std::fs::write(&md, "# Notes\n\n| a |\n|---|\n| 1 |\n").unwrap();
    export_file(&md, &out).unwrap();
    let html = std::fs::read_to_string(&out).unwrap();
    assert!(html.contains("<title>Notes</title>") && html.contains("<table>"));
}

#[test]
fn a_book_becomes_a_page_with_its_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("b.html");
    export_file(&crate::epub::tests::sample_epub(dir.path()), &out).unwrap();
    let html = std::fs::read_to_string(&out).unwrap();
    assert!(html.contains("Chapter One"));
    assert!(html.contains("data:image/png;base64,UE5HREFUQQ=="));
}

#[test]
fn errors_name_the_file_and_write_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("x.html");
    assert!(export_file(&dir.path().join("nope.md"), &out).unwrap_err().contains("nope.md"));
    assert!(export_file(dir.path(), &out).is_err());
    assert!(!out.exists());
    let md = dir.path().join("n.md");
    std::fs::write(&md, "x").unwrap();
    assert!(export_file(&md, &dir.path().join("no/such/dir/x.html")).unwrap_err().contains("x.html"));
}
```

- [ ] **Step 2: Run the tests, they fail**

Run: `cargo test -p opusdm-viewer export`
Expected: FAIL to compile.

- [ ] **Step 3: Implement**

- `args::parse`: recognise `EXPORT_FLAG` and `-o <path>`; with export: exactly one target, no `--sidecar`, `-o` needs a value; `-o` without export is an error. Errors carry the usage; extend `USAGE` with `opusdm-viewer --export-html <file.md|book.epub> [-o out.html]`.
- `main`: right after `args::parse`, `if let Some(export) = parsed.export` run `export::export_file(input, output.unwrap_or(default_output(input)))` before any GTK call: on `Ok` print the output path on stdout and return `ExitCode::SUCCESS`; on `Err(msg)` `err_log!("viewer", "{msg}")`, `eprintln!("opusdm-viewer: {msg}")`, return `ExitCode::from(1)`. The `check_target` loop stays for the normal path.
- Error messages include the path (`"cannot read {path}: {e}"`, `"cannot write {path}: {e}"`, `"{path}: not a file"`).

- [ ] **Step 4: Run the tests, they pass, and run the real binary**

Run: `cargo test -p opusdm-viewer` (expected: PASS, old tests unchanged).
Run: `cargo build -p opusdm-viewer && ./target/debug/opusdm-viewer --export-html README.md -o /tmp/claude-1000/s/921084380820/scratchpad/readme.html; echo $?` (expected: path printed, `0`; open the file in Firefox and look at it).
Run: `env -u DISPLAY -u WAYLAND_DISPLAY ./target/debug/opusdm-viewer --export-html README.md -o /tmp/claude-1000/s/921084380820/scratchpad/r2.html; echo $?` (expected: `0`, proves no display is needed).
Run: `./target/debug/opusdm-viewer --export-html /nope.md; echo $?` (expected: message on stderr, `1`).

- [ ] **Step 5: Clippy and commit**

Run: `cargo clippy -p opusdm-viewer --all-targets -- -D warnings`.
`CHANGES.md`: the new CLI flags and what was verified by hand.

```bash
git add crates/viewer/src/export.rs crates/viewer/src/args.rs crates/viewer/src/main.rs crates/viewer/src/markdown_view.rs CHANGES.md
git commit -m "viewer: --export-html converts Markdown and EPUB to HTML"
git push
```

---

### Task 4: `Ctrl+S` in the viewer window

**Files:**
- Modify: `crates/viewer/src/markdown_view.rs`
- Modify: `crates/viewer/src/window.rs`
- Modify: `CHANGES.md`

**Interfaces:**
- Consumes: `export::html_of`, `export::default_output`, `export::write_html` (Task 3).
- Produces:
  - `MarkdownView` keeps `source: RefCell<String>`, set in `_fill` (one extra line, rendering unchanged).
  - `pub struct ExportInput { pub markdown: String, pub base: PathBuf, pub pictures: HashMap<String, glib::Bytes> }` and `pub fn export_input(&self) -> ExportInput` on `MarkdownView` (clones of what is on screen).

- [ ] **Step 1: Write the failing test** in `markdown_view.rs` (GTK test: it returns early when `gtk::init()` fails, so it runs only where a display exists):

```rust
#[test]
fn the_shown_text_is_kept_for_the_export() {
    if gtk::init().is_err() { return; }
    let dir = tempfile::tempdir().unwrap();
    let md = dir.path().join("a.md");
    std::fs::write(&md, "# A\n").unwrap();
    let view = MarkdownView::new();
    view.show(&md).unwrap();
    let input = view.export_input();
    assert_eq!(input.markdown, "# A\n");
    assert_eq!(input.base, dir.path());
    assert!(input.pictures.is_empty());
}
```

- [ ] **Step 2: Run it, it fails**

Run: `cargo test -p opusdm-viewer the_shown_text_is_kept`
Expected: FAIL to compile.

- [ ] **Step 3: Implement**

- `MarkdownView`: the `source` field and `export_input`.
- `window.rs` `_wire_keys`: after the `_pdf_key` line and before the Ctrl/Alt filter, `if ctrl && matches!(k, gdk::Key::s | gdk::Key::S) && this._can_export() { this._ask_export(); return glib::Propagation::Stop; }`. Every other key keeps its current path.
- `fn _can_export(&self) -> bool`: current kind is `Markdown` or `Ebook` and `self.stack.visible_child_name()` is `"markdown"`.
- `fn _ask_export(self: &Rc<Self>)`: `gtk::FileDialog` titled "Export as HTML", filter `*.html`, initial name and folder from `export::default_output(current path)`; same structure as `crates/player/src/snapshot.rs` (dismissed: return quietly, it is the user's choice; other dialog error: log + requester). With the chosen path: take `self.markdown.export_input()` on the GTK thread, then `gio::spawn_blocking` runs `html_of` + `write_html`; the result comes back with `glib::spawn_future_local`, holding the window by `Rc::downgrade` and logging with `err_log!` when the upgrade fails (CLAUDE.md rule 2). Report with `opusdm_ui::requester(&window, "Export", …, None, &[("OK", true)], |_| {})`: "Saved <path>" or "Cannot export: <error>" (the error also through `err_log!`).

- [ ] **Step 4: Run tests and the real app**

Run: `cargo test -p opusdm-viewer && cargo clippy -p opusdm-viewer --all-targets -- -D warnings` (expected: PASS, no warnings).
Run the sandbox under `dbus-run-session` (the file dialog is a portal; see the memory note on sandbox D-Bus isolation) with `run-x11.sh` and check by hand:
- a `.md` with a table, code and a local picture: `Ctrl+S`, save, open the HTML in Firefox: table, colours and picture are there;
- an `.epub`: `Ctrl+S` while loading does nothing, after loading it exports with the cover picture;
- `Ctrl+S` on a picture, a PDF and a source file: nothing happens; `Ctrl+F`, `Ctrl+C`, F3, `s` (slideshow), arrows still work on a Markdown file;
- `Ctrl+S` with the search entry focused: no dialog;
- cancel the dialog: nothing written, no message;
- save into a read-only folder: error requester and a line in the log.
Then `scripts/live-update.sh --all` only after asking the owner (needs sudo); otherwise write in `CHANGES.md` that the live session was not checked.

- [ ] **Step 5: Commit**

`CHANGES.md`: the key, and exactly which checks were done by hand and which were not.

```bash
git add crates/viewer/src/markdown_view.rs crates/viewer/src/window.rs CHANGES.md
git commit -m "viewer: Ctrl+S exports the Markdown or EPUB on screen as HTML"
git push
```
