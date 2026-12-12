# Markdown to HTML export - design

Date: 2026-12-12. Status: approved (pictures folder: revised the same day).

## Intent

Use the viewer as a Markdown -> HTML converter: open a `.md` and save it as a
clean, standalone HTML document, or convert from the command line for scripts.
The output is a real document to use outside the viewer, not a copy of the
GTK rendering.

## Goals

- Output is a folder named after the document, holding `index.html` and,
  when the document has pictures, `images/`:
  `notes/index.html`, `notes/images/schema.png`.
- Viewer: `Ctrl+S` on a Markdown file or an EPUB book opens a save dialog;
  the proposed name is the file stem in the folder of the file, and the name
  typed becomes the output folder.
- Command line: `opusdm-viewer --export-html <file.md|book.epub> [-o <folder>]`,
  no window, exit code 0 on success, non zero with a message on stderr on
  error. Default output folder: `<folder of the input>/<stem>/`.
- CSS inside `index.html`. Local and book pictures copied into `images/`
  (name kept, made safe: characters other than letters, digits, `.`, `-`,
  `_` become `_`; a clash gets `-2`, `-3`... before the extension; the same
  picture used twice is copied once). Web pictures stay links, not
  downloaded. A missing picture keeps its address and is logged.
- Relative links of a Markdown file (not `#anchor`, not absolute, not
  `scheme:`) get `../` in front, so they still work while the output folder
  stays next to the original. EPUB links are left as they are.
- An existing output folder: `index.html` and pictures of the same name are
  overwritten, nothing else is deleted. An existing file with the folder name
  is an error.
- EPUB books: the Markdown the viewer already makes from the book
  (`epub::open` -> `Book`) is exported the same way; its pictures come from
  `Book::pictures` (memory) instead of the disk.
- Same Markdown flavour as the screen: tables, strikethrough, task lists.
- Code blocks highlighted with `opusdm-highlight` (`<span class="syn-...">`
  with matching CSS).

## Non-goals

- PDF (explicitly postponed).
- Export of source files.
- Markdown -> EPUB (writing books).
- Lister integration (the CLI can be wired later as a user function).
- Dark theme for the output.

## Anti-goals

- Any change to how Markdown is shown on screen: `parse.rs`, the tags and
  `MarkdownView` rendering stay untouched.
- Silent failure: every error (unreadable file, missing picture, write error)
  is logged with `err_log!` and shown to the user (dialog/message in the
  viewer, stderr in the CLI).

## Approaches

- **A. pulldown-cmark HTML generator (chosen by the owner).** Enable the
  `html` feature, walk the events once to rewrite pictures and code blocks,
  push the rest to `pulldown_cmark::html::push_html`.
- B. Chrome headless for PDF: dropped, no PDF for now.
- Pictures embedded as `data:` URIs: first chosen, then replaced by the
  owner with the `images/` folder.
- C. HTML built from our own `Run` list: rejected, the runs are made for a
  `TextView` (box-drawn tables, monospace) and would give a worse document.

## Design

- `crates/markdown/src/html.rs` (new, pure, unit tested):
  `to_html(source, base, fallback_title, book_pictures, prefix_links) -> HtmlDoc`:
  the page text plus the list of pictures to copy (where from, name in
  `images/`). No writing: the viewer writes the folder.
  - Same `Options` as `parse` (tables, strikethrough, task lists).
  - Code block events: replaced by highlighted `<pre><code>` HTML.
  - Image events: looked up first in the book pictures, else a relative or
    absolute local file; either way the address becomes `images/<name>`;
    a missing file keeps its original address and is logged.
  - Raw HTML of the Markdown passes through (same as pulldown-cmark).
  - Page: `<!DOCTYPE html>`, `<meta charset="utf-8">`, `<title>`, embedded
    light CSS (readable width, tables with borders, code background).
  - Title: text of the first heading, else the file name.
- `crates/viewer`: `Ctrl+S` only when a Markdown file or an EPUB book (not
  a source file) is shown; the viewer keeps the source text and pictures of
  what it shows so the export does not read the file again; `gtk::FileDialog` save; the work (copy pictures, write) off the
  GTK thread; result reported.
- `crates/viewer/src/args.rs` + `main.rs`: `--export-html` and `-o`; the
  kind comes from the extension (`.epub` -> `epub::open`, else read as
  Markdown); the export runs before GTK starts, so no window and no display
  needed.

## Left to the builder

- Exact CSS values.
- How the viewer reports success/failure (reuse whatever message surface the
  viewer already has).
