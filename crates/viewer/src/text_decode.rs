//! Text file bytes to a `String`: UTF-8, or UTF-16 told by its byte order mark.

/// Byte order mark of a UTF-8 text.
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
/// Byte order mark of a little-endian UTF-16 text.
const UTF16_LE_BOM: [u8; 2] = [0xFF, 0xFE];
/// Byte order mark of a big-endian UTF-16 text.
const UTF16_BE_BOM: [u8; 2] = [0xFE, 0xFF];

/// True when `head` starts with a UTF-16 byte order mark (either order).
pub fn has_utf16_bom(head: &[u8]) -> bool {
    head.starts_with(&UTF16_LE_BOM) || head.starts_with(&UTF16_BE_BOM)
}

/// The text of `bytes`: UTF-16 LE / BE when it starts with their byte order
/// mark, else UTF-8 (a UTF-8 byte order mark is dropped). Invalid sequences
/// become U+FFFD, as with `String::from_utf8_lossy`.
pub fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&UTF16_LE_BOM) { return _decode_utf16(rest, u16::from_le_bytes); }
    if let Some(rest) = bytes.strip_prefix(&UTF16_BE_BOM) { return _decode_utf16(rest, u16::from_be_bytes); }
    let rest = bytes.strip_prefix(&UTF8_BOM).unwrap_or(bytes);
    String::from_utf8_lossy(rest).into_owned()
}

/// UTF-16 units of `bytes` read with `unit`; an odd last byte becomes U+FFFD.
fn _decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let (pairs, rest) = bytes.as_chunks::<2>();
    let odd = !rest.is_empty();
    let units = pairs.iter().map(|pair| unit(*pair));
    let mut text: String = char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect();
    if odd { text.push(char::REPLACEMENT_CHARACTER); }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` as UTF-16 with its byte order mark, little or big endian.
    fn utf16(text: &str, little: bool) -> Vec<u8> {
        let mut out = if little { UTF16_LE_BOM.to_vec() } else { UTF16_BE_BOM.to_vec() };
        for u in text.encode_utf16() {
            out.extend_from_slice(&if little { u.to_le_bytes() } else { u.to_be_bytes() });
        }
        out
    }

    #[test]
    fn utf16_with_a_bom_is_decoded_in_both_orders() {
        let text = "# Lines\r\nKey=Valore è \u{1F600}\r\n";
        assert_eq!(decode_text(&utf16(text, true)), text);
        assert_eq!(decode_text(&utf16(text, false)), text);
    }

    #[test]
    fn utf8_is_kept_and_its_bom_dropped() {
        assert_eq!(decode_text("plain è\n".as_bytes()), "plain è\n");
        assert_eq!(decode_text(&[0xEF, 0xBB, 0xBF, b'a']), "a");
        assert_eq!(decode_text(b""), "");
    }

    #[test]
    fn broken_input_becomes_replacement_characters() {
        let mut bytes = utf16("ab", true);
        bytes.push(b'c');
        assert_eq!(decode_text(&bytes), "ab\u{FFFD}");
        // A lone high surrogate.
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x00, 0xD8, b'x', 0]), "\u{FFFD}x");
        assert_eq!(decode_text(&[b'a', 0xC9]), "a\u{FFFD}");
    }

    #[test]
    fn the_bom_check_sees_both_orders_only() {
        assert!(has_utf16_bom(&[0xFF, 0xFE, b'#', 0]));
        assert!(has_utf16_bom(&[0xFE, 0xFF]));
        assert!(!has_utf16_bom(&[0xEF, 0xBB, 0xBF]));
        assert!(!has_utf16_bom(b"text"));
    }
}
