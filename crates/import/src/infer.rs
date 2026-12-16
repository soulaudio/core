//! Metadata inference: a placeholder dictionary and the bitmask types the
//! scanner uses to record which fields of a track were inferred from the path
//! (vs. read verbatim from tags) and how confident the inference is.
//!
//! [`is_placeholder`] recognizes junk/placeholder values (ripper defaults,
//! MusicBrainz bracketed stand-ins, bare track numbers) so the scanner can
//! decide a tagged value is not worth keeping. [`infer_from_path`] turns one
//! file's root-relative path into an [`Inferred`], and [`refine_folder`]
//! settles per-folder ambiguities across files. `extract_raw` and
//! `build_catalog` (in `lib.rs`) consume all three, filling tag gaps only.
//!
//! Several lower-level helpers are still only reached through the two public
//! entry points or `#[cfg(test)]`, so each `pub(crate)` item keeps its own
//! `#[allow(dead_code)]` rather than a module-wide allow, consistent with
//! `media/src/pool.rs` (and `mem.rs`/`disk.rs`/`generated.rs`/`thumbhash.rs`
//! in the same crate).

use std::collections::HashSet;
use std::path::Path;

use soul_audio_tags::disc_folder;

/// Which fields of a track [`Inferred`] may fill in. One bit per field; later
/// tasks set a bit when they infer (rather than read verbatim) that field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(dead_code)]
pub(crate) struct FieldMask(u16);

impl FieldMask {
    #[allow(dead_code)]
    pub(crate) const TITLE: u16 = 1 << 0;
    #[allow(dead_code)]
    pub(crate) const ARTIST: u16 = 1 << 1;
    #[allow(dead_code)]
    pub(crate) const ALBUM: u16 = 1 << 2;
    #[allow(dead_code)]
    pub(crate) const ALBUM_ARTIST: u16 = 1 << 3;
    #[allow(dead_code)]
    pub(crate) const YEAR: u16 = 1 << 4;
    #[allow(dead_code)]
    pub(crate) const TRACK: u16 = 1 << 5;
    #[allow(dead_code)]
    pub(crate) const DISC: u16 = 1 << 6;

    /// Sets `bit` (one of the field constants above).
    #[allow(dead_code)]
    pub(crate) fn set(&mut self, bit: u16) {
        self.0 |= bit;
    }

    /// Clears `bit` - the field now comes from an authoritative source (a tag,
    /// or a cue sheet for a virtual track), not inference.
    #[allow(dead_code)]
    pub(crate) fn clear(&mut self, bit: u16) {
        self.0 &= !bit;
    }

    /// Whether `bit` is set.
    #[allow(dead_code)]
    pub(crate) fn contains(self, bit: u16) -> bool {
        self.0 & bit == bit
    }

    /// Whether no bit is set (nothing was inferred).
    #[allow(dead_code)]
    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The raw bits, for storage.
    #[allow(dead_code)]
    pub(crate) fn bits(self) -> u16 {
        self.0
    }
}

/// How sure an inference is. `None` means the field was not inferred at all
/// (either it came straight from tags, or inference did not produce a value).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(dead_code)]
pub(crate) enum Confidence {
    #[default]
    None,
    Low,
    Med,
    High,
}

impl Confidence {
    #[allow(dead_code)]
    fn from_bits(b: u16) -> Self {
        match b {
            0 => Confidence::None,
            1 => Confidence::Low,
            2 => Confidence::Med,
            _ => Confidence::High,
        }
    }

    #[allow(dead_code)]
    fn to_bits(self) -> u16 {
        match self {
            Confidence::None => 0,
            Confidence::Low => 1,
            Confidence::Med => 2,
            Confidence::High => 3,
        }
    }
}

/// A per-field [`Confidence`], packed 2 bits per field (the same field
/// constants as [`FieldMask`] index into it) into one `u16`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(dead_code)]
pub(crate) struct ConfidenceMask(u16);

impl ConfidenceMask {
    /// Sets the confidence of the field named by `field_bit` (a [`FieldMask`]
    /// constant, e.g. [`FieldMask::TITLE`]).
    #[allow(dead_code)]
    pub(crate) fn set(&mut self, field_bit: u16, confidence: Confidence) {
        let shift = Self::shift_of(field_bit);
        self.0 = (self.0 & !(0b11 << shift)) | (confidence.to_bits() << shift);
    }

    /// The confidence of the field named by `field_bit`.
    #[allow(dead_code)]
    pub(crate) fn get(self, field_bit: u16) -> Confidence {
        let shift = Self::shift_of(field_bit);
        Confidence::from_bits((self.0 >> shift) & 0b11)
    }

    /// The raw packed bits, for storage (mirrors [`FieldMask::bits`]).
    #[allow(dead_code)]
    pub(crate) fn bits(self) -> u16 {
        self.0
    }

    #[allow(dead_code)]
    fn shift_of(field_bit: u16) -> u32 {
        field_bit.trailing_zeros() * 2
    }
}

/// The inferred fields of one track, plus which fields were inferred
/// ([`FieldMask`]) and how confident each inference is ([`ConfidenceMask`]).
/// `None` means "no inference was attempted or it produced nothing" - it is
/// distinct from an inferred-but-empty value, which a later task would not
/// produce in the first place ([`is_placeholder`] exists to keep junk out).
///
/// The scanner carries one of these per [`RawTrack`](crate::RawTrack) (serde-
/// cached with it), so the folder-refinement pass can re-run the cross-file
/// heuristics on a warm rescan without re-reading any file.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(dead_code)]
pub(crate) struct Inferred {
    pub(crate) title: Option<String>,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
    pub(crate) album_artist: Option<String>,
    pub(crate) year: Option<i32>,
    pub(crate) track: Option<u32>,
    pub(crate) disc: Option<u32>,
    pub(crate) provenance: FieldMask,
    pub(crate) confidence: ConfidenceMask,
}

/// Whether `s`, trimmed and case-folded, is a known junk/placeholder value
/// rather than a real tag value - a tagger default (`Unknown Artist`,
/// `Various Artists`), a MusicBrainz bracketed stand-in (`[untitled]`,
/// `[data track]`), a bare track number used as a title (`07`), or a ripper
/// default title (`Track 03`, `track01`, `audio track 1`).
///
/// The match is on the **whole** trimmed value, not a substring, so a real
/// name that merely contains one of these words (`Unknown Mortal Orchestra`,
/// `Untitled 8`) is not flagged.
#[allow(dead_code)]
pub(crate) fn is_placeholder(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();

    const EXACT: &[&str] = &[
        "unknown",
        "unknown artist",
        "unknown album",
        "unknown genre",
        "various",
        "various artists",
        "untitled",
        "title",
        "artist",
        "track",
    ];
    if EXACT.contains(&lower.as_str()) {
        return true;
    }

    const BRACKETED: &[&str] = &["[unknown]", "[untitled]", "[silence]", "[data track]"];
    if BRACKETED.contains(&lower.as_str()) {
        return true;
    }

    // A ZERO-PADDED bare number is a ripper/tagger track-index default ("07",
    // "01", "003"), not a real name. A bare number WITHOUT a leading zero is kept:
    // albums and titles are commonly just a number ("23", "33", "1989", "4", "21"),
    // and rejecting those blanks a legitimately-named album (e.g. Hyukoh's "23").
    if lower.len() >= 2 && lower.starts_with('0') && lower.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }

    // Ripper/tagger default titles: "track 03", "track_03", "track-03",
    // "track03", "audio track 1".
    for prefix in ["audio track", "track"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let rest = rest.trim_start_matches([' ', '_', '-']);
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }

    false
}

/// Splits a path relative to the scan root into its parent folder names,
/// leaf-first (closest folder to the file first), and the file stem without
/// its extension - mirrors the crate's `file_stem` helper, but also yields
/// the folder chain a later task walks for folder-name-based inference
/// (e.g. the album folder's name as a fallback album title).
#[allow(dead_code)]
pub(crate) fn path_components(rel: &Path) -> (Vec<String>, String) {
    let stem = rel
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_owned();
    let mut parents: Vec<String> = rel
        .parent()
        .map(|p| {
            p.components()
                .filter_map(|c| c.as_os_str().to_str())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    parents.reverse();
    (parents, stem)
}

/// The fields [`parse_stem`] extracts from one file-name stem (no extension,
/// no parent folders). Any field it cannot determine is left at its default
/// (`None` for the optional ones, an empty string for `title` - callers that
/// get an empty title should fall back to something else, e.g. the stem
/// itself or a folder name).
#[derive(Clone, Debug, Default, PartialEq)]
#[allow(dead_code)]
pub(crate) struct StemParse {
    pub(crate) track: Option<u32>,
    pub(crate) disc: Option<u32>,
    pub(crate) title: String,
    pub(crate) artist: Option<String>,
}

/// Which separator followed a leading 1-3 digit run at the start of a stem.
/// `Dash`/`Underscore`/`Dot` are deliberate, unambiguous rip-tool
/// conventions; a bare `Space` is the weakest signal - it is indistinguishable
/// from an ordinary word boundary inside an artist name (`2 Unlimited`, `50
/// Cent`), so [`parse_stem`] holds it to a stricter bar before trusting it.
#[allow(dead_code)]
enum LeadingSep {
    Dash,
    Underscore,
    Dot,
    Space,
}

/// Extracts a leading 1-3 digit track number from the start of `s`, along
/// with which separator followed it and the text after that separator.
/// Returns `None` when there is no leading digit run, the run is longer than
/// 3 digits (not a plausible track number), no recognized separator follows
/// it immediately, or the text after the separator is empty/whitespace.
#[allow(dead_code)]
fn split_leading_track(s: &str) -> Option<(u32, LeadingSep, &str)> {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 || n > 3 {
        return None;
    }
    let digits = &s[..n];
    let remaining = &s[n..];

    let (sep, rest) = if let Some(r) = remaining.strip_prefix(" - ") {
        (LeadingSep::Dash, r)
    } else if let Some(r) = remaining.strip_prefix('_') {
        (LeadingSep::Underscore, r)
    } else if let Some(r) = remaining.strip_prefix(". ") {
        (LeadingSep::Dot, r)
    } else if let Some(r) = remaining.strip_prefix(' ') {
        (LeadingSep::Space, r)
    } else {
        return None;
    };
    if rest.trim().is_empty() {
        return None;
    }

    let track: u32 = digits.parse().ok()?;
    Some((track, sep, rest))
}

/// Recognizes the hyphen-joined numeric forms that a BARE `-` (no surrounding
/// spaces) carries, which [`split_leading_track`] deliberately leaves alone:
///
/// - **Disc-track** `D-NN<sep>Title` (the Plex convention, e.g. `1-01 Song` or
///   `1-01 - Song`): two hyphen-joined numbers before a real title separator
///   become disc + track.
/// - **Zero-padded no-space track** `0N-Title` (e.g. `01-Song`): a leading
///   ZERO-padded number tight against a `-` is a track index. The leading zero
///   is what tells it apart from a real title like `2-step` / `4-ever`, which a
///   non-padded `N-Title` is left as.
///
/// Returns `None` for anything else (a non-padded bare `N-Title`, no digits, or
/// no title left), so the caller falls through to the artist/title shapes.
#[allow(dead_code)]
fn try_disc_track(s: &str) -> Option<StemParse> {
    let n1 = s.bytes().take_while(u8::is_ascii_digit).count();
    if n1 == 0 || n1 > 3 {
        return None;
    }
    let first: u32 = s[..n1].parse().ok()?;
    let rest = s[n1..].strip_prefix('-')?; // a BARE hyphen, no spaces

    // Disc-track `D-NN<sep>Title`: a second number then a real title separator.
    let n2 = rest.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=3).contains(&n2) {
        let after = &rest[n2..];
        let title_raw = after
            .strip_prefix(" - ")
            .or_else(|| after.strip_prefix(' '))
            .or_else(|| after.strip_prefix('_'));
        if let Some(title_raw) = title_raw {
            let title = normalize_field(title_raw.trim());
            if !title.is_empty() {
                let track: u32 = rest[..n2].parse().ok()?;
                return Some(StemParse {
                    track: Some(track),
                    disc: Some(first),
                    artist: None,
                    title,
                });
            }
        }
    }

    // Zero-padded no-space track `0N-Title`.
    if s.as_bytes().first() == Some(&b'0') && first >= 1 {
        let title = normalize_field(rest.trim());
        if !title.is_empty() && !is_placeholder(&title) {
            return Some(StemParse {
                track: Some(first),
                disc: None,
                artist: None,
                title,
            });
        }
    }

    None
}

/// Tries the vinyl side forms (shape 5): a side letter `A`..`H` (mapped
/// `A` = 1, `B` = 2, ...) adjacent to a 1-2 digit track number, as the first
/// whitespace-delimited token of `s` - `A1 Title`, `A1 - Title`, `1A Title`.
/// Returns `None` when the first token is not one of those two forms, or
/// when there is no title text left after it.
#[allow(dead_code)]
fn try_vinyl(s: &str) -> Option<StemParse> {
    let space_idx = s.find(' ')?;
    let token = &s[..space_idx];
    let after = &s[space_idx + 1..];

    let (track, disc) = vinyl_token(token)?;

    let title_raw = after.strip_prefix("- ").unwrap_or(after);
    let title_trim = title_raw.trim();
    if title_trim.is_empty() {
        return None;
    }

    Some(StemParse {
        track: Some(track),
        disc: Some(disc),
        artist: None,
        title: normalize_field(title_trim),
    })
}

/// Recognizes a vinyl side+track token (`A1`, `1A`, ...): either a single
/// uppercase `A`..`H` followed by 1-2 digits, or 1-2 digits followed by a
/// single uppercase `A`..`H`. Returns `(track, disc)` with the side letter
/// mapped to a 1-based disc number.
#[allow(dead_code)]
fn vinyl_token(token: &str) -> Option<(u32, u32)> {
    if !token.is_ascii() || token.len() < 2 || token.len() > 3 {
        return None;
    }
    let bytes = token.as_bytes();
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];

    if (b'A'..=b'H').contains(&first) {
        let digits = &token[1..];
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            let track: u32 = digits.parse().ok()?;
            return Some((track, (first - b'A' + 1) as u32));
        }
    }
    if (b'A'..=b'H').contains(&last) {
        let digits = &token[..token.len() - 1];
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            let track: u32 = digits.parse().ok()?;
            return Some((track, (last - b'A' + 1) as u32));
        }
    }
    None
}

/// Decodes URL escapes and HTML entities that show up in file names pulled
/// from downloaded/ripped archives: `%20`/`%26`/... percent-escapes, `+` as a
/// space (only when the name already looks URL-ish, i.e. it has a
/// percent-escape elsewhere - otherwise a literal `+` is left alone), and the
/// handful of HTML entities that turn up in scraped track listings
/// (`&amp;`, `&apos;`, `&#39;`).
#[allow(dead_code)]
fn decode_escapes(raw: &str) -> String {
    let url_ish = is_url_ish(raw);

    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escape = (bytes[i] == b'%' && i + 2 < bytes.len())
            .then(|| (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])));
        match escape {
            Some((Some(hi), Some(lo))) => {
                out.push(hi * 16 + lo);
                i += 3;
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    let mut decoded = String::from_utf8_lossy(&out).into_owned();

    if url_ish {
        decoded = decoded.replace('+', " ");
    }

    decoded = decoded.replace("&amp;", "&");
    decoded = decoded.replace("&apos;", "'");
    decoded.replace("&#39;", "'")
}

/// Whether `s` contains a percent-escape (`%` followed by two hex digits)
/// anywhere - the signal [`decode_escapes`] uses to decide a bare `+` is
/// meant as a space rather than a literal character.
#[allow(dead_code)]
fn is_url_ish(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%' && hex_val(bytes[i + 1]).is_some() && hex_val(bytes[i + 2]).is_some() {
            return true;
        }
        i += 1;
    }
    false
}

#[allow(dead_code)]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Collapses runs of whitespace to a single space and trims both ends.
#[allow(dead_code)]
fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Final normalization applied to an extracted title or artist: underscores
/// become spaces, a trailing dedupe suffix (` (1)`, ` (2)`) or bracketed site
/// tag (`[320kbps]`, `(www.example.com)`) is stripped, then whitespace is
/// collapsed and the result trimmed.
#[allow(dead_code)]
fn normalize_field(raw: &str) -> String {
    let mut s = raw.replace('_', " ");
    loop {
        let trimmed = s.trim_end().to_string();
        match strip_trailing_bracket_group(&trimmed) {
            Some(stripped) => s = stripped,
            None => {
                s = trimmed;
                break;
            }
        }
    }
    collapse_ws(&s)
}

/// Strips one trailing bracket group from `s` if it looks like junk rather
/// than real title/artist text: any trailing `[...]` (site/quality tags like
/// `[320kbps]` are always square-bracketed), or a trailing `(...)` whose
/// contents are either a bare number (a dedupe suffix like `(1)`) or an
/// obvious site tag (contains `www.`). A real parenthetical like `(Live)` or
/// `(Remix)` does not match either case and is left alone. Returns `None`
/// when there is nothing to strip (the caller loops to peel off multiple
/// trailing groups, e.g. `(1) [320kbps]`).
#[allow(dead_code)]
fn strip_trailing_bracket_group(s: &str) -> Option<String> {
    let last = s.as_bytes().last().copied()?;
    let open = match last {
        b')' => '(',
        b']' => '[',
        _ => return None,
    };
    let open_idx = s.rfind(open)?;
    if open_idx == 0 {
        // The whole string is just the bracket group - stripping it would
        // leave nothing, so treat it as real content instead of junk.
        return None;
    }
    let inner = &s[open_idx + 1..s.len() - 1];
    let should_strip = if last == b']' {
        true
    } else {
        (!inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()))
            || inner.to_lowercase().contains("www.")
    };
    if !should_strip {
        return None;
    }
    Some(s[..open_idx].trim_end().to_string())
}

/// Extracts track/disc/title/artist from one file-name stem (no extension,
/// no parent folders) - see the module-level shapes this recognizes, tried
/// most-specific first:
///
/// 1. `NN - Artist - Title`
/// 2. `NN - Title` / `NN_Title` / `NN Title` / `NN. Title`
/// 3. `Artist - Title`
/// 4. `Title by Artist`
/// 5. Vinyl side forms: `A1 Title` / `A1 - Title` / `1A Title`
/// 6. Bare `Title` (last-resort fallback)
///
/// Splitting only ever happens on the exact substrings ` - ` (space-hyphen-
/// space) or ` by ` - never on a bare `.` or `-` - so `Dr. Dre - Still
/// D.R.E.` keeps its dots and splits only at the one real separator.
///
/// A leading digit run is only trusted as a track number when the separator
/// right after it is unambiguous (dash/underscore/dot) or, for a bare space,
/// when the number is small (see `WEAK_LEADING_TRACK_MAX` below) and the
/// remaining text does not itself still contain a ` - ` (which would mean
/// the number is actually the start of an artist name, e.g. `2 Unlimited -
/// Get Ready`, not a track number). This is a heuristic, not a precise rule:
/// `50 Cent` and `12 Outro` are structurally identical (digits, space, one
/// capitalized word) and can only be told apart by guessing that 50 is an
/// implausible bare-space track number while 12 is not.
#[allow(dead_code)]
pub(crate) fn parse_stem(stem: &str) -> StemParse {
    let decoded = decode_escapes(stem);
    let s = collapse_ws(&decoded);

    if let Some((track, sep, rest)) = split_leading_track(&s) {
        match sep {
            LeadingSep::Dash => {
                return if let Some(idx) = rest.find(" - ") {
                    StemParse {
                        track: Some(track),
                        disc: None,
                        artist: Some(normalize_field(&rest[..idx])),
                        title: normalize_field(&rest[idx + 3..]),
                    }
                } else {
                    StemParse {
                        track: Some(track),
                        disc: None,
                        artist: None,
                        title: normalize_field(rest),
                    }
                };
            }
            LeadingSep::Underscore | LeadingSep::Dot => {
                return StemParse {
                    track: Some(track),
                    disc: None,
                    artist: None,
                    title: normalize_field(rest),
                };
            }
            LeadingSep::Space => {
                // See the doc comment above: a bare space is the weakest
                // separator, so a plausible-but-not-certain track number is
                // only accepted when it is small and the rest of the text
                // does not look like it still has an artist/title split in
                // it.
                const WEAK_LEADING_TRACK_MAX: u32 = 49;
                let rest_trim = rest.trim();
                if track <= WEAK_LEADING_TRACK_MAX && !rest_trim.contains(" - ") {
                    return StemParse {
                        track: Some(track),
                        disc: None,
                        artist: None,
                        title: normalize_field(rest_trim),
                    };
                }
                // Falls through: leave the leading number in place for the
                // shapes below (vinyl, then artist/title on the whole `s`).
            }
        }
    }

    // Bare-hyphen numeric forms (`1-01 Title`, `01-Title`) that the spaced
    // separators above do not cover; tried before the artist/title split so a
    // `D-NN` prefix is not mistaken for an artist name.
    if let Some(parsed) = try_disc_track(&s) {
        return parsed;
    }

    if let Some(parsed) = try_vinyl(&s) {
        return parsed;
    }

    if let Some(idx) = s.find(" - ") {
        return StemParse {
            track: None,
            disc: None,
            artist: Some(normalize_field(&s[..idx])),
            title: normalize_field(&s[idx + 3..]),
        };
    }

    if let Some(idx) = s.find(" by ") {
        return StemParse {
            track: None,
            disc: None,
            artist: Some(normalize_field(&s[idx + 4..])),
            title: normalize_field(&s[..idx]),
        };
    }

    StemParse {
        track: None,
        disc: None,
        artist: None,
        title: normalize_field(&s),
    }
}

/// Recognizes a 4-digit year (`1900`..`2099`) as a bare token - the only
/// shape [`strip_album_decorations`] trusts: a leading `YYYY - ` or a
/// trailing `(YYYY)` / `[YYYY]`, never a 4-digit run found inside arbitrary
/// title text.
#[allow(dead_code)]
fn parse_year_token(s: &str) -> Option<i32> {
    let t = s.trim();
    if t.len() != 4 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !(t.starts_with("19") || t.starts_with("20")) {
        return None;
    }
    t.parse().ok()
}

/// Strips a leading `YYYY - ` year prefix from an album folder name, e.g.
/// `1996 - Brave Murder Day` -> `(1996, "Brave Murder Day")`. `None` when
/// there is no such prefix, or nothing would be left after it.
#[allow(dead_code)]
fn strip_leading_year(s: &str) -> Option<(i32, &str)> {
    let head = s.get(0..4)?;
    let year = parse_year_token(head)?;
    let rest = s.get(4..)?.strip_prefix(" - ")?;
    if rest.trim().is_empty() {
        return None;
    }
    Some((year, rest))
}

/// Strips the decorations an album folder name commonly carries - a leading
/// `YYYY - ` or a trailing `(YYYY)` / `[YYYY]` year token (captured, never
/// taken from inside the remaining title text), then any further trailing
/// bracketed junk ([`strip_trailing_bracket_group`], e.g. `[FLAC]`) - and
/// returns the cleaned album name (`None` if nothing is left) plus the year,
/// if one was found.
#[allow(dead_code)]
fn strip_album_decorations(name: &str) -> (Option<String>, Option<i32>) {
    let trimmed = name.trim();
    let mut year: Option<i32> = None;

    let mut s: String = match strip_leading_year(trimmed) {
        Some((y, rest)) => {
            year = Some(y);
            rest.trim().to_string()
        }
        None => trimmed.to_string(),
    };

    loop {
        let cur = s.trim_end().to_string();
        let last = cur.as_bytes().last().copied();
        let open = match last {
            Some(b')') => '(',
            Some(b']') => '[',
            _ => {
                s = cur;
                break;
            }
        };
        let Some(open_idx) = cur.rfind(open) else {
            s = cur;
            break;
        };
        if open_idx == 0 {
            // The whole name is one bracket group - treat it as real content,
            // not junk to strip away.
            s = cur;
            break;
        }
        let inner = &cur[open_idx + 1..cur.len() - 1];
        if let Some(y) = parse_year_token(inner) {
            if year.is_none() {
                year = Some(y);
            }
            s = cur[..open_idx].trim_end().to_string();
            continue;
        }
        match strip_trailing_bracket_group(&cur) {
            Some(stripped) => {
                s = stripped;
                continue;
            }
            None => {
                s = cur;
                break;
            }
        }
    }

    let album = collapse_ws(&s);
    let album = if album.is_empty() { None } else { Some(album) };
    (album, year)
}

/// Case-insensitive exact-match markers that mean "this is a various-artists
/// compilation", not a real artist/album-artist name.
const VA_MARKERS: &[&str] = &[
    "various artists",
    "various",
    "va",
    "compilations",
    "soundtracks",
];

/// Infers track/disc/title/artist/album/album_artist/year purely from a
/// path relative to the scan root - no tags are read (that is a later
/// task's job, applied fill-missing-only over this). Anchors on the file
/// (via [`parse_stem`] on its stem) and climbs the parent folders
/// ([`path_components`]): the folder containing the file is the album
/// folder, unless it is a disc folder ([`disc_folder::parse`], `CD1`,
/// `Disc 2 - Subtitle`), in which case that folder gives the disc number
/// and the album folder is its parent instead. The album folder's own
/// parent is the artist/album-artist folder, unless it is a
/// various-artists marker ([`VA_MARKERS`]), in which case the per-track
/// artist comes from the file name instead and `album_artist` becomes the
/// literal `"Various Artists"`.
///
/// Every field that is filled sets its [`FieldMask`] provenance bit and a
/// provisional [`Confidence`]; a field the path gives nothing trustworthy
/// for is left `None` with its bit unset.
#[allow(dead_code)]
pub(crate) fn infer_from_path(rel: &Path) -> Inferred {
    let (folders, stem) = path_components(rel);
    let stem_parse = parse_stem(&stem);

    let mut out = Inferred::default();

    if let Some(track) = stem_parse.track {
        out.track = Some(track);
        out.provenance.set(FieldMask::TRACK);
        out.confidence.set(FieldMask::TRACK, Confidence::High);
    }
    if let Some(disc) = stem_parse.disc {
        out.disc = Some(disc);
        out.provenance.set(FieldMask::DISC);
        out.confidence.set(FieldMask::DISC, Confidence::High);
    }

    // A structured stem (a track number, a vinyl disc marker, or a
    // split-out artist) makes the remaining text a trustworthy title; a
    // bare stem used whole, with none of that structure, is the weakest,
    // last-resort case.
    let stem_structured =
        stem_parse.track.is_some() || stem_parse.disc.is_some() || stem_parse.artist.is_some();
    if !stem_parse.title.is_empty() && !is_placeholder(&stem_parse.title) {
        out.title = Some(stem_parse.title.clone());
        out.provenance.set(FieldMask::TITLE);
        out.confidence.set(
            FieldMask::TITLE,
            if stem_structured {
                Confidence::High
            } else {
                Confidence::Low
            },
        );
    }
    let mut artist = stem_parse.artist.clone();

    // Climb past a disc folder if the closest one is one, so `Album/CD1` and
    // `Album/CD2` both resolve to the same album folder.
    let mut idx = 0usize;
    if let Some(folder0) = folders.first()
        && let Some(df) = disc_folder::parse(folder0)
    {
        out.disc = Some(u32::from(df.number));
        out.provenance.set(FieldMask::DISC);
        out.confidence.set(FieldMask::DISC, Confidence::High);
        idx = 1;
    }

    let album_folder = folders.get(idx);
    let artist_folder = folders.get(idx + 1);

    if let Some(album_name) = album_folder {
        let (album, year) = strip_album_decorations(album_name);
        if let Some(y) = year {
            out.year = Some(y);
            out.provenance.set(FieldMask::YEAR);
            out.confidence.set(FieldMask::YEAR, Confidence::High);
        }
        if let Some(album) = album
            && !is_placeholder(&album)
        {
            let confidence = if out.year.is_some() {
                Confidence::High
            } else if artist_folder.is_some() {
                Confidence::Med
            } else {
                Confidence::Low
            };
            out.album = Some(album);
            out.provenance.set(FieldMask::ALBUM);
            out.confidence.set(FieldMask::ALBUM, confidence);
        }
    }

    if let Some(artist_name) = artist_folder {
        let is_va = VA_MARKERS.contains(&artist_name.trim().to_lowercase().as_str());
        if is_va {
            out.album_artist = Some("Various Artists".to_string());
            out.provenance.set(FieldMask::ALBUM_ARTIST);
            out.confidence
                .set(FieldMask::ALBUM_ARTIST, Confidence::High);
            // Per-track artist, if any, stays the one `parse_stem` found in
            // the file name - that is the only reliable source in a
            // compilation (the folder name tells us nothing about who
            // performs any one track).
        } else {
            out.album_artist = Some(artist_name.clone());
            out.provenance.set(FieldMask::ALBUM_ARTIST);
            out.confidence
                .set(FieldMask::ALBUM_ARTIST, Confidence::High);
            if artist.is_none() {
                artist = Some(artist_name.clone());
            }
        }
    }
    if let Some(artist) = artist {
        out.artist = Some(artist);
        out.provenance.set(FieldMask::ARTIST);
        out.confidence.set(FieldMask::ARTIST, Confidence::High);
    }

    out
}

/// Post-processes the per-file [`Inferred`] results of every file in ONE
/// folder, using cross-file agreement to settle what a single file name
/// cannot. Pure: no I/O and no tags are read. `stems` and `inferred` are
/// parallel slices (same length, same order) for one folder's files, where
/// each `stems[i]` is the raw file-name stem (no extension, no parents) that
/// produced `inferred[i]` - re-parsed here where a raw leading number is
/// needed. A later task calls this per folder during the scan's grouping
/// pass.
///
/// Four heuristics run in order, each raising confidence where the folder
/// corroborates a field and lowering it where files conflict:
///
/// 1. **Track-number folder override.** [`parse_stem`] refuses a bare-space
///    leading number above 49 as a track (so `50 Cent` is not track 50). That
///    caution is unwarranted when the whole folder is uniformly
///    `<number><sep><rest>`: there, every file's leading number is its track.
///    When a strong majority of stems lead with a 1-3 digit run and a
///    separator (all of them, or all but one in a folder of at least four),
///    each file's track is set from its leading number at High confidence,
///    and where that number had been stuck in the title it is lifted back out.
/// 2. **Various-Artists detection (tag-free).** A folder with no album-artist
///    from a parent folder, at least two distinct per-file artists, and no
///    duplicate track numbers (one compilation disc) is treated as a
///    compilation: every file's `album_artist` becomes `"Various Artists"`
///    while each keeps its own `artist`.
/// 3. **Album-name agreement.** If every file that names an album names the
///    same one, album confidence rises to High; if they disagree the
///    folder/album assumption is shaky, so it drops to Low.
/// 4. **Classical de-rating.** When a majority of titles carry a classical
///    signal (a leading movement roman numeral, a tempo/movement word, or a
///    catalogue/opus marker), path position cannot tell composer from
///    performer from conductor, so `artist`, `album_artist`, and `album`
///    confidence drop to Low while `title` and `track` are kept. This runs
///    last so it overrides the album raise in step 3.
#[allow(dead_code)]
pub(crate) fn refine_folder(stems: &[String], inferred: &mut [Inferred]) {
    if inferred.is_empty() {
        return;
    }

    refine_track_uniformity(stems, inferred);
    refine_various_artists(inferred);
    refine_album_agreement(inferred);
    refine_classical(inferred);
}

/// Heuristic 1: when the folder uniformly numbers its tracks, trust every
/// file's leading number as its track regardless of [`parse_stem`]'s
/// conservative bare-space cutoff.
#[allow(dead_code)]
fn refine_track_uniformity(stems: &[String], inferred: &mut [Inferred]) {
    let numbers: Vec<Option<(u32, String)>> =
        stems.iter().map(|s| leading_track_and_rest(s)).collect();
    let total = stems.len().min(inferred.len());
    let matched = numbers.iter().take(total).filter(|n| n.is_some()).count();

    // Uniform = the folder clearly numbers its tracks: either every file leads
    // with a 1-3 digit run and a separator, or all but one do and there are
    // enough files (at least four) that one oddball - an intro or hidden track
    // without a number - does not weaken the signal.
    let uniform = total >= 2 && (matched == total || (matched == total - 1 && total >= 4));
    if !uniform {
        return;
    }

    for (entry, inf) in numbers.iter().zip(inferred.iter_mut()) {
        let Some((track, rest)) = entry.clone() else {
            continue;
        };
        let had_track = inf.track.is_some();
        inf.track = Some(track);
        inf.provenance.set(FieldMask::TRACK);
        inf.confidence.set(FieldMask::TRACK, Confidence::High);

        // If the number had been left in the title (parse_stem did not trust
        // it, e.g. the above-49 bare-space case), the text after the separator
        // is the real title - promote it.
        if !had_track && !rest.is_empty() && !is_placeholder(&rest) {
            inf.title = Some(rest);
            inf.provenance.set(FieldMask::TITLE);
            inf.confidence.set(FieldMask::TITLE, Confidence::High);
        }
    }
}

/// Re-parses `stem` just far enough to recover its leading 1-3 digit track
/// number (ignoring [`parse_stem`]'s bare-space cutoff) and the normalized
/// title text after the separator. `None` when the stem does not lead with a
/// digit run and a recognized separator.
#[allow(dead_code)]
fn leading_track_and_rest(stem: &str) -> Option<(u32, String)> {
    let decoded = decode_escapes(stem);
    let s = collapse_ws(&decoded);
    split_leading_track(&s).map(|(track, _sep, rest)| (track, normalize_field(rest)))
}

/// Heuristic 2: detect a tag-free compilation (Kodi-style) and stamp every
/// file's `album_artist` as `"Various Artists"` while keeping each file's own
/// `artist`.
#[allow(dead_code)]
fn refine_various_artists(inferred: &mut [Inferred]) {
    // Skip if the folder is already a compilation (a VA-marker parent set it)
    // or a real parent folder already supplied an album-artist.
    let mut real_album_artist = false;
    for inf in inferred.iter() {
        match inf.album_artist.as_deref() {
            Some(a) if a.eq_ignore_ascii_case("various artists") => return,
            Some(_) => real_album_artist = true,
            None => {}
        }
    }
    if real_album_artist {
        return;
    }

    let mut artists: HashSet<String> = HashSet::new();
    for inf in inferred.iter() {
        if let Some(a) = inf.artist.as_deref() {
            let key = a.trim().to_lowercase();
            if !key.is_empty() {
                artists.insert(key);
            }
        }
    }
    if artists.len() < 2 {
        return;
    }

    // A duplicate track number means this is not one clean compilation disc,
    // so stay out of it.
    let mut seen: HashSet<u32> = HashSet::new();
    for inf in inferred.iter() {
        if let Some(t) = inf.track
            && !seen.insert(t)
        {
            return;
        }
    }

    for inf in inferred.iter_mut() {
        inf.album_artist = Some("Various Artists".to_string());
        inf.provenance.set(FieldMask::ALBUM_ARTIST);
        inf.confidence.set(FieldMask::ALBUM_ARTIST, Confidence::Med);
    }
}

/// Heuristic 3: raise album confidence when every file that names an album
/// names the same one, lower it when they disagree.
#[allow(dead_code)]
fn refine_album_agreement(inferred: &mut [Inferred]) {
    let mut albums: HashSet<String> = HashSet::new();
    for inf in inferred.iter() {
        if let Some(a) = inf.album.as_deref() {
            albums.insert(a.to_lowercase());
        }
    }
    let with_album = inferred.iter().filter(|i| i.album.is_some()).count();

    let confidence = if albums.len() >= 2 {
        Confidence::Low
    } else if albums.len() == 1 && with_album >= 2 {
        // A single file agreeing with itself is no corroboration; require at
        // least two files carrying the same album name before raising.
        Confidence::High
    } else {
        return;
    };

    for inf in inferred.iter_mut() {
        if inf.album.is_some() {
            inf.confidence.set(FieldMask::ALBUM, confidence);
        }
    }
}

/// Heuristic 4: when a majority of the folder's titles look classical, de-rate
/// the fields the path cannot resolve (artist, album-artist, album) to Low,
/// keeping title and track.
#[allow(dead_code)]
fn refine_classical(inferred: &mut [Inferred]) {
    let total = inferred.len();
    let classical = inferred
        .iter()
        .filter(|i| i.title.as_deref().is_some_and(title_has_classical_signal))
        .count();

    // Require a strong majority, so a single "III. ..." movement or one stray
    // "Allegro" in an otherwise pop folder cannot trip the de-rating.
    if classical * 2 <= total {
        return;
    }

    for inf in inferred.iter_mut() {
        for field in [FieldMask::ARTIST, FieldMask::ALBUM_ARTIST, FieldMask::ALBUM] {
            if inf.provenance.contains(field) {
                inf.confidence.set(field, Confidence::Low);
            }
        }
    }
}

/// Catalogue/opus markers that, as a title token, signal classical music:
/// `Op.`, `BWV`, `K.`/`KV` (Köchel), `No.`.
#[allow(dead_code)]
fn is_catalogue_marker(token: &str) -> bool {
    token == "op"
        || token.starts_with("op.")
        || token.starts_with("bwv")
        || token == "kv"
        || token.starts_with("kv")
        || token.starts_with("k.")
        || token.starts_with("no.")
}

/// Tempo/movement words that signal classical music.
const TEMPO_WORDS: &[&str] = &[
    "allegro",
    "allegretto",
    "andante",
    "andantino",
    "adagio",
    "adagietto",
    "largo",
    "larghetto",
    "presto",
    "prestissimo",
    "moderato",
    "vivace",
    "vivacissimo",
    "lento",
    "grave",
    "scherzo",
    "menuetto",
    "minuetto",
    "minuet",
    "rondo",
    "finale",
];

/// Whether one title carries a classical signal: a leading movement roman
/// numeral (`I.`, `II.`, ...), a tempo/movement word ([`TEMPO_WORDS`]), or a
/// catalogue/opus marker ([`is_catalogue_marker`]).
#[allow(dead_code)]
fn title_has_classical_signal(title: &str) -> bool {
    if leading_movement_numeral(title) {
        return true;
    }
    let lower = title.to_lowercase();
    for raw in lower.split_whitespace() {
        // A tempo word may carry trailing punctuation (`Allegro,`); compare on
        // its alphabetic core. Catalogue markers rely on their dot, so match
        // those against the raw token.
        let word: String = raw.chars().filter(char::is_ascii_alphabetic).collect();
        if TEMPO_WORDS.contains(&word.as_str()) || is_catalogue_marker(raw) {
            return true;
        }
    }
    false
}

/// Whether `title` begins with a movement roman numeral followed by a dot
/// (`I.`, `II.`, ... up to `XX.`) - the classic "movement N" prefix. Limited
/// to a fixed set so an ordinary leading `I` or an `A.D.` is not mistaken for
/// one.
#[allow(dead_code)]
fn leading_movement_numeral(title: &str) -> bool {
    let trimmed = title.trim_start();
    let Some(dot) = trimmed.find('.') else {
        return false;
    };
    let head = trimmed[..dot].to_lowercase();
    const ROMAN: &[&str] = &[
        "i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x", "xi", "xii", "xiii", "xiv",
        "xv", "xvi", "xvii", "xviii", "xix", "xx",
    ];
    ROMAN.contains(&head.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_placeholder_flags_tagger_and_ripper_defaults() {
        assert!(is_placeholder("Unknown Artist"));
        assert!(is_placeholder("unknown"));
        assert!(is_placeholder("Various Artists"));
        assert!(is_placeholder("Track 03"));
        assert!(is_placeholder("track_03"));
        assert!(is_placeholder("track01"));
        assert!(is_placeholder("Audio Track 1"));
        assert!(is_placeholder("[untitled]"));
        assert!(is_placeholder("[data track]"));
        // Zero-padded bare numbers are ripper track-index defaults.
        assert!(is_placeholder("07"));
        assert!(is_placeholder("01"));
        assert!(is_placeholder("003"));
    }

    #[test]
    fn is_placeholder_does_not_flag_real_values() {
        assert!(!is_placeholder("Unknown Mortal Orchestra"));
        assert!(!is_placeholder("Untitled 8"));
        assert!(!is_placeholder("My Real Title"));
        // Bare numbers without a leading zero are real names (Hyukoh's albums
        // "20"/"22"/"23"/"33", Adele's "21"/"25", Taylor Swift's "1989").
        assert!(!is_placeholder("23"));
        assert!(!is_placeholder("33"));
        assert!(!is_placeholder("21"));
        assert!(!is_placeholder("1989"));
        assert!(!is_placeholder("4"));
    }

    #[test]
    fn is_placeholder_is_whole_value_and_case_insensitive() {
        assert!(is_placeholder("  UNKNOWN ARTIST  "));
        assert!(!is_placeholder("Unknown Artist's Lament"));
    }

    #[test]
    fn path_components_splits_parents_leaf_first_and_the_stem() {
        let p = Path::new("Music/Artist Name/Album Title/01 - Song.flac");
        let (parents, stem) = path_components(p);
        assert_eq!(
            parents,
            vec![
                "Album Title".to_string(),
                "Artist Name".to_string(),
                "Music".to_string(),
            ]
        );
        assert_eq!(stem, "01 - Song");
    }

    #[test]
    fn path_components_handles_a_bare_file_name() {
        let p = Path::new("Song.flac");
        let (parents, stem) = path_components(p);
        assert!(parents.is_empty());
        assert_eq!(stem, "Song");
    }

    #[test]
    fn field_mask_set_contains_is_empty_and_bits_round_trip() {
        let mut m = FieldMask::default();
        assert!(m.is_empty());
        m.set(FieldMask::TITLE);
        m.set(FieldMask::YEAR);
        assert!(m.contains(FieldMask::TITLE));
        assert!(m.contains(FieldMask::YEAR));
        assert!(!m.contains(FieldMask::ARTIST));
        assert!(!m.is_empty());
        assert_eq!(m.bits(), FieldMask::TITLE | FieldMask::YEAR);
    }

    #[test]
    fn confidence_mask_set_get_round_trip_per_field() {
        let mut c = ConfidenceMask::default();
        assert_eq!(c.get(FieldMask::TITLE), Confidence::None);
        c.set(FieldMask::TITLE, Confidence::High);
        c.set(FieldMask::ARTIST, Confidence::Low);
        assert_eq!(c.get(FieldMask::TITLE), Confidence::High);
        assert_eq!(c.get(FieldMask::ARTIST), Confidence::Low);
        assert_eq!(c.get(FieldMask::ALBUM), Confidence::None);
    }

    // -- parse_stem --------------------------------------------------------

    #[test]
    fn parse_stem_track_dash_title() {
        let p = parse_stem("09 - Momentum");
        assert_eq!(p.track, Some(9));
        assert_eq!(p.disc, None);
        assert_eq!(p.title, "Momentum");
        assert_eq!(p.artist, None);
    }

    #[test]
    fn parse_stem_track_underscore_title() {
        let p = parse_stem("01_My_Song");
        assert_eq!(p.track, Some(1));
        assert_eq!(p.title, "My Song");
        assert_eq!(p.artist, None);
    }

    #[test]
    fn parse_stem_track_dot_title() {
        let p = parse_stem("03. Interlude");
        assert_eq!(p.track, Some(3));
        assert_eq!(p.title, "Interlude");
        assert_eq!(p.artist, None);
    }

    #[test]
    fn parse_stem_track_space_title() {
        let p = parse_stem("12 Outro");
        assert_eq!(p.track, Some(12));
        assert_eq!(p.title, "Outro");
        assert_eq!(p.artist, None);
    }

    #[test]
    fn parse_stem_disc_track_numeric() {
        // Plex "D-NN Title": two hyphen-joined numbers = disc + track.
        let p = parse_stem("1-01 Song");
        assert_eq!(p.disc, Some(1));
        assert_eq!(p.track, Some(1));
        assert_eq!(p.title, "Song");
        assert_eq!(p.artist, None);

        let p2 = parse_stem("2-05 - Another Song");
        assert_eq!(p2.disc, Some(2));
        assert_eq!(p2.track, Some(5));
        assert_eq!(p2.title, "Another Song");
    }

    #[test]
    fn parse_stem_zero_padded_no_space_track() {
        // "0N-Title" (no space around the dash): the zero pad marks a track index.
        let p = parse_stem("01-Ima");
        assert_eq!(p.track, Some(1));
        assert_eq!(p.disc, None);
        assert_eq!(p.title, "Ima");
        assert_eq!(p.artist, None);
    }

    #[test]
    fn parse_stem_non_padded_no_space_stays_a_title() {
        // A non-padded bare "N-word" is ambiguous (real titles "2-step",
        // "10-Song"), so it is left whole rather than guessed as a track.
        let p = parse_stem("2-step");
        assert_eq!(p.track, None);
        assert_eq!(p.title, "2-step");

        let p2 = parse_stem("10-Song");
        assert_eq!(p2.track, None);
        assert_eq!(p2.title, "10-Song");
    }

    #[test]
    fn parse_stem_track_dash_artist_dash_title() {
        let p = parse_stem("03 - Daft Punk - Harder Better");
        assert_eq!(p.track, Some(3));
        assert_eq!(p.artist, Some("Daft Punk".to_string()));
        assert_eq!(p.title, "Harder Better".to_string());
    }

    #[test]
    fn parse_stem_artist_dash_title() {
        let p = parse_stem("Daft Punk - Harder Better");
        assert_eq!(p.track, None);
        assert_eq!(p.artist, Some("Daft Punk".to_string()));
        assert_eq!(p.title, "Harder Better".to_string());
    }

    #[test]
    fn parse_stem_title_by_artist() {
        let p = parse_stem("Song by Artist");
        assert_eq!(p.title, "Song");
        assert_eq!(p.artist, Some("Artist".to_string()));
        assert_eq!(p.track, None);
    }

    #[test]
    fn parse_stem_vinyl_side_letter_then_digit() {
        let p = parse_stem("A1 Foo");
        assert_eq!(p.disc, Some(1));
        assert_eq!(p.track, Some(1));
        assert_eq!(p.title, "Foo");
        assert_eq!(p.artist, None);
    }

    #[test]
    fn parse_stem_vinyl_side_letter_then_digit_with_dash() {
        let p = parse_stem("B2 - Bar");
        assert_eq!(p.disc, Some(2));
        assert_eq!(p.track, Some(2));
        assert_eq!(p.title, "Bar");
    }

    #[test]
    fn parse_stem_vinyl_side_digit_then_letter() {
        let p = parse_stem("1A Baz");
        assert_eq!(p.disc, Some(1));
        assert_eq!(p.track, Some(1));
        assert_eq!(p.title, "Baz");
    }

    #[test]
    fn parse_stem_bare_title_fallback() {
        let p = parse_stem("Just A Title");
        assert_eq!(p.title, "Just A Title");
        assert_eq!(p.artist, None);
        assert_eq!(p.track, None);
        assert_eq!(p.disc, None);
    }

    #[test]
    fn parse_stem_does_not_split_on_bare_dot_or_dash() {
        // "Dr. Dre - Still D.R.E." must split only on " - ", never at the
        // first bare '.' - the artist and title both contain dots.
        let p = parse_stem("Dr. Dre - Still D.R.E.");
        assert_eq!(p.artist, Some("Dr. Dre".to_string()));
        assert_eq!(p.title, "Still D.R.E.".to_string());
        assert_eq!(p.track, None);
    }

    #[test]
    fn parse_stem_leading_number_is_not_a_track_when_part_of_an_artist_name() {
        // "2 Unlimited" is an artist name, not a track number 2.
        let p = parse_stem("2 Unlimited - Get Ready");
        assert_eq!(p.track, None);
        assert_eq!(p.artist, Some("2 Unlimited".to_string()));
        assert_eq!(p.title, "Get Ready".to_string());
    }

    #[test]
    fn parse_stem_leading_number_alone_is_not_a_track() {
        // "50 Cent" alone (no separator before more text) stays a bare title,
        // not track 50 with an empty title.
        let p = parse_stem("50 Cent");
        assert_eq!(p.track, None);
        assert_eq!(p.title, "50 Cent");
        assert_eq!(p.artist, None);
    }

    #[test]
    fn parse_stem_leaves_feat_in_the_title() {
        // Featured-artist extraction is a later task; `feat.` stays in the title.
        let p = parse_stem("07 - Song feat. Someone");
        assert_eq!(p.track, Some(7));
        assert_eq!(p.title, "Song feat. Someone");
        assert_eq!(p.artist, None);
    }

    #[test]
    fn parse_stem_decodes_url_escapes_and_entities() {
        let p = parse_stem("01 - Rock%20%26%20Roll");
        assert_eq!(p.track, Some(1));
        assert_eq!(p.title, "Rock & Roll");
    }

    #[test]
    fn parse_stem_decodes_html_entities() {
        let p = parse_stem("Rock &amp; Roll by AC&apos;s Band");
        assert_eq!(p.title, "Rock & Roll");
        assert_eq!(p.artist, Some("AC's Band".to_string()));
    }

    #[test]
    fn parse_stem_strips_dedupe_suffix_and_site_tags() {
        let p = parse_stem("01 - My Song (1) [320kbps]");
        assert_eq!(p.track, Some(1));
        assert_eq!(p.title, "My Song");
    }

    #[test]
    fn parse_stem_strips_www_site_tag() {
        let p = parse_stem("My Song (www.example.com)");
        assert_eq!(p.title, "My Song");
    }

    #[test]
    fn parse_stem_collapses_whitespace_and_trims() {
        let p = parse_stem("01   -   My    Song  ");
        assert_eq!(p.track, Some(1));
        assert_eq!(p.title, "My Song");
    }

    // -- infer_from_path -----------------------------------------------------

    #[test]
    fn infer_from_path_artist_album_parens_year() {
        let p = Path::new("Artist/Album (2018)/09 - Momentum.flac");
        let inf = infer_from_path(p);
        assert_eq!(inf.album, Some("Album".to_string()));
        assert_eq!(inf.album_artist, Some("Artist".to_string()));
        assert_eq!(inf.artist, Some("Artist".to_string()));
        assert_eq!(inf.year, Some(2018));
        assert_eq!(inf.track, Some(9));
        assert_eq!(inf.disc, None);
        assert_eq!(inf.title, Some("Momentum".to_string()));
        assert!(inf.provenance.contains(FieldMask::ALBUM));
        assert!(inf.provenance.contains(FieldMask::ALBUM_ARTIST));
        assert!(inf.provenance.contains(FieldMask::ARTIST));
        assert!(inf.provenance.contains(FieldMask::YEAR));
        assert!(inf.provenance.contains(FieldMask::TRACK));
        assert!(inf.provenance.contains(FieldMask::TITLE));
        assert!(!inf.provenance.contains(FieldMask::DISC));
        // A parenthesized year on the album folder is an unambiguous
        // structural signal: High confidence.
        assert_eq!(inf.confidence.get(FieldMask::YEAR), Confidence::High);
        assert_eq!(inf.confidence.get(FieldMask::ALBUM), Confidence::High);
    }

    #[test]
    fn infer_from_path_leading_year_folder() {
        let p = Path::new("Katatonia/1996 - Brave Murder Day/01 - Day.flac");
        let inf = infer_from_path(p);
        assert_eq!(inf.album, Some("Brave Murder Day".to_string()));
        assert_eq!(inf.year, Some(1996));
        assert_eq!(inf.album_artist, Some("Katatonia".to_string()));
        assert_eq!(inf.artist, Some("Katatonia".to_string()));
        assert_eq!(inf.track, Some(1));
        assert_eq!(inf.title, Some("Day".to_string()));
    }

    #[test]
    fn infer_from_path_various_artists_compilation() {
        let p = Path::new(
            "Various Artists/Awesome Mix (2014)/01 - Blue Swede - Hooked on a Feeling.mp3",
        );
        let inf = infer_from_path(p);
        assert_eq!(inf.album_artist, Some("Various Artists".to_string()));
        assert_eq!(inf.artist, Some("Blue Swede".to_string()));
        assert_eq!(inf.title, Some("Hooked on a Feeling".to_string()));
        assert_eq!(inf.album, Some("Awesome Mix".to_string()));
        assert_eq!(inf.year, Some(2014));
        assert_eq!(inf.track, Some(1));
    }

    #[test]
    fn infer_from_path_disc_folder_is_climbed_past() {
        let p = Path::new("Pink Floyd/The Wall/Disc 2/01 - Hey You.flac");
        let inf = infer_from_path(p);
        assert_eq!(inf.disc, Some(2));
        assert_eq!(inf.album, Some("The Wall".to_string()));
        assert_eq!(inf.album_artist, Some("Pink Floyd".to_string()));
        assert_eq!(inf.artist, Some("Pink Floyd".to_string()));
        assert_eq!(inf.track, Some(1));
        assert_eq!(inf.title, Some("Hey You".to_string()));
        assert!(inf.provenance.contains(FieldMask::DISC));
    }

    #[test]
    fn infer_from_path_bare_file_at_root() {
        let p = Path::new("Song.flac");
        let inf = infer_from_path(p);
        assert_eq!(inf.title, Some("Song".to_string()));
        assert_eq!(inf.artist, None);
        assert_eq!(inf.album, None);
        assert_eq!(inf.album_artist, None);
        assert_eq!(inf.year, None);
        assert_eq!(inf.track, None);
        assert_eq!(inf.disc, None);
        assert!(inf.provenance.contains(FieldMask::TITLE));
        assert_eq!(inf.provenance.bits(), FieldMask::TITLE);
        // A bare stem used whole as a title, with no corroborating
        // structure at all, is the last-resort fallback: Low confidence.
        assert_eq!(inf.confidence.get(FieldMask::TITLE), Confidence::Low);
    }

    #[test]
    fn infer_from_path_bracketed_year_and_junk_suffix_stripped() {
        let p = Path::new("Artist/Album [2005] [FLAC]/01 - Track.flac");
        let inf = infer_from_path(p);
        assert_eq!(inf.album, Some("Album".to_string()));
        assert_eq!(inf.year, Some(2005));
    }

    #[test]
    fn infer_from_path_va_marker_variants() {
        for marker in ["VA", "various", "Compilations", "Soundtracks"] {
            let rel = format!("{marker}/Mix (2020)/01 - Someone - Track.flac");
            let inf = infer_from_path(Path::new(&rel));
            assert_eq!(
                inf.album_artist,
                Some("Various Artists".to_string()),
                "marker {marker:?} should trigger compilation mode"
            );
            assert_eq!(inf.artist, Some("Someone".to_string()));
        }
    }

    #[test]
    fn infer_from_path_album_folder_only_no_artist_folder() {
        // No grandparent folder to serve as artist/album-artist.
        let p = Path::new("Album Title/03 - Song.flac");
        let inf = infer_from_path(p);
        assert_eq!(inf.album, Some("Album Title".to_string()));
        assert_eq!(inf.album_artist, None);
        assert_eq!(inf.artist, None);
        assert_eq!(inf.track, Some(3));
        assert_eq!(inf.title, Some("Song".to_string()));
        // A folder name used directly as the album with no year and no
        // artist-level folder to corroborate it: Low confidence.
        assert_eq!(inf.confidence.get(FieldMask::ALBUM), Confidence::Low);
    }

    #[test]
    fn infer_from_path_placeholder_album_folder_left_none() {
        let p = Path::new("Artist/Unknown Album/01 - Track.flac");
        let inf = infer_from_path(p);
        assert_eq!(inf.album, None);
        assert!(!inf.provenance.contains(FieldMask::ALBUM));
    }

    // -- refine_folder -------------------------------------------------------

    /// Builds one folder's parallel `(stems, inferred)` slices the way the
    /// scanner's grouping pass (a later task) will: each path is run through
    /// [`infer_from_path`], and the file stem is captured alongside.
    fn build_folder(paths: &[&str]) -> (Vec<String>, Vec<Inferred>) {
        let mut stems = Vec::new();
        let mut inferred = Vec::new();
        for p in paths {
            let path = Path::new(p);
            let (_, stem) = path_components(path);
            stems.push(stem);
            inferred.push(infer_from_path(path));
        }
        (stems, inferred)
    }

    #[test]
    fn refine_folder_track_uniformity_overrides_the_49_cutoff() {
        let (stems, mut inf) = build_folder(&["50 Reasons.flac", "51 Ways.flac", "52 Things.flac"]);
        // Individually, each is title-only: a bare-space leading number above
        // 49 is not trusted as a track (it could be "50 Cent").
        assert_eq!(inf[0].track, None);
        assert_eq!(inf[1].track, None);
        assert_eq!(inf[2].track, None);

        refine_folder(&stems, &mut inf);

        assert_eq!(inf[0].track, Some(50));
        assert_eq!(inf[1].track, Some(51));
        assert_eq!(inf[2].track, Some(52));
        for i in &inf {
            assert!(i.provenance.contains(FieldMask::TRACK));
            assert_eq!(i.confidence.get(FieldMask::TRACK), Confidence::High);
        }
        // The leading number was pulled back out of the title.
        assert_eq!(inf[0].title, Some("Reasons".to_string()));
        assert_eq!(inf[2].title, Some("Things".to_string()));
    }

    #[test]
    fn refine_folder_detects_tag_free_various_artists_compilation() {
        let (stems, mut inf) = build_folder(&[
            "01 - Artist A - Song One.mp3",
            "02 - Artist B - Song Two.mp3",
        ]);
        assert_eq!(inf[0].album_artist, None);
        assert_eq!(inf[1].album_artist, None);

        refine_folder(&stems, &mut inf);

        assert_eq!(inf[0].album_artist, Some("Various Artists".to_string()));
        assert_eq!(inf[1].album_artist, Some("Various Artists".to_string()));
        assert!(inf[0].provenance.contains(FieldMask::ALBUM_ARTIST));
        assert!(inf[1].provenance.contains(FieldMask::ALBUM_ARTIST));
        // Each file keeps its own performer.
        assert_eq!(inf[0].artist, Some("Artist A".to_string()));
        assert_eq!(inf[1].artist, Some("Artist B".to_string()));
    }

    #[test]
    fn refine_folder_album_agreement_raises_confidence() {
        let (stems, mut inf) = build_folder(&[
            "Queen/Greatest Hits/01 - Bohemian Rhapsody.flac",
            "Queen/Greatest Hits/02 - We Will Rock You.flac",
        ]);
        refine_folder(&stems, &mut inf);
        for i in &inf {
            assert_eq!(i.album, Some("Greatest Hits".to_string()));
            assert_eq!(i.confidence.get(FieldMask::ALBUM), Confidence::High);
        }
    }

    #[test]
    fn refine_folder_album_disagreement_lowers_confidence() {
        let (stems, mut inf) = build_folder(&[
            "Artist/Album One/01 - Song A.flac",
            "Artist/Album Two/02 - Song B.flac",
        ]);
        refine_folder(&stems, &mut inf);
        for i in &inf {
            assert!(i.album.is_some());
            assert_eq!(i.confidence.get(FieldMask::ALBUM), Confidence::Low);
        }
    }

    #[test]
    fn refine_folder_classical_de_rates_artist_and_album_keeps_title_and_track() {
        let (stems, mut inf) = build_folder(&[
            "Beethoven/Symphony No. 5/I. Allegro con brio.flac",
            "Beethoven/Symphony No. 5/II. Andante con moto.flac",
            "Beethoven/Symphony No. 5/III. Scherzo.flac",
        ]);
        refine_folder(&stems, &mut inf);
        for i in &inf {
            assert_eq!(i.confidence.get(FieldMask::ARTIST), Confidence::Low);
            assert_eq!(i.confidence.get(FieldMask::ALBUM_ARTIST), Confidence::Low);
            assert_eq!(i.confidence.get(FieldMask::ALBUM), Confidence::Low);
        }
        // Title kept verbatim and no track fabricated from the roman numeral.
        assert_eq!(inf[0].title, Some("I. Allegro con brio".to_string()));
        assert_eq!(inf[0].track, None);
        assert!(inf[0].provenance.contains(FieldMask::TITLE));
    }

    #[test]
    fn refine_folder_leaves_a_normal_single_artist_album_alone() {
        let (stems, mut inf) = build_folder(&[
            "The Band/Some Album/01 - Song A.flac",
            "The Band/Some Album/02 - Song B.flac",
            "The Band/Some Album/03 - Song C.flac",
        ]);
        refine_folder(&stems, &mut inf);
        for i in &inf {
            assert_eq!(i.album_artist, Some("The Band".to_string()));
            assert_eq!(i.artist, Some("The Band".to_string()));
        }
        // Single-artist album with agreeing album name: album confidence still
        // rises to High, it is just not a compilation.
        assert_eq!(inf[0].confidence.get(FieldMask::ALBUM), Confidence::High);
    }

    /// A see-for-yourself simulation: run the pure path-inference over a battery
    /// of real-world layouts and print the resolved fields, so a human can spot a
    /// case that resolves wrong. Not an assertion harness; run with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore = "simulation dump; run with --ignored --nocapture"]
    fn simulate_path_inference_across_layouts() {
        let cases: &[(&str, &str)] = &[
            ("Artist One/Album One/01 - Track One.flac", "standard"),
            ("Artist One/Album One/1 - Track One.flac", "no-pad track"),
            (
                "Artist One/Album One/01-Track One.flac",
                "no-space (Edda filename)",
            ),
            ("Artist One/Album One/Track One.flac", "no track number"),
            (
                "Artist One/Album One/03.flac",
                "bare number title (placeholder)",
            ),
            ("Artist One/23/01 - Track One.flac", "numeric album (kept)"),
            (
                "Artist One/07/01 - Track One.flac",
                "zero-padded album (placeholder)",
            ),
            (
                "Artist One/2019 - Album Two/01 - Track.flac",
                "leading-year album",
            ),
            (
                "Artist One/Album Three (2020)/01 - Track.flac",
                "(year) suffix",
            ),
            (
                "Artist One/Album Four [2021]/01 - Track.flac",
                "[year] suffix",
            ),
            (
                "Various Artists/Comp One (2019)/01 - Artist Two - Track.flac",
                "VA compilation",
            ),
            ("VA/Comp Two/01 - Artist Three - Track.flac", "VA marker"),
            (
                "Artist One/Album Five/CD1/01 - Track.flac",
                "multi-disc CD1",
            ),
            (
                "Artist One/Album Five/Disc 2/01 - Track.flac",
                "multi-disc Disc 2",
            ),
            (
                "Artist One/Album Six - Disc 1/01 - Track.flac",
                "disc in folder name (Edda sibling)",
            ),
            ("Artist One/Album Seven/1-01 Track.flac", "disc-track 1-01"),
            ("Artist One/Album Eight/A1 Track.flac", "vinyl side A1"),
            ("Artist One/Album Eight/B2 - Track.flac", "vinyl side B2"),
            ("Album Nine/01 - Track.flac", "album-only, no artist folder"),
            ("Artist Four - Track Ten.flac", "flat single (no folders)"),
            ("Track Eleven.flac", "bare file at root"),
            (
                "Genre/Artist Five/Album Ten/01 - Track.flac",
                "extra top folder (genre)",
            ),
            (
                "Artist One/Album One/01 - Track [320kbps].flac",
                "bitrate junk suffix",
            ),
            (
                "Artist One/Album One/01 - Track (www.site.com).flac",
                "site junk suffix",
            ),
            (
                "Artist Six/Dr. Dre Album/01 - Track.flac",
                "dot-guard (Dr.)",
            ),
        ];
        let mut report = String::from("== path-inference simulation ==\n");
        for (path, note) in cases {
            let inf = infer_from_path(Path::new(path));
            let f = |o: &Option<String>| o.clone().unwrap_or_else(|| "-".into());
            let n = |o: Option<i64>| o.map_or("-".to_string(), |v| v.to_string());
            report.push_str(&format!(
                "[{note}]\n  {path}\n  -> artist={} | album={} | albumartist={} | title={} | trk={} disc={} yr={}\n",
                f(&inf.artist),
                f(&inf.album),
                f(&inf.album_artist),
                f(&inf.title),
                n(inf.track.map(i64::from)),
                n(inf.disc.map(i64::from)),
                n(inf.year.map(i64::from)),
            ));
        }
        print!("{report}");
        if let Ok(out) = std::env::var("SOUL_SIM_OUT") {
            std::fs::write(out, &report).unwrap();
        }
    }
}
