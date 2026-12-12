//! Export of a Markdown file or an EPUB book as a folder holding
//! `index.html` and, when the text has pictures, `images/`. Used by
//! `--export-html` on the command line and by Ctrl+S in the window.
//! See `docs/superpowers/specs/2026-12-12-markdown-html-export-design.md`.

use gtk4::glib;
use opusdm_markdown::{to_html, HtmlDoc, ImageFrom, IMAGES_DIR};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Name of the page inside the output folder.
const INDEX: &str = "index.html";
/// Extension of the books, read with `epub::open`.
const EPUB_EXT: &str = "epub";

/// Default output folder of `input`: next to it, named after its stem.
pub fn default_output(input: &Path) -> PathBuf {
    let stem = input.file_stem().map(|s| s.to_os_string()).unwrap_or_else(|| "export".into());
    input.parent().unwrap_or(Path::new("")).join(stem)
}

/// The output folder for the location `chosen` in the save dialog while
/// `input` is on screen. The GTK file chooser completes the proposed name
/// into the file itself (`notes` -> `notes.md`): that choice means the
/// default folder, so the file is never taken as the output.
pub fn output_for_choice(input: &Path, chosen: &Path) -> PathBuf {
    if chosen == input { return default_output(input); }
    chosen.to_path_buf()
}

/// Read `input` (a Markdown file or an EPUB book) and write it as HTML into
/// the folder `output`; the path of `index.html`. Blocking.
pub fn export_file(input: &Path, output: &Path) -> Result<PathBuf, String> {
    if !input.is_file() { return Err(format!("{}: not a file", input.display())); }
    let base = input.parent().unwrap_or(Path::new("")).to_path_buf();
    let title = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let is_book = input.extension().is_some_and(|e| e.eq_ignore_ascii_case(EPUB_EXT));
    let (markdown, pictures) = if is_book {
        let book = crate::epub::open(input).map_err(|e| format!("cannot read {}: {e}", input.display()))?;
        (book.markdown, book.pictures)
    } else {
        (_read_markdown(input)?, HashMap::new())
    };
    let doc = to_html(&markdown, &base, &title, &pictures, !is_book);
    write_doc(output, &doc, &pictures)
}

/// The text of the Markdown file at `path`, with the size limit of the view.
fn _read_markdown(path: &Path) -> Result<String, String> {
    let size = std::fs::metadata(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?.len();
    let limit = crate::markdown_view::MAX_BYTES;
    if size > limit { return Err(format!("{}: the file is too big ({} MiB, the limit is {} MiB)", path.display(), size / (1024 * 1024), limit / (1024 * 1024))); }
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(crate::text_decode::decode_text(&bytes))
}

/// True when a picture of `doc` comes from `dir/images/`: copying into it
/// could empty that picture (a file copied onto itself) or replace it with
/// another one of the same name before it is read.
fn _overwrites_a_source(dir: &Path, doc: &HtmlDoc) -> bool {
    let Ok(images) = dir.join(IMAGES_DIR).canonicalize() else { return false };
    doc.images.iter().any(|image| match &image.from {
        ImageFrom::File(path) => path.canonicalize().is_ok_and(|p| p.starts_with(&images)),
        ImageFrom::Book(_) => false,
    })
}

/// Write `doc` into the folder `dir`: its pictures into `images/` (from
/// `book` or from disk), then `index.html`, whose path is returned. Files
/// already in `dir` stay; a picture that cannot be copied is logged and the
/// export goes on. Blocking.
pub fn write_doc(dir: &Path, doc: &HtmlDoc, book: &HashMap<String, glib::Bytes>) -> Result<PathBuf, String> {
    if dir.exists() && !dir.is_dir() { return Err(format!("{}: exists and is not a folder", dir.display())); }
    if _overwrites_a_source(dir, doc) { return Err(format!("{}: its {IMAGES_DIR} folder holds pictures of the text, choose another folder", dir.display())); }
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    if !doc.images.is_empty() {
        let images = dir.join(IMAGES_DIR);
        std::fs::create_dir_all(&images).map_err(|e| format!("cannot create {}: {e}", images.display()))?;
        for image in &doc.images {
            let target = images.join(&image.name);
            let copied = match &image.from {
                ImageFrom::File(path) => std::fs::copy(path, &target).map(|_| ()).map_err(|e| format!("{}: {e}", path.display())),
                ImageFrom::Book(key) => match book.get(key) {
                    Some(bytes) => std::fs::write(&target, bytes).map_err(|e| format!("{key}: {e}")),
                    None => Err(format!("{key}: not in the book")),
                },
            };
            if let Err(e) = copied { opusdm_ipc::err_log!("viewer", "cannot copy picture to {}: {e}", target.display()); }
        }
    }
    let index = dir.join(INDEX);
    std::fs::write(&index, &doc.html).map_err(|e| format!("cannot write {}: {e}", index.display()))?;
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_output_is_a_folder_named_after_the_file() {
        assert_eq!(default_output(Path::new("/d/notes.md")), PathBuf::from("/d/notes"));
        assert_eq!(default_output(Path::new("/d/book.EPUB")), PathBuf::from("/d/book"));
    }

    #[test]
    fn choosing_the_file_itself_means_its_default_folder() {
        let input = Path::new("/d/notes.md");
        assert_eq!(output_for_choice(input, Path::new("/d/notes.md")), PathBuf::from("/d/notes"));
        assert_eq!(output_for_choice(input, Path::new("/d/other")), PathBuf::from("/d/other"));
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

    #[test]
    fn exporting_over_the_pictures_of_the_text_is_refused_and_they_stay() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("images")).unwrap();
        std::fs::create_dir_all(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("images/x.png"), b"REAL").unwrap();
        std::fs::write(dir.path().join("a/x.png"), b"OTHER").unwrap();
        let md = dir.path().join("n.md");
        std::fs::write(&md, "![1](a/x.png) ![2](images/x.png)").unwrap();
        assert!(export_file(&md, dir.path()).unwrap_err().contains("pictures of the text"));
        assert_eq!(std::fs::read(dir.path().join("images/x.png")).unwrap(), b"REAL");
        assert!(!dir.path().join("index.html").exists());
    }
}
