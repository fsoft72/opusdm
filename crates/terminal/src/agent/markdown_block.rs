//! An answer block of the agent sidebar rendered as Markdown, with the
//! renderer of `opusdm-viewer` (`opusdm-markdown`).
//!
//! The block is a read-only, selectable, wrapping `gtk::TextView` inside a
//! horizontal-only `gtk::ScrolledWindow`: a code block or a table (which do
//! not wrap) scrolls inside its block instead of widening the sidebar.
//!
//! # Safety of agent-supplied Markdown
//!
//! - Pictures are never loaded nor fetched: only their alt text is shown
//!   (`ImageMode::AltText`); a remote picture address would leak data.
//! - Raw HTML is dropped by the shared parser (the text between the tags
//!   stays), never interpreted.
//! - A link opens only on a click of the owner, only for `http`, `https`
//!   and `mailto` (see [`link_is_openable`]), through `gtk::UriLauncher`.
//!   Hovering a link shows its target in a tooltip. A click on any other
//!   link is logged and does nothing.
//! - The text is sanitised (`sidebar::display_text`) before parsing, and the
//!   parsed runs again (a character reference such as `&#x202e;` becomes a
//!   bidirectional override only after parsing).
//!
//! # Streaming and ownership
//!
//! Chunks are added with [`MarkdownBlock::append`]; the whole text is
//! parsed again and the buffer replaced at most every
//! `MARKDOWN_REFRESH_MS` (more when a rendering is slow: twice its time, up
//! to `MARKDOWN_MAX_DELAY_MS`), through one `glib::timeout_add_local_once`
//! that holds a `Weak<MarkdownBlock>` (a failed upgrade is logged), and once
//! more by [`MarkdownBlock::finish`], so the last chunk is never lost. Past
//! `MARKDOWN_LIVE_MAX_BYTES` a block is not rendered again until `finish`.
//!
//! The sidebar owns the `Rc<MarkdownBlock>` while the block is the one being
//! written (`TextBlock` in `sidebar.rs`); `finish` cancels the pending timer
//! before the sidebar lets the block go. After that the widgets live on in
//! the conversation box (owned by GTK, like every other row) and their
//! click and motion handlers hold only plain data: the link list in an
//! `Rc<RefCell<..>>` and the view taken from the event controller, so no
//! handler needs the `MarkdownBlock` any more and there is no cycle.

use crate::agent::sidebar::display_text;
use gtk4 as gtk;
use gtk::glib;
use gtk::prelude::*;
use opusdm_markdown::tags::{create_markdown_tags, insert_runs, ImageMode, LinkRange, RenderOptions};
use opusdm_markdown::{parse, Run};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Shortest time between two renderings of a streamed block, in
/// milliseconds.
pub const MARKDOWN_REFRESH_MS: u32 = 100;

/// Longest wait between two renderings of a streamed block, in
/// milliseconds, however slow the last rendering was (see [`next_gap_ms`]).
pub const MARKDOWN_MAX_DELAY_MS: u32 = 2000;

/// Size of the text, in bytes, above which a streamed block is no longer
/// rendered while it streams: re-parsing and refilling a big answer takes
/// long enough to make every terminal of the process stutter. The text
/// shown so far stays; `finish` renders the whole answer once.
pub const MARKDOWN_LIVE_MAX_BYTES: usize = 256 * 1024;

/// CSS class of the text view of a Markdown block (transparent background,
/// see `TERMINAL_CSS`).
pub const MARKDOWN_CLASS: &str = "agent-markdown";

/// Farthest the pointer may move between press and release, in pixels, for
/// a click on a link to count as a click (more is a selection drag).
const CLICK_SLOP_PX: f64 = 4.0;

/// Schemes of the links that open on a click, lower case, with the colon.
const OPENABLE_SCHEMES: [&str; 3] = ["http:", "https:", "mailto:"];

/// Percent-decoding passes applied to a `mailto:` query before looking for
/// `attach`; a query still changing after them is refused.
const MAILTO_DECODE_PASSES: usize = 4;

/// Log tag of this module.
const TAG: &str = "opusdm-terminal";

/// True only for a link target that may be opened: `http:`, `https:` or
/// `mailto:` (scheme in any case) after trimming the surrounding blanks.
/// Anything else (`javascript:`, `file:`, `data:`, other schemes, relative
/// or empty targets, a target holding a control character) is refused, and
/// so is a `mailto:` whose query mentions `attach` (some mail clients
/// attach the file named by `?attach=/path`), percent-encoded or not.
pub fn link_is_openable(target: &str) -> bool {
    if target.chars().any(char::is_control) { return false; }
    let target = target.trim();
    let Some(colon) = target.find(':') else { return false };
    let scheme = &target[..=colon];
    if !OPENABLE_SCHEMES.iter().any(|s| s.eq_ignore_ascii_case(scheme)) { return false; }
    if !scheme.eq_ignore_ascii_case("mailto:") { return true; }
    !_mailto_attaches(&target[colon + 1..])
}

/// True when the part after `mailto:` asks for an attachment. The whole
/// part is percent-decoded first (up to `MAILTO_DECODE_PASSES` passes, so an
/// encoded `?` is seen as the separator a mail client may see), then the
/// text after the first `?` is searched for `attach` in any case (the
/// address part is not). A part still encoded after the passes is refused.
fn _mailto_attaches(rest: &str) -> bool {
    let mut bytes = rest.as_bytes().to_vec();
    for _ in 0..MAILTO_DECODE_PASSES {
        let decoded = _percent_decode(&bytes);
        if decoded == bytes { break; }
        bytes = decoded;
    }
    if _percent_decode(&bytes) != bytes { return true; }
    let Some(at) = bytes.iter().position(|&b| b == b'?') else { return false };
    bytes[at..].to_ascii_lowercase().windows(b"attach".len()).any(|w| w == b"attach")
}

/// `bytes` with every `%XX` (two hex digits) replaced by its byte; other
/// bytes as they are.
fn _percent_decode(bytes: &[u8]) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let high = bytes.get(i + 1).copied().and_then(hex);
        let low = bytes.get(i + 2).copied().and_then(hex);
        if let (b'%', Some(high), Some(low)) = (bytes[i], high, low) {
            out.push((high * 16 + low) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// True when a block must be rendered now: it has text not yet shown
/// (`dirty`) and at least `gap_ms` (`MARKDOWN_REFRESH_MS`, or more after a
/// slow rendering, see [`next_gap_ms`]) passed since the last rendering
/// ended at `last_ms` (a clock that went back counts as no time). The final
/// rendering of a block does not ask: `finish` always renders a dirty block.
pub fn should_refresh(now_ms: u64, last_ms: u64, gap_ms: u32, dirty: bool) -> bool {
    dirty && now_ms >= last_ms && now_ms - last_ms >= u64::from(gap_ms)
}

/// The wait before the next rendering after one that took `render_ms`:
/// twice that time, at least `MARKDOWN_REFRESH_MS` and at most
/// `MARKDOWN_MAX_DELAY_MS`. While the gap is below the cap the main loop
/// (shared by every terminal window of the process) spends at most a third
/// of its time rendering; once the gap reaches the cap the share grows (a
/// 4 s rendering waits 2 s, about two thirds), bounded by the live cap
/// `MARKDOWN_LIVE_MAX_BYTES` on the text rendered while streaming.
pub fn next_gap_ms(render_ms: u64) -> u32 {
    let doubled = render_ms.saturating_mul(2).min(u64::from(MARKDOWN_MAX_DELAY_MS));
    u32::try_from(doubled).unwrap_or(MARKDOWN_MAX_DELAY_MS).max(MARKDOWN_REFRESH_MS)
}

/// True while a block of `source_bytes` bytes is still rendered as it
/// streams (see `MARKDOWN_LIVE_MAX_BYTES`).
pub fn renders_live(source_bytes: usize) -> bool {
    source_bytes <= MARKDOWN_LIVE_MAX_BYTES
}

/// Milliseconds to wait before the next rendering of a block whose last
/// rendering ended at `last_ms`: what is left of `gap_ms`, at least 1 and
/// at most `gap_ms` (a clock that went back waits the full time).
pub fn refresh_delay_ms(now_ms: u64, last_ms: u64, gap_ms: u32) -> u32 {
    if now_ms < last_ms { return gap_ms.max(1); }
    let left = u64::from(gap_ms).saturating_sub(now_ms - last_ms);
    u32::try_from(left).unwrap_or(gap_ms).max(1)
}

/// True when the interface is dark: the `gtk-interface-color-scheme` nick
/// (`dark` or `light`, GTK 4.20+) wins; without one (older GTK, or
/// `default`) the `gtk-application-prefer-dark-theme` flag decides.
pub fn dark_flag(scheme_nick: Option<&str>, prefer_dark: bool) -> bool {
    match scheme_nick {
        Some("dark") => true,
        Some("light") => false,
        _ => prefer_dark,
    }
}

/// True when a press at `press` and a release at `release` (widget
/// coordinates) are a click, not a selection drag.
pub fn is_plain_click(press: (f64, f64), release: (f64, f64)) -> bool {
    (release.0 - press.0).abs() <= CLICK_SLOP_PX && (release.1 - press.1).abs() <= CLICK_SLOP_PX
}

/// The link covering character `offset`, if any.
pub fn link_at_offset(links: &[LinkRange], offset: i32) -> Option<&LinkRange> {
    links.iter().find(|link| link.start <= offset && offset < link.end)
}

/// The runs of the agent text `source` (already sanitised by the sidebar),
/// with their text and link targets sanitised again: the parser turns
/// character references into characters, so `&#x202e;` would become a
/// bidirectional override.
pub fn safe_runs(source: &str) -> Vec<Run> {
    let mut runs = parse(source);
    for run in &mut runs {
        if let std::borrow::Cow::Owned(text) = display_text(&run.text) { run.text = text; }
        if let Some(std::borrow::Cow::Owned(link)) = run.link.as_deref().map(display_text) { run.link = Some(link); }
    }
    runs
}

/// One answer block rendered as Markdown. See the module documentation for
/// ownership.
pub struct MarkdownBlock {
    /// This block, for the timer it schedules.
    this: Weak<MarkdownBlock>,
    /// Horizontal-only scroller holding `view`: the row of the conversation.
    root: gtk::ScrolledWindow,
    view: gtk::TextView,
    /// The whole sanitised text received so far.
    source: RefCell<String>,
    /// True when `source` changed since the last rendering.
    dirty: Cell<bool>,
    /// Monotonic time of the end of the last rendering, in milliseconds
    /// (0: never).
    last_ms: Cell<u64>,
    /// Wait before the next rendering, from the length of the last one
    /// (see [`next_gap_ms`]).
    gap_ms: Cell<u32>,
    /// True once the text passed `MARKDOWN_LIVE_MAX_BYTES`: no rendering
    /// until `finish`.
    over_live_max: Cell<bool>,
    /// The pending refresh timer, if any. Taken by the timer itself when it
    /// fires, so a `Some` here is always a source that can be removed.
    timer: RefCell<Option<glib::SourceId>>,
    /// Links of the text on screen, shared with the click and motion
    /// handlers of the view.
    links: Rc<RefCell<Vec<LinkRange>>>,
    /// Renderings done, for the debug trace of `finish`.
    renders: Cell<u64>,
    /// Total and longest rendering time, in milliseconds, for the debug
    /// trace of `finish`.
    render_ms: Cell<(u64, u64)>,
}

impl MarkdownBlock {
    /// An empty block with its tags (dark or light from the current GTK
    /// settings) and its link handlers.
    pub fn new() -> Rc<MarkdownBlock> {
        let view = gtk::TextView::new();
        view.set_editable(false);
        view.set_cursor_visible(false);
        view.set_wrap_mode(gtk::WrapMode::WordChar);
        view.set_accepts_tab(false);
        view.add_css_class(MARKDOWN_CLASS);
        create_markdown_tags(&view.buffer(), _current_dark());
        let root = gtk::ScrolledWindow::new();
        root.set_hscrollbar_policy(gtk::PolicyType::Automatic);
        root.set_vscrollbar_policy(gtk::PolicyType::Never);
        // A long code line must not ask for a wide sidebar: it scrolls here.
        root.set_propagate_natural_width(false);
        root.set_child(Some(&view));
        let links = Rc::new(RefCell::new(Vec::new()));
        _wire_links(&view, &links);
        Rc::new_cyclic(|this| MarkdownBlock {
            this: this.clone(),
            root,
            view,
            source: RefCell::new(String::new()),
            dirty: Cell::new(false),
            last_ms: Cell::new(0),
            gap_ms: Cell::new(MARKDOWN_REFRESH_MS),
            over_live_max: Cell::new(false),
            timer: RefCell::new(None),
            links,
            renders: Cell::new(0),
            render_ms: Cell::new((0, 0)),
        })
    }

    /// The widget of the block, for the conversation.
    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.root
    }

    /// Add `chunk` (already sanitised) to the text; rendered now when the
    /// last rendering is old enough, else by the pending timer. Past
    /// `MARKDOWN_LIVE_MAX_BYTES` nothing is rendered until `finish`.
    pub fn append(&self, chunk: &str) {
        if chunk.is_empty() { return; }
        self.source.borrow_mut().push_str(chunk);
        self.dirty.set(true);
        if !self._live() { return; }
        let now = _now_ms();
        if should_refresh(now, self.last_ms.get(), self.gap_ms.get(), true) {
            self._cancel_timer();
            self._render();
            return;
        }
        self._schedule(refresh_delay_ms(now, self.last_ms.get(), self.gap_ms.get()));
    }

    /// True while the block is still rendered as it streams; the first
    /// time the text passes `MARKDOWN_LIVE_MAX_BYTES` the pending timer is
    /// dropped (and a debug trace written).
    fn _live(&self) -> bool {
        if self.over_live_max.get() { return false; }
        let bytes = self.source.borrow().len();
        if renders_live(bytes) { return true; }
        self.over_live_max.set(true);
        self._cancel_timer();
        opusdm_ipc::debug_log!(TAG, "agent markdown block: {bytes} bytes, over {MARKDOWN_LIVE_MAX_BYTES}: no more rendering until the answer ends");
        false
    }

    /// The block is complete: cancel the pending timer and render what was
    /// not shown yet.
    pub fn finish(&self) {
        self._cancel_timer();
        if self.dirty.get() { self._render(); }
        opusdm_ipc::debug_log!(
            TAG,
            "agent markdown block finished: {} source chars, {} shown chars, {} renderings ({} ms in all, longest {} ms), {} links, natural width {}, text hash {:016x}",
            self.source.borrow().chars().count(),
            self.text().chars().count(),
            self.renders.get(),
            self.render_ms.get().0,
            self.render_ms.get().1,
            self.links.borrow().len(),
            self.root.measure(gtk::Orientation::Horizontal, -1).1,
            _text_hash(&self.text())
        );
    }

    /// The text shown in the view (for checks and the debug trace).
    pub fn text(&self) -> String {
        let buffer = self.view.buffer();
        let (start, end) = buffer.bounds();
        buffer.text(&start, &end, false).to_string()
    }

    /// Schedule a rendering in `delay_ms`, unless one is pending already.
    fn _schedule(&self, delay_ms: u32) {
        if self.timer.borrow().is_some() { return; }
        let this = self.this.clone();
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(delay_ms.into()), move || {
            // `Drop` removes this timer, so a failed upgrade is a bug.
            let Some(block) = this.upgrade() else {
                opusdm_ipc::err_log!(TAG, "agent markdown block: gone before its refresh although its drop removes the timer, the last chunks are not shown");
                return;
            };
            block.timer.borrow_mut().take();
            if block.dirty.get() && !block.over_live_max.get() { block._render(); }
        });
        *self.timer.borrow_mut() = Some(id);
    }

    /// Remove the pending timer, if any.
    fn _cancel_timer(&self) {
        if let Some(id) = self.timer.borrow_mut().take() { id.remove(); }
    }

    /// Parse the whole text again and replace the buffer with it, keeping
    /// the selection by character offsets (clamped to the new text). The
    /// time it took sets the wait before the next one (see
    /// [`next_gap_ms`]); `last_ms` is the time it ended.
    fn _render(&self) {
        let started = _now_ms();
        let buffer = self.view.buffer();
        let selection = buffer.selection_bounds().map(|(a, b)| (a.offset(), b.offset()));
        let runs = safe_runs(&self.source.borrow());
        buffer.set_text("");
        let options = RenderOptions { images: ImageMode::AltText, log_tag: TAG };
        *self.links.borrow_mut() = insert_runs(&buffer, &runs, &options);
        if let Some((from, to)) = selection {
            let count = buffer.char_count();
            buffer.select_range(&buffer.iter_at_offset(from.min(count)), &buffer.iter_at_offset(to.min(count)));
        }
        self.dirty.set(false);
        let ended = _now_ms();
        let took = ended.saturating_sub(started);
        self.last_ms.set(ended);
        self.gap_ms.set(next_gap_ms(took));
        self.renders.set(self.renders.get() + 1);
        let (total, longest) = self.render_ms.get();
        self.render_ms.set((total + took, longest.max(took)));
    }
}

impl Drop for MarkdownBlock {
    /// Remove the pending refresh timer: a block dropped while it streams
    /// (its window closed) has nothing left to show, so the timer must not
    /// fire and report lost chunks.
    fn drop(&mut self) {
        if let Some(id) = self.timer.get_mut().take() { id.remove(); }
    }
}

/// A hash of the text shown, for the debug trace: two blocks showing the
/// same text log the same value (streamed and one-shot answers compared).
fn _text_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Monotonic time in milliseconds.
fn _now_ms() -> u64 {
    u64::try_from(glib::monotonic_time() / 1000).unwrap_or(0)
}

/// The dark flag of the current GTK settings (see [`dark_flag`]); light
/// when there are no settings (logged).
fn _current_dark() -> bool {
    let Some(settings) = gtk::Settings::default() else {
        opusdm_ipc::err_log!(TAG, "agent markdown block: no GTK settings, light colours used");
        return false;
    };
    let nick = settings.find_property("gtk-interface-color-scheme").and_then(|_| {
        let value = settings.property_value("gtk-interface-color-scheme");
        glib::EnumValue::from_value(&value).map(|(_, v)| v.nick().to_string())
    });
    dark_flag(nick.as_deref(), settings.is_gtk_application_prefer_dark_theme())
}

/// Wire the link handling of `view`: a click (not a drag) on an openable
/// link opens it, on another link logs; hovering a link shows its target
/// in a tooltip and, for an openable one, the hand pointer. The handlers
/// hold `links` and take the view from their controller.
fn _wire_links(view: &gtk::TextView, links: &Rc<RefCell<Vec<LinkRange>>>) {
    let click = gtk::GestureClick::new();
    let pressed_at = Rc::new(Cell::new((0.0, 0.0)));
    {
        let pressed_at = pressed_at.clone();
        click.connect_pressed(move |_, _, x, y| pressed_at.set((x, y)));
    }
    let click_links = links.clone();
    click.connect_released(move |gesture, n, x, y| {
        if n != 1 || gesture.current_button() != gtk::gdk::BUTTON_PRIMARY { return; }
        if !is_plain_click(pressed_at.get(), (x, y)) { return; }
        let Some(view) = gesture.widget().and_downcast::<gtk::TextView>() else {
            opusdm_ipc::err_log!(TAG, "agent markdown block: link click on a controller without its text view");
            return;
        };
        if view.buffer().has_selection() { return; }
        let Some(url) = _link_under(&view, &click_links.borrow(), x, y) else { return };
        _open_link(&view, &url);
    });
    view.add_controller(click);
    let motion = gtk::EventControllerMotion::new();
    let motion_links = links.clone();
    motion.connect_motion(move |controller, x, y| {
        let Some(view) = controller.widget().and_downcast::<gtk::TextView>() else {
            opusdm_ipc::err_log!(TAG, "agent markdown block: pointer motion on a controller without its text view");
            return;
        };
        let url = _link_under(&view, &motion_links.borrow(), x, y);
        let cursor = if url.as_deref().is_some_and(link_is_openable) { "pointer" } else { "text" };
        view.set_cursor_from_name(Some(cursor));
        if view.tooltip_text().as_deref() != url.as_deref() { view.set_tooltip_text(url.as_deref()); }
    });
    view.add_controller(motion);
}

/// Target of the link under the widget point (`x`, `y`) of `view`.
fn _link_under(view: &gtk::TextView, links: &[LinkRange], x: f64, y: f64) -> Option<String> {
    let (bx, by) = view.window_to_buffer_coords(gtk::TextWindowType::Widget, x as i32, y as i32);
    let iter = view.iter_at_location(bx, by)?;
    link_at_offset(links, iter.offset()).map(|link| link.url.clone())
}

/// Open `url` with the default handler when [`link_is_openable`]; log and
/// do nothing otherwise, or when the launch fails.
fn _open_link(view: &gtk::TextView, url: &str) {
    if !link_is_openable(url) {
        opusdm_ipc::err_log!(TAG, "agent markdown block: link not opened, only http, https and mailto (without an attachment) open: {}", crate::agent::text::log_excerpt(url));
        return;
    }
    let target = url.trim().to_string();
    let window = view.root().and_downcast::<gtk::Window>();
    opusdm_ipc::debug_log!(TAG, "agent markdown block: opening {target}");
    gtk::UriLauncher::new(&target).launch(window.as_ref(), None::<&gtk::gio::Cancellable>, move |result| {
        if let Err(e) = result { opusdm_ipc::err_log!(TAG, "agent markdown block: cannot open {target}: {e}"); }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_web_and_mail_schemes_open_in_any_case() {
        for target in ["http://example.org", "https://example.org/a?b=c", "mailto:me@example.org", "HTTPS://EXAMPLE.ORG", "Http://x", "MailTo:a@b", "  https://example.org  "] {
            assert!(link_is_openable(target), "{target:?}");
        }
    }

    #[test]
    fn every_other_link_is_refused() {
        for target in [
            "javascript:alert(1)", "JavaScript:alert(1)", "file:///etc/passwd", "data:text/html,x", "ftp://example.org", "ftp:", "a/b", "./a.md", "#anchor",
            "", "   ", "\u{1}https://example.org", "\x1bhttps://x", "https\u{0}://x", "https://x\u{7f}", "//example.org", "httpx://a", "http", "vbscript:x",
            "\u{202e}https://x",
        ] {
            assert!(!link_is_openable(target), "{target:?}");
        }
    }

    #[test]
    fn a_mailto_link_that_asks_for_an_attachment_is_refused() {
        for target in ["mailto:a@b.c", "mailto:a@b.c?subject=Hello", "MAILTO:a@b.c?subject=x&body=hi", "mailto:a@b.c?cc=d@e.f", "mailto:attach@x.com", "mailto:attach@x.com?subject=hi"] {
            assert!(link_is_openable(target), "{target:?}");
        }
        for target in [
            "mailto:a@b.c?attach=/etc/passwd", "mailto:a@b.c?ATTACH=/x", "mailto:a@b.c?subject=x&attachment=/x", "mailto:a@b.c?%61ttach=/x",
            "mailto:a@b.c?%41TTACH=/x", "mailto:a@b.c?subject=x&at%74ach=/x", "mailto:a@b.c?%2561ttach=/x", "MailTo:a@b.c?Attach=~/.ssh/id_rsa",
            "mailto:a@b.c%3Fattach=/etc/passwd", "mailto:a@b.c%3fattach=/etc/passwd", "mailto:a@b.c%253Fattach=/etc/passwd",
            "mailto:a@b.c?body=attachment", "mailto:a@b.c%3Fsubject=x%26attach=/x",
        ] {
            assert!(!link_is_openable(target), "{target:?}");
        }
    }

    #[test]
    fn a_dirty_block_refreshes_after_the_refresh_time() {
        let step = u64::from(MARKDOWN_REFRESH_MS);
        assert!(should_refresh(10_000, 0, MARKDOWN_REFRESH_MS, true), "the first rendering is at once");
        assert!(should_refresh(10_000 + step, 10_000, MARKDOWN_REFRESH_MS, true));
        assert!(should_refresh(10_000 + step + 50, 10_000, MARKDOWN_REFRESH_MS, true));
        assert!(!should_refresh(10_000 + step - 1, 10_000, MARKDOWN_REFRESH_MS, true));
        assert!(!should_refresh(10_000, 10_000, MARKDOWN_REFRESH_MS, true));
    }

    #[test]
    fn a_clean_block_never_refreshes_and_a_clock_going_back_waits() {
        assert!(!should_refresh(10_000, 0, MARKDOWN_REFRESH_MS, false));
        assert!(!should_refresh(99_999, 10_000, MARKDOWN_REFRESH_MS, false));
        assert!(!should_refresh(5_000, 10_000, MARKDOWN_REFRESH_MS, true));
    }

    #[test]
    fn the_timer_waits_what_is_left_of_the_refresh_time() {
        assert_eq!(refresh_delay_ms(10_030, 10_000, MARKDOWN_REFRESH_MS), MARKDOWN_REFRESH_MS - 30);
        assert_eq!(refresh_delay_ms(10_000, 10_000, MARKDOWN_REFRESH_MS), MARKDOWN_REFRESH_MS);
        assert_eq!(refresh_delay_ms(10_099, 10_000, MARKDOWN_REFRESH_MS), 1);
        assert_eq!(refresh_delay_ms(10_500, 10_000, MARKDOWN_REFRESH_MS), 1, "never zero: the timer always waits a little");
        assert_eq!(refresh_delay_ms(5_000, 10_000, MARKDOWN_REFRESH_MS), MARKDOWN_REFRESH_MS, "a clock going back waits the full time");
    }

    #[test]
    fn a_fast_rendering_keeps_the_refresh_time_and_a_slow_one_doubles() {
        assert_eq!(next_gap_ms(0), MARKDOWN_REFRESH_MS);
        assert_eq!(next_gap_ms(10), MARKDOWN_REFRESH_MS);
        assert_eq!(next_gap_ms(50), MARKDOWN_REFRESH_MS);
        assert_eq!(next_gap_ms(80), 160);
        assert_eq!(next_gap_ms(400), 800);
        assert_eq!(next_gap_ms(1000), MARKDOWN_MAX_DELAY_MS);
        assert_eq!(next_gap_ms(u64::MAX), MARKDOWN_MAX_DELAY_MS, "a huge duration is capped, no overflow");
    }

    #[test]
    fn the_gap_of_a_slow_block_delays_its_next_rendering() {
        assert!(!should_refresh(10_500, 10_000, 800, true));
        assert!(should_refresh(10_800, 10_000, 800, true));
        assert!(!should_refresh(10_800, 10_000, 800, false));
        assert!(!should_refresh(5_000, 10_000, 800, true));
        assert_eq!(refresh_delay_ms(10_500, 10_000, 800), 300);
        assert_eq!(refresh_delay_ms(5_000, 10_000, 800), 800);
        assert_eq!(refresh_delay_ms(20_000, 10_000, 800), 1);
    }

    #[test]
    fn a_big_block_stops_rendering_while_it_streams() {
        assert!(renders_live(0));
        assert!(renders_live(MARKDOWN_LIVE_MAX_BYTES));
        assert!(!renders_live(MARKDOWN_LIVE_MAX_BYTES + 1));
        assert!(!renders_live(1_500_000));
        assert_eq!(MARKDOWN_LIVE_MAX_BYTES, 256 * 1024);
    }

    #[test]
    fn the_color_scheme_wins_over_the_old_dark_flag() {
        assert!(dark_flag(Some("dark"), false));
        assert!(!dark_flag(Some("light"), true));
        assert!(dark_flag(Some("default"), true));
        assert!(!dark_flag(Some("default"), false));
        assert!(dark_flag(None, true));
        assert!(!dark_flag(None, false));
    }

    #[test]
    fn a_click_without_movement_is_a_click_and_a_drag_is_not() {
        assert!(is_plain_click((10.0, 10.0), (10.0, 10.0)));
        assert!(is_plain_click((10.0, 10.0), (12.0, 13.0)));
        assert!(!is_plain_click((10.0, 10.0), (30.0, 10.0)));
        assert!(!is_plain_click((10.0, 10.0), (10.0, 15.0)));
    }

    #[test]
    fn the_link_under_an_offset_is_found_with_an_exclusive_end() {
        let links = vec![LinkRange { start: 2, end: 5, url: "a".into() }, LinkRange { start: 8, end: 9, url: "b".into() }];
        assert_eq!(link_at_offset(&links, 1), None);
        assert_eq!(link_at_offset(&links, 2).map(|l| l.url.as_str()), Some("a"));
        assert_eq!(link_at_offset(&links, 4).map(|l| l.url.as_str()), Some("a"));
        assert_eq!(link_at_offset(&links, 5), None);
        assert_eq!(link_at_offset(&links, 8).map(|l| l.url.as_str()), Some("b"));
        assert_eq!(link_at_offset(&[], 0), None);
    }

    #[test]
    fn character_references_cannot_bring_back_unsafe_characters() {
        let source = display_text("a &#x202e;b&#x202E; `c` [l&#x1b;](https://x/&#x202e;) &#0; \u{0}\n\n```\nx&#x202e;\n```\n");
        let runs = safe_runs(&source);
        assert!(!runs.is_empty());
        for run in &runs {
            assert!(!run.text.chars().any(crate::agent::text::is_unsafe_char), "{run:?}");
            assert!(!run.link.as_deref().unwrap_or("").chars().any(crate::agent::text::is_unsafe_char), "{run:?}");
        }
    }

    /// Width under which the natural width of a block must stay, whatever
    /// its content, in pixels.
    const NARROW_PX: i32 = 120;

    /// The checks of a real `MarkdownBlock`: GTK needs a display, so the
    /// test says plainly on stderr when it is skipped. The checks run on the
    /// crate's GTK test thread (`crate::gtk_test`).
    #[test]
    fn markdown_block_gtk_checks() {
        use std::io::Write;
        let display = std::env::var_os("DISPLAY").filter(|d| !d.is_empty());
        if display.is_none() {
            let _ = writeln!(std::io::stderr(), "SKIPPED: no DISPLAY, markdown_block_gtk_checks did not run");
            return;
        }
        let ran = crate::gtk_test::run(|| {
            _streamed_and_one_shot_blocks_show_the_same_text();
            _the_timer_renders_and_finish_leaves_none_pending();
            _wide_content_does_not_widen_the_block();
            _a_rendering_keeps_the_selection();
            _a_big_block_renders_only_at_the_end();
            _a_dropped_block_removes_its_timer();
        });
        assert!(ran, "GTK could not be initialized although DISPLAY={display:?}");
    }

    /// Dropping a block with a pending refresh removes the timer source.
    fn _a_dropped_block_removes_its_timer() {
        let block = MarkdownBlock::new();
        block.append("first ");
        block.append("second");
        let raw = block.timer.borrow().as_ref().map(|id| id.as_raw()).expect("a pending timer");
        // SAFETY: a lookup by id in the default main context (NULL), on the
        // thread that runs it; the returned pointer is only compared to NULL.
        let source = || unsafe { glib::ffi::g_main_context_find_source_by_id(std::ptr::null_mut(), raw) };
        assert!(!source().is_null(), "the timer is pending before the drop");
        drop(block);
        assert!(source().is_null(), "the drop removed the timer");
        _spin(u64::from(MARKDOWN_REFRESH_MS) * 2);
    }

    /// Past `MARKDOWN_LIVE_MAX_BYTES` the text shown stays as it was, with
    /// no timer, until `finish` shows all of it.
    fn _a_big_block_renders_only_at_the_end() {
        let block = MarkdownBlock::new();
        block.append("start\n\n");
        let shown = block.text();
        let line = "word **bold** `code` more words\n\n";
        while block.source.borrow().len() <= MARKDOWN_LIVE_MAX_BYTES {
            block.append(line);
        }
        block.append("BIG END");
        assert!(block.over_live_max.get() && block.timer.borrow().is_none());
        _spin(u64::from(MARKDOWN_REFRESH_MS) * 3);
        assert_eq!(block.text(), shown, "no rendering while over the limit");
        block.finish();
        assert!(block.text().trim_end().ends_with("BIG END"));
        assert!(!block.dirty.get());
    }

    /// A Markdown text with every feature and hostile parts.
    fn _sample() -> String {
        format!(
            "# Title\n\n**b** *i* ~~s~~ `c` [web](https://example.org) [js](javascript:alert(1))\n\n```rust\nfn main() {{}}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- x\n  - y\n\n> q\n\n---\n\n![alt](http://127.0.0.1:9/p.png) <b>raw</b>\n\n{}\n\n```\nopen fence END",
            "w".repeat(5000)
        )
    }

    /// Run the main context for `ms` milliseconds.
    fn _spin(ms: u64) {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let context = glib::MainContext::default();
        while std::time::Instant::now() < until {
            while context.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// 7 character chunks with no main loop iteration in between, then
    /// `finish`: the same text as one chunk, and the last chunk is shown.
    fn _streamed_and_one_shot_blocks_show_the_same_text() {
        let sample = _sample();
        let one_shot = MarkdownBlock::new();
        one_shot.append(&sample);
        one_shot.finish();
        let streamed = MarkdownBlock::new();
        let chars: Vec<char> = sample.chars().collect();
        for chunk in chars.chunks(7) {
            streamed.append(&chunk.iter().collect::<String>());
        }
        assert!(streamed.dirty.get(), "the chunks after the first rendering wait for the timer");
        streamed.finish();
        assert_eq!(streamed.text(), one_shot.text());
        assert!(streamed.text().trim_end().ends_with("open fence END"), "the last chunk is shown");
        assert!(one_shot.text().contains("[image: alt]") && !one_shot.text().contains("<b>"), "picture as alt text, raw HTML dropped");
        assert_eq!(streamed.links.borrow().len(), 2);
        assert!(streamed.timer.borrow().is_none() && !streamed.dirty.get());
    }

    /// A pending timer renders the block after `MARKDOWN_REFRESH_MS` without
    /// `finish`, and clears itself.
    fn _the_timer_renders_and_finish_leaves_none_pending() {
        let block = MarkdownBlock::new();
        block.append("first ");
        block.append("second");
        assert_eq!(block.text().trim_end(), "first");
        assert!(block.timer.borrow().is_some());
        _spin(u64::from(MARKDOWN_REFRESH_MS) * 3);
        assert_eq!(block.text().trim_end(), "first second");
        assert!(block.timer.borrow().is_none() && !block.dirty.get());
        assert_eq!(block.renders.get(), 2);
        block.append(" third");
        block.finish();
        assert!(block.timer.borrow().is_none());
        _spin(u64::from(MARKDOWN_REFRESH_MS) * 2);
        assert_eq!(block.text().trim_end(), "first second third");
    }

    /// A 5000 character word, a wide table and a long code line do not
    /// raise the natural width of the block.
    fn _wide_content_does_not_widen_the_block() {
        let block = MarkdownBlock::new();
        let wide_table = format!("| {} |\n| {} |\n| {} |\n", vec!["column"; 40].join(" | "), vec!["---"; 40].join(" | "), vec!["value"; 40].join(" | "));
        block.append(&format!("{}\n\n{wide_table}\n```\n{}\n```\n", "w".repeat(5000), "c".repeat(3000)));
        block.finish();
        let (min, natural, _, _) = block.widget().measure(gtk::Orientation::Horizontal, -1);
        assert!(natural < NARROW_PX && min < NARROW_PX, "min {min}, natural {natural}");
    }

    /// A selection made before a rendering is still there after it.
    fn _a_rendering_keeps_the_selection() {
        let block = MarkdownBlock::new();
        block.append("hello world");
        let buffer = block.view.buffer();
        buffer.select_range(&buffer.iter_at_offset(0), &buffer.iter_at_offset(5));
        block.append(" and more");
        block.finish();
        let (from, to) = buffer.selection_bounds().expect("the selection survives the rendering");
        assert_eq!(buffer.text(&from, &to, false), "hello");
    }

    #[test]
    fn the_rendered_text_keeps_the_words_of_the_source() {
        let runs = safe_runs("# Title\n\nSome **bold** and `code`.\n");
        let text: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert!(text.contains("Title") && text.contains("bold") && text.contains("code"), "{text:?}");
        assert!(!text.contains("**") && !text.contains('#'), "{text:?}");
    }
}
