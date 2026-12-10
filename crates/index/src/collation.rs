//! Collation sort keys for browse ordering.
//!
//! The desktop baker sorts each `.soulidx` order table by these keys, so the
//! `no_std`/no-alloc **device reads the frozen order and never runs collation**
//! (it has no locale tables, no heap). The desktop `MultiCatalog` merge
//! recomputes the *same* key to compare heads across sources — which is why the
//! key is deterministic and byte-comparable: `key(a).cmp(&key(b))` is exactly
//! the browse order, whether compared on the desktop or baked for the device.
//!
//! The key folds the library conventions S-tier players use (see MusicBrainz
//! sort names + ICU collation keys):
//! - **leading articles** are stripped for the primary order ("The Beatles"
//!   files under **B**), but the **full name breaks ties** so "Kills" and "The
//!   Kills" keep a total order;
//! - **case** is folded (lower-cased);
//! - **numbers sort naturally** ("Track 2" before "Track 10"), leading zeros
//!   ignored ("007" == "7").
//!
//! This is a pragmatic, dependency-free pass (no full ICU). Because the device
//! only ever byte-compares the *frozen* order, the key algorithm can be enriched
//! later (fuller Unicode collation) without touching the reader or the format.

use alloc::string::String;
use alloc::vec::Vec;

/// Leading articles folded out of the primary order. Lower-cased, with the
/// trailing space (or apostrophe) that marks them an article and not a prefix of
/// a longer word ("the " strips from "The Kinks", not from "Theory").
const ARTICLES: &[&str] = &[
    "the ", "a ", "an ", "le ", "la ", "les ", "l'", "der ", "die ", "das ", "el ", "los ", "las ",
    "il ", "lo ", "gli ", "un ", "una ", "o ", "os ", "as ",
];

/// A byte-comparable collation key: `key(a).cmp(&key(b))` is the browse order.
#[must_use]
pub fn key(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    key_into(s, &mut out, &mut String::new());
    out
}

/// [`key`] written into `out` (cleared first), lower-casing through `lower`:
/// reusing both buffers makes a bulk key pass allocation-free once they have
/// grown. The bytes are exactly those of [`key`].
pub fn key_into(s: &str, out: &mut Vec<u8>, lower: &mut String) {
    lower.clear();
    if s.is_ascii() {
        // `str::to_lowercase` on ASCII is exactly the ASCII mapping.
        lower.push_str(s);
        lower.make_ascii_lowercase();
    } else {
        // Non-ASCII keeps the full Unicode rules (e.g. final sigma).
        lower.push_str(&s.to_lowercase());
    }
    let primary = strip_article(lower);
    out.clear();
    out.reserve(lower.len() * 2 + 2);
    natural_into(primary, out);
    out.push(0x00); // section break: article-stripped primary, then full-name tiebreak
    natural_into(lower, out);
}

/// Drop a single leading article, but only if a non-empty remainder follows.
fn strip_article(lower: &str) -> &str {
    for a in ARTICLES {
        if let Some(rest) = lower.strip_prefix(a) {
            let rest = rest.trim_start();
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    lower
}

/// Encode `s` so maximal ASCII-digit runs sort numerically: each becomes
/// `0x01, len, digits` (leading zeros trimmed), so "2" (len 1) sorts before "10"
/// (len 2). Other scalars pass through as their UTF-8 bytes.
fn natural_into(s: &str, out: &mut Vec<u8>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            let run = &b[start..i];
            let zeros = run.iter().take_while(|&&d| d == b'0').count();
            let t: &[u8] = if zeros == run.len() {
                b"0"
            } else {
                &run[zeros..]
            };
            out.push(0x01);
            out.push(t.len().min(255) as u8);
            out.extend_from_slice(t);
        } else {
            // Not an ASCII digit: copy the byte (UTF-8 continuation bytes are
            // never ASCII digits, so every scalar passes through whole).
            out.push(b[i]);
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{key, key_into};
    use alloc::vec;
    use alloc::vec::Vec;

    fn sorted(mut v: Vec<&str>) -> Vec<&str> {
        v.sort_by_key(|a| key(a));
        v
    }

    #[test]
    fn ignores_leading_article_but_keeps_total_order() {
        // "The Beatles" files under B; "Kills" and "The Kills" keep a total order
        // (stripped keys tie, full name breaks it: "kills" < "the kills").
        assert_eq!(
            sorted(vec!["Zz Top", "The Beatles", "ABBA", "The Kills", "Kills"]),
            vec!["ABBA", "The Beatles", "Kills", "The Kills", "Zz Top"],
        );
    }

    #[test]
    fn sorts_numbers_naturally() {
        assert_eq!(
            sorted(vec!["Track 10", "Track 2", "Track 1", "Track 20"]),
            vec!["Track 1", "Track 2", "Track 10", "Track 20"],
        );
    }

    #[test]
    fn leading_zeros_and_case_fold() {
        assert_eq!(key("Disc 007"), key("disc 7"));
        assert_eq!(key("ABBA"), key("abba"));
    }

    #[test]
    fn a_bare_article_is_not_stripped_to_empty() {
        // "The" alone (no following word) must not collapse to an empty key.
        assert!(!key("The").is_empty());
        assert_ne!(key("The"), key(""));
    }

    /// The pre-buffer-reuse algorithm, verbatim: `key_into` must match it byte
    /// for byte (baked order tables depend on it).
    fn reference_key(s: &str) -> Vec<u8> {
        let lower = s.to_lowercase();
        let primary = super::strip_article(&lower);
        let mut out = Vec::new();
        ref_natural(primary, &mut out);
        out.push(0x00);
        ref_natural(&lower, &mut out);
        out
    }

    fn ref_natural(part: &str, out: &mut Vec<u8>) {
        let mut chars = part.chars().peekable();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() {
                let mut digits = alloc::string::String::new();
                while let Some(&d) = chars.peek() {
                    if d.is_ascii_digit() {
                        digits.push(d);
                        chars.next();
                    } else {
                        break;
                    }
                }
                let trimmed = digits.trim_start_matches('0');
                let t = if trimmed.is_empty() { "0" } else { trimmed };
                out.push(0x01);
                out.push(t.len().min(255) as u8);
                out.extend_from_slice(t.as_bytes());
            } else {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                chars.next();
            }
        }
    }

    #[test]
    fn key_into_matches_the_reference_and_reuses_buffers() {
        let (mut out, mut lower) = (Vec::new(), alloc::string::String::new());
        for s in [
            "",
            "0",
            "000",
            "The",
            "The Beatles",
            "L'Amour 007",
            "Track 2 of 10",
            "ΟΔΟΣ ΣΟΦΙΑΣ",
            "İstanbul",
            "夜に駆ける 2",
            "Ária ÀB",
            "🎵 99 Luftballons",
            "a1b22c333",
            &"9".repeat(300),
        ] {
            key_into(s, &mut out, &mut lower);
            assert_eq!(out, reference_key(s), "{s}");
            assert_eq!(key(s), out, "{s}");
        }
    }
}
