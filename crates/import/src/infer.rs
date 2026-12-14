//! Metadata inference scaffold: a placeholder dictionary and the bitmask
//! types later tasks use to record which fields of a track were inferred
//! (vs. read verbatim from tags) and how confident the inference is.
//!
//! This module is scaffold only - nothing here is wired into the scanner
//! yet. [`is_placeholder`] recognizes junk/placeholder values (ripper
//! defaults, MusicBrainz bracketed stand-ins, bare track numbers) so a later
//! task can decide a tagged value is not worth keeping. [`path_components`]
//! mirrors the crate's `file_stem` helper, splitting a relative path into its
//! parent folder names (leaf-first) and file stem for a later task's
//! folder/filename-based inference.
//!
//! Scaffolded ahead of its consumer: nothing in this crate calls into this
//! module yet (a later task wires it into the scanner). Until then each
//! `pub(crate)` item is reachable only from `#[cfg(test)]`, so each carries
//! its own `#[allow(dead_code)]` rather than a module-wide allow, consistent
//! with `media/src/pool.rs` (and `mem.rs`/`disk.rs`/`generated.rs`/`thumbhash.rs`
//! in the same crate).

use std::path::Path;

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
/// This is scaffold only: later tasks populate the fields; A1 just defines
/// the shape.
#[derive(Clone, Debug, Default, PartialEq)]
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

    // A bare track number used as a title/album, e.g. "07".
    if lower.chars().all(|c| c.is_ascii_digit()) {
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
        assert!(is_placeholder("07"));
    }

    #[test]
    fn is_placeholder_does_not_flag_real_values() {
        assert!(!is_placeholder("Unknown Mortal Orchestra"));
        assert!(!is_placeholder("Untitled 8"));
        assert!(!is_placeholder("My Real Title"));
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
}
