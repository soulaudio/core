//! Seals LRC/SYLT timestamp parsing to its sanctioned crate.
//!
//! `tiers.rs` / `layering.rs` police dependency *edges* (which crates a crate
//! may depend on). They cannot see symbol-level reimplementation: a crate
//! could simply paste in its own timestamp-parsing logic with no illegal
//! dependency edge to catch. This test closes that gap the same way
//! `sealed_media.rs` does for image decoding: scan production source text
//! for the sealed symbols directly.
//!
//! Only `soul-audio-lyrics` may parse LRC `[mm:ss.xx]` timestamps or build
//! SYLT pairs. Everything else must go through its public API.
//!
//! To change who may parse these timestamps: update the design docs first,
//! then the allowlist below.

use cargo_metadata::{MetadataCommand, Package};
use std::path::{Path, PathBuf};

/// Crate whose PRODUCTION source may parse LRC/SYLT timestamps.
/// `soul-audio-lyrics` is the sanctioned entry point for lyrics parsing.
const LYRICS_ALLOWLIST: &[&str] = &["soul-audio-lyrics"];

/// Substrings that mean "LRC/SYLT timestamp parsing got reimplemented here".
// Sealed symbols: the LRC/SYLT timestamp parsers live ONLY in soul-audio-lyrics.
// (Timestamp DETECTION `has_stamp`/`lyrics_flags` stays in soul-audio-tags and is
// a different, non-parsing concern, so it is not sealed here.)
const LYRICS_SEALED: &[&str] = &["parse_lrc_timestamp(", "from_sylt_pairs("];

fn src_dir_of(p: &Package) -> PathBuf {
    p.manifest_path
        .parent()
        .expect("manifest_path has a parent directory")
        .as_std_path()
        .join("src")
}

/// Recursively collect every `*.rs` file under `dir`. Called only on a
/// crate's `src/` dir, which never contains `tests/`, `benches/`, or
/// `examples/` -- those are fixtures that live beside, not under, `src/`,
/// and are never visited by this walk.
fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The production-code slice of a source file: everything before the file's
/// first `#[cfg(test)]`. This repo consistently puts a trailing
/// `#[cfg(test)] mod tests` at the end of a file, so production code lives
/// above it; a file with no `#[cfg(test)]` at all is production code end to
/// end and is scanned whole.
fn production_text(src: &str) -> &str {
    match src.find("#[cfg(test)]") {
        Some(idx) => &src[..idx],
        None => src,
    }
}

/// Walk every workspace member's production source and assert no `sealed`
/// symbol appears outside `allowlist`. Shared by both checks below.
fn assert_sealed_outside(allowlist: &[&str], sealed: &[&str], what: &str) {
    let md = MetadataCommand::new().exec().unwrap();

    let mut violations: Vec<String> = Vec::new();

    for id in &md.workspace_members {
        let p = &md[id];
        if allowlist.contains(&p.name.as_str()) {
            continue;
        }

        let mut files = Vec::new();
        collect_rs_files(&src_dir_of(p), &mut files);

        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            let production = production_text(&text);
            if sealed.iter().any(|sym| production.contains(sym)) {
                violations.push(format!("{}: {}", p.name, file.display()));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "{what} found outside the sanctioned crates {allowlist:?}:\n{}",
        violations.join("\n")
    );
}

#[test]
fn lrc_and_sylt_parsing_is_sealed_to_soul_audio_lyrics() {
    assert_sealed_outside(
        LYRICS_ALLOWLIST,
        LYRICS_SEALED,
        "ADR 0004 (docs/adr/0004-each-capability-is-sealed-to-one-crate.md): LRC/SYLT timestamp \
         parsing",
    );
}
