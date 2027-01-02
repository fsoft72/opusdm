//! Tells whether the entries of an archive can be read on their own, in any
//! order, from the first bytes of the file.

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Bytes read from the start of the file: more than any header checked here needs.
const HEAD_LEN: u64 = 64;
const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
const RAR4_MAGIC: &[u8] = b"Rar!\x1a\x07\x00";
const RAR5_MAGIC: &[u8] = b"Rar!\x1a\x07\x01\x00";
/// Type of the main header, right after the signature.
const RAR4_MAIN: u8 = 0x73;
const RAR5_MAIN: u64 = 1;
/// Flags of the RAR 4 main header: part of a set, solid, encrypted headers.
const RAR4_BLOCKERS: u16 = 0x0001 | 0x0008 | 0x0080;
/// Flags of any RAR 5 header: an extra area size, a data area size follow.
const RAR5_HAS_EXTRA: u64 = 0x0001;
const RAR5_HAS_DATA: u64 = 0x0002;
/// Flags of the RAR 5 main header: part of a set, solid.
const RAR5_BLOCKERS: u64 = 0x0001 | 0x0004;

/// True when every entry of `archive` is compressed on its own: a ZIP, or a
/// RAR that is not solid and not split. Anything else, and a file that cannot
/// be read, is false: the caller reads it in order and reports the error.
pub fn is_random_access(archive: &Path) -> bool {
    let mut head = Vec::new();
    let read = File::open(archive).and_then(|f| f.take(HEAD_LEN).read_to_end(&mut head));
    read.is_ok() && _head_is_random_access(&head)
}

/// [`is_random_access`] on the first bytes of the file.
fn _head_is_random_access(head: &[u8]) -> bool {
    if head.starts_with(ZIP_MAGIC) { return true; }
    if let Some(rest) = head.strip_prefix(RAR5_MAGIC) { return _rar5_flags(rest).is_some_and(|f| f & RAR5_BLOCKERS == 0); }
    if let Some(rest) = head.strip_prefix(RAR4_MAGIC) { return _rar4_flags(rest).is_some_and(|f| f & RAR4_BLOCKERS == 0); }
    false
}

/// Flags of the RAR 4 main header in `rest`: checksum (2 bytes), type, flags.
fn _rar4_flags(rest: &[u8]) -> Option<u16> {
    if *rest.get(2)? != RAR4_MAIN { return None; }
    Some(u16::from_le_bytes([*rest.get(3)?, *rest.get(4)?]))
}

/// Archive flags of the RAR 5 main header in `rest`: checksum (4 bytes), then
/// the header size, type, header flags, optional sizes and archive flags.
fn _rar5_flags(rest: &[u8]) -> Option<u64> {
    let mut rest = rest.get(4..)?;
    _vint(&mut rest)?;
    if _vint(&mut rest)? != RAR5_MAIN { return None; }
    let flags = _vint(&mut rest)?;
    if flags & RAR5_HAS_EXTRA != 0 { _vint(&mut rest)?; }
    if flags & RAR5_HAS_DATA != 0 { _vint(&mut rest)?; }
    _vint(&mut rest)
}

/// Take a RAR 5 number from `bytes`: 7 bits per byte, lowest first, the high
/// bit tells that another byte follows.
fn _vint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let (byte, rest) = bytes.split_first()?;
        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 { return Some(value); }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Start of a RAR 4 file with these main header flags.
    fn rar4(flags: u16) -> Vec<u8> {
        [RAR4_MAGIC, &[0xcf, 0x90, RAR4_MAIN], &flags.to_le_bytes(), &[0x0d, 0]].concat()
    }

    /// Start of a RAR 5 file: `fields` are the bytes after the header size.
    fn rar5(fields: &[u8]) -> Vec<u8> {
        [RAR5_MAGIC, &[1, 2, 3, 4, 0x8a, 0x00], fields].concat()
    }

    #[test]
    fn zip_and_plain_rar_are_random_access() {
        assert!(_head_is_random_access(b"PK\x03\x04rest"));
        assert!(_head_is_random_access(&rar4(0)));
        assert!(_head_is_random_access(&rar5(&[1, 0, 0])));
        assert!(_head_is_random_access(&rar5(&[1, 1, 7, 0])), "the extra area size is skipped");
    }

    #[test]
    fn solid_split_encrypted_and_unknown_files_are_not() {
        for flags in [0x0001, 0x0008, 0x0080] { assert!(!_head_is_random_access(&rar4(flags)), "{flags:#x}"); }
        assert!(!_head_is_random_access(&rar5(&[1, 0, 4])), "solid");
        assert!(!_head_is_random_access(&rar5(&[1, 1, 4, 1])), "split");
        assert!(!_head_is_random_access(&rar5(&[4, 0, 0])), "encrypted headers come first");
        assert!(!_head_is_random_access(b"7z\xbc\xaf\x27\x1c"));
        assert!(!_head_is_random_access(RAR4_MAGIC), "cut short");
        assert!(!_head_is_random_access(b""));
    }
}
