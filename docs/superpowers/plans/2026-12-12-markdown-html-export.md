# Markdown/EPUB to HTML export Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The viewer saves the Markdown file or EPUB book on screen as a folder holding `index.html` and `images/` (`Ctrl+S`), and `opusdm-viewer --export-html` does the same from the command line without a window.

**Architecture:** A new module `crates/markdown/src/html.rs` turns Markdown text into a full HTML page with pulldown-cmark's HTML generator (code blocks replaced by highlighted HTML) and returns, with the page, the list of pictures to copy and their new names under `images/`; it writes nothing. The viewer gets an `export` module that writes the folder, used both by the CLI (before GTK starts) and by `Ctrl+S` in the window (save dialog, work off the GTK thread). The screen rendering (`parse.rs`, `tags.rs`, `MarkdownView::_fill`) is not changed.

**Tech Stack:** Rust, pulldown-cmark 0.13 (`html` feature), `opusdm-highlight`, GTK4 (`gtk::FileDialog`, `gio::spawn_blocking`).

**Spec:** `docs/superpowers/specs/2026-12-12-markdown-html-export-design.md`

## Global Constraints

- The on-screen Markdown rendering must not change: no edits to `crates/markdown/src/parse.rs`, `crates/markdown/src/tags.rs` or the rendering path of `MarkdownView`.
- Same Markdown options as the screen: `Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS`.
- Output: a folder `<name>/` with `index.html` (CSS inside) and, only when at least one picture is copied, `images/`.
- Picture names in `images/`: original file name with every character other than ASCII letters, digits, `.`, `-`, `_` turned into `_`; a clash with a different picture gets `-2`, `-3`... before the extension; the same source used twice is copied once. Web pictures (`http://`, `https://`), `data:` addresses and missing files keep their address (missing: logged).
- Relative links (`Tag::Link`) of a Markdown file get `../` in front; not touched: empty, `#anchor`, absolute paths (`/...`), anything with a scheme (`x:` before the first `/`, e.g. `https:`, `mailto:`, `file:`). EPUB links are never touched.
- Existing output folder: `index.html` and pictures of the same name are overwritten, nothing else is deleted. An existing non-folder at the output path is an error.
- Light theme only. Code colours: `opusdm_highlight::LIGHT_COLORS`, classes `Category::tag_name()` (`syn-*`).
- Every failure is logged with `opusdm_ipc::err_log!("viewer", ...)` (or `"markdown"` inside the markdown crate) and shown to the user: a requester in the window, stderr plus exit code 1 in the CLI. No silent return.
- CLI: `opusdm-viewer --export-html <file.md|book.epub> [-o <folder>]`; default output folder `<folder of the input>/<file stem>/`; on success the path of `index.html` is printed on stdout.
- `Ctrl+S` acts only when the current file is `MediaKind::Markdown` or `MediaKind::Ebook` and the `markdown` page of the stack is visible.
- No PDF, no export of source files, no Markdown -> EPUB, no Lister change, no picture download.
- Code rules of the repo: comments on every function, exit conditions first as one-liners, private helpers start with `_`, constants UPPERCASE, no long dash character, `CHANGES.md` updated in every task, commit + `git push` after every commit.

## Review Focus

- A picture whose address is percent-escaped (`my%20pic.png`) or sits in a parent folder (`../img/a.png`) must be copied, as the viewer shows it; covered by a test in Task 2.
- Two different pictures with the same file name (`a/x.png`, `b/x.png`) must both survive; covered in Task 2.
- A link like `other.md#part` or `docs/a b.pdf` gets `../`, while `#top`, `mailto:x@y`, `/etc/x` do not; covered in Task 2.
- The CLI on a missing input, a folder as input, or an output path that is an existing file must exit 1 with a message and write nothing; covered in Task 3.
- `Ctrl+S` while the search entry or the PDF page entry has the focus, or on an image/PDF/source file, must do nothing new (the old behaviour stays); checked by hand in Task 4.

---

### Task 1: HTML page from Markdown (`opusdm_markdown::html`)

**Files:**
- Modify: `crates/markdown/Cargo.toml` (`pulldown-cmark = { version = "0.13", default-features = false, features = ["html"] }`)
- Create: `crates/markdown/src/html.rs`
- Modify: `crates/markdown/src/lib.rs` (`pub mod html;` and `pub use html::{to_html, HtmlDoc, ImageCopy, ImageFrom, IMAGES_DIR};`)
- Modify: `CHANGES.md`

**Interfaces:**
- Produces, in `crates/markdown/src/html.rs` (`glib` is `gtk4::glib`):
  - `pub const IMAGES_DIR: &str = "images";`
  - `pub enum ImageFrom { Book(String), File(PathBuf) }` (book picture key, or file on disk), `#[derive(Debug, Clone, PartialEq, Eq, Hash)]`
  - `pub struct ImageCopy { pub from: ImageFrom, pub name: String }` (`name`: file name inside `images/`), same derives
  - `pub struct HtmlDoc { pub html: String, pub images: Vec<ImageCopy> }`, `#[derive(Debug)]`
  - `pub fn to_html(source: &str, base: &Path, fallback_title: &str, book_pictures: &HashMap<String, glib::Bytes>, prefix_links: bool) -> HtmlDoc`
  In this task addresses and links pass through untouched and `images` is always empty; Task 2 fills them in.

- [ ] **Step 1: Write the failing tests** in `html.rs` `mod tests` (helper `fn page(md: &str) -> String { to_html(md, Path::new("/nowhere"), "Fallback", &HashMap::new(), false).html }`):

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
Add an `Unreleased` entry to `CHANGES.md`: "markdown: `to_html` builds a standalone HTML page (tables, task lists, highlighted code); raw HTML passes through, its pictures are not copied".

```bash
git add crates/markdown/Cargo.toml crates/markdown/src/html.rs crates/markdown/src/lib.rs Cargo.lock CHANGES.md
git commit -m "markdown: build a standalone HTML page from Markdown"
git push
```

---

### Task 2: Pictures to copy and relative links

**Files:**
- Modify: `crates/markdown/src/html.rs`
- Modify: `crates/markdown/Cargo.toml` (`[dev-dependencies] tempfile.workspace = true`)
- Modify: `CHANGES.md`

**Interfaces:**
- Consumes: `to_html`, `HtmlDoc`, `ImageCopy`, `ImageFrom`, `IMAGES_DIR` from Task 1.
- Produces: same signature; image addresses become `images/<name>` with one `ImageCopy` per distinct source, in order of first use; links get `../` when `prefix_links` is true.

- [ ] **Step 1: Write the failing tests** (helper `fn doc(md: &str, base: &Path, book: &HashMap<String, glib::Bytes>, prefix: bool) -> HtmlDoc { to_html(md, base, "t", book, prefix) }`):

```rust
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
    for sub in ["a", "b"] { std::fs::create_dir(dir.path().join(sub)).unwrap(); std::fs::write(dir.path().join(sub).join("x.png"), b"P").unwrap(); }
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
```

- [ ] **Step 2: Run the tests, they fail**

Run: `cargo test -p opusdm-markdown html::`
Expected: the six new tests FAIL.

- [ ] **Step 3: Implement**

- `fn _picture_source(url: &str, base: &Path, book: &HashMap<String, glib::Bytes>) -> Option<ImageFrom>`: `None` for `data:` or an address with a scheme; name = `glib::Uri::unescape_string(url, None)` (the same lookup as `MarkdownView::_picture`); `Book(name)` when `book` has it, else `File(base.join(name))` when that `is_file()`, else `err_log!("markdown", "picture {url} not found, its address is kept")` and `None`.
- `fn _safe_name(name: &str) -> String` (characters outside `[A-Za-z0-9._-]` -> `_`, empty -> `image`) and a small `Namer` keeping `HashMap<ImageFrom, String>` plus the set of used names (`Hash` on `ImageFrom` comes from Task 1), adding `-2`, `-3`... before the extension on a clash.
- `fn _is_relative_link(url: &str) -> bool`: false for empty, `#...`, `/...`, or a `:` before the first `/` (or anywhere when there is no `/`); prefix `../` when `prefix_links` and true.
- Rewrite `Tag::Image { dest_url, .. }` and `Tag::Link { dest_url, .. }` events before `push_html`.

- [ ] **Step 4: Run the tests, they pass**

Run: `cargo test -p opusdm-markdown`
Expected: PASS.

- [ ] **Step 5: Clippy and commit**

Run: `cargo clippy -p opusdm-markdown --all-targets -- -D warnings`.
`CHANGES.md`: "markdown: HTML export lists the pictures to copy into `images/` and prefixes relative links with `../`".

```bash
git add crates/markdown/Cargo.toml crates/markdown/src/html.rs Cargo.lock CHANGES.md
git commit -m "markdown: pictures folder and relative links for the HTML export"
git push
```

---

### Task 3: Write the folder and `--export-html` on the command line

**Files:**
- Create: `crates/viewer/src/export.rs`
- Modify: `crates/viewer/src/args.rs`, `crates/viewer/src/main.rs` (`mod export;` and the early branch), `crates/viewer/src/markdown_view.rs` (`MAX_BYTES` becomes `pub(crate)`)
- Modify: `CHANGES.md`

**Interfaces:**
- Consumes: `opusdm_markdown::{to_html, HtmlDoc, ImageCopy, ImageFrom, IMAGES_DIR}`; `crate::epub::open(path) -> Result<Book, String>` (`Book { markdown, pictures }`); test helper `crate::epub::tests::sample_epub(dir) -> PathBuf` (cover stored as `OEBPS/img/cover.png`, bytes `PNGDATA`).
- Produces:
  - `args::Args` gains `pub export: Option<Export>`; `#[derive(Debug, PartialEq, Eq)] pub struct Export { pub input: String, pub output: Option<String> }`; constant `EXPORT_FLAG: &str = "--export-html"`; `-o <folder>` only valid with it.
  - `export::default_output(input: &Path) -> PathBuf`: `<parent>/<file stem>`.
  - `export::write_doc(dir: &Path, doc: &HtmlDoc, book: &HashMap<String, glib::Bytes>) -> Result<PathBuf, String>`: blocking; error when `dir` exists and is not a folder; `create_dir_all(dir)`; `images/` created only when `doc.images` is not empty; each picture copied (`std::fs::copy` for `File`, `std::fs::write` for `Book`); a picture that fails is logged with `err_log!` and the export goes on; `index.html` written last; returns the path of `index.html`.
  - `export::export_file(input: &Path, output: &Path) -> Result<PathBuf, String>`: blocking; `.epub` (case-insensitive) through `epub::open` with `prefix_links = false`, else the file read (size limit `MAX_BYTES` of `markdown_view.rs`) and decoded with `crate::text_decode::decode_text`, `prefix_links = true`; `base` = parent of the input; title fallback = file stem; then `write_doc`.

- [ ] **Step 1: Write the failing tests**

In `args.rs`:

```rust
#[test]
fn export_takes_one_input_and_an_optional_output() {
    assert_eq!(p(&["--export-html", "a.md"]).unwrap().export, Some(Export { input: "a.md".into(), output: None }));
    assert_eq!(p(&["--export-html", "a.md", "-o", "out"]).unwrap().export, Some(Export { input: "a.md".into(), output: Some("out".into()) }));
    assert!(p(&["--export-html"]).is_err());
    assert!(p(&["--export-html", "a.md", "b.md"]).is_err());
    assert!(p(&["--export-html", "a.md", "-o"]).is_err());
    assert!(p(&["a.md", "-o", "out"]).is_err());
    assert!(p(&["--export-html", "a.md", "--sidecar"]).is_err());
}
```

In `export.rs` (`tempfile` is already a dev-dependency of the viewer):

```rust
#[test]
fn the_default_output_is_a_folder_named_after_the_file() {
    assert_eq!(default_output(Path::new("/d/notes.md")), PathBuf::from("/d/notes"));
    assert_eq!(default_output(Path::new("/d/book.EPUB")), PathBuf::from("/d/book"));
}

#[test]
fn a_markdown_file_becomes_a_folder_with_index_and_images() {
    let dir = tempfile::tempdir().unwrap();
    let md = dir.path().join("n.md");
    std::fs::write(dir.path().join("p.png"), b"PNG").unwrap();
    std::fs::write(&md, "# Notes\n\n![p](p.png) [x](x.md)\n").unwrap();
    let index = export_file(&md, &dir.path().join("n")).unwrap();
    assert_eq!(index, dir.path().join("n/index.html"));
    let html = std::fs::read_to_string(&index).unwrap();
    assert!(html.contains("<title>Notes</title>") && html.contains("src=\"images/p.png\"") && html.contains("href=\"../x.md\""));
    assert_eq!(std::fs::read(dir.path().join("n/images/p.png")).unwrap(), b"PNG");
}

#[test]
fn no_pictures_no_images_folder_and_other_files_survive() {
    let dir = tempfile::tempdir().unwrap();
    let (md, out) = (dir.path().join("n.md"), dir.path().join("n"));
    std::fs::write(&md, "text").unwrap();
    std::fs::create_dir(&out).unwrap();
    std::fs::write(out.join("keep.txt"), b"k").unwrap();
    export_file(&md, &out).unwrap();
    assert!(!out.join("images").exists());
    assert!(out.join("keep.txt").exists());
}

#[test]
fn a_book_becomes_a_folder_with_its_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let index = export_file(&crate::epub::tests::sample_epub(dir.path()), &dir.path().join("b")).unwrap();
    assert!(std::fs::read_to_string(&index).unwrap().contains("Chapter One"));
    assert_eq!(std::fs::read(dir.path().join("b/images/cover.png")).unwrap(), b"PNGDATA");
}

#[test]
fn errors_name_the_path_and_write_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("x");
    assert!(export_file(&dir.path().join("nope.md"), &out).unwrap_err().contains("nope.md"));
    assert!(export_file(dir.path(), &out).is_err());
    assert!(!out.exists());
    let md = dir.path().join("n.md");
    std::fs::write(&md, "x").unwrap();
    std::fs::write(&out, b"a file").unwrap();
    assert!(export_file(&md, &out).unwrap_err().contains("not a folder"));
}
```

- [ ] **Step 2: Run the tests, they fail**

Run: `cargo test -p opusdm-viewer export`
Expected: FAIL to compile.

- [ ] **Step 3: Implement**

- `args::parse`: recognise `EXPORT_FLAG` and `-o <folder>`; with export: exactly one target, no `--sidecar`, `-o` needs a value; `-o` without export is an error. Errors carry the usage; extend `USAGE` with `opusdm-viewer --export-html <file.md|book.epub> [-o folder]`.
- `main`: right after `args::parse`, `if let Some(export) = parsed.export` call `export::export_file(input, output or default_output(input))` before any GTK call: on `Ok(index)` print `index` on stdout and return `ExitCode::SUCCESS`; on `Err(msg)` `err_log!("viewer", "{msg}")`, `eprintln!("opusdm-viewer: {msg}")`, return `ExitCode::from(1)`. The `check_target` loop stays for the normal path.
- Error messages include the path (`"cannot read {path}: {e}"`, `"cannot write {path}: {e}"`, `"{path}: not a file"`, `"{path}: exists and is not a folder"`).

- [ ] **Step 4: Run the tests, they pass, and run the real binary**

Run: `cargo test -p opusdm-viewer` (expected: PASS, old tests unchanged).
Run: `cargo build -p opusdm-viewer && ./target/debug/opusdm-viewer --export-html README.md -o /tmp/claude-1000/s/921084380820/scratchpad/readme; echo $?` (expected: path of `index.html` printed, `0`; open it in Firefox and look at it, pictures included).
Run: `env -u DISPLAY -u WAYLAND_DISPLAY ./target/debug/opusdm-viewer --export-html README.md -o /tmp/claude-1000/s/921084380820/scratchpad/r2; echo $?` (expected: `0`, no display needed).
Run: `./target/debug/opusdm-viewer --export-html /nope.md; echo $?` (expected: message on stderr, `1`).

- [ ] **Step 5: Clippy and commit**

Run: `cargo clippy -p opusdm-viewer --all-targets -- -D warnings`.
`CHANGES.md`: the new CLI flags and what was verified by hand.

```bash
git add crates/viewer/src/export.rs crates/viewer/src/args.rs crates/viewer/src/main.rs crates/viewer/src/markdown_view.rs CHANGES.md
git commit -m "viewer: --export-html converts Markdown and EPUB to an HTML folder"
git push
```

---

### Task 4: `Ctrl+S` in the viewer window

**Files:**
- Modify: `crates/viewer/src/markdown_view.rs`
- Modify: `crates/viewer/src/window.rs`
- Modify: `CHANGES.md`

**Interfaces:**
- Consumes: `opusdm_markdown::to_html`, `export::default_output`, `export::write_doc` (Task 3).
- Produces:
  - `MarkdownView` keeps `source: RefCell<String>` and `is_book: Cell<bool>`, set in `show` / `show_book` (one extra line each, rendering unchanged).
  - `pub struct ExportInput { pub markdown: String, pub base: PathBuf, pub pictures: HashMap<String, glib::Bytes>, pub is_book: bool }` and `pub fn export_input(&self) -> ExportInput` on `MarkdownView` (clones of what is on screen).

- [ ] **Step 1: Write the failing test** in `markdown_view.rs` (it returns early when `gtk::init()` fails, so it runs only where a display exists):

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
    assert!(input.pictures.is_empty() && !input.is_book);
}
```

- [ ] **Step 2: Run it, it fails**

Run: `cargo test -p opusdm-viewer the_shown_text_is_kept`
Expected: FAIL to compile.

- [ ] **Step 3: Implement**

- `MarkdownView`: the two fields and `export_input`.
- `window.rs` `_wire_keys`: after the `_pdf_key` line and before the Ctrl/Alt filter, `if ctrl && matches!(k, gdk::Key::s | gdk::Key::S) && this._can_export() { this._ask_export(); return glib::Propagation::Stop; }`. Every other key keeps its current path.
- `fn _can_export(&self) -> bool`: current kind is `Markdown` or `Ebook` and `self.stack.visible_child_name()` is `"markdown"`.
- `fn _ask_export(self: &Rc<Self>)`: `gtk::FileDialog` titled "Export as HTML", initial folder and name from `export::default_output(current path)`; same structure as `crates/player/src/snapshot.rs` (dismissed: return quietly, it is the user's choice; other dialog error: log + requester). The chosen path is the output folder. Take `self.markdown.export_input()` on the GTK thread, then `gio::spawn_blocking` runs `to_html(..., prefix_links = !is_book)` + `write_doc`; the result comes back with `glib::spawn_future_local`, holding the window by `Rc::downgrade` and logging with `err_log!` when the upgrade fails (CLAUDE.md rule 2). Report with `opusdm_ui::requester(&window, "Export", ..., None, &[("OK", true)], |_| {})`: "Saved <index.html path>" or "Cannot export: <error>" (the error also through `err_log!`).

- [ ] **Step 4: Run tests and the real app**

Run: `cargo test -p opusdm-viewer && cargo clippy -p opusdm-viewer --all-targets -- -D warnings` (expected: PASS, no warnings).
Run the sandbox under `dbus-run-session` (the file dialog is a portal) with `run-x11.sh` and check by hand:
- a `.md` with a table, code, a local picture and a relative link: `Ctrl+S`, save, open `index.html` in Firefox: table, colours, picture and link work;
- an `.epub`: `Ctrl+S` while loading does nothing, after loading it exports with the cover in `images/`;
- `Ctrl+S` on a picture, a PDF and a source file: nothing happens; `Ctrl+F`, `Ctrl+C`, F3, `s` (slideshow), arrows still work on a Markdown file;
- `Ctrl+S` with the search entry focused: no dialog;
- cancel the dialog: nothing written, no message;
- save into a read-only folder: error requester and a line in the log.
Then `scripts/live-update.sh --all` only after asking the owner (needs sudo); otherwise write in `CHANGES.md` that the live session was not checked.

- [ ] **Step 5: Commit**

`CHANGES.md`: the key, and exactly which checks were done by hand and which were not.

```bash
git add crates/viewer/src/markdown_view.rs crates/viewer/src/window.rs CHANGES.md
git commit -m "viewer: Ctrl+S exports the Markdown or EPUB on screen as an HTML folder"
git push
```
