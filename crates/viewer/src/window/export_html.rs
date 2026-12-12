//! Ctrl+S: the Markdown file or EPUB book on screen saved as a folder holding
//! `index.html` and `images/`. The dialog asks for the folder; the pictures
//! are copied and the page written on a worker; the result is shown in a
//! requester. See `docs/superpowers/specs/2026-12-12-markdown-html-export-design.md`.

use super::State;
use crate::export::{default_output, output_for_choice, write_doc};
use crate::kind::MediaKind;
use gtk4 as gtk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use opusdm_markdown::to_html;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Page of the stack that shows Markdown files and EPUB books.
const MARKDOWN_PAGE: &str = "markdown";

impl State {
    /// True when the text on screen can be exported: a Markdown file or an
    /// EPUB book, already shown (a book still loading is not: the view still
    /// holds the previous text).
    pub(super) fn _can_export(&self) -> bool {
        let Some((path, kind)) = self._current() else { return false };
        matches!(kind, MediaKind::Markdown | MediaKind::Ebook) && self.stack.visible_child_name().as_deref() == Some(MARKDOWN_PAGE) && self.markdown.is_showing(&path)
    }

    /// Ask for the output folder, proposed next to the file and named after
    /// it, then export there. A dismissed dialog does nothing.
    pub(super) fn _ask_export(self: &Rc<Self>) {
        let Some((path, _)) = self._current() else { return opusdm_ipc::err_log!("viewer", "export asked with no file on screen") };
        let proposed = default_output(&path);
        let dialog = gtk::FileDialog::builder().title("Export as HTML").modal(true).build();
        if let Some(name) = proposed.file_name() { dialog.set_initial_name(Some(&name.to_string_lossy())); }
        if let Some(dir) = proposed.parent().filter(|d| d.is_dir()) { dialog.set_initial_folder(Some(&gio::File::for_path(dir))); }
        let this = self.clone();
        dialog.save(Some(&self.window), gio::Cancellable::NONE, move |result| {
            let file = match result {
                Ok(f) => f,
                Err(e) if e.matches(gtk::DialogError::Dismissed) => return,
                Err(e) => return this._export_failed(&format!("the save dialog failed: {e}")),
            };
            let Some(folder) = file.path() else { return this._export_failed("the chosen location is not a local folder") };
            this._export_to(&path, output_for_choice(&path, &folder));
        });
    }

    /// Write the text on screen (read from `path`) into `folder` on a worker
    /// and report the result.
    fn _export_to(self: &Rc<Self>, path: &Path, folder: PathBuf) {
        // The dialog is modal but a Sidecar can get a new file meanwhile.
        if !self.markdown.is_showing(path) { return self._export_failed(&format!("{} is no longer on screen", path.display())); }
        let input = self.markdown.export_input();
        let title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let handle = gio::spawn_blocking(move || {
            let doc = to_html(&input.markdown, &input.base, &title, &input.pictures, !input.is_book);
            write_doc(&folder, &doc, &input.pictures)
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = handle.await.unwrap_or_else(|_| Err("the export worker stopped".to_string()));
            let Some(this) = weak.upgrade() else {
                return opusdm_ipc::err_log!("viewer", "the window closed before the export ended: {result:?}");
            };
            match result {
                Ok(index) => opusdm_ui::requester(&this.window, "Export", &format!("Saved {}", index.display()), None, &[("OK", true)], |_| {}),
                Err(e) => this._export_failed(&e),
            }
        });
    }

    /// Log and show an export failure.
    fn _export_failed(&self, message: &str) {
        opusdm_ipc::err_log!("viewer", "cannot export as HTML: {message}");
        opusdm_ui::requester(&self.window, "Export", &format!("Cannot export: {message}"), None, &[("OK", true)], |_| {});
    }
}
