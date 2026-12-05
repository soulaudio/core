//! Layered per-artist "entity key": a stable identity for one credited artist that
//! merges name variants (punctuation, diacritics, a leading "The", and, via an
//! embedded MusicBrainz id, even cross-script romaji/kanji) so the same person is one
//! entity across the library instead of one card per spelling.
//!
//! The key is NAMESPACED by the rule that produced it, so two files that disagree on
//! how strong a signal they carry do not silently merge, and a later rescan that
//! upgrades a file to a stronger signal (an MBID) is a tracked migration, not a split.
//!
//! Precedence (first rule that yields a value):
//! 1. `mbid:<uuid>` — an embedded MusicBrainz **artist** MBID (the gold standard;
//!    the only tier that can merge different spellings like "C418" / "Daniel Rosenfeld").
//! 2. `name:<norm>` — the normalized display name (merges punctuation / diacritic /
//!    "The"-prefix variants of the SAME spelling).
//! 3. `raw:<trim>` — the raw name, last resort (normalization produced nothing, e.g.
//!    a name that is entirely punctuation).
//!
//! A sort-name tier (`sort:`) is intentionally deferred: per-credit sort names are not
//! captured yet, and the name tier already covers the "The"-prefix case via its
//! article strip. See the design spec (Sub-project 3) for the eventual full ladder.
//!
//! This derives identity; it never rewrites the user's tags.

use crate::genre_norm::matching_key;

/// Leading articles stripped from a normalized name key (lowercase, since
/// [`matching_key`] already lowercases). Deliberately only the dominant English
/// "the ": a broader list risks merging distinct artists ("La Roux" vs "Roux",
/// "A Perfect Circle" vs "Perfect Circle").
const LEADING_ARTICLES: &[&str] = &["the "];

/// Normalize an artist name into a comparable key fragment, or `None` when nothing
/// usable remains. Reuses the genre matcher's fold (lowercase, Latin-diacritic fold,
/// punctuation strip, whitespace collapse, `&`->`and`) then strips a leading article.
fn normalize(name: &str) -> Option<String> {
    let base = matching_key(name)?;
    for a in LEADING_ARTICLES {
        if let Some(rest) = base.strip_prefix(a).map(str::trim)
            && !rest.is_empty()
        {
            return Some(rest.to_owned());
        }
    }
    Some(base)
}

/// Whether `s` is a syntactically valid MusicBrainz MBID: a canonical 8-4-4-4-12
/// hex UUID (either case). Guards against junk / placeholder values in the tag so a
/// garbage "MBID" never forms a bogus merge bucket.
pub(crate) fn is_mbid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    b.iter().enumerate().all(|(i, &c)| match i {
        8 | 13 | 18 | 23 => c == b'-',
        _ => c.is_ascii_hexdigit(),
    })
}

/// The layered entity key for one credited artist (see module docs). `mbid` is the
/// raw artist MBID tag for this credit (ignored unless syntactically valid).
#[must_use]
pub fn entity_key(name: &str, mbid: Option<&str>) -> String {
    if let Some(m) = mbid.map(str::trim).filter(|m| is_mbid(m)) {
        let mut out = String::with_capacity(5 + 36);
        out.push_str("mbid:");
        out.extend(m.chars().map(|c| c.to_ascii_lowercase()));
        return out;
    }
    if let Some(n) = normalize(name) {
        return format!("name:{n}");
    }
    format!("raw:{}", name.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_valid_mbid_wins_and_lowercases() {
        let k = entity_key("C418", Some("D3D3D3D3-1111-2222-3333-444444444444"));
        assert_eq!(k, "mbid:d3d3d3d3-1111-2222-3333-444444444444");
    }

    #[test]
    fn the_same_mbid_merges_different_spellings() {
        let m = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        assert_eq!(
            entity_key("C418", Some(m)),
            entity_key("Daniel Rosenfeld", Some(m)),
            "one MBID, one entity, regardless of spelling"
        );
    }

    #[test]
    fn junk_mbid_falls_through_to_the_name() {
        for junk in ["", "   ", "not-a-uuid", "0", "12345"] {
            assert_eq!(entity_key("Radiohead", Some(junk)), "name:radiohead");
        }
    }

    #[test]
    fn name_tier_folds_case_punctuation_and_the_prefix() {
        // Case + a leading "The".
        assert_eq!(entity_key("The Beatles", None), "name:beatles");
        assert_eq!(entity_key("beatles", None), "name:beatles");
        // Diacritics fold (via matching_key).
        assert_eq!(entity_key("Beyoncé", None), entity_key("Beyonce", None));
        // Punctuation strip.
        assert_eq!(
            entity_key("Daniel \"C418\" Rosenfeld", None),
            "name:daniel c418 rosenfeld"
        );
    }

    #[test]
    fn different_spellings_without_an_mbid_do_not_merge() {
        // The name tier cannot merge genuinely different strings; only an MBID can.
        assert_ne!(
            entity_key("C418", None),
            entity_key("Daniel Rosenfeld", None)
        );
    }

    #[test]
    fn a_name_that_normalizes_to_nothing_falls_back_to_raw() {
        // All punctuation -> matching_key yields nothing -> raw tier on the trimmed input.
        let k = entity_key("  ...  ", None);
        assert_eq!(k, "raw:...");
    }

    #[test]
    fn is_mbid_accepts_canonical_uuids_only() {
        assert!(is_mbid("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(is_mbid("AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"));
        assert!(!is_mbid("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeee")); // too short
        assert!(!is_mbid("aaaaaaaaXbbbbXccccXddddXeeeeeeeeeeee")); // wrong separators
        assert!(!is_mbid("gggggggg-bbbb-cccc-dddd-eeeeeeeeeeee")); // non-hex
    }

    #[test]
    fn normalize_collapses_to_a_comparable_key() {
        assert_eq!(
            normalize("Simon & Garfunkel"),
            Some("simon and garfunkel".to_string())
        );
    }
}
