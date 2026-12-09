//! Seals raw `.soulidx` reader construction to the sanctioned crates.
//!
//! `layering.rs`'s `INDEX_DIRECT_DEP_ALLOWLIST` /
//! `index_is_only_reached_through_the_repository_or_internal_bakers` enforce
//! which crates may carry a direct Cargo dependency on `soul-audio-index`.
//! But `soul-audio-repository` is Kernel-tier (tiers.rs), so *every* crate in
//! the workspace may depend on it — and `soul-audio-repository` publicly
//! re-exports `IndexReader` and `CachedSource`. That means a crate with no
//! dependency edge on `soul-audio-index` at all can still bypass the
//! repository's slices by writing
//! `soul_audio_repository::IndexReader::new(soul_audio_repository::CachedSource::new(..))`
//! directly. The dependency-edge tests cannot see this: they only see
//! *which crates* a crate depends on, never *which symbols* it calls. This
//! test closes that gap by scanning production source text for the two
//! construction calls directly.
//!
//! To change who may construct a raw reader: update
//! `docs/ARCHITECTURE.md` §3/§7 first, then `READER_CONSTRUCTION_ALLOWLIST`
//! below.

use cargo_metadata::{MetadataCommand, Package};
use std::path::{Path, PathBuf};

/// Crates whose PRODUCTION source may construct a raw reader. Mirrors
/// INDEX_DIRECT_DEP_ALLOWLIST one layer down (symbol use, not dep edge):
/// repository owns `Repository::open`/`reset_source`; library owns `reader_for`;
/// index is the defining crate.
const READER_CONSTRUCTION_ALLOWLIST: &[&str] = &[
    "soul-audio-repository",
    "soul-audio-library",
    "soul-audio-index",
];

/// Substrings that mean "a raw reader got constructed here".
const SEALED_SYMBOLS: &[&str] = &["IndexReader::new(", "CachedSource::new("];

fn src_dir_of(p: &Package) -> PathBuf {
    p.manifest_path
        .parent()
        .expect("manifest_path has a parent directory")
        .as_std_path()
        .join("src")
}

/// Recursively collect every `*.rs` file under `dir`. Called only on a
/// crate's `src/` dir, which never contains `tests/`, `benches/`, or
/// `examples/` — those are fixtures that live beside, not under, `src/`,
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

#[test]
fn raw_reader_construction_is_sealed_to_the_sanctioned_crates() {
    let md = MetadataCommand::new().exec().unwrap();

    let mut violations: Vec<String> = Vec::new();

    for id in &md.workspace_members {
        let p = &md[id];
        if READER_CONSTRUCTION_ALLOWLIST.contains(&p.name.as_str()) {
            continue;
        }

        let mut files = Vec::new();
        collect_rs_files(&src_dir_of(p), &mut files);

        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            let production = production_text(&text);
            if SEALED_SYMBOLS.iter().any(|sym| production.contains(sym)) {
                violations.push(format!("{}: {}", p.name, file.display()));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "ADR 0004 (docs/adr/0004-each-capability-is-sealed-to-one-crate.md): raw reader \
         construction found outside the sanctioned crates {READER_CONSTRUCTION_ALLOWLIST:?}:\n{}\n\n\
         construct readers via soul_audio_repository::Repository::open / \
         soul_audio_library, never a raw IndexReader::new/CachedSource::new",
        violations.join("\n")
    );
}
