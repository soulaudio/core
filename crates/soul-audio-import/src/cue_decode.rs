//! Cue-sheet byte -> text decoding: cue files carry no charset declaration
//! (unlike e.g. an ID3 frame or a text file with a `<?xml encoding=…?>`
//! header), so a real-world `.cue` is UTF-8 (with or without a BOM),
//! Windows-1252/Latin-1, or Shift-JIS, decided purely by sniffing the bytes.

/// Decode cue-sheet bytes into text. Cue files carry no charset; real ones are
/// UTF-8 (with or without BOM), Windows-1252/Latin-1, or Shift-JIS. Strip a
/// UTF-8 BOM, try strict UTF-8, else sniff with `chardetng` and decode via
/// `encoding_rs`. Lossy as a last resort so parsing always proceeds.
#[allow(dead_code)] // called from the real cue Segmenter, wired up in a later task
pub(crate) fn decode_cue_bytes(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(s) = core::str::from_utf8(bytes) {
        return s.to_owned();
    }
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
    fn strips_utf8_bom() {
        let mut b = vec![0xEF, 0xBB, 0xBF];
        b.extend_from_slice("TITLE \"Hi\"".as_bytes());
        assert_eq!(decode_cue_bytes(&b), "TITLE \"Hi\"");
    }
    #[test]
    fn decodes_latin1_accents() {
        // "Café" in Windows-1252: 0xE9 = é
        let b = [b'C', b'a', b'f', 0xE9];
        assert_eq!(decode_cue_bytes(&b), "Café");
    }
    #[test]
    fn decodes_shift_jis() {
        // Shift-JIS for "音楽" (ongaku)
        let b = [0x89, 0xB9, 0x8A, 0x79];
        assert_eq!(decode_cue_bytes(&b), "音楽");
    }
    #[test]
    fn plain_ascii_unchanged() {
        assert_eq!(decode_cue_bytes(b"REM GENRE Rock"), "REM GENRE Rock");
    }
}
