//! The library scan, over **real fixtures of every format this workspace
//! decodes** — the behaviour behind `library::SUPPORTED`, rather than the
//! contents of the list.
//!
//! This is the crate's first integration test, and it exists because the list
//! had drifted to nine extensions while the importer's carried eighteen. The
//! symptom is the worst kind: a `.wv`, `.aiff`, `.caf` or `.mka` library
//! decoded perfectly and simply **did not appear** in the player — no error,
//! nothing logged, the albums just weren't there.
//!
//! `architecture-tests/tests/extension_lists.rs` holds the *list* to the
//! committed fixtures. This holds the *scan* to them: it copies one fixture per
//! format into a temporary tree and asserts the scan returns every one. A list
//! can be right while the walk drops files (hidden-file rules, depth, sorting),
//! so both levels are worth having.

use std::path::{Path, PathBuf};

use soul_audio_service::library::Library;

fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/soul-audio-service -> workspace root")
        .join("testdata")
}

/// One fixture per container the scan must see. The first four are the formats
/// the list used to omit; `mp1`/`mp2` are the MPEG Layer I/II files it also
/// missed, and `flac` is the control that always worked.
const FIXTURES: &[&str] = &[
    "tone.wv",             // WavPack
    "tone.caf",            // CAF
    "tone-aiff.aiff",      // AIFF
    "tone-aifc-sowt.aifc", // AIFF-C — omitted by *both* lists
    "tone-flac.mka",       // Matroska
    "tone-opus.webm",      // WebM
    "tone-layer1.mp1",     // MPEG Layer I
    "tone.mp2",            // MPEG Layer II
    "tone.flac",           // control
];

fn temp_library(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sas_scan_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("create temp library");
    d
}

#[test]
fn the_scan_finds_every_format_this_workspace_decodes() {
    let src = testdata();
    let lib_dir = temp_library("formats");

    let mut expected: Vec<String> = Vec::new();
    for name in FIXTURES {
        let from = src.join(name);
        assert!(
            from.is_file(),
            "fixture {name} is missing — this test's premise is that we ship it"
        );
        std::fs::copy(&from, lib_dir.join(name)).expect("copy fixture");
        expected.push((*name).to_string());
    }
    expected.sort();

    let lib = Library::scan(&lib_dir).expect("scan the temp library");
    let mut found: Vec<String> = lib
        .tracks
        .iter()
        .filter_map(|t| t.path.file_name().and_then(|n| n.to_str()))
        .map(str::to_owned)
        .collect();
    found.sort();

    assert_eq!(
        found, expected,
        "the scan did not return every fixture it was given — a format whose \
         extension is missing from `library::SUPPORTED` is invisible in the \
         player even though it decodes"
    );

    // Ids must be dense and in scan order, since `path_of` indexes by them.
    for (i, t) in lib.tracks.iter().enumerate() {
        assert_eq!(t.id as usize, i, "track ids must be dense and ordered");
        assert_eq!(
            lib.path_of(t.id),
            Some(t.path.as_path()),
            "path_of({}) disagrees with the track it indexes",
            t.id
        );
    }
    let _ = std::fs::remove_dir_all(&lib_dir);
}

/// Nested folders, a hidden directory, an AppleDouble sidecar and an
/// unsupported file: the scan must recurse, and skip exactly the right things.
#[test]
fn the_scan_recurses_and_skips_the_right_files() {
    let src = testdata();
    let root = temp_library("tree");
    let album = root.join("Artist/Album (2024)");
    let disc = album.join("CD2");
    std::fs::create_dir_all(&disc).expect("nested dirs");
    std::fs::create_dir_all(root.join(".hidden")).expect("hidden dir");

    std::fs::copy(src.join("tone.flac"), album.join("01.flac")).unwrap();
    std::fs::copy(src.join("tone.wv"), disc.join("02.wv")).unwrap();
    // Must be skipped: hidden dir, AppleDouble sidecar, unsupported extension.
    std::fs::copy(src.join("tone.flac"), root.join(".hidden/hidden.flac")).unwrap();
    std::fs::copy(src.join("tone.flac"), album.join("._01.flac")).unwrap();
    std::fs::write(album.join("notes.txt"), b"not audio").unwrap();

    let lib = Library::scan(&root).expect("scan nested tree");
    let names: Vec<String> = lib
        .tracks
        .iter()
        .filter_map(|t| t.path.file_name().and_then(|n| n.to_str()))
        .map(str::to_owned)
        .collect();

    assert!(
        names.contains(&"01.flac".to_string()) && names.contains(&"02.wv".to_string()),
        "the scan must recurse into nested album/disc folders, got {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.starts_with("._")),
        "AppleDouble sidecars must be skipped, got {names:?}"
    );
    assert!(
        !names.contains(&"hidden.flac".to_string()),
        "files under a dot-directory must be skipped, got {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.ends_with(".txt")),
        "unsupported extensions must be skipped, got {names:?}"
    );
    assert_eq!(
        names.len(),
        2,
        "expected exactly the two real tracks: {names:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}
