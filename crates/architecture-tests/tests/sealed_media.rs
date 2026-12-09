//! Seals image decoding and cover-selection ranking to their sanctioned crates.
//!
//! `tiers.rs` / `layering.rs` police dependency *edges* (which crates a crate
//! may depend on). They cannot see symbol-level reimplementation: a crate with
//! a `dev-dep` on `image` (for test fixtures, say) or one that simply pastes in
//! its own stem-priority list has no illegal dependency edge to catch. This
//! test closes that gap the same way `sealed_reader.rs` does for raw reader
//! construction: scan production source text for the sealed symbols directly.
//!
//! This is the ARCHITECTURE doc's "two entry points" rule (§2 decision 13):
//! `Library`/`Repository` for catalog data, `MediaStore` for visual media.
//! Nothing else may decode an image or re-rank cover candidates.
//!
//! To change who may decode images or rank covers: update
//! `docs/ARCHITECTURE.md` §2/§7 first, then the allowlists below.

use cargo_metadata::{MetadataCommand, Package};
use std::path::{Path, PathBuf};

/// Crates whose PRODUCTION source may decode arbitrary image bytes.
/// `soul-audio-media` is the sanctioned visual-media entry point
/// (`MediaStore`); `soul-audio-artbake` is the 1-bit DAP art encoder, which
/// also legitimately needs to decode source images to re-render them.
const DECODE_ALLOWLIST: &[&str] = &["soul-audio-media", "soul-audio-artbake"];

/// Substrings that mean "arbitrary bytes got handed to an image decoder
/// here". Scoped to the three decode-of-arbitrary-bytes entry points, NOT
/// general image-crate usage (`image::RgbaImage`, `image::imageops`,
/// `image::DynamicImage` etc. are legitimate outside these crates, e.g. for
/// building/resizing already-decoded pixels, and are deliberately not sealed).
///
/// Sealed on the CALL-SITE form, not the fully-qualified path, mirroring
/// `sealed_reader.rs`'s `*::new(` convention: a plain substring match on an
/// FQ path like `"jxl::api::JxlDecoder"` is blind to a grouped import
/// (`use jxl::api::{JxlDecoder, ...}; JxlDecoder::new(..)`), where the `{}`
/// and the bare call site never spell out that literal substring anywhere in
/// the file. The call-site form is immune to import style, so it can't be
/// evaded that way.
const DECODE_SEALED: &[&str] = &["load_from_memory(", "ImageReader::new(", "JxlDecoder::new("];

/// Crates whose PRODUCTION source may rank cover candidates by stem priority.
/// `soul-audio-tags` is the defining crate (`side::best_cover`); the other two
/// are its sanctioned callers for cover selection.
const SELECTION_ALLOWLIST: &[&str] = &["soul-audio-tags", "soul-audio-import", "soul-audio-media"];

/// Substring that means "cover-stem ranking got reimplemented here".
const SELECTION_SEALED: &[&str] = &["COVER_STEMS"];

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
fn image_decode_is_sealed_to_the_media_crates() {
    assert_sealed_outside(
        DECODE_ALLOWLIST,
        DECODE_SEALED,
        "ADR 0004 (docs/adr/0004-each-capability-is-sealed-to-one-crate.md): arbitrary-bytes \
         image decode (image::load_from_memory / image::ImageReader / jxl::api::JxlDecoder) -- \
         decode via soul_audio_media::MediaStore, never a raw decoder",
    );
}

#[test]
fn cover_selection_ranking_is_sealed_to_soul_audio_tags_and_its_callers() {
    assert_sealed_outside(
        SELECTION_ALLOWLIST,
        SELECTION_SEALED,
        "cover-stem ranking (COVER_STEMS) -- rank via soul_audio_tags::side::best_cover, \
         never a local reimplementation",
    );
}
