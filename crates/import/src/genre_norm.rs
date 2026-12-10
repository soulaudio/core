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
        &[
            "ost",
            "original soundtrack",
            "original score",
            "original game soundtrack",
            "soundtracks",
            // Soundtrack sprawl: film/game/score synonyms collapse to one genre. A real
            // library tags these a dozen ways; merging keeps one browsable "Soundtrack".
            "score",
            "film",
            "films",
            "film soundtrack",
            "film soundtracks",
            "game",
            "games",
            "game soundtrack",
            "game music",
            "video game music",
            "anime soundtrack",
            "stage and screen", // Discogs' soundtrack supergenre
            // Foreign-language soundtrack terms (seeded from CC0 MusicBrainz aliases).
            "bandes originales de films", // fr
            "bande originale",            // fr
            "サウンドトラック",           // ja
        ],
    ),
    ("World", &["world music", "worldmusic"]),
    // Foreign-language display names folded onto their canonical English genre. Keys are
    // already matching-key-normalized (lowercased, diacritics folded); CJK scripts pass
    // through unchanged. Seeded from CC0 MusicBrainz locale-tagged aliases.
    ("Pop", &["ポップ"]),
    ("Indie", &["인디", "inde"]),
    (
        "Alternative",
        &["alternatif", "alternatif et inde", "alternative en indie"],
    ),
    ("EDM", &[]),
    ("IDM", &[]),
    ("EBM", &[]),
];

/// Build the canonical matching key for a single raw genre string.
///
/// Returns `None` for blank / whitespace-only / punctuation-only input (the
/// caller maps that to the "Unknown Genre" bucket). Deterministic and pure.
///
/// Steps, in order: trim; lowercase; fold LATIN diacritics (NFD, drop the
/// U+0300..=U+036F combining marks, NFC-recompose so CJK stays intact); drop
/// apostrophes/quotes and periods; map `&` to " and "; map any run of
/// whitespace/`-`/`_` to a single space; collapse spaces and trim.
///
/// `/` and `,` are intentionally left verbatim (so "Funk / Soul" stays one
/// entity); split-sensitive handling of `/` belongs to the multi-value spec.
pub fn matching_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Lowercase, then fold LATIN diacritics only: NFD-decompose, drop combining marks in
    // the Latin "Combining Diacritical Marks" block (U+0300..=U+036F), and NFC-recompose.
    // Dropping ALL combining marks would mangle CJK (a katakana semi-voiced mark turns
    // ポ into ホ; Hangul decomposes into jamo), so foreign genre names like "ポップ" /
    // "인디" could never match an alias. Recomposing keeps them intact while "é" -> "e".
    let lowered = trimmed.to_lowercase();
    let folded: String = lowered
        .nfd()
        .filter(|c| !('\u{0300}'..='\u{036F}').contains(c))
        .collect::<String>()
        .nfc()
        .collect();

    // Rewrite characters while collapsing whitespace runs in a single pass.
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_space = false;
    let push_space = |out: &mut String, prev_space: &mut bool| {
        if !*prev_space {
            out.push(' ');
            *prev_space = true;
        }
    };
    for c in folded.chars() {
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

/// Placeholder / non-genre tag values that should resolve to the "Unknown Genre" bucket
/// (via `None`) rather than mint a spurious genre entity: generic filler ("Music",
/// "Other", "Miscellaneous", "Various"/French "Divers"), and the numbered placeholders
/// some taggers emit ("Genre_071"). Keys are already matching-key-normalized.
fn is_junk_key(key: &str) -> bool {
    matches!(
        key,
        "miscellaneous"
            | "misc"
            | "music"
            | "other"
            | "none"
            | "unknown"
            | "unknown genre"
            | "various"
            | "various artists"
            | "divers"
            | "genre"
    ) || is_numbered_placeholder(key)
}

/// A `Genre_NNN`-style placeholder, which `matching_key` renders as "genre <digits>".
fn is_numbered_placeholder(key: &str) -> bool {
    key.strip_prefix("genre ")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Resolve a single raw genre string to its `(key, display)`.
///
/// - `key` = `matching_key(canonical_display)` when the raw key is aliased,
///   else `matching_key(raw)`.
/// - `display` = the curated alias display when aliased; otherwise the trimmed
///   original, except that an all-lowercase original is Title-Cased so merged
///   case variants render consistently ("alternative" + "Alternative" both show
///   as "Alternative"). Mixed- and upper-case originals are kept verbatim, so
///   intentional acronyms (UKG) and casing are preserved.
///
/// Returns `None` for blank input. This resolves a SINGLE genre; a multi-value
/// tag string ("Hip-Hop/Rap") must be split first with [`split_genres`] /
/// [`canonicalize_multi`] / [`primary_genre`].
pub fn canonicalize(raw: &str) -> Option<GenreName> {
    let key0 = matching_key(raw)?;
    // Placeholder / filler tags resolve to the Unknown bucket, not a spurious genre.
    if is_junk_key(&key0) {
        return None;
    }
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
        None => {
            let trimmed = raw.trim();
            let display = if is_all_lowercase(trimmed) {
                title_cased(trimmed)
            } else {
                trimmed.to_owned()
            };
            Some(GenreName { key: key0, display })
        }
    }
}

/// Multi-value separators. A single tag often packs several genres with these
/// ("Hip-Hop/Rap", "Orchestral; Classical", "Electronic, Rock, Stage & Screen").
/// `&` is deliberately NOT a separator, so "Drum & Bass" / "Stage & Screen" /
/// "R&B" survive intact. `/` and `,` do appear inside a few compound names
/// (Discogs "Funk / Soul", "Folk, World, & Country"), but in real libraries they
/// are overwhelmingly multi-value delimiters, and splitting those compounds into
/// their component genres is itself defensible.
const GENRE_SEPARATORS: &[char] = &[';', '/', ','];

/// Split a raw genre tag string into its component genre substrings (trimmed,
/// non-empty). A tag with no separator yields a single element; a blank yields
/// an empty vec.
#[must_use]
pub fn split_genres(raw: &str) -> Vec<&str> {
    raw.split(GENRE_SEPARATORS)
        .map(str::trim)
        // A trailing-conjunction split fragment like "& Country" (from splitting
        // "Folk, World, & Country" on commas) keeps a leading ampersand; strip it so the
        // component reads "Country". Does not touch "R&B"/"Drum & Bass" (no leading `&`).
        .map(|s| s.trim_start_matches('&').trim())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Canonicalize a (possibly multi-value) raw genre tag into its ordered,
/// de-duplicated set of canonical genres. "Hip-Hop/Rap" -> [Hip-Hop, Rap];
/// "Rap/Hip Hop" -> [Rap, Hip-Hop]. Order follows the tag; duplicates (by key)
/// are dropped, keeping the first occurrence.
#[must_use]
pub fn canonicalize_multi(raw: &str) -> Vec<GenreName> {
    let mut out: Vec<GenreName> = Vec::new();
    for part in split_genres(raw) {
        if let Some(g) = canonicalize(part)
            && !out.iter().any(|e| e.key == g.key)
        {
            out.push(g);
        }
    }
    out
}

/// The primary (first-listed) canonical genre of a raw tag, or `None` if blank.
/// Used where only one genre id is stored per track.
#[must_use]
pub fn primary_genre(raw: &str) -> Option<GenreName> {
    split_genres(raw).into_iter().find_map(canonicalize)
}

/// Has at least one lowercase letter and no uppercase letter (so Title-casing it
/// is a safe normalization, not a mangling of intentional mixed/acronym casing).
fn is_all_lowercase(s: &str) -> bool {
    s.chars().any(char::is_lowercase) && !s.chars().any(char::is_uppercase)
}

/// Title-case: capitalize the first letter of each word (word boundary = start,
/// whitespace, or `-`/`/`/`_`); leave other characters as-is.
fn title_cased(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut at_boundary = true;
    for c in s.chars() {
        if c.is_alphabetic() {
            if at_boundary {
                out.extend(c.to_uppercase());
            } else {
                out.push(c);
            }
            at_boundary = false;
        } else {
            out.push(c);
            at_boundary = matches!(c, ' ' | '\t' | '-' | '/' | '_' | '&');
        }
    }
    out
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

    #[test]
    fn all_lowercase_display_is_title_cased() {
        assert_eq!(canon("alternative").display, "Alternative");
        assert_eq!(canon("folk").display, "Folk");
        assert_eq!(canon("boom bap").display, "Boom Bap");
        assert_eq!(canon("lo-fi hip hop").display, "Lo-Fi Hip Hop");
        // `&` is a word boundary, so the letter after it capitalizes too
        assert_eq!(canon("alternative r&b").display, "Alternative R&B");
        // merged case variants render identically
        assert_eq!(canon("alternative").display, canon("Alternative").display);
    }

    #[test]
    fn split_genres_on_separators_not_ampersand() {
        assert_eq!(split_genres("Hip-Hop/Rap"), ["Hip-Hop", "Rap"]);
        assert_eq!(
            split_genres("Orchestral; Classical"),
            ["Orchestral", "Classical"]
        );
        // commas split, but `&` does NOT, so "Stage & Screen" survives
        assert_eq!(
            split_genres("Electronic, Rock, Stage & Screen"),
            ["Electronic", "Rock", "Stage & Screen"]
        );
        assert_eq!(split_genres("Rock"), ["Rock"]);
        assert!(split_genres("").is_empty());
        assert!(split_genres(" ; / , ").is_empty());
    }

    #[test]
    fn canonicalize_multi_splits_and_dedupes() {
        let disp = |raw: &str| {
            canonicalize_multi(raw)
                .into_iter()
                .map(|g| g.display)
                .collect::<Vec<_>>()
        };
        assert_eq!(disp("Hip-Hop/Rap"), ["Hip-Hop", "Rap"]);
        assert_eq!(disp("Rap/Hip Hop"), ["Rap", "Hip-Hop"]);
        // dedupe by key: two spellings of one genre collapse
        assert_eq!(disp("Hip Hop/hip-hop"), ["Hip-Hop"]);
        assert_eq!(disp("Orchestral; Classical"), ["Orchestral", "Classical"]);
    }

    #[test]
    fn primary_genre_takes_first_component() {
        assert_eq!(primary_genre("Hip-Hop/Rap").unwrap().display, "Hip-Hop");
        assert_eq!(primary_genre("Rap/Hip Hop").unwrap().display, "Rap");
        assert_eq!(
            primary_genre("Orchestral; Classical").unwrap().display,
            "Orchestral"
        );
        assert_eq!(primary_genre("Soundtracks").unwrap().display, "Soundtrack");
        assert!(primary_genre("").is_none());
        assert!(primary_genre("  ;  ").is_none());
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

    #[test]
    fn soundtrack_sprawl_collapses_to_one_genre() {
        for v in [
            "Film",
            "Films",
            "Game",
            "Games",
            "Score",
            "Game Soundtrack",
            "Video Game Music",
            "Anime Soundtrack",
            "Stage & Screen",
            "OST",
        ] {
            assert_eq!(canon(v).display, "Soundtrack", "{v:?} should be Soundtrack");
        }
    }

    #[test]
    fn foreign_language_names_fold_to_canonical_english() {
        assert_eq!(canon("ポップ").display, "Pop"); // ja
        assert_eq!(canon("サウンドトラック").display, "Soundtrack"); // ja
        assert_eq!(canon("Bandes originales de films").display, "Soundtrack"); // fr
        assert_eq!(canon("인디").display, "Indie"); // ko
        assert_eq!(canon("Alternatif").display, "Alternative"); // fr
        assert_eq!(canon("Alternatif et Indé").display, "Alternative"); // fr
    }

    #[test]
    fn junk_and_placeholder_tags_resolve_to_unknown() {
        for junk in [
            "Genre_071",
            "Genre_042",
            "Miscellaneous",
            "Music",
            "Other",
            "Divers",
            "Various",
        ] {
            assert_eq!(canonicalize(junk), None, "{junk:?} should be Unknown");
        }
        // A real genre is not caught just because it neighbours a junk word.
        assert!(canonicalize("Math Rock").is_some());
        assert!(canonicalize("Musique Concrète").is_some());
    }

    #[test]
    fn leading_ampersand_split_fragment_is_cleaned() {
        // "Folk, World, & Country" splits on commas; the trailing-conjunction fragment
        // "& Country" must read as "Country", never "& Country" / "And Country".
        let displays: Vec<String> = canonicalize_multi("Folk, World, & Country")
            .into_iter()
            .map(|g| g.display)
            .collect();
        assert!(displays.iter().any(|d| d == "Country"), "got {displays:?}");
        assert!(
            !displays
                .iter()
                .any(|d| d.starts_with('&') || d.starts_with("And ")),
            "no leading-conjunction fragment survives: {displays:?}"
        );
    }

    #[test]
    fn latin_diacritic_folding_survives_the_cjk_safe_fold() {
        // The CJK-safe fold must not regress Latin diacritic folding.
        assert_eq!(key("Reggaetón"), key("Reggaeton"));
        assert_eq!(key("Música"), "musica");
        assert_eq!(key("Nümetal"), "numetal");
    }
}
