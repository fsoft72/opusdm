//! Where the pages of a document go in the continuous view: one under the
//! other, centred, with a gap between them. Pure geometry, no widget: sizes
//! are pixels on screen, `y` grows downwards from the top of the column.

use crate::zoom::{rotated_size, ZOOM_MIN};
use std::ops::Range;

/// Pixels between two pages, and above the first / below the last one.
pub const PAGE_GAP: f64 = 12.0;

/// The pages of a document laid out for one zoom and rotation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageLayout {
    /// Top of each page.
    tops: Vec<f64>,
    /// Size on screen of each page, turned.
    sizes: Vec<(f64, f64)>,
    /// Size of the whole column, gaps included.
    pub width: f64,
    pub height: f64,
}

/// `size` (unturned) turned by `rotation` degrees.
fn _turned(size: (f64, f64), rotation: u16) -> (f64, f64) {
    if rotation % 180 == 90 { (size.1, size.0) } else { size }
}

impl PageLayout {
    /// Lay out pages of `base` sizes (pixels of their pictures, unturned)
    /// shown at `zoom` screen pixels per picture pixel, turned by `rotation`.
    pub fn new(base: &[(f64, f64)], zoom: f64, rotation: u16) -> PageLayout {
        let mut tops = Vec::with_capacity(base.len());
        let mut sizes = Vec::with_capacity(base.len());
        let mut y = PAGE_GAP;
        let mut widest: f64 = 0.0;
        for &size in base {
            let (w, h) = _turned(size, rotation);
            let (w, h) = ((w * zoom).max(1.0), (h * zoom).max(1.0));
            tops.push(y);
            sizes.push((w, h));
            y += h + PAGE_GAP;
            widest = widest.max(w);
        }
        PageLayout { tops, sizes, width: widest + 2.0 * PAGE_GAP, height: y }
    }

    /// Number of pages.
    pub fn len(&self) -> usize {
        self.tops.len()
    }

    /// True when there is no page.
    pub fn is_empty(&self) -> bool {
        self.tops.is_empty()
    }

    /// Top of page `index` (the end of the column past the last page).
    pub fn top(&self, index: usize) -> f64 {
        self.tops.get(index).copied().unwrap_or(self.height)
    }

    /// Size on screen of page `index`, turned.
    pub fn size(&self, index: usize) -> (f64, f64) {
        self.sizes.get(index).copied().unwrap_or((0.0, 0.0))
    }

    /// Box `(x0, y0, x1, y1)` of page `index` in a column `width` wide (the
    /// pages are centred in it).
    pub fn page_box(&self, index: usize, width: f64) -> (f64, f64, f64, f64) {
        let (w, h) = self.size(index);
        let x0 = ((width.max(self.width) - w) / 2.0).max(0.0);
        let y0 = self.top(index);
        (x0, y0, x0 + w, y0 + h)
    }

    /// The first page whose bottom is at or below `y` (the last page past the end).
    fn _first_ending_after(&self, y: f64) -> usize {
        let n = self.len();
        if n == 0 { return 0; }
        let index = self.tops.partition_point(|&top| top <= y);
        // `index` is the first page starting below `y`: the page before it may still cover `y`.
        let before = index.saturating_sub(1);
        if index > 0 && self.top(before) + self.size(before).1 >= y { before } else { index.min(n - 1) }
    }

    /// The pages that show, even in part, between `y0` and `y1`.
    pub fn visible(&self, y0: f64, y1: f64) -> Range<usize> {
        if self.is_empty() || y1 < y0 { return 0..0; }
        let first = self._first_ending_after(y0);
        let end = self.tops.partition_point(|&top| top < y1);
        first..end.max(first + 1).min(self.len())
    }

    /// The page being read in a view from `y0` to `y1`: the one that takes
    /// the most of its height (the first of them on a tie), or the last page
    /// once the view is scrolled to the end of the column.
    pub fn current(&self, y0: f64, y1: f64) -> usize {
        if y0 > 0.0 && y1 >= self.height - 0.5 { return self.len().saturating_sub(1); }
        let mut best = (self._first_ending_after(y0), 0.0);
        for index in self.visible(y0, y1) {
            let top = self.top(index);
            let shown = (top + self.size(index).1).min(y1) - top.max(y0);
            // Half a pixel more is needed to win: two whole pages tie.
            if shown > best.1 + 0.5 { best = (index, shown); }
        }
        best.0
    }

    /// The page under the point `(x, y)` of a column `width` wide and the point
    /// inside it (pixels on screen from its top-left corner, turned); `None` in
    /// a gap or beside the pages.
    pub fn hit(&self, x: f64, y: f64, width: f64) -> Option<(usize, (f64, f64))> {
        if self.is_empty() { return None; }
        let index = self._first_ending_after(y);
        let (x0, y0, x1, y1) = self.page_box(index, width);
        (x >= x0 && x <= x1 && y >= y0 && y <= y1).then_some((index, (x - x0, y - y0)))
    }

    /// Where `y` is: the page across it (or the next one in a gap) and how far
    /// down that page, as a share of its height; to keep a point in place
    /// when the zoom changes.
    pub fn anchor(&self, y: f64) -> (usize, f64) {
        let index = self._first_ending_after(y);
        let (_, h) = self.size(index);
        (index, ((y - self.top(index)) / h.max(1.0)).clamp(0.0, 1.0))
    }

    /// The `y` of an [`Self::anchor`] in this layout.
    pub fn anchor_y(&self, anchor: (usize, f64)) -> f64 {
        self.top(anchor.0) + anchor.1 * self.size(anchor.0).1
    }
}

/// Where a point of an unturned page `size` (any unit) lands once the page is
/// turned clockwise by `rotation` degrees.
pub fn turn_point(p: (f64, f64), size: (f64, f64), rotation: u16) -> (f64, f64) {
    let (w, h) = size;
    match rotation % 360 {
        90 => (h - p.1, p.0),
        180 => (w - p.0, h - p.1),
        270 => (p.1, w - p.0),
        _ => p,
    }
}

/// The opposite of [`turn_point`]: from the turned page back to the unturned one.
pub fn unturn_point(p: (f64, f64), size: (f64, f64), rotation: u16) -> (f64, f64) {
    let (w, h) = size;
    match rotation % 360 {
        90 => (p.1, h - p.0),
        180 => (w - p.0, h - p.1),
        270 => (w - p.1, p.0),
        _ => p,
    }
}

/// Zoom that shows the whole page of `base` size (unturned picture pixels)
/// in a view of `view` pixels, gaps included: never above 100%, never below
/// the minimum. A page or view with no size gives 1.0.
pub fn fit_zoom(base: (f64, f64), view: (f64, f64), rotation: u16) -> f64 {
    let (w, h) = rotated_size(base.0.round() as u32, base.1.round() as u32, rotation);
    let room = (view.0 - 2.0 * PAGE_GAP, view.1 - 2.0 * PAGE_GAP);
    if w == 0 || h == 0 || room.0 <= 0.0 || room.1 <= 0.0 { return 1.0; }
    (room.0 / w as f64).min(room.1 / h as f64).clamp(ZOOM_MIN, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three pages: 100 x 200, 300 x 100 and 100 x 200, at zoom 1.
    fn three() -> PageLayout {
        PageLayout::new(&[(100.0, 200.0), (300.0, 100.0), (100.0, 200.0)], 1.0, 0)
    }

    #[test]
    fn pages_are_stacked_with_gaps_and_centred() {
        let l = three();
        let g = PAGE_GAP;
        assert_eq!((l.top(0), l.top(1), l.top(2)), (g, g + 200.0 + g, g + 300.0 + 2.0 * g));
        assert_eq!(l.height, 500.0 + 4.0 * g);
        assert_eq!(l.width, 300.0 + 2.0 * g);
        // In a column wider than the pages they are centred.
        assert_eq!(l.page_box(0, 1000.0), (450.0, g, 550.0, g + 200.0));
        assert_eq!(l.page_box(1, 0.0).0, g);
    }

    #[test]
    fn zoom_and_rotation_change_the_sizes() {
        let l = PageLayout::new(&[(100.0, 200.0)], 2.0, 90);
        assert_eq!(l.size(0), (400.0, 200.0));
        assert_eq!(l.height, 200.0 + 2.0 * PAGE_GAP);
    }

    #[test]
    fn visible_pages_of_a_view() {
        let l = three();
        let g = PAGE_GAP;
        assert_eq!(l.visible(0.0, 50.0), 0..1);
        assert_eq!(l.visible(150.0, g + 250.0), 0..2);
        assert_eq!(l.visible(0.0, l.height), 0..3);
        // A view inside a gap still has a page: the next one.
        assert_eq!(l.visible(g + 201.0, g + 205.0), 1..2);
        assert_eq!(PageLayout::default().visible(0.0, 100.0), 0..0);
    }

    #[test]
    fn the_current_page_takes_the_most_of_the_view() {
        let l = three();
        let g = PAGE_GAP;
        assert_eq!(l.current(0.0, 100.0), 0);
        assert_eq!(l.current(l.top(1) - g, l.top(1) + 50.0), 1);
        // 62 pixels of page 0, 26 of page 1.
        assert_eq!(l.current(150.0, 250.0), 0);
        // 10 pixels of page 0, all of page 1.
        assert_eq!(l.current(l.top(0) + 190.0, l.top(1) + 100.0), 1);
        // Two whole pages: the first one.
        assert_eq!(l.current(0.0, l.top(2) - 1.0), 0);
        // Scrolled to the end: the last page, even when another one is at the top.
        assert_eq!(l.current(l.top(1), l.height), 2);
        // Everything fits: no scroll, the first page.
        assert_eq!(l.current(0.0, l.height), 0);
    }

    #[test]
    fn turn_and_unturn_points() {
        let size = (4.0, 2.0);
        assert_eq!(turn_point((0.0, 0.0), size, 90), (2.0, 0.0));
        assert_eq!(turn_point((0.0, 0.0), size, 180), (4.0, 2.0));
        assert_eq!(turn_point((0.0, 0.0), size, 270), (0.0, 4.0));
        for rotation in [0, 90, 180, 270] {
            let p = (1.0, 0.5);
            assert_eq!(unturn_point(turn_point(p, size, rotation), size, rotation), p, "{rotation}");
        }
    }

    #[test]
    fn hit_finds_the_page_and_the_point_in_it() {
        let l = three();
        let g = PAGE_GAP;
        let width = l.width;
        assert_eq!(l.hit(width / 2.0, g + 10.0, width), Some((0, (50.0, 10.0))));
        assert_eq!(l.hit(g + 5.0, g + 200.0 + g + 1.0, width), Some((1, (5.0, 1.0))));
        assert_eq!(l.hit(1.0, g + 10.0, width), None, "beside a narrow page");
        assert_eq!(l.hit(width / 2.0, g + 205.0, width), None, "in a gap");
    }

    #[test]
    fn an_anchor_keeps_its_place_across_zooms() {
        let small = three();
        let big = PageLayout::new(&[(100.0, 200.0), (300.0, 100.0), (100.0, 200.0)], 2.0, 0);
        let anchor = small.anchor(small.top(1) + 25.0);
        assert_eq!(anchor, (1, 0.25));
        assert_eq!(big.anchor_y(anchor), big.top(1) + 50.0);
    }

    #[test]
    fn fit_zoom_shows_the_whole_page_without_enlarging() {
        let room = 2.0 * PAGE_GAP;
        assert_eq!(fit_zoom((1000.0, 2000.0), (1000.0 + room, 1000.0 + room), 0), 0.5);
        assert_eq!(fit_zoom((1000.0, 2000.0), (1000.0 + room, 1000.0 + room), 90), 0.5);
        assert_eq!(fit_zoom((2000.0, 1000.0), (500.0 + room, 2000.0 + room), 90), 0.5);
        assert_eq!(fit_zoom((10.0, 10.0), (1000.0, 1000.0), 0), 1.0);
        assert_eq!(fit_zoom((0.0, 10.0), (1000.0, 1000.0), 0), 1.0);
    }
}
