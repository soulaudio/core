//! Genre canonicalization for the scan/index pipeline.
//!
//! Collapses genre spelling, punctuation, and case variants to a single
//! canonical genre entity with a clean display name, so a library tagged
//! "Hip-Hop", "Hip Hop", and "hiphop" surfaces one genre, not three.
//!
//! The one structural idea is to separate the **matching key** (drives
//! dedup / identity) from the **display form** (shown to the user). Today the
//! interner keys on the raw string, so "Rock" and "rock" are distinct; this
//! module introduces the split and [`Interner::genre`](crate) is rewired onto
//! it.
//!
//! Rules are deterministic plus a small hand-authored alias table. There is no
//! fuzzy / edit-distance matching: genuinely distinct genres that merely look
//! similar (Electronic vs Electronica, Rap vs Hip-Hop, Metal vs Heavy Metal)
//! stay separate, and a locked-in test asserts they keep different keys.
//!
//! This is display/index normalization only: it never rewrites the user's
//! on-disk `GENRE` tag (the index is rebaked from the files every scan).

use std::collections::HashMap;
use std::sync::OnceLock;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// A resolved genre: `key` drives dedup (identity), `display` is shown in the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenreName {
    pub key: String,
    pub display: String,
}

/// Curated alias table: `(canonical display, &[extra variant keys])`.
///
/// Each entry's identity is `matching_key(display)`; the listed variant keys
/// are the EXTRA matching keys that the [`matching_key`] rules do not already
/// unify (variants that reduce to `matching_key(display)` fold in for free and
/// need not be listed). Entries with an empty variant list exist only to pin a
/// display casing (e.g. abbreviations like EDM).
///
/// Only SAFE merges live here: pure spelling / punctuation / case / common
/// abbreviation variants. Semantically distinct genres are deliberately absent.
static ALIASES: &[(&str, &[&str])] = &[
    ("Hip-Hop", &["hiphop"]),
    ("R&B", &["rnb", "r n b", "rhythm and blues"]),
    ("Drum & Bass", &["dnb", "d n b", "drum n bass", "drumnbass"]),
    ("Rock & Roll", &["rock n roll", "rocknroll"]),
    ("Synth-pop", &["synthpop"]),
    ("Alternative Rock", &["alt rock", "altrock"]),
    ("Progressive Rock", &["prog rock"]),
    ("Post-Rock", &["postrock"]),
    ("Post-Punk", &["postpunk"]),
    ("Pop Punk", &["poppunk"]),
    ("Trip-Hop", &["triphop"]),
    ("Lo-Fi", &["lofi"]),
    ("Nu Metal", &["numetal"]),
    ("Metalcore", &["metal core"]),
    ("Death Metal", &["deathmetal"]),
    ("Black Metal", &["blackmetal"]),
    ("Heavy Metal", &["heavymetal"]),
    ("Hard Rock", &["hardrock"]),
    ("Classic Rock", &["classicrock"]),
    ("Folk Rock", &["folkrock"]),
    ("Indie Rock", &["indierock"]),
    ("Indie Pop", &["indiepop"]),
    ("Math Rock", &["mathrock"]),
    ("Ska Punk", &["skapunk"]),
    ("New Wave", &["newwave"]),
    ("Darkwave", &["dark wave"]),
    ("Shoegaze", &["shoe gaze"]),
    ("J-Pop", &["jpop"]),
    ("K-Pop", &["kpop"]),
    ("Psytrance", &["psy trance"]),
    ("Downtempo", &["down tempo"]),
    ("Drumfunk", &["drum funk"]),
    ("Singer-Songwriter", &["singersongwriter"]),
    ("A Cappella", &["acappella", "a capella", "acapella"]),
    ("Reggaeton", &[]),
    (
        "Soundtrack",
        &["ost", "original soundtrack", "original score"],
    ),
    ("World", &["world music", "worldmusic"]),
    ("EDM", &[]),
    ("IDM", &[]),
    ("EBM", &[]),
];

/// Build the canonical matching key for a single raw genre string.
///
/// Returns `None` for blank / whitespace-only / punctuation-only input (the
/// caller maps that to the "Unknown Genre" bucket). Deterministic and pure.
///
/// Steps, in order: trim; lowercase; fold diacritics (NFD, drop combining
/// marks); drop apostrophes/quotes and periods; map `&` to " and "; map any
/// run of whitespace/`-`/`_` to a single space; collapse spaces and trim.
///
/// `/` and `,` are intentionally left verbatim (so "Funk / Soul" stays one
/// entity); split-sensitive handling of `/` belongs to the multi-value spec.
pub fn matching_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Lowercase, then fold diacritics: NFD-decompose and drop combining marks.
    let lowered = trimmed.to_lowercase();
    let folded = lowered.nfd().filter(|c| !is_combining_mark(*c));

    // Rewrite characters while collapsing whitespace runs in a single pass.
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_space = false;
    let push_space = |out: &mut String, prev_space: &mut bool| {
        if !*prev_space {
            out.push(' ');
            *prev_space = true;
        }
    };
    for c in folded {
        match c {
            '\'' | '\u{2019}' | '`' | '\u{00B4}' | '"' | '.' => {}
            '&' => {
                push_space(&mut out, &mut prev_space);
                out.push_str("and");
                out.push(' ');
                prev_space = true;
            }
            '-' | '_' => push_space(&mut out, &mut prev_space),
            c if c.is_whitespace() => push_space(&mut out, &mut prev_space),
            c => {
                out.push(c);
                prev_space = false;
            }
        }
    }

    let key = out.trim();
    if key.is_empty() {
        None
    } else {
        Some(key.to_owned())
    }
}

/// Resolve a single raw genre string to its `(key, display)`.
///
/// - `key` = `matching_key(canonical_display)` when the raw key is aliased,
///   else `matching_key(raw)`.
/// - `display` = the curated alias display when aliased, else the trimmed
///   original (preserving the user's casing).
///
/// Returns `None` for blank input.
pub fn canonicalize(raw: &str) -> Option<GenreName> {
    let key0 = matching_key(raw)?;
    match alias_map().get(key0.as_str()).copied() {
        Some(display) => {
            // Identity is the canonical display's own key, so every aliased
            // variant folds onto one entity regardless of input spelling.
            let key = matching_key(display).unwrap_or(key0);
            Some(GenreName {
                key,
                display: display.to_owned(),
            })
        }
        None => Some(GenreName {
            key: key0,
            display: raw.trim().to_owned(),
        }),
    }
}

/// Flattened `variant key -> canonical display` lookup, built once from
/// [`ALIASES`]. For each entry we insert both `matching_key(display)` and every
/// listed variant key.
fn alias_map() -> &'static HashMap<String, &'static str> {
    static MAP: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::new();
        for (display, variants) in ALIASES {
            if let Some(k) = matching_key(display) {
                m.insert(k, *display);
            }
            for v in *variants {
                m.insert((*v).to_owned(), *display);
            }
        }
        m
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(s: &str) -> String {
        matching_key(s).unwrap_or_default()
    }

    fn canon(s: &str) -> GenreName {
        canonicalize(s).expect("non-blank")
    }

    #[test]
    fn blank_and_punctuation_only_are_none() {
        assert_eq!(matching_key(""), None);
        assert_eq!(matching_key("   "), None);
        assert_eq!(matching_key("\t \n"), None);
        assert_eq!(matching_key("..."), None);
        assert_eq!(matching_key("'"), None);
        assert_eq!(canonicalize(""), None);
    }

    #[test]
    fn case_and_whitespace_fold_to_one_key() {
        assert_eq!(key("Rock"), key("rock"));
        assert_eq!(key("ROCK"), key("rock"));
        assert_eq!(key("  Rock  "), key("rock"));
        assert_eq!(key("Drum\tand   Bass"), key("drum and bass"));
    }

    #[test]
    fn hyphen_underscore_and_space_are_equivalent() {
        assert_eq!(key("Hip-Hop"), key("Hip Hop"));
        assert_eq!(key("post_rock"), key("post rock"));
        assert_eq!(key("Hip-Hop"), "hip hop");
    }

    #[test]
    fn ampersand_and_apostrophe_and_period_handling() {
        assert_eq!(key("Rock & Roll"), key("Rock and Roll"));
        assert_eq!(key("Rock 'n' Roll"), "rock n roll");
        assert_eq!(key("E.D.M."), "edm");
        assert_eq!(key("R&B"), "r and b");
    }

    #[test]
    fn diacritics_are_folded() {
        assert_eq!(key("Reggaetón"), key("Reggaeton"));
        assert_eq!(key("Nümetal"), "numetal");
        assert_eq!(key("Música"), "musica");
    }

    #[test]
    fn hip_hop_variants_merge_to_one_display() {
        let want = "Hip-Hop";
        for v in ["Hip-Hop", "Hip Hop", "hiphop", "HIP HOP", "hip-hop"] {
            let g = canon(v);
            assert_eq!(g.display, want, "input {v:?}");
        }
        // one identity key for the whole family
        assert_eq!(canon("hiphop").key, canon("Hip Hop").key);
    }

    #[test]
    fn idiom_families_merge_to_curated_display() {
        for v in [
            "Drum & Bass",
            "drum and bass",
            "DnB",
            "drum n bass",
            "drumnbass",
        ] {
            assert_eq!(canon(v).display, "Drum & Bass", "input {v:?}");
        }
        for v in [
            "Rock & Roll",
            "Rock and Roll",
            "rock n roll",
            "Rock 'n' Roll",
        ] {
            assert_eq!(canon(v).display, "Rock & Roll", "input {v:?}");
        }
        for v in ["R&B", "RnB", "rhythm and blues", "R & B"] {
            assert_eq!(canon(v).display, "R&B", "input {v:?}");
        }
    }

    #[test]
    fn abbreviations_keep_uppercase_display() {
        assert_eq!(canon("edm").display, "EDM");
        assert_eq!(canon("E.D.M.").display, "EDM");
        assert_eq!(canon("idm").display, "IDM");
    }

    #[test]
    fn reggaeton_folds_accent_and_pins_display() {
        assert_eq!(canon("Reggaetón").display, "Reggaeton");
        assert_eq!(canon("reggaeton").display, "Reggaeton");
    }

    #[test]
    fn non_aliased_genre_keeps_user_casing() {
        assert_eq!(canon("Vaporwave").display, "Vaporwave");
        assert_eq!(canon("VAPORWAVE").display, "VAPORWAVE");
        // but still deduped by key
        assert_eq!(canon("Vaporwave").key, canon("vaporwave").key);
    }

    /// The guardrail: genres that merely look similar MUST keep different keys,
    /// so a future bad alias that collapses them fails here.
    #[test]
    fn distinct_genres_are_never_merged() {
        let distinct = [
            ("Electronic", "Electronica"),
            ("Electronic", "Electro"),
            ("Rap", "Hip-Hop"),
            ("Metal", "Heavy Metal"),
            ("Soul", "R&B"),
            ("Afrobeat", "Afrobeats"),
            ("Dub", "Dubstep"),
            ("Trance", "Psytrance"),
            ("Techno", "Tech House"),
            ("House", "Deep House"),
            ("Punk", "Post-Punk"),
            ("Punk", "Pop Punk"),
            ("Indie", "Indie Rock"),
            ("Indie", "Indie Pop"),
            ("Folk", "Folk Rock"),
            ("Classical", "Classic Rock"),
            ("Alternative", "Alternative Rock"),
        ];
        for (a, b) in distinct {
            assert_ne!(key(a), key(b), "{a:?} must not merge with {b:?}");
            assert_ne!(
                canon(a).key,
                canon(b).key,
                "{a:?} must not merge with {b:?}"
            );
        }
    }

    /// No variant key may map to two different canonical displays.
    #[test]
    fn alias_table_has_no_conflicting_keys() {
        let mut seen: HashMap<String, &str> = HashMap::new();
        for (display, variants) in ALIASES {
            let mut keys = vec![matching_key(display).expect("display has a key")];
            keys.extend(variants.iter().map(|v| (*v).to_owned()));
            for k in keys {
                if let Some(prev) = seen.insert(k.clone(), display) {
                    assert_eq!(prev, *display, "variant key {k:?} maps to two displays");
                }
            }
        }
    }

    /// Every listed variant key must actually resolve to its entry's display.
    #[test]
    fn every_variant_resolves_to_its_display() {
        for (display, variants) in ALIASES {
            for v in *variants {
                let g = canonicalize(v).expect("variant is non-blank");
                assert_eq!(&g.display, display, "variant {v:?}");
            }
        }
    }
}
