# Cue Image Support — CORE (PR1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Make a library scan turn a single-file "cue image" album (one audio file + an external `.cue` or a FLAC-embedded CUESHEET) into virtual tracks baked into the v9 index.

**Architecture:** Core's v9 "Phase 0c" segment pipeline (segmenter seam, uid-carry, `link_cues`, segment emit/read, `Catalog::segment`, `open_track_range`/`SubRange`) is already built and tested. This plan supplies the missing connective code: a `CueRange → SegmentSpec` converter, cue-byte text decoding, a production `Segmenter` that discovers and reads a sidecar `.cue`, a FLAC-embedded CUESHEET reader, and a segmenting scan entry point.

**Tech Stack:** Rust (stable 1.93.1), `soul-audio-import`, `soul-audio-playlist` (`cue::*`), `soul-audio-tags` (FLAC reader), `encoding_rs` + `chardetng` (cue text decoding).

## Global Constraints
- `CARGO_TARGET_DIR=E:/cargo-target/core-cue` in every shell. Run cargo from the worktree root `D:/dev/soulaudio/core-cue`.
- Pinned stable toolchain **1.93.1**. Keep `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, and the `architecture-tests` crate all green.
- Conventional Commits, **no** AI/Claude/Co-Authored-By trailers. Never `--no-verify`; never bypass signing.
- Headless-testable (no GPU, no audio device). Land via a signed squash PR to `soul-audio-core` main (strict up-to-date, required aggregate CI check).
- Boundary policy: **gaps-appended** (`CueFile::ranges` already does this); last track runs to decoded EOF (`end_sample = 0`); the first segment always starts at sample 0 so leading/HTOA audio is never dropped.

## Known interfaces (verified at `4e65a79`)
```rust
// soul-audio-import/src/segments.rs
pub struct SegmentSpec { pub start_sample: u64, pub end_sample: u64 /*0=EOF*/, pub cue_track: u8,
    pub title: String, pub performer: Option<String>, pub flags: u8, pub cue: Option<PathBuf> }
pub struct Segmenter<'a> { pub id: &'a str,
    pub cut: &'a (dyn Fn(&Path, &RawTrack) -> Option<Vec<SegmentSpec>> + Sync) }
impl Segmenter<'static> { pub const NONE: Segmenter<'static>; }
fn valid_segments(specs: &[SegmentSpec]) -> bool; // sorted by start, cue_track strictly rising, disjoint, <2^40, only last end_sample==0
// RawTrack public accessors: path()->&Path, sample_rate()->u32, duration_ms()->u32

// soul-audio-playlist/src/cue.rs
pub fn parse(text: &str) -> Result<CueSheet, CueError>;
pub struct CueSheet { pub title:Option<String>, pub performer:Option<String>, pub songwriter:Option<String>,
    pub catalog:Option<String>, pub genre:Option<String>, pub date:Option<String>, pub comment:Option<String>, pub files: Vec<CueFile> }
pub struct CueFile { pub name: String, pub format: String, pub tracks: Vec<CueTrack> }
impl CueFile { pub fn ranges(&self, sample_rate: u32, total_frames: Option<u64>) -> Vec<CueRange>; }
pub struct CueRange { pub track: usize, pub start_frame: u64, pub frames: Option<u64> }
pub struct CueTrack { pub number: u16, pub kind: String, pub title: Option<String>,
    pub performer: Option<String>, pub songwriter: Option<String>, pub isrc: Option<String>,
    pub start: Option<CueTime>, pub pregap_start: Option<CueTime>, pub extra_indexes: Vec<(u16, CueTime)> }

// soul-audio-catalog: SEGMENT_HTOA: u8 = 2; SEGMENT_PREGAP_IN_PREVIOUS: u8 = 1;
// soul-audio-tags/src/owned.rs: pub fn read_owned<S: SeekSource>(src:&mut S) -> Result<(Tags, StreamFacts), TagError>;
```

---

### Task 1: `CueFile` → `SegmentSpec` converter (pure)

**Files:**
- Create: `crates/soul-audio-import/src/cue_segment.rs`
- Modify: `crates/soul-audio-import/src/lib.rs` (add `mod cue_segment;`)

**Interfaces:**
- Consumes: `soul_audio_playlist::cue::{CueSheet, CueFile, CueRange, CueTrack}`; `crate::segments::SegmentSpec`; `soul_audio_catalog::SEGMENT_HTOA`.
- Produces: `pub(crate) fn file_to_segments(file: &CueFile, sample_rate: u32, cue: Option<PathBuf>) -> Option<Vec<SegmentSpec>>`.

- [ ] **Step 1: Write failing tests** in `cue_segment.rs` `#[cfg(test)]`:
```rust
use soul_audio_playlist::cue;
fn sheet(text: &str) -> cue::CueSheet { cue::parse(text).unwrap() }

#[test]
fn three_tracks_gaps_appended_at_44k() {
    // 2:00 and 4:00 boundaries; 44100*120 = 5_292_000, *240 = 10_584_000
    let s = sheet("FILE \"a.flac\" WAVE\n\
        TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
        TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n\
        TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 04:00:00\n");
    let segs = file_to_segments(&s.files[0], 44_100, None).unwrap();
    assert_eq!(segs.len(), 3);
    assert_eq!((segs[0].start_sample, segs[0].end_sample), (0, 5_292_000));
    assert_eq!((segs[1].start_sample, segs[1].end_sample), (5_292_000, 10_584_000));
    assert_eq!((segs[2].start_sample, segs[2].end_sample), (10_584_000, 0)); // 0 = to EOF
    assert_eq!(segs[0].cue_track, 1);
    assert_eq!(segs[0].title, "One");
}

#[test]
fn htoa_folds_into_track_one_and_sets_flag() {
    let s = sheet("FILE \"a.flac\" WAVE\n\
        TRACK 01 AUDIO\n  INDEX 00 00:00:00\n  INDEX 01 00:02:00\n\
        TRACK 02 AUDIO\n  INDEX 01 02:00:00\n"); // t1 starts at 2s of audio
    let segs = file_to_segments(&s.files[0], 44_100, None).unwrap();
    assert_eq!(segs[0].start_sample, 0, "leading HTOA audio folded into track 1, never dropped");
    assert_eq!(segs[0].flags & soul_audio_catalog::SEGMENT_HTOA, soul_audio_catalog::SEGMENT_HTOA);
}

#[test]
fn missing_title_becomes_track_nn() {
    let s = sheet("FILE \"a.flac\" WAVE\nTRACK 01 AUDIO\n  INDEX 01 00:00:00\n");
    let segs = file_to_segments(&s.files[0], 44_100, None).unwrap();
    assert_eq!(segs[0].title, "Track 01");
}

#[test]
fn no_audio_tracks_returns_none() {
    let s = sheet("FILE \"a.bin\" BINARY\nTRACK 01 MODE1/2352\n  INDEX 01 00:00:00\n");
    assert!(file_to_segments(&s.files[0], 44_100, None).is_none());
}

#[test]
fn boundary_math_at_48k_is_exact() {
    // 48000/75 = 640 samples/frame; 01:00:00 = 60s*75 = 4500 frames -> 2_880_000 samples
    let s = sheet("FILE \"a.flac\" WAVE\n\
        TRACK 01 AUDIO\n  INDEX 01 00:00:00\n\
        TRACK 02 AUDIO\n  INDEX 01 01:00:00\n");
    let segs = file_to_segments(&s.files[0], 48_000, None).unwrap();
    assert_eq!(segs[0].end_sample, 2_880_000);
}
```
- [ ] **Step 2: Run, verify they fail** — `cargo test -p soul-audio-import cue_segment` → FAIL (`file_to_segments` undefined).
- [ ] **Step 3: Implement** `file_to_segments`:
```rust
use std::path::{Path, PathBuf};
use soul_audio_playlist::cue::CueFile;
use soul_audio_catalog::SEGMENT_HTOA;
use crate::segments::SegmentSpec;

/// Convert one cue `FILE`'s audio tracks into a segment table at `sample_rate`,
/// gaps-appended (each track runs to the next track's `INDEX 01`, the last to
/// EOF). The first segment always starts at sample 0 so any leading / hidden
/// (HTOA) audio before track 1's `INDEX 01` is folded into track 1, never
/// dropped (and flagged `SEGMENT_HTOA`). Returns `None` when the file has no
/// playable audio tracks or the resulting table is invalid (caller then keeps
/// the file as one whole-file track).
pub(crate) fn file_to_segments(
    file: &CueFile,
    sample_rate: u32,
    cue: Option<PathBuf>,
) -> Option<Vec<SegmentSpec>> {
    let ranges = file.ranges(sample_rate, None);
    if ranges.is_empty() {
        return None;
    }
    let n = ranges.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let r = &ranges[i];
        let track = &file.tracks[r.track];
        let start_sample = if i == 0 { 0 } else { r.start_frame };
        let end_sample = if i + 1 < n { ranges[i + 1].start_frame } else { 0 };
        let flags = if i == 0 && r.start_frame > 0 { SEGMENT_HTOA } else { 0 };
        let title = track
            .title
            .clone()
            .unwrap_or_else(|| format!("Track {:02}", track.number));
        out.push(SegmentSpec {
            start_sample,
            end_sample,
            cue_track: u8::try_from(track.number).ok()?, // >255 -> bail to whole-file
            title,
            performer: track.performer.clone(),
            flags,
            cue: cue.clone(),
        });
    }
    // Reject a table a malformed sheet could produce (non-ascending starts give
    // a zero-length middle range; duplicate TRACK numbers; etc.) so the file
    // falls back to one whole-file track instead of baking a broken index.
    if crate::segments::valid_segments(&out) {
        Some(out)
    } else {
        None
    }
}
```
- [ ] **Step 4: Expose `valid_segments`** — in `crates/soul-audio-import/src/segments.rs`, change `fn valid_segments` to `pub(crate) fn valid_segments`.
- [ ] **Step 5: Run, verify pass** — `cargo test -p soul-audio-import cue_segment` → all pass. Then `cargo clippy -p soul-audio-import --all-targets -- -D warnings` clean.
- [ ] **Step 6: Commit** — `feat(import): convert a cue FILE's tracks into a segment table`.

---

### Task 2: Cue text decoding (encoding detection)

**Files:**
- Modify: `crates/soul-audio-import/Cargo.toml` (add deps)
- Create: `crates/soul-audio-import/src/cue_decode.rs`
- Modify: `crates/soul-audio-import/src/lib.rs` (`mod cue_decode;`)

**Interfaces:**
- Produces: `pub(crate) fn decode_cue_bytes(bytes: &[u8]) -> String`.

- [ ] **Step 1: Add deps** to `crates/soul-audio-import/Cargo.toml` under `[dependencies]`:
```toml
encoding_rs = "0.8"
chardetng = "0.1"
```
- [ ] **Step 2: Write failing tests** in `cue_decode.rs`:
```rust
#[test]
fn strips_utf8_bom() {
    let mut b = vec![0xEF, 0xBB, 0xBF];
    b.extend_from_slice("TITLE \"Hi\"".as_bytes());
    assert_eq!(decode_cue_bytes(&b), "TITLE \"Hi\"");
}
#[test]
fn decodes_latin1_accents() {
    // "Café" in Windows-1252: 0xE9 = é
    let b = [b'C', b'a', b'f', 0xE9];
    assert_eq!(decode_cue_bytes(&b), "Café");
}
#[test]
fn decodes_shift_jis() {
    // Shift-JIS for "音楽" (ongaku)
    let b = [0x89, 0xB9, 0x8A, 0x79];
    assert_eq!(decode_cue_bytes(&b), "音楽");
}
#[test]
fn plain_ascii_unchanged() {
    assert_eq!(decode_cue_bytes(b"REM GENRE Rock"), "REM GENRE Rock");
}
```
- [ ] **Step 3: Run, verify fail** — `cargo test -p soul-audio-import cue_decode` → FAIL.
- [ ] **Step 4: Implement**:
```rust
/// Decode cue-sheet bytes into text. Cue files carry no charset; real ones are
/// UTF-8 (with or without BOM), Windows-1252/Latin-1, or Shift-JIS. Strip a
/// UTF-8 BOM, try strict UTF-8, else sniff with `chardetng` and decode via
/// `encoding_rs`. Lossy as a last resort so parsing always proceeds.
pub(crate) fn decode_cue_bytes(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(s) = core::str::from_utf8(bytes) {
        return s.to_owned();
    }
    let mut det = chardetng::EncodingDetector::new();
    det.feed(bytes, true);
    let enc = det.guess(None, true);
    let (text, _, _) = enc.decode(bytes);
    text.into_owned()
}
```
- [ ] **Step 5: Run, verify pass**; `cargo clippy -p soul-audio-import --all-targets -- -D warnings`.
- [ ] **Step 6: Check architecture-tests** — `cargo test -p architecture-tests` (the dep-layering / tier manifests). If the two new deps trip a manifest, add them to the allowlist for `soul-audio-import` the same way existing deps are listed (grep the failing test name for the list it checks; `encoding_rs`/`chardetng` are pure-data decoders, std-tier, no I/O). Keep it green.
- [ ] **Step 7: Commit** — `feat(import): decode cue-sheet bytes with charset detection`.

---

### Task 3: Sidecar discovery + production `Segmenter` (external `.cue`)

**Files:**
- Modify: `crates/soul-audio-import/src/cue_segment.rs` (add discovery + `cue_segmenter`)
- Modify: `crates/soul-audio-import/src/lib.rs` (re-export `pub use cue_segment::cue_segmenter;`)
- Test: `crates/soul-audio-import/tests/cue_images.rs` (new integration test, mirrors `tests/segments.rs` harness)

**Interfaces:**
- Consumes: `Segmenter`, `RawTrack` (`path()`, `sample_rate()`), `cue::parse`, `decode_cue_bytes`, `file_to_segments`.
- Produces: `pub fn cue_segmenter() -> Segmenter<'static>`.

- [ ] **Step 1: Write failing integration test** `crates/soul-audio-import/tests/cue_images.rs`, reusing `tests/segments.rs`'s in-memory FLAC builder pattern (copy its `flac(title,album,seed,seconds)` helper, which writes a FLAC with STREAMINFO 44_100 Hz / `total = 44_100*seconds`). Write a sibling `.cue` to the temp dir and scan with `cue_segmenter()`:
```rust
// Harness: write `Img/Album.flac` (300s) + `Img/Album.cue` naming it with 3 tracks.
// Scan with soul_audio_import::scan_incremental_with(root, &prior, 1, &mut |_|{}, soul_audio_import::cue_segmenter())
// Assert: 3 track rows, titles One/Two/Three, track 1 duration == 120s (0..2:00), etc.
#[test] fn an_external_cue_splits_an_image_into_virtual_tracks() { /* ... */ }

// A cue with TWO FILE entries (one per track) is NOT an image -> whole-file track kept.
#[test] fn a_multi_file_cue_is_not_an_image() { /* ... assert 1 whole-file track ... */ }

// Cue FILE name mismatched to the real file resolves by basename/only-audio-file.
#[test] fn a_cue_whose_file_line_has_the_wrong_extension_still_matches() { /* "Album.wav" vs Album.flac */ }

// Garbage / no-TRACK cue -> whole-file fallback.
#[test] fn a_malformed_cue_leaves_a_whole_file_track() { /* ... */ }
```
- [ ] **Step 2: Run, verify fail** — `cargo test -p soul-audio-import --test cue_images` → FAIL (`cue_segmenter` undefined).
- [ ] **Step 3: Implement discovery + segmenter** in `cue_segment.rs`:
```rust
use crate::cue_decode::decode_cue_bytes;
use crate::segments::Segmenter;
use crate::RawTrack;
use soul_audio_playlist::cue;

/// A production segmenter: a single-file album named by a sibling `.cue` (or,
/// later, a FLAC-embedded CUESHEET) becomes virtual tracks. Multi-FILE cues
/// (one file per track) and anything unparseable stay whole-file tracks.
pub fn cue_segmenter() -> Segmenter<'static> {
    Segmenter { id: "cue/1", cut: &cut_cue_image }
}

fn cut_cue_image(path: &Path, raw: &RawTrack) -> Option<Vec<SegmentSpec>> {
    let (sheet, cue_path) = find_sidecar_cue(path)?;      // external .cue only (Task 5 adds embedded)
    // A single-image cue has exactly one FILE; a multi-FILE cue is per-track, not an image.
    if sheet.files.len() != 1 {
        return None;
    }
    file_to_segments(&sheet.files[0], raw.sample_rate(), Some(cue_path))
}

/// Find a `.cue` in `audio`'s folder whose single FILE resolves to `audio`.
fn find_sidecar_cue(audio: &Path) -> Option<(cue::CueSheet, PathBuf)> {
    let dir = audio.parent()?;
    let audio_name = audio.file_name()?.to_string_lossy().to_ascii_lowercase();
    let audio_stem = audio.file_stem()?.to_string_lossy().to_ascii_lowercase();
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(dir).ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cue")))
        .collect();
    candidates.sort();
    for cue_path in candidates {
        let Ok(bytes) = std::fs::read(&cue_path) else { continue };
        let Ok(sheet) = cue::parse(&decode_cue_bytes(&bytes)) else { continue };
        if sheet.files.iter().any(|f| {
            let n = f.name.to_ascii_lowercase();
            n == audio_name
                || std::path::Path::new(&n).file_stem()
                    .is_some_and(|s| s.to_string_lossy().to_ascii_lowercase() == audio_stem)
        }) {
            return Some((sheet, cue_path));
        }
    }
    None
}
```
(If no FILE matches by name but the folder holds exactly one audio file and one cue, accept it — add that fallback inside `find_sidecar_cue` after the loop.)
- [ ] **Step 4: Run, verify pass**; clippy clean.
- [ ] **Step 5: Commit** — `feat(import): segment single-file cue images from a sidecar .cue`.

---

### Task 4: FLAC-embedded CUESHEET reader (soul-audio-tags)

**Files:**
- Modify: `crates/soul-audio-tags/src/vorbis.rs` (handle block type 5; map Vorbis `CUESHEET` comment)
- Modify: `crates/soul-audio-tags/src/owned.rs` (carry the embedded cue on `Tags` or `StreamFacts`)

**Interfaces:**
- Produces: an embedded-cue accessor on the tags output, e.g. `StreamFacts::embedded_cue: Option<EmbeddedCue>` where `EmbeddedCue { tracks: Vec<EmbeddedCueTrack>, cuesheet_tag: Option<String> }`, `EmbeddedCueTrack { number: u8, start_sample: u64 }`. (The binary block gives sample offsets + numbers; titles live only in the `CUESHEET` Vorbis comment, if present.)

- [ ] **Step 1: Write failing unit test** in `vorbis.rs` `#[cfg(test)]` using the crate's FLAC test-builder (grep existing tests for how they synthesize a FLAC with blocks). Build a FLAC with a CUESHEET metadata block (type 5) describing 2 tracks at samples 0 and 2_646_000, plus a lead-out, and assert `read_owned` surfaces `embedded_cue` with those two offsets. Add a second test: a FLAC carrying a Vorbis comment `CUESHEET=<full text cue>` surfaces `cuesheet_tag`.
- [ ] **Step 2: Run, verify fail**.
- [ ] **Step 3: Implement** per RFC 9639 §8.7. In `read_flac`'s block `match`, add arm `5 => read_cuesheet(src, body_len, &mut facts)?`. Parse: 128-byte media catalog number, `u64` lead-in, 1 bit is-CD + 7+258*8 reserved bits, `u8` track count; then per track: `u64` offset (samples), `u8` number, 12-byte ISRC, 1 bit type + 1 bit pre-emphasis + 6+13*8 reserved, `u8` index-point count, then that many (`u64` offset, `u8` index number, 3 reserved bytes). The **last** track (number 170 or 255) is the lead-out — record its offset as total length but not a playable track. Store numbers 1..=99 with their offsets in `facts.embedded_cue`. Also, in `map_vorbis_key`, add a `CUESHEET` arm that stores the comment value into `facts.embedded_cue`'s `cuesheet_tag` (or a side channel merged in `owned.rs`).
- [ ] **Step 4: Run, verify pass**; clippy clean; `cargo test -p soul-audio-tags` whole-crate green (no regression in existing FLAC tests).
- [ ] **Step 5: Commit** — `feat(tags): read the FLAC embedded CUESHEET block and tag`.

---

### Task 5: Embedded path in `cue_segmenter` (precedence sidecar > embedded)

**Files:**
- Modify: `crates/soul-audio-import/src/cue_segment.rs`
- Test: `crates/soul-audio-import/tests/cue_images.rs`

**Interfaces:**
- Consumes: Task 4's `StreamFacts::embedded_cue`; Task 1's converter; `soul_audio_tags::read_owned`.

- [ ] **Step 1: Write failing tests**: an image FLAC with an embedded CUESHEET block **and no sidecar** splits into virtual tracks; when the block has no titles and no `CUESHEET` tag, titles are `Track 01..NN`; when a `CUESHEET` tag is present its titles win; a sidecar `.cue` beside an embedded-cue FLAC takes precedence over the embedded block.
- [ ] **Step 2: Run, verify fail**.
- [ ] **Step 3: Implement**: in `cut_cue_image`, after `find_sidecar_cue` returns `None`, read the file's `embedded_cue` (via `soul_audio_tags::read_owned` on the path, or thread it through from the already-read `RawTrack`/facts if available — check whether the scan already holds facts for this file to avoid a re-read). Build `SegmentSpec`s: offsets from the block; titles from parsing the `cuesheet_tag` text cue (reuse `cue::parse` + `file_to_segments`) when present, else `Track NN`; set `cue: None`. Convert block offsets (already samples) into the same shape (first segment start 0, last end 0).
- [ ] **Step 4: Run, verify pass**; clippy clean.
- [ ] **Step 5: Commit** — `feat(import): segment cue images from an embedded FLAC CUESHEET`.

---

### Task 6: Segmenting scan entry point + end-to-end + arch/docs

**Files:**
- Modify: `crates/soul-audio-import/src/lib.rs` (add `scan_incremental_throttled_with`)
- Test: `crates/soul-audio-import/tests/cue_images.rs` (scan→index→`open_track_range` round trip)
- Modify: `docs/ARCHITECTURE.md` (one line: cue images → virtual tracks at scan time)

**Interfaces:**
- Produces: `pub fn scan_incremental_throttled_with(root, prior, threads, budget, progress, segmenter: Segmenter<'_>) -> io::Result<ScanOutcome>` (mirror `scan_incremental_throttled`, threading the segmenter to `scan_incremental_inner`).

- [ ] **Step 1: Write failing test**: scan a temp image+cue with `scan_incremental_throttled_with(.., cue_segmenter())`, bake the index, open the baked catalog, and for virtual track 2 call `soul_audio_desktop::decoder::open_track_range(path, seg.start_sample, len)` and assert the decoded frame count equals the segment length (reuse `soul-audio-playlist/tests/cue_playback.rs` style assertions). Confirm `scan_incremental_throttled` (NONE) on the same folder yields ONE whole-file track.
- [ ] **Step 2: Run, verify fail** (`scan_incremental_throttled_with` undefined).
- [ ] **Step 3: Implement** the throttled `_with` variant mirroring `scan_incremental_throttled` (same body, pass `segmenter` instead of `Segmenter::NONE` into `scan_incremental_inner`).
- [ ] **Step 4: Run, verify pass**.
- [ ] **Step 5: Full gate** — from worktree root: `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test -p soul-audio-import -p soul-audio-tags -p soul-audio-playlist`, and `cargo test -p architecture-tests`. All green.
- [ ] **Step 6: Docs + commit** — add the ARCHITECTURE.md line and stage the design spec `docs/superpowers/specs/2026-12-03-cue-image-support-design.md`. Commit — `feat(import): segmenting scan entry point for cue images`.

---

## Notes for the executor
- `scan_incremental_throttled`'s exact signature (the `budget`/throttle param) is in `crates/soul-audio-import/src/lib.rs` ~1548 — read it and mirror it verbatim, adding the `Segmenter<'_>` param last.
- The in-memory FLAC builder to copy for integration tests is in `crates/soul-audio-import/tests/segments.rs` (`flac(..)` / `flac_with(..)`), which also shows the `scan_incremental_with` call shape and `prior`/`ScanCache` setup.
- Do not restructure existing files; add new modules (`cue_segment.rs`, `cue_decode.rs`) and extend the FLAC reader in place.
- If `architecture-tests` constrains which crate may parse image/decoder formats, note that cue parsing stays in `soul-audio-playlist`/`soul-audio-import` and the embedded-CUESHEET binary read stays in `soul-audio-tags` (where FLAC is already parsed) — no new crate crosses a tier.
