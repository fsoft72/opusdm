# Markdown to HTML export - design

Date: 2026-12-12. Status: approved.

## Intent

Use the viewer as a Markdown -> HTML converter: open a `.md` and save it as a
clean, standalone HTML document, or convert from the command line for scripts.
The output is a real document to use outside the viewer, not a copy of the
GTK rendering.

## Goals

- Viewer: `Ctrl+S` on a Markdown file or an EPUB book opens a save dialog
  (default: same folder, same name, `.html`) and writes the HTML.
- Command line: `opusdm-viewer --export-html <file.md|book.epub> [-o <out.html>]`, no
  window, exit code 0 on success, non zero with a message on stderr on error.
  Default output: the same path with `.html`.
- One self-contained file: CSS inside, local pictures embedded as `data:` URIs,
  web pictures and links left as they are.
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
- C. HTML built from our own `Run` list: rejected, the runs are made for a
  `TextView` (box-drawn tables, monospace) and would give a worse document.

## Design

- `crates/markdown/src/html.rs` (new, pure, unit tested):
  `to_html(source: &str, base: &Path, title: &str, pictures: &HashMap<String, glib::Bytes>) -> String`
  (`pictures` empty for a Markdown file, the book pictures for an EPUB).
  - Same `Options` as `parse` (tables, strikethrough, task lists).
  - Code block events: replaced by highlighted `<pre><code>` HTML.
  - Image events: looked up first in `pictures` (book), else a relative or
    absolute local path read from disk; either way embedded as base64 `data:` URI; a missing/unreadable file keeps its
    original address and is logged.
  - Raw HTML of the Markdown passes through (same as pulldown-cmark).
  - Page: `<!DOCTYPE html>`, `<meta charset="utf-8">`, `<title>`, embedded
    light CSS (readable width, tables with borders, code background).
  - Title: text of the first heading, else the file name.
- `crates/viewer`: `Ctrl+S` only when a Markdown file or an EPUB book (not
  a source file) is shown; the viewer keeps the source text and pictures of
  what it shows so the export does not read the file again; `gtk::FileDialog` save; the work (read pictures, write) off the
  GTK thread; result reported.
- `crates/viewer/src/args.rs` + `main.rs`: `--export-html` and `-o`; the
  kind comes from the extension (`.epub` -> `epub::open`, else read as
  Markdown); the export runs before GTK starts, so no window and no display
  needed.

## Left to the builder

- Exact CSS values.
- How the viewer reports success/failure (reuse whatever message surface the
  viewer already has).
- Size limit for embedded pictures (reuse the viewer limits if sensible).
