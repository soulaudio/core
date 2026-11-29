//! Tag reading against **known written values**, across the axes a tag parser
//! branches on.
//!
//! `differential.rs` checks our reader against `lofty` on the committed
//! fixtures, and they agree. That is worth having and has two limits: it is the
//! fixture *list* (a handful of files, each tagged once, by one writer), and it
//! is *parity* rather than correctness — two parsers can be wrong the same way,
//! and neither of them knows what the file was supposed to say.
//!
//! This checks the other thing. `testdata/generate-tag-matrix.py` writes the
//! tags itself and records what it wrote in `manifest.json`, so every assertion
//! here is against a value known by construction:
//!
//! | axis | why it is a branch |
//! |---|---|
//! | ID3v2.2 / 2.3 / 2.4 | three-character frame ids in v2.2; 3-byte, 4-byte and syncsafe frame sizes respectively |
//! | Latin-1 / UTF-16+BOM / UTF-16BE / UTF-8 | four different text decodes, two of them endian-dependent |
//! | ID3v2 **and** ID3v1 disagreeing | precedence, pinned rather than incidental |
//! | APEv2 (WavPack) | a different container and key casing |
//! | Vorbis comments (FLAC, Ogg) | `FIELD=value`, UTF-8 only |
//! | MP4 `ilst` | four-byte atom names, one of them `©`-prefixed |
//! | RIFF INFO | no encoding declaration at all |
//!
//! Non-ASCII values (accents, CJK, an emoji — a character outside the BMP) are
//! used wherever the format can carry them, because a decode that mangles or
//! truncates multi-byte text passes every ASCII fixture.
//!
//! `#[ignore]`d: it needs a generated matrix (mutagen + ffmpeg, neither on CI).
//!
//! ```sh
//! python3 testdata/generate-tag-matrix.py
//! cargo test -p soul-audio-tags --features std --test tag_matrix -- --ignored --nocapture
//! ```
//!
//! It looks in `testdata/tag-matrix-local/` by default, or `$SOUL_TAG_MATRIX`.
#![cfg(feature = "std")]

use std::fs::File;
use std::path::{Path, PathBuf};

use embedded_io_adapters::std::FromStd;

/// What the generator says a file should read back as.
struct Expected {
    file: String,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    note: String,
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/soul-audio-tags -> workspace root")
        .to_path_buf()
}

fn matrix_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("SOUL_TAG_MATRIX") {
        let d = PathBuf::from(d);
        return d.is_dir().then_some(d);
    }
    let local = workspace_root().join("testdata/tag-matrix-local");
    local.is_dir().then_some(local)
}

/// Read (title, artist, album) through `read_owned`, over the same
/// `std::fs::File` → `embedded_io` bridge `soul-audio-desktop` uses for real
/// files.
fn our_fields(path: &Path) -> (Option<String>, Option<String>, Option<String>) {
    let file = File::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    let mut src = FromStd::new(file);
    match soul_audio_tags::read_owned(&mut src) {
        Ok((tags, _facts)) => (tags.title, tags.artist, tags.album),
        Err(_) => (None, None, None),
    }
}

fn parse_manifest(json: &str) -> Vec<Expected> {
    let v: serde_json::Value = serde_json::from_str(json).expect("manifest.json is not valid JSON");
    let arr = v.as_array().expect("manifest.json is not an array");
    arr.iter()
        .map(|e| {
            let s = |k: &str| e.get(k).and_then(|x| x.as_str()).map(str::to_owned);
            Expected {
                file: s("file").expect("manifest entry has no `file`"),
                title: s("title"),
                artist: s("artist"),
                album: s("album"),
                note: s("note").unwrap_or_default(),
            }
        })
        .collect()
}

#[test]
#[ignore = "needs a generated matrix; run `python3 testdata/generate-tag-matrix.py` first"]
fn written_tags_read_back_exactly() {
    let Some(dir) = matrix_dir() else {
        println!(
            "SKIP: no matrix — run `python3 testdata/generate-tag-matrix.py` \
             (or set SOUL_TAG_MATRIX)"
        );
        return;
    };
    let manifest = std::fs::read_to_string(dir.join("manifest.json"))
        .expect("manifest.json missing — regenerate the matrix");
    let expected = parse_manifest(&manifest);

    // Vacuity floor: a manifest that stopped listing files, or a generator whose
    // every write failed, would otherwise pass this test in silence.
    assert!(
        expected.len() >= 12,
        "manifest lists only {} file(s) — the generator mostly failed; check its \
         skip lines",
        expected.len()
    );

    let mut problems: Vec<String> = Vec::new();
    let mut checked = 0usize;
    let mut kinds: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    for e in &expected {
        let path = dir.join(&e.file);
        if !path.is_file() {
            problems.push(format!(
                "{}: listed in the manifest but not on disk — regenerate",
                e.file
            ));
            continue;
        }
        kinds.insert(e.note.split_whitespace().next().unwrap_or("?").to_owned());
        let (title, artist, album) = our_fields(&path);
        for (field, got, want) in [
            ("title", &title, &e.title),
            ("artist", &artist, &e.artist),
            ("album", &album, &e.album),
        ] {
            if got != want {
                problems.push(format!(
                    "{} [{}]: {field} is {got:?}, written as {want:?}",
                    e.file, e.note
                ));
            }
        }
        checked += 1;
    }

    println!(
        "tag matrix: {checked} file(s) checked across {} tag kind(s) ({}), \
         {} problem(s)",
        kinds.len(),
        kinds.iter().cloned().collect::<Vec<_>>().join(", "),
        problems.len()
    );
    for p in problems.iter().take(25) {
        println!("  {p}");
    }
    assert!(
        problems.is_empty(),
        "{} tag(s) did not read back as written — see the list above",
        problems.len()
    );
}

/// The reader must not *invent* fields either. A file whose manifest entry says
/// a field is absent (`null`) must read back as `None`, not as an empty string
/// or a value borrowed from another frame.
#[test]
#[ignore = "needs a generated matrix; run `python3 testdata/generate-tag-matrix.py` first"]
fn absent_fields_stay_absent() {
    let Some(dir) = matrix_dir() else {
        println!("SKIP: no matrix");
        return;
    };
    let manifest = std::fs::read_to_string(dir.join("manifest.json"))
        .expect("manifest.json missing — regenerate the matrix");
    let mut checked = 0usize;
    let mut problems = Vec::new();
    for e in parse_manifest(&manifest) {
        let path = dir.join(&e.file);
        if !path.is_file() {
            continue;
        }
        let (title, artist, album) = our_fields(&path);
        for (field, got, want) in [
            ("title", title, e.title),
            ("artist", artist, e.artist),
            ("album", album, e.album),
        ] {
            if want.is_none() {
                checked += 1;
                if let Some(g) = got {
                    problems.push(format!(
                        "{} [{}]: {field} invented as {g:?}",
                        e.file, e.note
                    ));
                }
            }
        }
    }
    println!(
        "absent-field checks: {checked}, {} problem(s)",
        problems.len()
    );
    for p in &problems {
        println!("  {p}");
    }
    assert!(problems.is_empty(), "{} invented field(s)", problems.len());
}
