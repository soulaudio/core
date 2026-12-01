//! Side files: the non-audio files that travel with an album (scans, booklets,
//! rip logs, cue sheets, lyrics). One classifier for the importer (which
//! indexes them) and the organizer (which moves them). `no_std`, no-alloc.

use core::cmp::Ordering;

use soul_audio_catalog::{InfoKind, LYRICS_SYNCED, LYRICS_WORD_SYNC, SideKind, SideRole};

use crate::disc_folder;

/// Every audio extension (lower-case): the importer's decodable set plus
/// formats it recognises but does not decode. A file with one is never a side file.
pub const AUDIO_EXTS: &[&str] = &[
    "wav", "flac", "mp3", "mp2", "mp1", "m4a", "aac", "ogg", "oga", "opus", "aiff", "aif", "dsf",
    "dff", "mka", "webm", "wv", "caf", "wma", "ape", "mpc", "tta", "shn", "ra", "m4b", "m4p",
    "aifc", "au", "ac3", "dts", "amr",
];
const IMAGE_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "jxl", "avif", "heic",
];
const SCAN_DIRS: &[&str] = &[
    "scans", "scan", "bk", "booklet", "artwork", "artworks", "art", "covers", "cover", "images",
    "pics",
];
const INFO_EXTS: &[(&str, InfoKind)] = &[
    ("txt", InfoKind::Txt),
    ("nfo", InfoKind::Nfo),
    ("log", InfoKind::Log),
    ("cue", InfoKind::Cue),
    ("m3u", InfoKind::Playlist),
    ("m3u8", InfoKind::Playlist),
    ("accurip", InfoKind::Checksum),
    ("sfv", InfoKind::Checksum),
    ("md5", InfoKind::Checksum),
    ("ffp", InfoKind::Checksum),
];
/// Words meaning a generic "this is the cover" (Front unless a specific word appears).
const GENERIC_FRONT: &[&str] = &["cover", "folder", "albumart", "albumartsmall"];
const ROLE_WORDS: &[(&str, SideRole)] = &[
    ("front", SideRole::Front),
    ("frontcover", SideRole::Front),
    ("back", SideRole::Back),
    ("rear", SideRole::Back),
    ("backcover", SideRole::Back),
    ("booklet", SideRole::Booklet),
    ("book", SideRole::Booklet),
    ("page", SideRole::Booklet),
    ("pages", SideRole::Booklet),
    ("cd", SideRole::Medium),
    ("disc", SideRole::Medium),
    ("disk", SideRole::Medium),
    ("dvd", SideRole::Medium),
    ("vinyl", SideRole::Medium),
    ("lp", SideRole::Medium),
    ("label", SideRole::Medium),
    ("medium", SideRole::Medium),
    ("tray", SideRole::Tray),
    ("case", SideRole::Tray),
    ("obi", SideRole::Obi),
    ("spine", SideRole::Spine),
    ("inlay", SideRole::Liner),
    ("liner", SideRole::Liner),
    ("insert", SideRole::Liner),
    ("inside", SideRole::Liner),
    ("inner", SideRole::Liner),
    ("sticker", SideRole::Sticker),
    ("poster", SideRole::Poster),
    ("matrix", SideRole::Matrix),
    ("runout", SideRole::Matrix),
    ("box", SideRole::Box),
];

/// Most bytes [`refine_info`] and [`lyrics_flags`] look at (callers pass a file's first bytes).
pub const HEADER_CAP: usize = 4096;

/// The extension after the last `.` (none for `.hidden` or no dot).
pub fn extension(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty()).then_some(ext)
}

pub fn is_audio_ext(ext: &str) -> bool {
    AUDIO_EXTS.iter().any(|a| a.eq_ignore_ascii_case(ext))
}

pub fn is_audio_name(name: &str) -> bool {
    extension(name).is_some_and(is_audio_ext)
}

/// Hidden (`.`-prefixed: `.DS_Store`, AppleDouble `._x`) or OS junk.
pub fn is_junk(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    hay.as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// A folder that holds artwork scans (`Scans`, `BK`, `Artwork`, `*dpi*`, …).
pub fn is_scan_dir(name: &str) -> bool {
    SCAN_DIRS.iter().any(|d| d.eq_ignore_ascii_case(name)) || contains_ci(name, "dpi")
}

pub fn info_kind_of_ext(ext: &str) -> Option<InfoKind> {
    INFO_EXTS
        .iter()
        .find(|(e, _)| e.eq_ignore_ascii_case(ext))
        .map(|&(_, k)| k)
}

/// The kind of a side file, by extension.
pub fn kind_of(name: &str) -> SideKind {
    let Some(ext) = extension(name) else {
        return SideKind::Other;
    };
    if IMAGE_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
        SideKind::Image
    } else if ext.eq_ignore_ascii_case("pdf") {
        SideKind::Pdf
    } else if ext.eq_ignore_ascii_case("lrc") || ext.eq_ignore_ascii_case("elrc") {
        SideKind::Lyrics
    } else if info_kind_of_ext(ext).is_some() {
        SideKind::Info
    } else {
        SideKind::Other
    }
}

fn find(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// `needle` as UTF-16LE (each ASCII byte followed by `0`).
fn find_utf16le(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len() * 2).any(|w| {
        w.chunks_exact(2)
            .zip(needle)
            .all(|(c, &n)| c[0] == n && c[1] == 0)
    })
}

fn has_text(hay: &[u8], needle: &[u8]) -> bool {
    find(hay, needle) || find_utf16le(hay, needle)
}

/// Refine an info subtype from the file's first bytes (`head`, up to 4 KiB):
/// EAC / XLD rip logs, a cue sheet saved as `.txt`. Longer input is clamped to
/// [`HEADER_CAP`] bytes.
pub fn refine_info(kind: InfoKind, head: &[u8]) -> InfoKind {
    let head = &head[..head.len().min(HEADER_CAP)];
    if !matches!(kind, InfoKind::Log | InfoKind::Txt) {
        return kind;
    }
    if has_text(head, b"Exact Audio Copy") || has_text(head, b"EAC extraction logfile") {
        InfoKind::EacLog
    } else if has_text(head, b"X Lossless Decoder") {
        InfoKind::XldLog
    } else if kind == InfoKind::Txt && find(head, b"FILE \"") && find(head, b"TRACK ") {
        InfoKind::Cue
    } else {
        kind
    }
}

/// `open` + `mm:ss` anywhere in `t`.
fn has_stamp(t: &[u8], open: u8) -> bool {
    t.windows(6).any(|w| {
        w[0] == open
            && w[1].is_ascii_digit()
            && w[2].is_ascii_digit()
            && w[3] == b':'
            && w[4].is_ascii_digit()
            && w[5].is_ascii_digit()
    })
}

/// [`LYRICS_SYNCED`] / [`LYRICS_WORD_SYNC`] bits for a lyrics text (only its
/// first [`HEADER_CAP`] bytes are examined).
pub fn lyrics_flags(text: &[u8]) -> u8 {
    let text = &text[..text.len().min(HEADER_CAP)];
    let mut f = 0;
    if has_stamp(text, b'[') {
        f |= LYRICS_SYNCED;
    }
    if has_stamp(text, b'<') {
        f |= LYRICS_WORD_SYNC;
    }
    f
}

fn split_rel(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

fn stem_of(file: &str) -> &str {
    match file.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => file,
    }
}

fn lookup(tok: &str) -> Option<SideRole> {
    ROLE_WORDS
        .iter()
        .find(|(w, _)| w.eq_ignore_ascii_case(tok))
        .map(|&(_, r)| r)
}

fn is_generic(tok: &str) -> bool {
    GENERIC_FRONT.iter().any(|g| g.eq_ignore_ascii_case(tok))
}

/// The role named in one name: the first specific role word wins, a medium
/// word (`cd`, `disc`, …) only when no other one appears; a generic cover word
/// alone means Front. A leading disc-shaped prefix (`Disc 1 - booklet`) only
/// scopes the file to a disc: the rest of the name is matched first. Tokens
/// are ASCII-alphanumeric runs with trailing digits dropped (`page03` ->
/// `page`); a plural `s` is tolerated.
fn role_in(text: &str) -> Option<SideRole> {
    if let Some(rest) = disc_folder::parse(text).and_then(|d| d.subtitle)
        && let Some(r) = role_words(rest)
    {
        return Some(r);
    }
    role_words(text)
}

fn role_words(text: &str) -> Option<SideRole> {
    let mut generic = false;
    let mut medium = false;
    for raw in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        let tok = raw.trim_end_matches(|c: char| c.is_ascii_digit());
        if tok.is_empty() {
            continue;
        }
        let singular = tok
            .strip_suffix('s')
            .or_else(|| tok.strip_suffix('S'))
            .filter(|s| !s.is_empty());
        match lookup(tok).or_else(|| singular.and_then(lookup)) {
            Some(SideRole::Medium) => medium = true,
            Some(r) => return Some(r),
            None => {}
        }
        generic |= is_generic(tok) || singular.is_some_and(is_generic);
    }
    if medium {
        Some(SideRole::Medium)
    } else {
        generic.then_some(SideRole::Front)
    }
}

/// Role of an image/PDF at `rel` (relative to the album root): from the file
/// stem, else from its folders (innermost first; disc folders skipped).
pub fn role_of(rel: &str) -> SideRole {
    let (dirs, file) = split_rel(rel);
    if let Some(r) = role_in(stem_of(file)) {
        return r;
    }
    for comp in dirs.rsplit('/') {
        if comp.is_empty() || disc_folder::parse(comp).is_some() {
            continue;
        }
        if let Some(r) = role_in(comp) {
            return r;
        }
    }
    SideRole::Other
}

/// A disc number narrowed to the on-disk `u8` disc field. A value that
/// overflows it (`> 255`, reachable only from a 3-digit `\d{1,3}` run) is **not**
/// a real disc, so it collapses to `0` (whole album) — never a truncated 255.
fn clamp_disc(n: u16) -> u8 {
    u8::try_from(n).unwrap_or(0)
}

/// The disc a disc-folder-shaped name resolves to: a name that spans a
/// range/set of discs (its subtitle is really a second disc number, see
/// [`spans_more_than_one_disc`]) covers the whole album → `0`, not disc 1.
fn disc_from_folder(number: u16, subtitle: Option<&str>) -> u8 {
    if subtitle.is_some_and(spans_more_than_one_disc) {
        0
    } else {
        clamp_disc(number)
    }
}

/// The text after a disc number names a **second** disc, so the name spans a
/// range or set of discs (`Disc 1 & 2`, `Disc 1-2`, `Disc 1 to 2`, `Disc 1,2`,
/// `Disc 1+2`) and belongs to the whole album (disc 0), not disc 1. True iff —
/// after an optional connector (`&`/`,`/`+`/the word `to`; a `-`/`.`/`_`/space
/// is already consumed as a separator) — a bare number follows on a word
/// boundary, so `Disc 1 - Mondstadt`, `Disc 1 (Bonus)` and `Disc 1 2nd press`
/// are NOT spans.
fn spans_more_than_one_disc(after: &str) -> bool {
    let sep = |c: char| c.is_whitespace() || matches!(c, '-' | '.' | '_');
    let s = after.trim_start_matches(sep);
    let b = s.as_bytes();
    let after_conn = if matches!(b.first(), Some(b'&' | b',' | b'+')) {
        &s[1..]
    } else if b.len() >= 2
        && b[0].eq_ignore_ascii_case(&b't')
        && b[1].eq_ignore_ascii_case(&b'o')
        && s[2..].starts_with(|c: char| sep(c) || c.is_ascii_digit())
    {
        &s[2..]
    } else {
        s
    };
    let tail = after_conn.trim_start_matches(sep);
    let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && !tail
            .as_bytes()
            .get(digits)
            .is_some_and(u8::is_ascii_alphanumeric)
}

/// Disc a side file belongs to: the innermost disc folder on its path, else a
/// disc-folder-shaped stem (`CD3.jpg`), else a disc word anywhere in the stem
/// (`Album - Disc 2.log`, `11 Disc 1.jpg`), else `0` (whole album). A name that
/// spans more than one disc, or a number that overflows the `u8` disc field, is
/// `0` (whole album).
pub fn disc_of(rel: &str) -> u8 {
    let (dirs, file) = split_rel(rel);
    for comp in dirs.rsplit('/') {
        if let Some(d) = disc_folder::parse(comp) {
            return disc_from_folder(d.number, d.subtitle);
        }
    }
    let stem = stem_of(file);
    if let Some(d) = disc_folder::parse(stem) {
        return disc_from_folder(d.number, d.subtitle);
    }
    disc_word(stem).map_or(0, clamp_disc)
}

/// A `disc|disk|cd|dvd` word followed by a 1-3 digit number (`[\s._-]*`
/// between them), on word boundaries: `Disc 2`, `CD3`. Not `Discography 2`,
/// `abcd 1`, `CD 2024`.
fn disc_word(stem: &str) -> Option<u16> {
    const WORDS: [&str; 4] = ["disc", "disk", "dvd", "cd"];
    let b = stem.as_bytes();
    for i in 0..b.len() {
        if i > 0 && b[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        let Some(w) = WORDS.iter().find(|w| {
            b.len() >= i + w.len() && b[i..i + w.len()].eq_ignore_ascii_case(w.as_bytes())
        }) else {
            continue;
        };
        let mut j = i + w.len();
        while j < b.len() && matches!(b[j], b' ' | b'.' | b'_' | b'-') {
            j += 1;
        }
        let n = b[j..].iter().take_while(|c| c.is_ascii_digit()).count();
        if (1..=3).contains(&n) && !b.get(j + n).is_some_and(|c| c.is_ascii_alphanumeric()) {
            // `Album - Disc 1-2`: a second disc number follows → the name spans
            // a range of discs, so it names no single disc (whole album).
            if spans_more_than_one_disc(&stem[j + n..]) {
                return None;
            }
            return b[j..j + n]
                .iter()
                .try_fold(0u16, |v, &d| Some(v * 10 + u16::from(d - b'0')));
        }
    }
    None
}

/// Everything the name says about a side file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SideClass {
    pub kind: SideKind,
    /// Meaningful for images and PDFs; [`SideRole::Other`] otherwise.
    pub role: SideRole,
    /// For [`SideKind::Info`]: the subtype by extension (refine with [`refine_info`]).
    pub info: Option<InfoKind>,
    pub disc: u8,
}

/// Classify the side file at `rel` (relative to its album root, `/`-separated).
pub fn classify(rel: &str) -> SideClass {
    let (_, file) = split_rel(rel);
    let kind = kind_of(file);
    let role = match kind {
        SideKind::Image | SideKind::Pdf => role_of(rel),
        _ => SideRole::Other,
    };
    let info = match kind {
        SideKind::Info => extension(file).and_then(info_kind_of_ext),
        _ => None,
    };
    SideClass {
        kind,
        role,
        info,
        disc: disc_of(rel),
    }
}

/// Cover-art stems (lower-case), highest priority first. The union of what
/// the importer baker and the backend classifier each look for.
const COVER_STEMS: &[&str] = &["cover", "folder", "front", "albumart", "album", "artwork"];

/// [`best_cover`]'s choice when two candidates tie on cover-stem priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tiebreak {
    Smallest,
    Largest,
}

/// `stem`'s [`COVER_STEMS`] rank (lower is better), or `None` if it matches
/// none: an exact case-insensitive match gets that entry's index (`0..=5`);
/// failing that, a stem that merely starts with `"front"` (case-insensitive —
/// `front-01`, `frontinsert`) gets [`COVER_STEMS`]`.len()` (worse than every
/// exact match, including `artwork`). Mirrors the canonical rule in
/// `soul-player-backend::art::external_cover`.
fn cover_stem_rank(stem: &str) -> Option<u32> {
    if let Some(i) = COVER_STEMS
        .iter()
        .position(|s| stem.eq_ignore_ascii_case(s))
    {
        return Some(i as u32);
    }
    let starts_with_front = stem.len() >= "front".len()
        && stem.as_bytes()[.."front".len()].eq_ignore_ascii_case(b"front");
    if starts_with_front {
        return Some(COVER_STEMS.len() as u32);
    }
    None
}

/// `a < b`, comparing both ASCII-upper-cased byte-by-byte. No allocation.
fn upper_lt(a: &str, b: &str) -> bool {
    a.bytes()
        .map(|c| c.to_ascii_uppercase())
        .cmp(b.bytes().map(|c| c.to_ascii_uppercase()))
        == Ordering::Less
}

/// Pick the best cover among `candidates` (file name, size): the highest
/// [`COVER_STEMS`] priority wins; on a stem-rank tie, `tiebreak` decides by
/// size; on a further tie, the name that sorts first upper-cased wins.
/// Non-image files, and stems matching no [`COVER_STEMS`] entry, are
/// ignored. Returns the winner's index, or `None` if none match. A single
/// linear scan over `candidates`: no allocation.
pub fn best_cover(candidates: &[(&str, u64)], tiebreak: Tiebreak) -> Option<usize> {
    // (index, stem_rank, size, name) of the current best.
    let mut best: Option<(usize, u32, u64, &str)> = None;
    for (i, &(name, size)) in candidates.iter().enumerate() {
        if kind_of(name) != SideKind::Image {
            continue;
        }
        let Some(rank) = cover_stem_rank(stem_of(name)) else {
            continue;
        };
        let wins = match best {
            None => true,
            Some((_, best_rank, best_size, best_name)) => match rank.cmp(&best_rank) {
                Ordering::Less => true,
                Ordering::Greater => false,
                Ordering::Equal => match size.cmp(&best_size) {
                    Ordering::Equal => upper_lt(name, best_name),
                    Ordering::Less => tiebreak == Tiebreak::Smallest,
                    Ordering::Greater => tiebreak == Tiebreak::Largest,
                },
            },
        };
        if wins {
            best = Some((i, rank, size, name));
        }
    }
    best.map(|(i, ..)| i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_catalog::{InfoKind, LYRICS_SYNCED, LYRICS_WORD_SYNC, SideKind, SideRole};

    #[test]
    fn audio_and_junk_rules_match_the_old_organizer_lists() {
        assert!(is_audio_name("01.FLAC") && is_audio_name("x.wma") && is_audio_name("a.b.m4a"));
        assert!(!is_audio_name("Box.cue") && !is_audio_name(".flac") && !is_audio_name("flac"));
        assert_eq!(AUDIO_EXTS.len(), 31);
        assert!(
            is_junk("Thumbs.db")
                && is_junk("DESKTOP.INI")
                && is_junk(".DS_Store")
                && is_junk("._cover.jpg")
        );
        assert!(!is_junk("cover.jpg"));
    }

    #[test]
    fn scan_dirs() {
        for d in [
            "Scans",
            "scan",
            "BK",
            "Booklet",
            "Artwork",
            "Artworks",
            "Art",
            "Covers",
            "cover",
            "Images",
            "Pics",
            "Scans 600dpi",
            "300DPI",
        ] {
            assert!(is_scan_dir(d), "{d}");
        }
        assert!(!is_scan_dir("CD1") && !is_scan_dir("Bonus"));
    }

    #[test]
    fn kinds_by_extension() {
        for n in [
            "a.jpg", "a.JPEG", "a.png", "a.webp", "a.gif", "a.bmp", "a.tif", "a.tiff", "a.jxl",
            "a.avif", "a.heic",
        ] {
            assert_eq!(kind_of(n), SideKind::Image, "{n}");
        }
        assert_eq!(kind_of("Booklet.PDF"), SideKind::Pdf);
        assert_eq!(kind_of("01 Intro.lrc"), SideKind::Lyrics);
        assert_eq!(kind_of("01 Intro.elrc"), SideKind::Lyrics);
        for n in [
            "a.txt",
            "a.nfo",
            "a.log",
            "a.cue",
            "a.m3u",
            "a.m3u8",
            "a.accurip",
            "a.sfv",
            "a.md5",
            "a.ffp",
        ] {
            assert_eq!(kind_of(n), SideKind::Info, "{n}");
        }
        assert_eq!(kind_of("shortcut.url"), SideKind::Other);
        assert_eq!(kind_of("README"), SideKind::Other);
        assert_eq!(info_kind_of_ext("M3U8"), Some(InfoKind::Playlist));
        assert_eq!(info_kind_of_ext("ffp"), Some(InfoKind::Checksum));
    }

    #[test]
    fn info_subtype_from_the_header() {
        assert_eq!(
            refine_info(
                InfoKind::Log,
                b"Exact Audio Copy V1.6 from 23. October 2020"
            ),
            InfoKind::EacLog
        );
        // EAC writes UTF-16LE with a BOM.
        let mut utf16 = std::vec![0xFFu8, 0xFE];
        for b in b"Exact Audio Copy V1.0" {
            utf16.extend_from_slice(&[*b, 0]);
        }
        assert_eq!(refine_info(InfoKind::Log, &utf16), InfoKind::EacLog);
        assert_eq!(
            refine_info(InfoKind::Log, b"X Lossless Decoder version 20230627"),
            InfoKind::XldLog
        );
        assert_eq!(refine_info(InfoKind::Log, b"whipper log"), InfoKind::Log);
        assert_eq!(
            refine_info(
                InfoKind::Txt,
                b"PERFORMER \"A\"\nFILE \"a.flac\" WAVE\n  TRACK 01 AUDIO"
            ),
            InfoKind::Cue
        );
        assert_eq!(refine_info(InfoKind::Txt, b"liner notes"), InfoKind::Txt);
        assert_eq!(
            refine_info(InfoKind::Nfo, b"Exact Audio Copy"),
            InfoKind::Nfo
        );
    }

    #[test]
    fn lyrics_sync_flags() {
        assert_eq!(lyrics_flags(b"[ar:Someone]\nplain words"), 0);
        assert_eq!(lyrics_flags(b"[00:12.34]line"), LYRICS_SYNCED);
        assert_eq!(
            lyrics_flags(b"[00:12.34]<00:12.34>w <00:12.90>x"),
            LYRICS_SYNCED | LYRICS_WORD_SYNC
        );
    }

    #[test]
    fn header_scans_are_capped_at_4_kib() {
        let mut late = std::vec![b' '; HEADER_CAP];
        late.extend_from_slice(b"Exact Audio Copy");
        assert_eq!(refine_info(InfoKind::Log, &late), InfoKind::Log);
        let mut early = b"Exact Audio Copy".to_vec();
        early.resize(HEADER_CAP * 2, b' ');
        assert_eq!(refine_info(InfoKind::Log, &early), InfoKind::EacLog);
        let mut stamp = std::vec![b'x'; HEADER_CAP];
        stamp.extend_from_slice(b"[00:12.34]");
        assert_eq!(lyrics_flags(&stamp), 0);
        stamp.splice(0..0, *b"[00:01.00]");
        assert_eq!(lyrics_flags(&stamp), LYRICS_SYNCED);
    }

    #[test]
    fn roles_from_survey_names() {
        use SideRole::*;
        for (rel, role) in [
            ("folder.jpg", Front),
            ("cover.png", Front),
            ("Front.jpg", Front),
            ("Front Cover.jpg", Front),
            ("Back.jpg", Back),
            ("Cover Back.jpg", Back),
            ("rear.png", Back),
            ("Scans/Booklet 01.jpg", Booklet),
            ("Scans/Booklet/01.jpg", Booklet),
            ("Scans/page03.jpg", Booklet),
            ("BK/obi.jpg", Obi),
            ("Artwork/Tray.png", Tray),
            ("Scans/Case.jpg", Tray),
            ("Scans/CD.jpg", Medium),
            ("Scans/Disc 2.jpg", Medium),
            ("Scans/spine.tif", Spine),
            ("Scans/Inlay.jpg", Liner),
            ("Scans/inside.jpg", Liner),
            ("Scans/insert.jpg", Liner),
            ("sticker.jpg", Sticker),
            ("poster.jpg", Poster),
            ("matrix.jpg", Matrix),
            ("Box Front.jpg", Box),
            ("CD1/folder.jpg", Front),
            ("Scans/IMG_0001.jpg", Other),
            ("Covers/01.jpg", Front),
            ("booklet.pdf", Booklet),
        ] {
            assert_eq!(role_of(rel), role, "{rel}");
        }
        // A leading disc-shaped prefix scopes the file to a disc; it does not
        // make it a disc image.
        for (rel, role, disc) in [
            ("Disc 1 - booklet (10).jxl", Booklet, 1),
            ("Disc 1 - cover.jpg", Front, 1),
            ("Disc 1 - front.jpg", Front, 1),
            ("Disc 1 - obi.jxl", Obi, 1),
            ("11 Disc 1.jpg", Medium, 1),
            ("CD Tray.jpg", Tray, 0),
        ] {
            assert_eq!((role_of(rel), disc_of(rel)), (role, disc), "{rel}");
        }
        assert_eq!(disc_of("Album - Disc 2.log"), 2);
    }

    #[test]
    fn disc_numbers_from_folders_then_names() {
        assert_eq!(disc_of("CD2/folder.jpg"), 2);
        assert_eq!(disc_of("Disc 1 - Mondstadt/Scans/a.jpg"), 1);
        assert_eq!(disc_of("Scans/CD3.jpg"), 3);
        assert_eq!(disc_of("Scans/Front.jpg"), 0);
        // A "Disc N" / "CD N" word anywhere in the stem.
        assert_eq!(disc_of("Album - Disc 2.cue"), 2);
        assert_eq!(disc_of("03 CD3 back.jpg"), 3);
        assert_eq!(disc_of("Scans/Album (Disk 4).jpg"), 4);
        // Not a disc word: glued words, no number, a 4-digit run.
        assert_eq!(disc_of("Discography 2.txt"), 0);
        assert_eq!(disc_of("abcd 1.jpg"), 0);
        assert_eq!(disc_of("Disc.jpg"), 0);
        assert_eq!(disc_of("CD 2024 remaster.jpg"), 0);
        // M1 — a name that spans a RANGE/SET of discs covers the whole album,
        // so it is disc 0, not disc 1 (the first number).
        assert_eq!(disc_of("Disc 1 & 2.jpg"), 0);
        assert_eq!(disc_of("Disc 1-2.jpg"), 0);
        assert_eq!(disc_of("Disc 1 to 2.jpg"), 0);
        assert_eq!(disc_of("Disc 1,2.jpg"), 0);
        assert_eq!(disc_of("Disc 1+2.jpg"), 0);
        // …also when the disc word is not at the start (the `disc_word` path).
        assert_eq!(disc_of("Album - Disc 1-2.cue"), 0);
        // A name-only subtitle (even one containing a later number) stays disc 1.
        assert_eq!(disc_of("Disc 1 - Mondstadt.jpg"), 1);
        assert_eq!(disc_of("Disc 1 (Bonus).jpg"), 1);
        assert_eq!(disc_of("Disc 1 - booklet (10).jxl"), 1);
        // M2 — a disc number over 255 overflows the u8 disc field → disc 0
        // (whole album), never a truncated/clamped 255.
        assert_eq!(disc_of("CD500.jpg"), 0);
        assert_eq!(disc_of("Disc 300 - Bonus.jpg"), 0);
    }

    #[test]
    fn best_cover_prefers_stem_priority_then_tiebreak() {
        // cover.jpg (stem 0) beats folder.png (stem 1) regardless of size.
        let c = [
            ("folder.png", 10u64),
            ("cover.jpg", 1u64),
            ("back.jpg", 99u64),
        ];
        assert_eq!(best_cover(&c, Tiebreak::Smallest), Some(1));
        // same stem "front" (both match via the front prefix), Smallest vs Largest flip.
        let t = [("front-0.jpg", 20u64), ("front-1.jpg", 5u64)];
        assert_eq!(best_cover(&t, Tiebreak::Smallest), Some(1));
        assert_eq!(best_cover(&t, Tiebreak::Largest), Some(0));
        // non-cover / non-image rejected.
        assert_eq!(
            best_cover(&[("notes.txt", 1), ("disc.log", 2)], Tiebreak::Largest),
            None
        );
        // a non-exact non-front stem does NOT match (canonical, not prefix-all).
        assert_eq!(
            best_cover(&[("coverart-insert.jpg", 9u64)], Tiebreak::Largest),
            None
        );
    }

    #[test]
    fn best_cover_ranks_exact_matches_above_front_prefix_only() {
        // exact `artwork` (rank 5) beats a front-prefix-only insert (rank 6), both tiebreaks.
        let c = [("front-insert.jpg", 500u64), ("artwork.jpg", 50u64)];
        assert_eq!(best_cover(&c, Tiebreak::Largest), Some(1));
        assert_eq!(best_cover(&c, Tiebreak::Smallest), Some(1));
    }

    #[test]
    fn classify_combines_kind_role_info_disc() {
        let c = classify("CD2/Album.log");
        assert_eq!(
            (c.kind, c.role, c.info, c.disc),
            (SideKind::Info, SideRole::Other, Some(InfoKind::Log), 2)
        );
        let c = classify("Scans/Back.jpg");
        assert_eq!(
            (c.kind, c.role, c.info, c.disc),
            (SideKind::Image, SideRole::Back, None, 0)
        );
        let c = classify("01 Intro.lrc");
        assert_eq!((c.kind, c.role), (SideKind::Lyrics, SideRole::Other));
    }
}
