//! The bar over a PDF: the button that opens and closes the page panel, the
//! previous / next page buttons with the page field between them, the
//! search field with its previous / next buttons and the match count; the
//! fit, zoom buttons and the dark switch of a text document.

use gtk4 as gtk;
use gtk::prelude::*;

/// Widgets of the bar; the window connects their signals.
pub struct PdfBar {
    pub root: gtk::Box,
    pub pages: gtk::ToggleButton,
    /// Continuous view (pages one under the other) or one page at a time.
    pub continuous: gtk::ToggleButton,
    /// Previous / next page of a PDF.
    pub page_prev: gtk::Button,
    pub page_next: gtk::Button,
    /// The page on screen (1-based), typed to jump to another page, and ` / count` after it.
    pub page_entry: gtk::Entry,
    pub page_total: gtk::Label,
    pub entry: gtk::SearchEntry,
    pub prev: gtk::Button,
    pub next: gtk::Button,
    pub status: gtk::Label,
    /// The whole page of a PDF in the window.
    pub fit: gtk::Button,
    /// Font size of a text document, zoom of a PDF page.
    pub zoom_out: gtk::Button,
    pub zoom_in: gtk::Button,
    /// Dark / light switch of a text document; shown for Markdown and source texts only.
    pub dark_box: gtk::Box,
    pub dark: gtk::Switch,
    /// Save the Markdown file or EPUB book as an HTML folder (as Ctrl+S);
    /// shown only while one is on screen.
    pub export: gtk::Button,
}

impl PdfBar {
    /// Build the bar, hidden until a PDF shows.
    pub fn new() -> PdfBar {
        let pages = gtk::ToggleButton::with_label("Pages");
        pages.set_focusable(false);
        pages.set_tooltip_text(Some("Show or hide the page panel (F9)"));
        let continuous = gtk::ToggleButton::new();
        continuous.set_icon_name("view-continuous-symbolic");
        continuous.set_active(true);
        continuous.set_focusable(false);
        continuous.set_tooltip_text(Some("Pages one under the other, or one page at a time (C)"));
        let page_prev = gtk::Button::from_icon_name("go-previous-symbolic");
        page_prev.set_focusable(false);
        page_prev.set_tooltip_text(Some("Previous page (Page Up)"));
        let page_next = gtk::Button::from_icon_name("go-next-symbolic");
        page_next.set_focusable(false);
        page_next.set_tooltip_text(Some("Next page (Page Down)"));
        let page_entry = gtk::Entry::new();
        page_entry.set_width_chars(4);
        page_entry.set_max_width_chars(6);
        EntryExt::set_alignment(&page_entry, 1.0);
        page_entry.set_input_purpose(gtk::InputPurpose::Digits);
        page_entry.set_tooltip_text(Some("Page on screen: type a number and press Enter to go there"));
        let page_total = gtk::Label::new(None);
        page_total.add_css_class("dim-label");
        let entry = gtk::SearchEntry::new();
        entry.set_placeholder_text(Some("Find in document (Ctrl+F)"));
        entry.set_width_chars(28);
        let prev = gtk::Button::from_icon_name("go-up-symbolic");
        prev.set_focusable(false);
        prev.set_tooltip_text(Some("Previous match (Shift+Enter, Shift+F3)"));
        let next = gtk::Button::from_icon_name("go-down-symbolic");
        next.set_focusable(false);
        next.set_tooltip_text(Some("Next match (Enter, F3)"));
        let status = gtk::Label::new(None);
        status.set_width_chars(10);
        status.set_xalign(0.0);
        let fit = gtk::Button::from_icon_name("zoom-fit-best-symbolic");
        fit.set_focusable(false);
        fit.set_tooltip_text(Some("Fit the page in the window (0)"));
        let zoom_out = gtk::Button::from_icon_name("zoom-out-symbolic");
        zoom_out.set_focusable(false);
        zoom_out.set_tooltip_text(Some("Smaller text, or zoom out of the page"));
        let zoom_in = gtk::Button::from_icon_name("zoom-in-symbolic");
        zoom_in.set_focusable(false);
        zoom_in.set_tooltip_text(Some("Bigger text, or zoom in on the page"));
        let dark = gtk::Switch::new();
        dark.set_focusable(false);
        dark.set_valign(gtk::Align::Center);
        dark.set_tooltip_text(Some("Dark or light document (the window is not changed)"));
        let dark_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        dark_box.append(&gtk::Label::new(Some("Dark")));
        dark_box.append(&dark);
        dark_box.set_visible(false);
        let export = gtk::Button::with_label("Export HTML");
        export.set_focusable(false);
        export.set_tooltip_text(Some("Save as a folder with index.html and images/ (Ctrl+S)"));
        export.set_visible(false);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        root.add_css_class("viewer-pdf-bar");
        for widget in [pages.upcast_ref::<gtk::Widget>(), continuous.upcast_ref(), page_prev.upcast_ref(), page_entry.upcast_ref(), page_total.upcast_ref(), page_next.upcast_ref(), spacer.upcast_ref(), fit.upcast_ref(), zoom_out.upcast_ref(), zoom_in.upcast_ref(), dark_box.upcast_ref(), export.upcast_ref(), entry.upcast_ref(), prev.upcast_ref(), next.upcast_ref(), status.upcast_ref()] {
            root.append(widget);
        }
        root.set_visible(false);
        PdfBar { root, pages, continuous, page_prev, page_next, page_entry, page_total, entry, prev, next, status, fit, zoom_out, zoom_in, dark_box, dark, export }
    }

    /// True while the keyboard focus is in the search field.
    pub fn entry_has_focus(&self, window: &gtk::ApplicationWindow) -> bool {
        _has_focus(window, self.entry.upcast_ref())
    }

    /// True while the keyboard focus is in the page field.
    pub fn page_entry_has_focus(&self, window: &gtk::ApplicationWindow) -> bool {
        _has_focus(window, self.page_entry.upcast_ref())
    }

    /// Show page `page` (0-based) of `count` in the page field; empty while
    /// the count is not known yet. `keep_typed` leaves the text being typed.
    pub fn show_page(&self, page: usize, count: usize, keep_typed: bool) {
        self.page_total.set_text(&if count == 0 { String::new() } else { format!("/ {count}") });
        if keep_typed { return; }
        self.page_entry.set_text(&if count == 0 { String::new() } else { (page + 1).to_string() });
    }
}

/// True while the focus of `window` is `widget` or inside it.
fn _has_focus(window: &gtk::ApplicationWindow, widget: &gtk::Widget) -> bool {
    gtk::prelude::GtkWindowExt::focus(window).is_some_and(|w| w == *widget || w.is_ancestor(widget))
}

/// The page index (0-based) typed in the page field of a document of `count`
/// pages: a number out of range goes to the first or the last page; `None`
/// when the text is not a number or the document has no pages.
pub fn typed_page(text: &str, count: usize) -> Option<usize> {
    if count == 0 { return None; }
    let number: usize = text.trim().parse().ok()?;
    Some(number.clamp(1, count) - 1)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_typed_number_is_a_page_index_kept_in_range() {
        assert_eq!(typed_page("3", 10), Some(2));
        assert_eq!(typed_page(" 1 ", 10), Some(0));
        assert_eq!(typed_page("0", 10), Some(0));
        assert_eq!(typed_page("99", 10), Some(9));
    }

    #[test]
    fn not_a_number_or_no_pages_is_nothing() {
        assert_eq!(typed_page("", 10), None);
        assert_eq!(typed_page("abc", 10), None);
        assert_eq!(typed_page("-2", 10), None);
        assert_eq!(typed_page("3", 0), None);
    }

    /// The Export HTML button: its label, hidden until a text shows, never
    /// taking the focus. Called by `markdown_view::tests::gtk_widgets_of_the_export`
    /// (GTK runs on one thread only).
    pub(crate) fn the_export_button_says_export_html_and_starts_hidden() {
        let bar = PdfBar::new();
        assert_eq!(bar.export.label().as_deref(), Some("Export HTML"));
        assert!(!bar.export.is_visible());
        assert!(!bar.export.is_focusable());
    }
}
