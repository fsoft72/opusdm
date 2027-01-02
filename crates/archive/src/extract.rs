//! Extraction: one entry to a stream, or a selection / everything to a folder.

use crate::error::{ArchiveError, Result};
use crate::{names, random};
use crate::reader::{EntryKind, Reader};
use crate::writer::DiskWriter;
use std::collections::HashSet;
use std::io::Write;
use std::path::Path;

/// Size in bytes from which [`read_files`] uses threads.
const PARALLEL_MIN: u64 = 16 * 1024 * 1024;
/// Most threads [`read_files`] uses.
const MAX_THREADS: usize = 8;

/// What an extraction did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Extracted {
    /// Entries written (folders are not counted).
    pub written: usize,
    /// Entries left alone because the destination already had them.
    pub skipped: usize,
}

/// Copy the file `name` of `archive` into `out`.
pub fn extract_entry(archive: &Path, name: &str, out: &mut dyn Write) -> Result<()> {
    let wanted = names::normalize(name);
    let mut reader = Reader::open(archive)?;
    while reader.next_header()? {
        if names::normalize(&reader.entry_path()) != wanted {
            continue;
        }
        if reader.entry_kind() != EntryKind::File {
            return Err(ArchiveError::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{wanted:?} is not a file"))));
        }
        return _copy_data(&mut reader, out);
    }
    Err(ArchiveError::NotFound(wanted))
}

/// The data of every file of `archive` whose normalised name `wanted`
/// accepts, as `(name, bytes)` in archive order. A solid archive is read in
/// one pass, so it is decompressed once; a big one whose entries can be read
/// on their own is shared out among threads.
pub fn read_files(archive: &Path, wanted: &(dyn Fn(&str) -> bool + Sync)) -> Result<Vec<(String, Vec<u8>)>> {
    let big = archive.metadata().is_ok_and(|m| m.len() >= PARALLEL_MIN);
    if big && random::is_random_access(archive) {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(MAX_THREADS);
        // On a failure the pass in order below decides the result and the error.
        if let Ok(files) = _read_shared(archive, wanted, threads) { return Ok(files); }
    }
    Ok(_read_share(archive, wanted, 0, 1)?.into_iter().map(|(_, name, data)| (name, data)).collect())
}

/// A file read from an archive: its place among the wanted ones, name and data.
type Numbered = (usize, String, Vec<u8>);

/// [`read_files`] on `threads` threads, each with its own reader.
fn _read_shared(archive: &Path, wanted: &(dyn Fn(&str) -> bool + Sync), threads: usize) -> Result<Vec<(String, Vec<u8>)>> {
    let shares: Result<Vec<Vec<Numbered>>> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|share| scope.spawn(move || _read_share(archive, wanted, share, threads))).collect();
        workers.into_iter().map(|w| w.join().unwrap_or_else(|_| Err(ArchiveError::Read("a reader thread panicked".into())))).collect()
    });
    let mut files: Vec<Numbered> = shares?.into_iter().flatten().collect();
    files.sort_unstable_by_key(|(place, _, _)| *place);
    Ok(files.into_iter().map(|(_, name, data)| (name, data)).collect())
}

/// Read the wanted files whose place modulo `shares` is `share`; the others
/// are skipped without decompressing them.
fn _read_share(archive: &Path, wanted: &dyn Fn(&str) -> bool, share: usize, shares: usize) -> Result<Vec<Numbered>> {
    let mut reader = Reader::open(archive)?;
    let mut files = Vec::new();
    let mut place = 0;
    while reader.next_header()? {
        let name = names::normalize(&reader.entry_path());
        if reader.entry_kind() != EntryKind::File || !wanted(&name) {
            continue;
        }
        if place % shares == share {
            let mut data = Vec::with_capacity(reader.entry_size() as usize);
            _copy_data(&mut reader, &mut data)?;
            files.push((place, name, data));
        }
        place += 1;
    }
    Ok(files)
}

/// Write the data of the reader's current entry to `out`, filling the holes
/// of sparse entries with zeros.
fn _copy_data(reader: &mut Reader, out: &mut dyn Write) -> Result<()> {
    let mut pos: i64 = 0;
    while let Some((block, offset)) = reader.next_block()? {
        if offset > pos {
            _write_zeros(out, (offset - pos) as u64)?;
        }
        out.write_all(block)?;
        pos = offset + block.len() as i64;
    }
    Ok(())
}

/// Write `count` zero bytes to `out`.
fn _write_zeros(out: &mut dyn Write, mut count: u64) -> Result<()> {
    const ZEROS: [u8; 4096] = [0; 4096];
    while count > 0 {
        let step = count.min(ZEROS.len() as u64) as usize;
        out.write_all(&ZEROS[..step])?;
        count -= step as u64;
    }
    Ok(())
}

/// Extract `only` (names, folders take everything below them) or the whole
/// archive into the existing folder `dest`. Existing files are never
/// overwritten, and a hard link whose target was not written by this same
/// extraction is refused. `cancel` is polled before every entry and every
/// data block.
pub fn extract(archive: &Path, dest: &Path, only: Option<&[String]>, cancel: &dyn Fn() -> bool) -> Result<Extracted> {
    if !dest.is_dir() {
        return Err(ArchiveError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, format!("{} is not a folder", dest.display()))));
    }
    let selection: Option<Vec<String>> = only.map(|names| names.iter().map(|n| names::normalize(n)).collect());
    if let Some(sel) = &selection {
        if let Some(bad) = sel.iter().find(|n| n.is_empty() || !names::is_safe(n)) {
            return Err(ArchiveError::UnsafePath(bad.clone()));
        }
    }
    let mut reader = Reader::open(archive)?;
    let mut writer = DiskWriter::new()?;
    let mut done = Extracted::default();
    let mut hits = vec![false; selection.as_ref().map_or(0, Vec::len)];
    // Names of the files written by this extraction, the only valid hard
    // link targets.
    let mut written: HashSet<String> = HashSet::new();
    while reader.next_header()? {
        if cancel() {
            return Err(ArchiveError::Cancelled);
        }
        let name = names::normalize(&reader.entry_path());
        if name.is_empty() {
            continue;
        }
        if let Some(sel) = &selection {
            if !names::is_selected(&name, sel) {
                continue;
            }
            for (hit, wanted) in hits.iter_mut().zip(sel) {
                *hit |= names::is_selected(&name, std::slice::from_ref(wanted));
            }
        }
        let link = reader.entry_hardlink().map(|l| names::normalize(&l));
        if !names::is_safe(&name) || link.as_deref().is_some_and(|l| !names::is_safe(l)) {
            return Err(ArchiveError::UnsafePath(name));
        }
        let is_dir = reader.entry_kind() == EntryKind::Dir;
        if let Ok(existing) = dest.join(&name).symlink_metadata() {
            // A folder already there is kept as it is (its permissions too).
            if !(is_dir && existing.is_dir()) {
                done.skipped += 1;
            }
            continue;
        }
        // A hard link may only point at a file this extraction wrote: one to
        // a file already in `dest` would let the entry's data rewrite it.
        if link.as_ref().is_some_and(|l| !written.contains(l)) {
            return Err(ArchiveError::UnsafePath(name));
        }
        let entry = writer
            .write_header(&reader, dest, &name, link.as_deref())
            .and_then(|()| _copy_to_disk(&mut reader, &mut writer, cancel))
            .and_then(|()| writer.finish_entry());
        if let Err(e) = entry {
            // The entry did not exist before (checked above), so whatever is
            // there now is a partial write: a later run would skip it as
            // already extracted. Close the writer first so it holds no file.
            drop(writer);
            if !is_dir {
                _remove_partial(&dest.join(&name));
            }
            return Err(e);
        }
        if !is_dir {
            done.written += 1;
            written.insert(name);
        }
    }
    writer.close()?;
    if let (Some(sel), true) = (&selection, hits.contains(&false)) {
        let missing = sel.iter().zip(&hits).find(|(_, hit)| !**hit).map(|(n, _)| n.clone()).unwrap_or_default();
        return Err(ArchiveError::NotFound(missing));
    }
    Ok(done)
}

/// Remove the partly written entry at `path`. A missing entry is fine; any
/// other failure is printed, since the caller already reports the first error.
fn _remove_partial(path: &Path) {
    let Err(e) = std::fs::remove_file(path) else { return };
    if e.kind() == std::io::ErrorKind::NotFound { return; }
    eprintln!("opusdm-archive: cannot remove the partial file {}: {e}", path.display());
}

/// Move the data of the reader's current entry to the disk writer.
fn _copy_to_disk(reader: &mut Reader, writer: &mut DiskWriter, cancel: &dyn Fn() -> bool) -> Result<()> {
    while let Some((block, offset)) = reader.next_block()? {
        if cancel() {
            return Err(ArchiveError::Cancelled);
        }
        writer.write_block(block, offset)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_read_the_same_files_in_the_same_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("many.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for i in 0..23u8 {
            zip.start_file(format!("{}.bin", 50 - i), zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(&vec![i; 1000 * i as usize]).unwrap();
        }
        zip.finish().unwrap();
        let wanted = |name: &str| name != "45.bin";
        let expected = read_files(&path, &wanted).unwrap();
        assert_eq!(expected.len(), 22);
        for threads in [1, 2, 8, 40] { assert_eq!(_read_shared(&path, &wanted, threads).unwrap(), expected, "{threads} threads"); }
    }
}
