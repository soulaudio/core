//! Parse an artist tag into an ordered artist-credit list: `(name, join phrase,
//! role)` per credited artist. Navigation uses the names (interned as entities);
//! the display credit reassembles from `name + join_phrase`.
//!
//! Two sources, in precedence order:
//! 1. An explicit multi-value list (the plural `ARTISTS`/`ALBUMARTISTS` tag, or a
//!    repeated/`NUL`-split singular tag) with more than one entry -> those are the
//!    entities, all `Main` (an equal collaboration), joined with `", "`.
//! 2. Otherwise the single string is split on featured-artist markers
//!    (` feat. ` / ` ft. ` / ` featuring `) and `;` only. It is NEVER split on
//!    `&`, `/`, or `,`, so "AC/DC", "Simon & Garfunkel", "Earth, Wind & Fire" and
//!    "Drum & Bass"-style names survive intact. Everything before the first feat
//!    marker is `Main`; everything after is `Featured`.
//!
//! This parses; it never rewrites the user's tags.

use soul_audio_catalog::ArtistRole;

/// One parsed credit from an artist tag.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RawCredit {
    /// The artist name as credited here.
    pub name: String,
    /// Text that follows this name when reassembling the display credit
    /// (`" feat. "`, `"; "`, `", "`, or `""` for the last).
    pub join_phrase: String,
    /// [`ArtistRole`] as `u8`.
    pub role: u8,
    /// The raw MusicBrainz **artist** MBID tagged for this credit, or empty. The
    /// parser leaves it empty (it has only names); the scan's `extract_raw` fills it by
    /// pairing the `MUSICBRAINZ_ARTISTID` list positionally with the credited names.
    /// The baker folds it into the artist entity key (see [`crate::entity`]), so a
    /// change to the *key logic* is a rebake, not a re-extract.
    #[cfg_attr(feature = "serde", serde(default))]
    pub mbid: String,
}

/// Whitespace-delimited, case-insensitive featured-artist markers. Checked as
/// whole words, so "Daft Punk" (contains "ft") and a band literally named "Feat"
/// are not mis-split.
const FEAT_MARKERS: &[&str] = &["featuring", "feat.", "feat", "ft.", "ft"];

/// Names that must never be split despite containing a separator. Splitting is
/// already conservative (only feat markers + `;`), so this guards the rare name
/// that contains a `;` (e.g. "Kairon; IRSE!"). Case-insensitive, exact match.
const SPLIT_EXCEPTIONS: &[&str] = &["Kairon; IRSE!"];

/// Build the ordered credit list from a raw tag: the single display value
/// (`single`) plus any explicit multi-value list (`multi`). Returns empty for a
/// blank/absent tag.
#[must_use]
pub fn credits_from(single: Option<&str>, multi: &[String]) -> Vec<RawCredit> {
    let clean: Vec<&str> = multi
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if clean.len() > 1 {
        return equal_mains(&clean);
    }
    let s = clean
        .first()
        .copied()
        .or_else(|| single.map(str::trim))
        .unwrap_or("")
        .trim();
    if s.is_empty() {
        return Vec::new();
    }
    split_credits(s)
}

fn one_main(name: &str) -> RawCredit {
    RawCredit {
        name: name.to_owned(),
        join_phrase: String::new(),
        role: ArtistRole::Main as u8,
        mbid: String::new(),
    }
}

/// Several explicit entities, all `Main` (an equal collaboration), `", "`-joined.
fn equal_mains(names: &[&str]) -> Vec<RawCredit> {
    let n = names.len();
    names
        .iter()
        .enumerate()
        .map(|(i, name)| RawCredit {
            name: (*name).to_owned(),
            join_phrase: if i + 1 < n {
                ", ".to_owned()
            } else {
                String::new()
            },
            role: ArtistRole::Main as u8,
            mbid: String::new(),
        })
        .collect()
}

/// Build credits for a flat list of role `names` (the COMPOSER / PRODUCER / REMIXER tag
/// values), all sharing `role`. Each raw value is split on `;` (the multi-value
/// separator), trimmed, and de-duplicated by name; join phrases are `", "` between and
/// `""` on the last so the display reassembles as a list. feat. markers are NOT parsed
/// (these are single-role credit lists, not the artist line). Returns empty for no names.
#[must_use]
pub fn role_credits(names: &[String], role: ArtistRole) -> Vec<RawCredit> {
    let mut out: Vec<RawCredit> = Vec::new();
    for raw in names {
        for name in split_semi(raw) {
            if !out.iter().any(|c| c.name == name) {
                out.push(RawCredit {
                    name: name.to_owned(),
                    join_phrase: String::new(),
                    role: role as u8,
                    mbid: String::new(),
                });
            }
        }
    }
    let n = out.len();
    for (i, c) in out.iter_mut().enumerate() {
        if i + 1 < n {
            c.join_phrase = ", ".to_owned();
        }
    }
    out
}

/// Split one credit string on the first feat marker (into primary vs featured),
/// and on `;` within each side.
fn split_credits(s: &str) -> Vec<RawCredit> {
    if SPLIT_EXCEPTIONS.iter().any(|e| e.eq_ignore_ascii_case(s)) {
        return vec![one_main(s)];
    }
    let (primary_part, featured_part) = match find_feat(s) {
        Some((a, b)) => (&s[..a], Some(&s[b..])),
        None => (s, None),
    };
    let primaries = split_semi(primary_part);
    let featureds = featured_part.map(split_semi).unwrap_or_default();
    let np = primaries.len();
    let total = np + featureds.len();
    if total == 0 {
        return vec![one_main(s)];
    }
    let mut out = Vec::with_capacity(total);
    for (idx, name) in primaries.iter().chain(featureds.iter()).enumerate() {
        let role = if idx < np {
            ArtistRole::Main
        } else {
            ArtistRole::Featured
        };
        let join = if idx + 1 == total {
            ""
        } else if idx + 1 == np && !featureds.is_empty() {
            " feat. "
        } else {
            "; "
        };
        out.push(RawCredit {
            name: (*name).to_owned(),
            join_phrase: join.to_owned(),
            role: role as u8,
            mbid: String::new(),
        });
    }
    out
}

/// Split on `;`, trim, drop empties.
fn split_semi(s: &str) -> Vec<&str> {
    s.split(';')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect()
}

/// Byte range of the first whole-word feat-marker separator (leading whitespace
/// through trailing whitespace), or `None`. Scans the original string (no
/// lowercasing-then-indexing, so non-ASCII names are safe).
fn find_feat(s: &str) -> Option<(usize, usize)> {
    let mut word_start: Option<usize> = None;
    for (off, ch) in s.char_indices() {
        if ch.is_whitespace() {
            if let Some(ws) = word_start.take() {
                let word = &s[ws..off];
                if FEAT_MARKERS.iter().any(|m| word.eq_ignore_ascii_case(m)) {
                    let start = s[..ws].trim_end_matches(char::is_whitespace).len();
                    let trail =
                        s[off..].len() - s[off..].trim_start_matches(char::is_whitespace).len();
                    let end = off + trail;
                    // `start < ws` means real whitespace preceded the marker (it is
                    // a separator, not a leading word) and there is a primary part.
                    if start < ws {
                        return Some((start, end));
                    }
                }
            }
        } else if word_start.is_none() {
            word_start = Some(off);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(cs: &[RawCredit]) -> Vec<&str> {
        cs.iter().map(|c| c.name.as_str()).collect()
    }
    fn roles(cs: &[RawCredit]) -> Vec<u8> {
        cs.iter().map(|c| c.role).collect()
    }
    const MAIN: u8 = ArtistRole::Main as u8;
    const FEAT: u8 = ArtistRole::Featured as u8;

    fn c(single: &str) -> Vec<RawCredit> {
        credits_from(Some(single), &[])
    }

    #[test]
    fn role_credits_build_a_list_with_the_given_role() {
        let c = role_credits(
            &["Hans Zimmer".to_string(), "Lorne Balfe".to_string()],
            ArtistRole::Composer,
        );
        assert_eq!(roles(&c), [ArtistRole::Composer as u8; 2]);
        assert_eq!(c[0].name, "Hans Zimmer");
        assert_eq!(c[0].join_phrase, ", ");
        assert_eq!(c[1].join_phrase, "");
        // Splits a ";"-packed value and de-dupes by name; carries the role.
        let d = role_credits(&["A; B; A".to_string()], ArtistRole::Producer);
        assert_eq!(
            d.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["A", "B"]
        );
        assert!(d.iter().all(|c| c.role == ArtistRole::Producer as u8));
        assert!(role_credits(&[], ArtistRole::Remixer).is_empty());
    }

    #[test]
    fn single_artist_is_one_main() {
        let cs = c("Radiohead");
        assert_eq!(names(&cs), ["Radiohead"]);
        assert_eq!(roles(&cs), [MAIN]);
        assert_eq!(cs[0].join_phrase, "");
    }

    #[test]
    fn feat_splits_into_main_and_featured() {
        for input in [
            "A feat. B",
            "A ft. B",
            "A featuring B",
            "A FEAT. B",
            "A ft B",
        ] {
            let cs = c(input);
            assert_eq!(names(&cs), ["A", "B"], "input {input:?}");
            assert_eq!(roles(&cs), [MAIN, FEAT], "input {input:?}");
            assert_eq!(cs[0].join_phrase, " feat. ");
            assert_eq!(cs[1].join_phrase, "");
        }
    }

    #[test]
    fn semicolon_splits_co_primaries() {
        let cs = c("A; B");
        assert_eq!(names(&cs), ["A", "B"]);
        assert_eq!(roles(&cs), [MAIN, MAIN]);
        assert_eq!(cs[0].join_phrase, "; ");
    }

    #[test]
    fn never_splits_ampersand_slash_comma() {
        for input in [
            "Simon & Garfunkel",
            "AC/DC",
            "Earth, Wind & Fire",
            "Drum & Bass",
        ] {
            let cs = c(input);
            assert_eq!(names(&cs), [input], "must not split {input:?}");
            assert_eq!(roles(&cs), [MAIN]);
        }
    }

    #[test]
    fn feat_then_semicolon_featured_group() {
        // "A feat. B; C" -> A main, then B and C both featured.
        let cs = c("A feat. B; C");
        assert_eq!(names(&cs), ["A", "B", "C"]);
        assert_eq!(roles(&cs), [MAIN, FEAT, FEAT]);
    }

    #[test]
    fn featured_keeps_ampersand_group() {
        // The featured side is NOT split on `&`.
        let cs = c("A feat. B & C");
        assert_eq!(names(&cs), ["A", "B & C"]);
        assert_eq!(roles(&cs), [MAIN, FEAT]);
    }

    #[test]
    fn explicit_multi_value_is_equal_mains() {
        let cs = credits_from(Some("A & B"), &["A".into(), "B".into()]);
        assert_eq!(names(&cs), ["A", "B"]);
        assert_eq!(roles(&cs), [MAIN, MAIN]);
        assert_eq!(cs[0].join_phrase, ", ");
    }

    #[test]
    fn multi_value_preferred_over_the_display_string() {
        // Picard: ARTIST="A feat. B" (display) + ARTISTS=[A, B] -> use the entities.
        let cs = credits_from(Some("A feat. B"), &["A".into(), "B".into()]);
        assert_eq!(names(&cs), ["A", "B"]);
    }

    #[test]
    fn blank_is_empty() {
        assert!(credits_from(Some("   "), &[]).is_empty());
        assert!(credits_from(None, &[]).is_empty());
        assert!(credits_from(None, &["  ".into()]).is_empty());
    }

    #[test]
    fn split_exception_is_not_split() {
        let cs = c("Kairon; IRSE!");
        assert_eq!(names(&cs), ["Kairon; IRSE!"]);
    }

    #[test]
    fn leading_or_trailing_feat_word_is_not_a_separator() {
        // A name that merely starts with a marker word, or a trailing marker.
        assert_eq!(names(&c("Feat Mode")), ["Feat Mode"]);
        assert_eq!(names(&c("A feat.")), ["A feat."]);
    }

    #[test]
    fn reassembles_the_display_credit() {
        let cs = c("A feat. B");
        let joined: String = cs
            .iter()
            .map(|x| format!("{}{}", x.name, x.join_phrase))
            .collect();
        assert_eq!(joined, "A feat. B");
    }
}
