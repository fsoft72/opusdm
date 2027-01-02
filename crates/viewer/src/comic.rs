//! Comic book archives (`.cbz` zip, `.cbr` rar): the pictures inside, in
//! natural name order, are the pages. The archive is read in one pass through
//! libarchive; the pages are decoded from memory like any picture.

use crate::gallery::natural_cmp;
use crate::loader::{upright, RawImage};
use crate::pdf::{PageSize, RenderedPage};
use gtk4::gdk_pixbuf::prelude::*;
use gtk4::gdk_pixbuf::Pixbuf;
use gtk4::{gio, glib};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

/// Extensions of the archive entries that are pages (lower case).
const PAGE_EXTS: [&str; 8] = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff"];
/// Bytes handed to the picture loader at a time while looking for the size.
const SIZE_CHUNK: usize = 16 * 1024;
/// Folder of resource forks a Mac zip tool adds; its files are not pages.
const MAC_FORKS: &str = "__MACOSX/";

/// The comic read last, shared by the page sizes, the page worker and the page
/// panel: reading a big one takes seconds and its size in memory. This static
/// owns it until another comic is opened.
static LAST: Mutex<Option<Shared>> = Mutex::new(None);

/// A comic being read or already read: the first thread that asks reads it,
/// the others wait for its result.
type Slot = Arc<OnceLock<Result<Arc<Comic>, String>>>;

/// The file behind a [`Slot`]; a file that changed is read again.
#[derive(Clone, PartialEq)]
struct FileId {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

/// What [`LAST`] holds.
struct Shared {
    id: FileId,
    slot: Slot,
}

/// The pages of one comic, compressed as they are stored, in reading order.
pub struct Comic {
    pages: Vec<Vec<u8>>,
}

impl Comic {
    /// Number of pages.
    pub fn count(&self) -> usize {
        self.pages.len()
    }
}

/// True for an archive entry that is a page: a picture, not hidden, not a Mac resource fork.
pub fn is_page_name(name: &str) -> bool {
    if name.starts_with(MAC_FORKS) { return false; }
    let base = name.rsplit('/').next().unwrap_or(name);
    if base.starts_with('.') { return false; }
    let Some((_, ext)) = base.rsplit_once('.') else { return false };
    PAGE_EXTS.contains(&ext.to_lowercase().as_str())
}

/// Read every page of the comic at `path`. Blocking: call it off the GTK thread.
pub fn open(path: &Path) -> Result<Comic, String> {
    let mut files = opusdm_archive::read_files(path, &is_page_name).map_err(|e| e.to_string())?;
    if files.is_empty() { return Err("the comic has no pages".to_string()); }
    files.sort_by(|a, b| natural_cmp(&a.0, &b.0));
    Ok(Comic { pages: files.into_iter().map(|(_, data)| data).collect() })
}

/// The comic at `path`, read only when it is not the one read last. Blocking:
/// call it off the GTK thread.
pub fn open_shared(path: &Path) -> Result<Arc<Comic>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let id = FileId { path: path.to_path_buf(), len: meta.len(), modified: meta.modified().ok() };
    let slot = _slot(id);
    // `LAST` is not locked while the file is read: another comic does not wait.
    let result = slot.get_or_init(|| open(path).map(Arc::new)).clone();
    if result.is_err() { _forget(&slot); }
    result
}

/// The slot of the file `id`: the one in [`LAST`], or a new one that replaces it.
fn _slot(id: FileId) -> Slot {
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(shared) = last.as_ref().filter(|s| s.id == id) { return shared.slot.clone(); }
    let slot = Slot::default();
    *last = Some(Shared { id, slot: slot.clone() });
    slot
}

/// Drop a failed `slot`, so the next request reads the file again.
fn _forget(slot: &Slot) {
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if last.as_ref().is_some_and(|s| Arc::ptr_eq(&s.slot, slot)) { *last = None; }
}

/// Page `index` (0-based) of `comic`, at its own size.
pub fn render_page(comic: &Comic, index: usize) -> Result<RenderedPage, String> {
    let count = comic.count();
    let Some(data) = comic.pages.get(index) else { return Err(format!("page {} does not exist ({count} pages)", index + 1)) };
    let raw = decode(data, None)?;
    Ok(RenderedPage { raw, count, scale: 1.0, links: Vec::new(), text: Default::default() })
}

/// Size of every page of `comic`, read from the start of each picture (it is
/// not decoded); a page whose size cannot be read gets the size of the first
/// readable one, and the view fixes it once the page is decoded.
pub fn page_sizes(comic: &Comic) -> Result<Vec<PageSize>, String> {
    let sizes: Vec<Option<(i32, i32)>> = comic.pages.iter().map(|data| _picture_size(data)).collect();
    let fallback = sizes.iter().flatten().next().copied().ok_or("no page of the comic is a picture this viewer can read")?;
    Ok(sizes.into_iter().map(|size| {
        let (w, h) = size.unwrap_or(fallback);
        PageSize { width: w.max(1) as f64, height: h.max(1) as f64, scale: 1.0 }
    }).collect())
}

/// Size of the picture in `data`, read from its header. Only a header that
/// cannot be parsed goes to the picture loader.
fn _picture_size(data: &[u8]) -> Option<(i32, i32)> {
    if let Ok(size) = imagesize::blob_size(data) {
        if let (Ok(w), Ok(h)) = (i32::try_from(size.width), i32::try_from(size.height)) { return Some((w, h)); }
    }
    _loader_size(data)
}

/// Size of the picture in `data` from the picture loader. Slow: where
/// gdk-pixbuf uses glycin the loader decodes the whole picture in another process.
fn _loader_size(data: &[u8]) -> Option<(i32, i32)> {
    let loader = gtk4::gdk_pixbuf::PixbufLoader::new();
    let size = std::rc::Rc::new(std::cell::Cell::new(None));
    let seen = size.clone();
    loader.connect_size_prepared(move |_, w, h| seen.set(Some((w, h))));
    for chunk in data.chunks(SIZE_CHUNK) {
        if loader.write(chunk).is_err() || size.get().is_some() { break; }
    }
    // The picture was not read to its end: closing it is expected to fail.
    let _ = loader.close();
    size.get()
}

/// Page `index` of `comic` scaled to `width` pixels wide, for the page panel.
pub fn render_page_thumb(comic: &Comic, index: usize, width: i32) -> Result<RawImage, String> {
    let data = comic.pages.get(index).ok_or_else(|| format!("page {} does not exist", index + 1))?;
    decode(data, Some((width, -1)))
}

/// The first page scaled to fit a `px` x `px` box, for the thumbnail strip.
/// Only that page is extracted.
pub fn render_thumb(path: &Path, px: i32) -> Result<RawImage, String> {
    let entries = opusdm_archive::list(path).map_err(|e| e.to_string())?;
    let first = entries
        .iter()
        .filter(|e| e.kind == opusdm_archive::EntryKind::File && is_page_name(&e.path))
        .min_by(|a, b| natural_cmp(&a.path, &b.path))
        .ok_or("the comic has no pages")?;
    let mut data = Vec::new();
    opusdm_archive::extract_entry(path, &first.path, &mut data).map_err(|e| e.to_string())?;
    decode(&data, Some((px, px)))
}

/// Decode a stored picture, scaled to fit `fit` (`-1` leaves a side free)
/// when given, turned as its EXIF orientation says. Safe on any thread.
fn decode(data: &[u8], fit: Option<(i32, i32)>) -> Result<RawImage, String> {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(data));
    let pixbuf = match fit {
        Some((w, h)) => Pixbuf::from_stream_at_scale(&stream, w, h, true, gio::Cancellable::NONE),
        None => Pixbuf::from_stream(&stream, gio::Cancellable::NONE),
    };
    let pixbuf = pixbuf.map_err(|e| format!("a page cannot be decoded: {}", e.message()))?;
    Ok(RawImage::from_pixbuf(&upright(pixbuf)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gtk4::gdk_pixbuf::Colorspace;
    use std::io::Write;

    /// PNG bytes of a `w` x `h` picture.
    fn png(w: i32, h: i32) -> Vec<u8> {
        let pixbuf = Pixbuf::new(Colorspace::Rgb, false, 8, w, h).unwrap();
        pixbuf.fill(0x00ff00ff);
        pixbuf.save_to_bufferv("png", &[]).unwrap()
    }

    /// Write a `.cbz` holding `entries` (name, bytes) in that order.
    pub(crate) fn write_cbz(path: &Path, entries: &[(&str, Vec<u8>)]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    /// A `.cbz` whose pages are 10, 20 and 30 pixels wide (stored out of order).
    pub(crate) fn sample_cbz(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("comic.cbz");
        write_cbz(&path, &[("p10.png", png(30, 6)), ("p2.png", png(20, 6)), ("p1.png", png(10, 6)), ("ComicInfo.xml", b"<x/>".to_vec()), ("__MACOSX/._p1.png", b"fork".to_vec())]);
        path
    }

    #[test]
    fn pages_are_pictures_only() {
        assert!(is_page_name("001.jpg"));
        assert!(is_page_name("Chapter 1/Page 02.JPEG"));
        assert!(is_page_name("a.webp"));
        assert!(!is_page_name("ComicInfo.xml"));
        assert!(!is_page_name("__MACOSX/._001.jpg"));
        assert!(!is_page_name("sub/.hidden.png"));
        assert!(!is_page_name("noext"));
    }

    #[test]
    fn pages_come_in_natural_order() {
        let dir = tempfile::tempdir().unwrap();
        let comic = open(&sample_cbz(dir.path())).unwrap();
        assert_eq!(comic.count(), 3);
        let widths: Vec<u32> = (0..3).map(|i| render_page(&comic, i).unwrap().raw.width).collect();
        assert_eq!(widths, vec![10, 20, 30], "p1, p2, p10");
        let page = render_page(&comic, 0).unwrap();
        assert_eq!((page.count, page.scale), (3, 1.0));
        assert!(render_page(&comic, 3).is_err());
    }

    #[test]
    fn page_sizes_are_read_without_decoding() {
        let dir = tempfile::tempdir().unwrap();
        let comic = open(&sample_cbz(dir.path())).unwrap();
        let sizes: Vec<(f64, f64)> = page_sizes(&comic).unwrap().iter().map(|s| (s.width, s.height)).collect();
        assert_eq!(sizes, vec![(10.0, 6.0), (20.0, 6.0), (30.0, 6.0)]);
        // A page that is not a picture gets the size of the first readable one.
        let path = dir.path().join("broken.cbz");
        write_cbz(&path, &[("1.png", b"not a png".to_vec()), ("2.png", png(7, 9))]);
        let sizes: Vec<(f64, f64)> = page_sizes(&open(&path).unwrap()).unwrap().iter().map(|s| (s.width, s.height)).collect();
        assert_eq!(sizes, vec![(7.0, 9.0), (7.0, 9.0)]);
    }

    #[test]
    fn a_shared_comic_is_read_once_until_the_file_changes() {
        // The other tests replace the shared comic at any time, so a few tries.
        let dir = tempfile::tempdir().unwrap();
        let path = sample_cbz(dir.path());
        let shared = (0..50).any(|_| Arc::ptr_eq(&open_shared(&path).unwrap(), &open_shared(&path).unwrap()));
        assert!(shared, "the second request gets the comic of the first");
        write_cbz(&path, &[("1.png", png(7, 9))]);
        assert_eq!(open_shared(&path).unwrap().count(), 1, "a changed file is read again");
    }

    #[test]
    fn a_comic_that_failed_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("late.cbz");
        assert!(open_shared(&path).is_err());
        std::fs::write(&path, b"not an archive").unwrap();
        assert!(open_shared(&path).is_err());
        let slot = _slot(FileId { path: path.clone(), len: 1, modified: None });
        _forget(&slot);
        assert!(!Arc::ptr_eq(&slot, &_slot(FileId { path, len: 1, modified: None })), "a forgotten slot is not reused");
    }

    #[test]
    fn the_size_comes_from_the_header_alone() {
        // Only the start of the file: a loader that decodes the picture fails on it.
        let whole = png(40, 25);
        assert_eq!(_picture_size(&whole[..40]), Some((40, 25)));
        let whole = Pixbuf::new(Colorspace::Rgb, false, 8, 33, 21).unwrap().save_to_bufferv("jpeg", &[]).unwrap();
        assert_eq!(_picture_size(&whole[..whole.len() / 2]), Some((33, 21)));
    }

    #[test]
    fn thumbnails_fit_their_box() {
        let dir = tempfile::tempdir().unwrap();
        let path = sample_cbz(dir.path());
        let thumb = render_thumb(&path, 5).unwrap();
        assert_eq!((thumb.width, thumb.height), (5, 3), "the first page, 10 x 6, fits a 5 x 5 box");
        let comic = open(&path).unwrap();
        assert_eq!(render_page_thumb(&comic, 2, 15).unwrap().width, 15);
    }

    #[test]
    fn a_comic_without_pictures_or_a_damaged_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.cbz");
        write_cbz(&empty, &[("readme.txt", b"hi".to_vec())]);
        assert!(open(&empty).err().expect("no pages is an error").contains("no pages"));
        assert!(render_thumb(&empty, 10).is_err());
        let bad = dir.path().join("bad.cbz");
        std::fs::write(&bad, b"not an archive").unwrap();
        assert!(open(&bad).is_err());
        let broken = dir.path().join("broken.cbz");
        write_cbz(&broken, &[("1.png", b"not a png".to_vec())]);
        let comic = open(&broken).unwrap();
        assert!(render_page(&comic, 0).unwrap_err().contains("cannot be decoded"));
    }
}
