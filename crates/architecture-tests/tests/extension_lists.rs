//! Fitness function: the crates that **decide which files a user sees** must
//! accept every format this workspace decodes.
//!
//! Two crates maintain a hand-written extension list:
//!
//! * `soul-audio-import` — what goes into a baked catalog;
//! * `soul-audio-service` — what the desktop player's library scan lists.
//!
//! Neither is derived from the decoders, so both drift silently, and the
//! symptom is the worst kind: a file that decodes perfectly is simply **not
//! there**. No error, nothing in a log — the album just doesn't exist as far as
//! the user can tell.
//!
//! It had drifted. The service's list carried nine extensions while the
//! importer's carried eighteen, so a WavPack, AIFF, CAF or Matroska library
//! scanned to nothing in the player while indexing happily in the importer.
//! Both lists also omitted `aifc` — AIFF-C, the variant that carries `sowt`,
//! `fl32`/`fl64` and `ulaw`/`alaw` — despite five committed `.aifc` fixtures
//! and a decoder that has always handled them.
//!
//! # The source of truth
//!
//! The **committed fixtures**. If this workspace ships an audio fixture of some
//! format, it decodes that format on purpose, and a scanner that skips its
//! extension is wrong. That makes the gate self-maintaining: adding a fixture
//! for a newly supported container fails here until both lists name it, which
//! is exactly the reminder that was missing.
//!
//! Non-audio files in those directories (reference PCM, conformance vectors,
//! scripts, docs, images) are excluded explicitly rather than by guessing.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The two lists under test: (crate path, source file, const name).
const LISTS: &[(&str, &str)] = &[
    ("soul-audio-import", "crates/soul-audio-import/src/lib.rs"),
    (
        "soul-audio-service",
        "crates/soul-audio-service/src/library.rs",
    ),
];

/// Extensions in the fixture directories that are **not** audio containers we
/// scan for: reference decodes, conformance vectors, tooling, docs.
const NON_AUDIO: &[&str] = &[
    "pcm", // committed reference decodes (`*.ref.pcm`, `*.fixed.pcm`)
    "bit", // MPEG/Opus conformance bitstreams (not containers)
    "dec", // Opus conformance reference output
    "bin", // serialized identity blob (`identity-v1.bin`), the on-disk scan-state format fixture
    "sh", "py", "md", "png", "json", "txt", "toml", "lock", "wv2",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/architecture-tests -> workspace root")
        .to_path_buf()
}

/// Lower-cased extensions of every file directly inside the fixture dirs.
fn fixture_extensions() -> BTreeSet<String> {
    let root = workspace_root();
    let dirs = [
        root.join("testdata"),
        root.join("crates/soul-audio-core/testdata"),
    ];
    let mut out = BTreeSet::new();
    for d in &dirs {
        let Ok(rd) = std::fs::read_dir(d) else {
            panic!("fixture dir {} not found — update this gate", d.display());
        };
        for e in rd.filter_map(Result::ok) {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            if let Some(ext) = p.extension().and_then(|x| x.to_str()) {
                let ext = ext.to_ascii_lowercase();
                if !NON_AUDIO.contains(&ext.as_str()) {
                    out.insert(ext);
                }
            }
        }
    }
    assert!(
        out.len() >= 15,
        "only {} fixture extension(s) found ({out:?}) — the scan broke and this \
         gate would pass vacuously",
        out.len()
    );
    out
}

/// Parse a `const SUPPORTED: &[&str] = &[ … ];` list out of a source file.
fn parse_supported(rel: &str) -> BTreeSet<String> {
    let text = std::fs::read_to_string(workspace_root().join(rel))
        .unwrap_or_else(|e| panic!("read {rel}: {e}"));
    let start = text
        .find("const SUPPORTED: &[&str] = &[")
        .unwrap_or_else(|| panic!("{rel} has no `const SUPPORTED: &[&str]` — update this gate"));
    let body = &text[start..];
    let end = body
        .find("];")
        .unwrap_or_else(|| panic!("{rel}'s SUPPORTED list is unterminated"));
    let body = &body[..end];
    let mut out = BTreeSet::new();
    let mut rest = body;
    while let Some(open) = rest.find('"') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('"') else { break };
        let token = &rest[..close];
        // Skip the `&[&str]` in the declaration itself and any doc prose.
        if !token.is_empty() && token.chars().all(|c| c.is_ascii_alphanumeric()) {
            out.insert(token.to_ascii_lowercase());
        }
        rest = &rest[close + 1..];
    }
    assert!(
        out.len() >= 10,
        "parsed only {} extension(s) from {rel} ({out:?}) — the parse broke",
        out.len()
    );
    out
}

#[test]
fn every_fixture_format_is_scannable() {
    let fixtures = fixture_extensions();
    let mut failures = Vec::new();

    for (crate_name, rel) in LISTS {
        let listed = parse_supported(rel);
        let missing: Vec<&String> = fixtures.difference(&listed).collect();
        if !missing.is_empty() {
            failures.push(format!(
                "  {crate_name} ({rel}) does not scan for: {missing:?}\n\
                 \x20   — this workspace ships fixtures of those formats, so they decode; \
                 a scanner that skips them makes the files invisible with no error"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "extension list(s) have drifted from the formats this workspace decodes:\n{}",
        failures.join("\n")
    );
}

/// The two lists must also agree with **each other**. A file the importer
/// indexes but the player's scan ignores (or the reverse) is invisible in
/// exactly one place, which is harder to diagnose than being unsupported
/// everywhere.
#[test]
fn the_import_and_service_lists_agree() {
    let import = parse_supported(LISTS[0].1);
    let service = parse_supported(LISTS[1].1);

    let only_import: Vec<&String> = import.difference(&service).collect();
    let only_service: Vec<&String> = service.difference(&import).collect();

    assert!(
        only_import.is_empty() && only_service.is_empty(),
        "the two scan lists disagree:\n  importer only: {only_import:?}\n  \
         service only: {only_service:?}\n  Both decide which files a user sees; \
         they must accept the same set."
    );
}

/// The gate's own parsing, pinned: a scanner that silently stops finding things
/// would make both tests above pass on an empty set.
#[test]
fn the_parser_and_fixture_scan_find_what_they_claim() {
    let fixtures = fixture_extensions();
    for known in ["flac", "wav", "mp3", "wv", "caf", "aifc", "mka", "dsf"] {
        assert!(
            fixtures.contains(known),
            "fixture scan missed `.{known}`, which is committed — the scan is broken"
        );
    }
    assert!(
        !fixtures.contains("pcm") && !fixtures.contains("bit"),
        "reference/conformance data leaked into the audio set: {fixtures:?}"
    );

    let import = parse_supported(LISTS[0].1);
    assert!(
        import.contains("flac") && import.contains("wv"),
        "the SUPPORTED parser returned something implausible: {import:?}"
    );
}
