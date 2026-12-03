//! Decode lyric-file bytes to a `String`. `.lrc` files are not guaranteed UTF-8
//! (CJK libraries ship Shift-JIS / GB18030 / UTF-16); decode BOM-marked encodings
//! first, then UTF-8, then a detected legacy charset, never panicking.

/// Decode `bytes` to text. Strategy: honor a UTF-8/UTF-16 BOM; else try strict
/// UTF-8; else detect a legacy charset with `chardetng` and decode with
/// `encoding_rs` (lossy as a last resort).
pub fn decode_bytes(bytes: &[u8]) -> String {
    // BOM wins (UTF-8 / UTF-16LE / UTF-16BE).
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _) = enc.decode_without_bom_handling(&bytes[bom_len..]);
        return text.into_owned();
    }
    // Strict UTF-8 (the common case).
    if let Ok(s) = core::str::from_utf8(bytes) {
        return s.to_owned();
    }
    // Legacy charset: detect, then decode lossily.
    let mut det = chardetng::EncodingDetector::new();
    det.feed(bytes, true);
    let enc = det.guess(None, true);
    let (text, _, _) = enc.decode(bytes);
    text.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf8_and_strips_bom() {
        assert_eq!(decode_bytes("hello".as_bytes()), "hello");
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("bom".as_bytes());
        assert_eq!(decode_bytes(&bom), "bom");
    }

    #[test]
    fn decodes_utf16le_bom() {
        let mut b = vec![0xFF, 0xFE];
        for u in "hi".encode_utf16() {
            b.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_bytes(&b), "hi");
    }

    // NOTE: the CJK samples below are multi-line realistic lyric blocks, NOT a
    // couple of characters. `chardetng` is a statistical detector tuned for
    // page-length text; 2-3 characters are too few to disambiguate GB18030 from
    // EUC-KR, or Shift-JIS from windows-1252. A real `.lrc` is a whole song, so a
    // realistic fixture both passes and reflects actual input. The characters used
    // are common BMP CJK so GBK/GB18030 (and Shift_JIS/windows-31j) round-trip
    // identically regardless of which label the detector picks.
    #[test]
    fn decodes_gb18030_chinese() {
        let original = "月光洒在大地上\n我们一起歌唱这首歌\n微风轻轻吹过山谷\n星星在夜空中闪耀";
        let (bytes, _, _) = encoding_rs::GB18030.encode(original);
        assert_eq!(decode_bytes(&bytes), original);
    }

    #[test]
    fn decodes_shift_jis_japanese() {
        let original = "月の光が大地を照らす\n私たちは一緒に歌おう\n風がやさしく山を吹き抜ける\n星が夜空に輝いている";
        let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(original);
        assert_eq!(decode_bytes(&bytes), original);
    }

    #[test]
    fn invalid_bytes_never_panic() {
        let _ = decode_bytes(&[0xFF, 0x00, 0x9A, 0xF0]);
    }
}
