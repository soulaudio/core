//! Header-only facts about side files: image dimensions without decoding
//! (JPEG SOF, PNG IHDR, WebP VP8/VP8L/VP8X, GIF LSD, BMP, TIFF IFD, JPEG XL
//! SizeHeader; AVIF/HEIC recognised with size 0×0) and a best-effort PDF page
//! count. `no_std`, no-alloc, bounded reads.

use embedded_io::SeekFrom;
use soul_audio_catalog::ImageFormat;
use soul_audio_core::SeekSource;

use crate::locate::read_full;
use crate::util::read_exact;

/// Header facts of an image side file. Dimensions are as stored in the header
/// (EXIF orientation is not applied).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    pub format: ImageFormat,
    /// Pixels, clamped to `u16::MAX`; `0` when the format is known but its size is not.
    pub width: u16,
    pub height: u16,
}

fn clamp(v: u32) -> u16 {
    u16::try_from(v).unwrap_or(u16::MAX)
}

fn at<S: SeekSource>(src: &mut S, off: u64, buf: &mut [u8]) -> Option<()> {
    src.seek(SeekFrom::Start(off)).ok()?;
    read_exact(src, buf).ok()
}

fn u24le(b: &[u8]) -> u32 {
    u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16
}

/// Sniff `src` and read its dimensions from headers only.
pub fn image_info<S: SeekSource>(src: &mut S) -> Option<ImageInfo> {
    let mut buf = [0u8; 32];
    src.seek(SeekFrom::Start(0)).ok()?;
    let n = read_full(src, &mut buf).ok()?;
    let h = &buf[..n];
    let mk = |format, (w, ht): (u32, u32)| ImageInfo {
        format,
        width: clamp(w),
        height: clamp(ht),
    };
    if h.starts_with(&[0x89, b'P', b'N', b'G']) && n >= 24 {
        let w = u32::from_be_bytes([h[16], h[17], h[18], h[19]]);
        let ht = u32::from_be_bytes([h[20], h[21], h[22], h[23]]);
        return Some(mk(ImageFormat::Png, (w, ht)));
    }
    if (h.starts_with(b"GIF87a") || h.starts_with(b"GIF89a")) && n >= 10 {
        let w = u16::from_le_bytes([h[6], h[7]]);
        let ht = u16::from_le_bytes([h[8], h[9]]);
        return Some(mk(ImageFormat::Gif, (w.into(), ht.into())));
    }
    if h.starts_with(b"BM") && n >= 26 {
        let dib = u32::from_le_bytes([h[14], h[15], h[16], h[17]]);
        if !matches!(dib, 12 | 40 | 52 | 56 | 64 | 108 | 124) {
            return None;
        }
        let dims = if dib == 12 {
            (
                u32::from(u16::from_le_bytes([h[18], h[19]])),
                u32::from(u16::from_le_bytes([h[20], h[21]])),
            )
        } else {
            let w = i32::from_le_bytes([h[18], h[19], h[20], h[21]]);
            let ht = i32::from_le_bytes([h[22], h[23], h[24], h[25]]);
            (w.unsigned_abs(), ht.unsigned_abs())
        };
        return Some(mk(ImageFormat::Bmp, dims));
    }
    if h.starts_with(b"RIFF") && n >= 25 && &h[8..12] == b"WEBP" {
        let dims = match &h[12..16] {
            b"VP8X" if n >= 30 => (1 + u24le(&h[24..27]), 1 + u24le(&h[27..30])),
            b"VP8L" if h[20] == 0x2f => {
                let b = u32::from_le_bytes([h[21], h[22], h[23], h[24]]);
                (1 + (b & 0x3FFF), 1 + ((b >> 14) & 0x3FFF))
            }
            b"VP8 " if n >= 30 && h[23..26] == [0x9d, 0x01, 0x2a] => (
                u32::from(u16::from_le_bytes([h[26], h[27]]) & 0x3FFF),
                u32::from(u16::from_le_bytes([h[28], h[29]]) & 0x3FFF),
            ),
            _ => return None,
        };
        return Some(mk(ImageFormat::Webp, dims));
    }
    if h.starts_with(&[0xFF, 0xD8]) {
        return jpeg(src).map(|d| mk(ImageFormat::Jpeg, d));
    }
    if h.starts_with(b"II*\0") || h.starts_with(b"MM\0*") {
        return tiff(src, h[0] == b'I').map(|d| mk(ImageFormat::Tiff, d));
    }
    if h.starts_with(&[0xFF, 0x0A]) {
        return jxl_size(&h[2..]).map(|d| mk(ImageFormat::Jxl, d));
    }
    if h.starts_with(&[0, 0, 0, 12, b'J', b'X', b'L', b' ']) {
        return jxl_container(src).map(|d| mk(ImageFormat::Jxl, d));
    }
    if n >= 12 && &h[4..8] == b"ftyp" {
        let brand = |b: &[u8]| match b {
            b"avif" | b"avis" => Some(ImageFormat::Avif),
            b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" => Some(ImageFormat::Heic),
            _ => None,
        };
        let major = &h[8..12];
        let format = if matches!(major, b"mif1" | b"msf1") {
            // Generic major brand: the compatible brands (after the 4-byte
            // minor version) say which codec.
            h.get(16..n)
                .unwrap_or(&[])
                .chunks_exact(4)
                .find_map(brand)?
        } else {
            brand(major)?
        };
        return Some(ImageInfo {
            format,
            width: 0,
            height: 0,
        });
    }
    None
}

fn jpeg<S: SeekSource>(src: &mut S) -> Option<(u32, u32)> {
    let mut pos = 2u64;
    for _ in 0..1024 {
        let mut m = [0u8; 2];
        at(src, pos, &mut m)?;
        if m[0] != 0xFF {
            return None;
        }
        match m[1] {
            0xFF => pos += 1, // fill byte
            0x01 | 0xD0..=0xD8 => pos += 2,
            0xD9 | 0xDA => return None, // EOI / SOS before any SOF
            marker => {
                let mut l = [0u8; 2];
                read_exact(src, &mut l).ok()?;
                let len = u64::from(u16::from_be_bytes(l));
                if len < 2 {
                    return None;
                }
                if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                    let mut sof = [0u8; 5];
                    read_exact(src, &mut sof).ok()?;
                    let ht = u16::from_be_bytes([sof[1], sof[2]]);
                    let w = u16::from_be_bytes([sof[3], sof[4]]);
                    return Some((w.into(), ht.into()));
                }
                pos += 2 + len;
            }
        }
    }
    None
}

fn tiff<S: SeekSource>(src: &mut S, le: bool) -> Option<(u32, u32)> {
    let u16_ = |b: [u8; 2]| {
        if le {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    };
    let u32_ = |b: [u8; 4]| {
        if le {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    };
    let mut b4 = [0u8; 4];
    at(src, 4, &mut b4)?;
    let ifd = u64::from(u32_(b4));
    let mut b2 = [0u8; 2];
    at(src, ifd, &mut b2)?;
    let (mut w, mut ht) = (0u32, 0u32);
    for i in 0..u64::from(u16_(b2).min(256)) {
        let mut e = [0u8; 12];
        at(src, ifd + 2 + i * 12, &mut e)?;
        let v = if u16_([e[2], e[3]]) == 3 {
            u32::from(u16_([e[8], e[9]]))
        } else {
            u32_([e[8], e[9], e[10], e[11]])
        };
        match u16_([e[0], e[1]]) {
            256 => w = v,
            257 => ht = v,
            _ => {}
        }
        if w != 0 && ht != 0 {
            break;
        }
    }
    Some((w, ht))
}

/// LSB-first bit reader over a JPEG XL codestream (after `FF 0A`).
struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn u(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for i in 0..n {
            let byte = *self.b.get(self.pos / 8)?;
            v |= u32::from((byte >> (self.pos % 8)) & 1) << i;
            self.pos += 1;
        }
        Some(v)
    }

    /// SizeHeader distribution `U32(1+u(9), 1+u(13), 1+u(18), 1+u(30))`.
    fn size(&mut self) -> Option<u32> {
        let bits = [9, 13, 18, 30][self.u(2)? as usize];
        Some(1 + self.u(bits)?)
    }
}

fn jxl_size(cs: &[u8]) -> Option<(u32, u32)> {
    let mut r = Bits { b: cs, pos: 0 };
    let small = r.u(1)? == 1;
    let height = if small { (r.u(5)? + 1) * 8 } else { r.size()? };
    let ratio = r.u(3)?;
    let width = match ratio {
        0 if small => (r.u(5)? + 1) * 8,
        0 => r.size()?,
        _ => {
            const RATIOS: [(u64, u64); 7] =
                [(1, 1), (12, 10), (4, 3), (3, 2), (16, 9), (5, 4), (2, 1)];
            let (num, den) = RATIOS[ratio as usize - 1];
            (u64::from(height) * num / den) as u32
        }
    };
    Some((width, height))
}

fn jxl_container<S: SeekSource>(src: &mut S) -> Option<(u32, u32)> {
    let mut pos = 0u64;
    for _ in 0..64 {
        let mut hd = [0u8; 8];
        at(src, pos, &mut hd)?;
        let size = u64::from(u32::from_be_bytes([hd[0], hd[1], hd[2], hd[3]]));
        let skip = match &hd[4..8] {
            b"jxlc" => 0,
            b"jxlp" => 4,
            _ if size < 8 => return None,
            _ => {
                pos += size;
                continue;
            }
        };
        // A short codestream may end the file: read what is there.
        let mut cs = [0u8; 16];
        src.seek(SeekFrom::Start(pos + 8 + skip)).ok()?;
        let n = read_full(src, &mut cs).ok()?;
        if n < 2 || cs[..2] != [0xFF, 0x0A] {
            return None;
        }
        return jxl_size(&cs[2..n]);
    }
    None
}

/// Best-effort page count: the largest `/Count N` that sits in a dictionary
/// declaring `/Type /Pages` (so an outline's `/Count` never counts), scanning
/// the first and last `scratch.len()` bytes. `0` = unknown (e.g. page tree in
/// object streams). The largest page-tree count wins: an incremental update may
/// leave a stale tree in the file; we do not resolve which is live.
pub fn pdf_page_count<S: SeekSource>(src: &mut S, len: u64, scratch: &mut [u8]) -> u32 {
    let window = scratch.len() as u64;
    let mut best = 0u32;
    for start in [0, len.saturating_sub(window)] {
        if src.seek(SeekFrom::Start(start)).is_err() {
            return best;
        }
        let Ok(n) = read_full(src, scratch) else {
            return best;
        };
        best = best.max(scan_counts(&scratch[..n]));
        if len <= window {
            break;
        }
    }
    best
}

/// Byte range of the innermost `<< ... >>` dictionary around `key`, or `None`
/// when its opening `<<` is outside the window. A missing close (truncated
/// window) extends to the end.
fn enclosing_dict(b: &[u8], key: usize) -> Option<(usize, usize)> {
    let mut depth = 0u32;
    let mut i = key;
    let start = loop {
        if i < 2 {
            return None;
        }
        match &b[i - 2..i] {
            b">>" => {
                depth += 1;
                i -= 2;
                continue;
            }
            b"<<" if depth == 0 => break i,
            b"<<" => {
                depth -= 1;
                i -= 2;
                continue;
            }
            _ => {}
        }
        i -= 1;
    };
    let mut depth = 0u32;
    let mut end = b.len();
    let mut k = key;
    // Step two bytes past each delimiter so `>>>>` / `<<<<` pair up exactly once.
    while k + 2 <= b.len() {
        match &b[k..k + 2] {
            b"<<" => {
                depth += 1;
                k += 2;
            }
            b">>" if depth == 0 => {
                end = k;
                break;
            }
            b">>" => {
                depth -= 1;
                k += 2;
            }
            _ => k += 1,
        }
    }
    Some((start, end))
}

/// `/Type /Pages` (or `/Type/Pages`) in `d`; not `/Page`.
fn declares_pages(d: &[u8]) -> bool {
    let mut from = 0;
    while let Some(off) = d[from..].windows(5).position(|w| w == b"/Type") {
        let mut j = from + off + 5;
        while j < d.len() && d[j].is_ascii_whitespace() {
            j += 1;
        }
        if d[j..].starts_with(b"/Pages") && !d.get(j + 6).is_some_and(u8::is_ascii_alphanumeric) {
            return true;
        }
        from += off + 5;
    }
    false
}

fn scan_counts(b: &[u8]) -> u32 {
    let mut best = 0u32;
    let mut i = 0;
    while let Some(off) = b[i..].windows(6).position(|w| w == b"/Count") {
        let key = i + off;
        i = key + 6;
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let digits_at = j;
        let mut v = 0u32;
        while j < b.len() && b[j].is_ascii_digit() {
            v = v.saturating_mul(10).saturating_add(u32::from(b[j] - b'0'));
            j += 1;
        }
        // No digits, or a number cut off by the window end: skip.
        if j == digits_at || j == b.len() {
            continue;
        }
        if let Some((s, e)) = enclosing_dict(b, key)
            && declares_pages(&b[s..e])
        {
            best = best.max(v);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_catalog::ImageFormat;
    use soul_audio_core::SliceSource;

    fn info(b: &[u8]) -> Option<(ImageFormat, u16, u16)> {
        image_info(&mut SliceSource::new(b)).map(|i| (i.format, i.width, i.height))
    }

    #[test]
    fn png_gif_bmp() {
        let mut png = std::vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]);
        assert_eq!(info(&png), Some((ImageFormat::Png, 640, 480)));
        png[16..20].copy_from_slice(&70_000u32.to_be_bytes());
        assert_eq!(
            info(&png),
            Some((ImageFormat::Png, u16::MAX, 480)),
            "clamped"
        );

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&320u16.to_le_bytes());
        gif.extend_from_slice(&200u16.to_le_bytes());
        assert_eq!(info(&gif), Some((ImageFormat::Gif, 320, 200)));

        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&[0; 12]);
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&100i32.to_le_bytes());
        bmp.extend_from_slice(&(-50i32).to_le_bytes());
        assert_eq!(info(&bmp), Some((ImageFormat::Bmp, 100, 50)));
    }

    fn riff_webp(chunk: &[u8; 4], body: &[u8]) -> std::vec::Vec<u8> {
        let mut v = b"RIFF".to_vec();
        v.extend_from_slice(&((4 + 8 + body.len()) as u32).to_le_bytes());
        v.extend_from_slice(b"WEBP");
        v.extend_from_slice(chunk);
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn webp_three_flavours() {
        let mut x = std::vec![0u8; 4]; // VP8X flags, then w-1 / h-1 as u24
        x.extend_from_slice(&1023u32.to_le_bytes()[..3]);
        x.extend_from_slice(&767u32.to_le_bytes()[..3]);
        assert_eq!(
            info(&riff_webp(b"VP8X", &x)),
            Some((ImageFormat::Webp, 1024, 768))
        );
        let mut l = std::vec![0x2f]; // VP8L signature, then 14-bit w-1 / h-1
        l.extend_from_slice(&(399u32 | (299 << 14)).to_le_bytes());
        assert_eq!(
            info(&riff_webp(b"VP8L", &l)),
            Some((ImageFormat::Webp, 400, 300))
        );
        let mut k = std::vec![0, 0, 0, 0x9d, 0x01, 0x2a]; // VP8 frame tag + start code
        k.extend_from_slice(&(0xC000u16 | 200).to_le_bytes());
        k.extend_from_slice(&100u16.to_le_bytes());
        assert_eq!(
            info(&riff_webp(b"VP8 ", &k)),
            Some((ImageFormat::Webp, 200, 100))
        );
    }

    #[test]
    fn jpeg_walks_markers_to_the_sof() {
        // SOI, APP0(16), a fill byte, DHT(len 3), then SOF2 480x640.
        let mut j = std::vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        j.extend_from_slice(&[0u8; 14]);
        j.extend_from_slice(&[0xFF, 0xFF, 0xC4, 0x00, 0x03, 0x00]);
        j.extend_from_slice(&[0xFF, 0xC2, 0x00, 0x11, 0x08, 0x01, 0xE0, 0x02, 0x80]);
        assert_eq!(info(&j), Some((ImageFormat::Jpeg, 640, 480)));
        assert_eq!(info(&[0xFF, 0xD8, 0xFF, 0xD9]), None, "EOI before any SOF");
    }

    #[test]
    fn tiff_ifd_both_byte_orders() {
        let mut t = b"II*\0".to_vec();
        t.extend_from_slice(&8u32.to_le_bytes());
        t.extend_from_slice(&2u16.to_le_bytes());
        for (tag, ty, val) in [(256u16, 3u16, 800u32), (257, 4, 600)] {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&ty.to_le_bytes());
            t.extend_from_slice(&1u32.to_le_bytes());
            t.extend_from_slice(&val.to_le_bytes());
        }
        assert_eq!(info(&t), Some((ImageFormat::Tiff, 800, 600)));
        let mut m = b"MM\0*".to_vec();
        m.extend_from_slice(&8u32.to_be_bytes());
        m.extend_from_slice(&1u16.to_be_bytes());
        m.extend_from_slice(&256u16.to_be_bytes());
        m.extend_from_slice(&3u16.to_be_bytes());
        m.extend_from_slice(&1u32.to_be_bytes());
        m.extend_from_slice(&[0x01, 0x2C, 0, 0]); // SHORT 300, left-justified
        assert_eq!(info(&m), Some((ImageFormat::Tiff, 300, 0)));
    }

    #[test]
    fn jpeg_xl_codestream_and_container() {
        // small=1, height (3+1)*8 = 32, ratio 0, width (7+1)*8 = 64 (LSB-first bits).
        let cs = [0xFF, 0x0A, 0x07, 0x0E];
        assert_eq!(info(&cs), Some((ImageFormat::Jxl, 64, 32)));
        let mut c = std::vec![0, 0, 0, 12, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A];
        c.extend_from_slice(&[0, 0, 0, 20]);
        c.extend_from_slice(b"ftypjxl \0\0\0\0jxl ");
        c.extend_from_slice(&[0, 0, 0, 12]);
        c.extend_from_slice(b"jxlc");
        c.extend_from_slice(&cs);
        assert_eq!(info(&c), Some((ImageFormat::Jxl, 64, 32)));
    }

    #[test]
    fn avif_heic_recognised_without_size_and_garbage_is_none() {
        let mut a = std::vec![0, 0, 0, 24];
        a.extend_from_slice(b"ftypavif\0\0\0\0avifmif1");
        assert_eq!(info(&a), Some((ImageFormat::Avif, 0, 0)));
        a[8..12].copy_from_slice(b"heic");
        assert_eq!(info(&a), Some((ImageFormat::Heic, 0, 0)));
        assert_eq!(info(b"not an image at all"), None);
        assert_eq!(info(b""), None);
    }

    #[test]
    fn pdf_pages_from_the_page_tree_count() {
        let pdf = b"%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
                    2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >> endobj\n\
                    3 0 obj << /Type /Page /Parent 2 0 R >> endobj\n%%EOF";
        let mut scratch = [0u8; 4096];
        assert_eq!(
            pdf_page_count(&mut SliceSource::new(pdf), pdf.len() as u64, &mut scratch),
            3
        );
        let bad = b"%PDF-1.7 compressed object streams only";
        assert_eq!(
            pdf_page_count(&mut SliceSource::new(bad), bad.len() as u64, &mut scratch),
            0
        );
    }

    #[test]
    fn truncated_and_garbage_input_never_panics() {
        let mut samples: std::vec::Vec<std::vec::Vec<u8>> = std::vec![
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x02\x80\0\0\x01\xe0".to_vec(),
            b"GIF89a\x40\x01\xc8\0".to_vec(),
            std::vec![
                0xFF, 0xD8, 0xFF, 0xC0, 0, 0x11, 8, 1, 0xE0, 2, 0x80, 3, 0, 0, 0, 0, 0
            ],
            b"II*\0\x08\0\0\0\x02\0\0\x01\x03\0\x01\0\0\0\x20\x03\0\0".to_vec(),
            std::vec![0xFF, 0x0A, 0xFF, 0xFF, 0xFF, 0xFF],
            std::vec![
                0, 0, 0, 12, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A, 0, 0, 0, 0, b'j',
                b'x', b'l', b'c'
            ],
            riff_webp(b"VP8X", &[0; 10]),
        ];
        let mut x = 0x1234_5678u32;
        for _ in 0..64 {
            let v: std::vec::Vec<u8> = (0..40)
                .map(|_| {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (x >> 24) as u8
                })
                .collect();
            samples.push(v);
        }
        for s in &samples {
            for n in 0..=s.len() {
                let _ = image_info(&mut SliceSource::new(&s[..n]));
                let mut scratch = [0u8; 16];
                let _ = pdf_page_count(&mut SliceSource::new(&s[..n]), n as u64, &mut scratch);
            }
        }
        let mut empty: [u8; 0] = [];
        assert_eq!(
            pdf_page_count(&mut SliceSource::new(b"/Pages /Count 5"), 15, &mut empty),
            0
        );
    }

    #[test]
    fn pdf_count_binds_to_its_own_pages_dictionary() {
        let mut scratch = [0u8; 4096];
        let mut pdf = b"%PDF-1.4\n2 0 obj << /Type /Pages /Kids [".to_vec();
        for k in 0..40 {
            pdf.extend_from_slice(std::format!("{} 0 R ", 10 + k).as_bytes());
        }
        pdf.extend_from_slice(b"] /Count 40 >> endobj\n%%EOF");
        assert_eq!(
            pdf_page_count(&mut SliceSource::new(&pdf), pdf.len() as u64, &mut scratch),
            40
        );
        let o = b"%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R /Outlines 9 0 R >> endobj\n\
                  9 0 obj << /Type/Outlines /Count 40 >> endobj\n\
                  2 0 obj << /Type/Pages /Resources << /Font << >> >> /Count 3 /Kids [3 0 R] >> endobj";
        assert_eq!(
            pdf_page_count(&mut SliceSource::new(o), o.len() as u64, &mut scratch),
            3
        );
        let inline = b"<< /Type /Catalog /Pages 2 0 R /Outlines << /Count 40 >> >>";
        assert_eq!(
            pdf_page_count(
                &mut SliceSource::new(inline),
                inline.len() as u64,
                &mut scratch
            ),
            0
        );
        // Compact nested dictionaries: `>>>>` / `<<<<` must pair up exactly once.
        let compact =
            b"2 0 obj<</Type/Pages/Resources<</Font<</F1 5 0 R>>>>/Count 3/Kids[3 0 R]>>endobj";
        assert_eq!(
            pdf_page_count(
                &mut SliceSource::new(compact),
                compact.len() as u64,
                &mut scratch
            ),
            3,
            "backward walk over `>>>>`"
        );
        // `/Type` after the nested `>>>>`: a forward scan that closes the outer
        // dictionary early never sees it.
        let trailing = b"2 0 obj<</Count 3/Resources<</Font<</F1 5 0 R>>>>/Type/Pages>>endobj";
        assert_eq!(
            pdf_page_count(
                &mut SliceSource::new(trailing),
                trailing.len() as u64,
                &mut scratch
            ),
            3,
            "forward scan over `>>>>` to a later `/Type`"
        );
        let cut = b"<< /Type /Pages /Count 12";
        assert_eq!(
            pdf_page_count(&mut SliceSource::new(cut), cut.len() as u64, &mut scratch),
            0,
            "truncated number"
        );
    }

    #[test]
    fn bmp_needs_a_valid_dib_header() {
        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&[0; 12]);
        bmp.extend_from_slice(&7u32.to_le_bytes());
        bmp.extend_from_slice(&[1; 12]);
        assert_eq!(info(&bmp), None);
    }

    #[test]
    fn ftyp_generic_brands_use_compatible_brands() {
        let mk = |major: &[u8; 4], compat: &[u8; 4]| {
            let mut a = std::vec![0, 0, 0, 24];
            a.extend_from_slice(b"ftyp");
            a.extend_from_slice(major);
            a.extend_from_slice(&[0; 4]);
            a.extend_from_slice(compat);
            a
        };
        assert_eq!(info(&mk(b"mif1", b"avif")), Some((ImageFormat::Avif, 0, 0)));
        assert_eq!(info(&mk(b"msf1", b"heic")), Some((ImageFormat::Heic, 0, 0)));
        assert_eq!(info(&mk(b"mif1", b"heim")), Some((ImageFormat::Heic, 0, 0)));
        assert_eq!(info(&mk(b"mif1", b"xxxx")), None);
    }

    #[test]
    fn tiff_stops_once_both_sizes_are_known() {
        // Claims 50 entries but the file ends after the two size entries.
        let mut t = b"II*\0".to_vec();
        t.extend_from_slice(&8u32.to_le_bytes());
        t.extend_from_slice(&50u16.to_le_bytes());
        for (tag, val) in [(256u16, 800u16), (257, 600)] {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&3u16.to_le_bytes());
            t.extend_from_slice(&1u32.to_le_bytes());
            t.extend_from_slice(&u32::from(val).to_le_bytes());
        }
        assert_eq!(info(&t), Some((ImageFormat::Tiff, 800, 600)));
    }
}
