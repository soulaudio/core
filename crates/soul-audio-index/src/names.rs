//! File-name rules shared by the organizer (which writes names) and the
//! `.soulidx` baker/reader (which stores most names as a template id).
//!
//! The sanitizer is the organizer's: every Windows-illegal ASCII character
//! (`< > : " / \ | ? *`) and every control byte `0x00..=0x1F` becomes `_`;
//! leading spaces and trailing spaces/dots are trimmed; an empty result is
//! `_`; a reserved device stem (`CON`, `PRN`, `AUX`, `NUL`, `COM1-9`,
//! `LPT1-9`, case-insensitive) gets a `_`. Only ASCII bytes are ever matched or
//! written, so UTF-8 stays valid. The no-alloc in-place forms let the DAP
//! reader render a templated name into a caller buffer.

/// Windows-reserved device names (checked case-insensitively).
const RESERVED: [&[u8]; 4] = [b"CON", b"PRN", b"AUX", b"NUL"];

/// `true` for a byte the sanitizer replaces with `_`.
#[inline]
pub const fn is_illegal_byte(b: u8) -> bool {
    b < 0x20
        || matches!(
            b,
            b'<' | b'>' | b':' | b'"' | b'/' | b'\\' | b'|' | b'?' | b'*'
        )
}

/// Whether `stem` (the bytes before a segment's first `.`) is a reserved
/// device name.
pub fn is_reserved_stem(stem: &[u8]) -> bool {
    if RESERVED.iter().any(|r| stem.eq_ignore_ascii_case(r)) {
        return true;
    }
    stem.len() == 4
        && (stem[..3].eq_ignore_ascii_case(b"COM") || stem[..3].eq_ignore_ascii_case(b"LPT"))
        && matches!(stem[3], b'1'..=b'9')
}

/// Clean `buf[..len]` in place (illegal/control → `_`, trim leading spaces and
/// trailing spaces/dots, empty → `_`). The result is moved to the front of
/// `buf`; returns its length. `buf` must be non-empty.
pub fn clean_in_place(buf: &mut [u8], len: usize) -> usize {
    let len = len.min(buf.len());
    for b in &mut buf[..len] {
        if is_illegal_byte(*b) {
            *b = b'_';
        }
    }
    let start = buf[..len].iter().position(|&b| b != b' ').unwrap_or(len);
    let mut end = len;
    while end > start && matches!(buf[end - 1], b' ' | b'.') {
        end -= 1;
    }
    if end == start {
        buf[0] = b'_';
        return 1;
    }
    buf.copy_within(start..end, 0);
    end - start
}

/// A path **segment** (folder name or template stem): [`clean_in_place`], then a
/// reserved stem gets `_` appended at the end. `None` when `buf` has no room
/// for that `_`.
pub fn segment_in_place(buf: &mut [u8], len: usize) -> Option<usize> {
    let n = clean_in_place(buf, len);
    let stem_end = buf[..n].iter().position(|&b| b == b'.').unwrap_or(n);
    if is_reserved_stem(&buf[..stem_end]) {
        *buf.get_mut(n)? = b'_';
        return Some(n + 1);
    }
    Some(n)
}

/// A **file name** that keeps its extension: like [`segment_in_place`] but the
/// `_` of a reserved stem is inserted before the first `.` (`con.txt` →
/// `con_.txt`).
pub fn file_name_in_place(buf: &mut [u8], len: usize) -> Option<usize> {
    let n = clean_in_place(buf, len);
    let stem_end = buf[..n].iter().position(|&b| b == b'.').unwrap_or(n);
    if is_reserved_stem(&buf[..stem_end]) {
        if n >= buf.len() {
            return None;
        }
        buf.copy_within(stem_end..n, stem_end + 1);
        buf[stem_end] = b'_';
        return Some(n + 1);
    }
    Some(n)
}

/// File extensions a template can name, lower-case. Code = index + 1; `0` =
/// any other extension (incl. other letter case) → the name is stored literally.
pub const EXTS: [&str; 18] = [
    "flac", "mp3", "m4a", "ogg", "opus", "wav", "aiff", "aif", "dsf", "dff", "wv", "mka", "webm",
    "caf", "aac", "oga", "mp2", "mp1",
];

/// The extension code of `ext` (exact, case-sensitive), `0` if not listed.
pub fn ext_code(ext: &str) -> u8 {
    EXTS.iter()
        .position(|e| *e == ext)
        .map_or(0, |i| i as u8 + 1)
}

/// The extension for a code, `None` for `0` / unknown codes.
pub fn ext_of(code: u8) -> Option<&'static str> {
    EXTS.get(usize::from(code).checked_sub(1)?).copied()
}

/// How a track's file name is derived from its row. `NN` = track number,
/// zero-padded to 2; `D` = disc number padded to the digit width of the
/// album's disc count (the organizer's `{DiscPrefix}` rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NameTemplate {
    /// Stored verbatim in the `LITERAL_NAMES` section.
    Literal = 0,
    /// `NN - Title.ext`
    NnDashTitle = 1,
    /// `D-NN - Title.ext`
    DiscNnDashTitle = 2,
    /// `NN. Title.ext`
    NnDotTitle = 3,
    /// `NN Title.ext`
    NnSpaceTitle = 4,
    /// `D-NN Title.ext`
    DiscNnSpaceTitle = 5,
}

impl NameTemplate {
    /// Every renderable template, in the order the baker tries them.
    pub const ALL: [NameTemplate; 5] = [
        NameTemplate::NnDashTitle,
        NameTemplate::DiscNnDashTitle,
        NameTemplate::NnDotTitle,
        NameTemplate::NnSpaceTitle,
        NameTemplate::DiscNnSpaceTitle,
    ];

    pub const fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => NameTemplate::Literal,
            1 => NameTemplate::NnDashTitle,
            2 => NameTemplate::DiscNnDashTitle,
            3 => NameTemplate::NnDotTitle,
            4 => NameTemplate::NnSpaceTitle,
            5 => NameTemplate::DiscNnSpaceTitle,
            _ => return None,
        })
    }

    /// Whether the template starts with a disc number (needs the album's disc count).
    pub const fn has_disc(self) -> bool {
        matches!(
            self,
            NameTemplate::DiscNnDashTitle | NameTemplate::DiscNnSpaceTitle
        )
    }
}

fn put(buf: &mut [u8], at: usize, s: &[u8]) -> Option<usize> {
    buf.get_mut(at..at + s.len())?.copy_from_slice(s);
    Some(at + s.len())
}

fn digits(mut v: u32) -> usize {
    let mut n = 1;
    while v >= 10 {
        v /= 10;
        n += 1;
    }
    n
}

fn put_num(buf: &mut [u8], at: usize, v: u32, width: usize) -> Option<usize> {
    let mut d = [0u8; 10];
    let (mut n, mut x) = (0usize, v);
    loop {
        d[n] = b'0' + (x % 10) as u8;
        n += 1;
        x /= 10;
        if x == 0 {
            break;
        }
    }
    let w = width.max(n);
    let out = buf.get_mut(at..at + w)?;
    for (i, o) in out.iter_mut().enumerate() {
        *o = if i < w - n { b'0' } else { d[w - 1 - i] };
    }
    Some(at + w)
}

/// Write the template's prefix (`NN - `, `D-NN - `, …) at the start of `buf`.
/// `None` for [`NameTemplate::Literal`] or when `buf` is too small.
pub fn write_prefix(
    t: NameTemplate,
    disc: u16,
    disc_count: u16,
    track_no: u16,
    buf: &mut [u8],
) -> Option<usize> {
    let sep: &[u8] = match t {
        NameTemplate::Literal => return None,
        NameTemplate::NnDashTitle | NameTemplate::DiscNnDashTitle => b" - ",
        NameTemplate::NnDotTitle => b". ",
        NameTemplate::NnSpaceTitle | NameTemplate::DiscNnSpaceTitle => b" ",
    };
    let mut at = 0;
    if t.has_disc() {
        let width = digits(u32::from(disc_count.max(disc)));
        at = put_num(buf, at, u32::from(disc), width)?;
        at = put(buf, at, b"-")?;
    }
    at = put_num(buf, at, u32::from(track_no), 2)?;
    put(buf, at, sep)
}

/// Sanitize the stem `buf[..stem_len]` as a segment and append `.ext`.
pub fn finish(buf: &mut [u8], stem_len: usize, ext: &str) -> Option<usize> {
    let n = segment_in_place(buf, stem_len)?;
    let at = put(buf, n, b".")?;
    put(buf, at, ext.as_bytes())
}

#[cfg(feature = "alloc")]
mod owned {
    use super::{
        NameTemplate, ext_code, file_name_in_place, finish, segment_in_place, write_prefix,
    };
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    fn run(s: &str, f: fn(&mut [u8], usize) -> Option<usize>) -> String {
        let mut v = vec![0u8; s.len() + 2];
        v[..s.len()].copy_from_slice(s.as_bytes());
        let n = f(&mut v, s.len()).expect("two spare bytes reserved");
        v.truncate(n);
        String::from_utf8(v).expect("only ASCII bytes are edited")
    }

    /// The organizer's segment sanitizer (folder names, template stems).
    pub fn sanitize_segment(s: &str) -> String {
        run(s, segment_in_place)
    }

    /// The organizer's file-name sanitizer (keeps the extension).
    pub fn sanitize_file_name(s: &str) -> String {
        run(s, file_name_in_place)
    }

    /// Render a template to an owned name (`None` for `Literal`).
    pub fn render(
        t: NameTemplate,
        disc: u16,
        disc_count: u16,
        track_no: u16,
        title: &str,
        ext: &str,
    ) -> Option<String> {
        let mut buf = vec![0u8; 24 + title.len() + ext.len()];
        let p = write_prefix(t, disc, disc_count, track_no, &mut buf)?;
        buf[p..p + title.len()].copy_from_slice(title.as_bytes());
        let n = finish(&mut buf, p + title.len(), ext)?;
        buf.truncate(n);
        String::from_utf8(buf).ok()
    }

    /// Whether template `t` renders `file_name` exactly, rendering into
    /// `scratch` (cleared, grown only when needed) — the baker's hot path.
    pub fn template_matches(
        t: NameTemplate,
        disc: u16,
        disc_count: u16,
        track_no: u16,
        title: &str,
        file_name: &str,
        scratch: &mut Vec<u8>,
    ) -> bool {
        let Some((_, ext)) = file_name.rsplit_once('.') else {
            return false;
        };
        scratch.clear();
        scratch.resize(24 + title.len() + ext.len(), 0);
        let Some(p) = write_prefix(t, disc, disc_count, track_no, scratch) else {
            return false;
        };
        scratch[p..p + title.len()].copy_from_slice(title.as_bytes());
        match finish(scratch, p + title.len(), ext) {
            Some(n) => &scratch[..n] == file_name.as_bytes(),
            None => false,
        }
    }

    /// The first template that renders `file_name` byte-exactly, with the
    /// extension code; `(Literal, code)` when none does.
    pub fn choose_template(
        file_name: &str,
        disc: u16,
        disc_count: u16,
        track_no: u16,
        title: &str,
    ) -> (NameTemplate, u8) {
        choose_template_with(
            file_name,
            disc,
            disc_count,
            track_no,
            title,
            &mut Vec::new(),
        )
    }

    /// [`choose_template`] rendering into a caller-owned `scratch`, so a bake
    /// reuses one buffer for every track.
    pub fn choose_template_with(
        file_name: &str,
        disc: u16,
        disc_count: u16,
        track_no: u16,
        title: &str,
        scratch: &mut Vec<u8>,
    ) -> (NameTemplate, u8) {
        let Some((_, ext)) = file_name.rsplit_once('.') else {
            return (NameTemplate::Literal, 0);
        };
        let code = ext_code(ext);
        if code == 0 {
            return (NameTemplate::Literal, 0);
        }
        for t in NameTemplate::ALL {
            if template_matches(t, disc, disc_count, track_no, title, file_name, scratch) {
                return (t, code);
            }
        }
        (NameTemplate::Literal, code)
    }
}
#[cfg(feature = "alloc")]
pub use owned::{
    choose_template, choose_template_with, render, sanitize_file_name, sanitize_segment,
    template_matches,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Run the in-place segment sanitizer over `s` (no alloc feature needed).
    fn seg(s: &str) -> std::string::String {
        let mut buf = std::vec![0u8; s.len() + 2];
        buf[..s.len()].copy_from_slice(s.as_bytes());
        let n = segment_in_place(&mut buf, s.len()).unwrap();
        std::string::String::from_utf8(buf[..n].to_vec()).unwrap()
    }

    #[test]
    fn illegal_and_control_bytes_become_underscores() {
        assert_eq!(seg("a:b*c?"), "a_b_c_");
        assert_eq!(seg("AC/DC"), "AC_DC");
        assert_eq!(seg("a\u{07}b"), "a_b");
        assert_eq!(seg("x<y>z|\"q\\"), "x_y_z__q_");
    }

    #[test]
    fn trims_leading_spaces_and_trailing_spaces_and_dots() {
        assert_eq!(seg("  trail. "), "trail");
        assert_eq!(seg("What?."), "What_");
        assert_eq!(seg("...And Justice for All"), "...And Justice for All");
        assert_eq!(seg(""), "_");
        assert_eq!(seg(" . "), "_");
    }

    #[test]
    fn unicode_is_preserved_verbatim() {
        assert_eq!(seg("Re：Zero"), "Re：Zero"); // fullwidth colon is legal
        assert_eq!(seg("夜に駆ける"), "夜に駆ける");
        assert_eq!(seg("Café"), "Café");
    }

    #[test]
    fn reserved_device_names() {
        assert_eq!(seg("CON"), "CON_");
        assert_eq!(seg("con.foo"), "con.foo_");
        assert_eq!(seg("COM1"), "COM1_");
        assert_eq!(seg("COM0"), "COM0");
        assert_eq!(seg("COM10"), "COM10");
        let mut b = *b"con.txt\0";
        let n = file_name_in_place(&mut b, 7).unwrap();
        assert_eq!(&b[..n], b"con_.txt");
    }

    #[test]
    fn extension_codes_round_trip_and_are_exact() {
        for (i, e) in EXTS.iter().enumerate() {
            assert_eq!(ext_code(e), i as u8 + 1);
            assert_eq!(ext_of(i as u8 + 1), Some(*e));
        }
        assert_eq!(ext_code("FLAC"), 0, "case must round-trip byte-exactly");
        assert_eq!(ext_code("ape"), 0);
        assert_eq!(ext_of(0), None);
        assert_eq!(ext_of(200), None);
    }

    fn render_buf(
        t: NameTemplate,
        disc: u16,
        dc: u16,
        tn: u16,
        title: &str,
        ext: &str,
    ) -> std::string::String {
        let mut buf = [0u8; 256];
        let p = write_prefix(t, disc, dc, tn, &mut buf).unwrap();
        buf[p..p + title.len()].copy_from_slice(title.as_bytes());
        let n = finish(&mut buf, p + title.len(), ext).unwrap();
        std::string::String::from_utf8(buf[..n].to_vec()).unwrap()
    }

    #[test]
    fn templates_render_the_organizer_forms() {
        use NameTemplate::*;
        assert_eq!(
            render_buf(NnDashTitle, 1, 1, 1, "Aria", "flac"),
            "01 - Aria.flac"
        );
        assert_eq!(
            render_buf(DiscNnDashTitle, 2, 2, 5, "Liyue", "flac"),
            "2-05 - Liyue.flac"
        );
        assert_eq!(
            render_buf(DiscNnDashTitle, 2, 12, 5, "Liyue", "flac"),
            "02-05 - Liyue.flac"
        );
        assert_eq!(
            render_buf(NnDotTitle, 1, 1, 3, "Aria", "mp3"),
            "03. Aria.mp3"
        );
        assert_eq!(
            render_buf(NnSpaceTitle, 1, 1, 3, "Aria", "mp3"),
            "03 Aria.mp3"
        );
        assert_eq!(
            render_buf(DiscNnSpaceTitle, 1, 3, 12, "X", "wv"),
            "1-12 X.wv"
        );
        assert_eq!(
            render_buf(NnDashTitle, 1, 1, 123, "Long", "flac"),
            "123 - Long.flac"
        );
        assert_eq!(
            render_buf(NnDashTitle, 1, 1, 1, "Re: Zero?", "flac"),
            "01 - Re_ Zero_.flac"
        );
        assert_eq!(
            render_buf(NnDashTitle, 1, 1, 1, "Vol.", "flac"),
            "01 - Vol.flac"
        );
        assert_eq!(render_buf(NnDashTitle, 1, 1, 1, "", "flac"), "01 -.flac");
        assert!(write_prefix(Literal, 1, 1, 1, &mut [0u8; 16]).is_none());
        assert!(
            write_prefix(NnDashTitle, 1, 1, 1, &mut [0u8; 3]).is_none(),
            "too small"
        );
    }

    #[test]
    fn template_ids_are_stable() {
        for t in NameTemplate::ALL {
            assert_eq!(NameTemplate::from_u8(t as u8), Some(t));
        }
        assert_eq!(NameTemplate::from_u8(0), Some(NameTemplate::Literal));
        assert_eq!(NameTemplate::from_u8(6), None);
    }

    #[cfg(feature = "alloc")]
    #[test]
    fn choose_template_round_trips_or_falls_back_to_literal() {
        use NameTemplate::*;
        let flac = ext_code("flac");
        assert_eq!(
            choose_template("01 - Aria.flac", 1, 1, 1, "Aria"),
            (NnDashTitle, flac)
        );
        assert_eq!(
            choose_template("1-01 - Intro.flac", 1, 2, 1, "Intro"),
            (DiscNnDashTitle, flac)
        );
        assert_eq!(
            choose_template("01. Aria.flac", 1, 1, 1, "Aria"),
            (NnDotTitle, flac)
        );
        assert_eq!(
            choose_template("01 - Re_ Zero.flac", 1, 1, 1, "Re: Zero"),
            (NnDashTitle, flac)
        );
        // A tagger that wrote a fullwidth colon does not round-trip: literal.
        assert_eq!(
            choose_template("01 - Re： Zero.flac", 1, 1, 1, "Re: Zero"),
            (Literal, flac)
        );
        assert_eq!(
            choose_template("01 - Aria (live).flac", 1, 1, 1, "Aria"),
            (Literal, flac)
        );
        assert_eq!(
            choose_template("01 - Aria.FLAC", 1, 1, 1, "Aria"),
            (Literal, 0)
        );
        assert_eq!(choose_template("noext", 1, 1, 1, "noext"), (Literal, 0));
        assert_eq!(sanitize_segment("a:b"), "a_b");
        assert_eq!(sanitize_file_name("con.txt"), "con_.txt");
    }

    #[cfg(feature = "alloc")]
    #[test]
    fn template_matches_reuses_its_scratch() {
        let mut scratch = std::vec::Vec::new();
        assert!(template_matches(
            NameTemplate::NnDashTitle,
            1,
            1,
            1,
            "Aria",
            "01 - Aria.flac",
            &mut scratch
        ));
        assert!(!template_matches(
            NameTemplate::NnDotTitle,
            1,
            1,
            1,
            "Aria",
            "01 - Aria.flac",
            &mut scratch
        ));
        let cap = scratch.capacity();
        assert!(template_matches(
            NameTemplate::NnDashTitle,
            1,
            1,
            2,
            "B",
            "02 - B.flac",
            &mut scratch
        ));
        assert_eq!(scratch.capacity(), cap, "no regrowth for a shorter name");
    }

    #[cfg(feature = "alloc")]
    #[test]
    fn choose_template_with_agrees_with_choose_template() {
        let mut scratch = std::vec::Vec::new();
        for (f, d, dc, n, t) in [
            ("01 - Aria.flac", 1, 1, 1, "Aria"),
            ("1-01 - Intro.flac", 1, 2, 1, "Intro"),
            ("01. Aria.flac", 1, 1, 1, "Aria"),
            ("01 Aria.mp3", 1, 1, 1, "Aria"),
            ("02-07 X.wv", 2, 12, 7, "X"),
            ("01 - Re_ Zero.flac", 1, 1, 1, "Re: Zero"),
            ("01 - Aria.FLAC", 1, 1, 1, "Aria"),
            ("noext", 1, 1, 1, "noext"),
            ("01 - 夜に駆ける.flac", 1, 1, 1, "夜に駆ける"),
        ] {
            assert_eq!(
                choose_template_with(f, d, dc, n, t, &mut scratch),
                choose_template(f, d, dc, n, t),
                "{f}"
            );
        }
    }
}
