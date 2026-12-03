# Cue Image Support (`.cue` sheets) — Design

**Goal:** Index, split, and play "cue image" albums end to end — a single album-length
audio file plus a cue sheet (external `.cue` or FLAC-embedded CUESHEET) that marks each
track's boundaries — so the app lists and plays the virtual tracks like any other track.

**Delivery:** two dependency-ordered PRs. **PR1 = CORE** (`soul-audio-core`): a scan turns
a cue image into virtual tracks baked into the v9 index. **PR2 = APP** (`soul-player-ng`):
bump the core pin, wire the scan, carry the segment to playback, show the tracks.

## Background: Phase 0c is mostly already built

The v9 "Phase 0c" seam exists and is tested; the format brief and a code-contract audit
confirm the following are **DONE** in core and only need to be *connected*:

- Segmenter seam `Segmenter { id, cut: &dyn Fn(&Path, &RawTrack) -> Option<Vec<SegmentSpec>> }`,
  with `valid_segments` validation, uid-carry across rescans/moves/cue-edits, and `link_cues`
  (`crates/soul-audio-import/src/segments.rs`).
- Cue text parser `cue::parse(&str) -> Result<CueSheet, CueError>` and
  `CueFile::ranges(sample_rate, total_frames: Option<u64>) -> Vec<CueRange>` — already lenient,
  clamps to EOF, skips data/un-indexed tracks, never backwards
  (`crates/soul-audio-playlist/src/cue.rs`). Handles REM GENRE/DATE/COMMENT, per-track
  TITLE/PERFORMER/ISRC, INDEX 00 (`pregap_start`), multi-`FILE`.
- Index segment emit/validate/read, `CueImage` side-rows, and `Catalog::segment(id) -> Segment`
  (`crates/soul-audio-index`, `crates/soul-audio-catalog`).
- Sample-exact bounded playback `open_track_range(path, start, frames) -> SubRange<OwnedDecoder>`
  + `SubRange` (`crates/soul-audio-desktop/src/decoder.rs`, `crates/soul-audio-core/src/subrange.rs`).
- Scan entry points `scan_incremental_with(.., Segmenter)` and the test harness
  `crates/soul-audio-import/tests/segments.rs` (synthesizes an in-memory FLAC image + a `cut`).

What is **NOT** built, and is this project's work:

- No `CueRange + CueTrack -> SegmentSpec` converter and no production `Segmenter` that reads a
  real cue. `Segmenter::NONE` (no file is an image) is hardcoded by every production scan.
- No text decoding: `cue::parse` takes `&str`, but real cue files are Latin-1/Windows-1252/
  Shift-JIS/UTF-8(±BOM).
- No FLAC-embedded CUESHEET reader: block type 5 and the Vorbis `CUESHEET` comment are skipped
  in `crates/soul-audio-tags/src/vorbis.rs`.
- The app never calls a segmenting scan, never carries a segment on `TrackView`, and never
  branches playback to `open_track_range`.

## PR1 — Core

### 1. `CueRange` → `SegmentSpec` converter (new)
Pure function: given a parsed `CueSheet`, the chosen `CueFile`, the image's `sample_rate`, and
the cue path, produce `Vec<SegmentSpec>`:
- `ranges(sample_rate, None)` yields `(track_index, start_frame, frames)` per audio track
  (last track `frames = None` → `end_sample = 0` = "to EOF"). Map `start_frame -> start_sample`,
  `frames -> end_sample` (`start+frames`, or `0`), `CueTrack.number -> cue_track`.
- `title`: track TITLE, else `"Track {nn:02}"`. `performer`: track PERFORMER, else `None`
  (inherits the image's artist via `virtual_track`). `cue: Some(cue_path)` for a sidecar;
  `None` for embedded.
- Boundary policy: **gaps-appended** (track *k* = `[INDEX 01 of k, INDEX 01 of k+1)`); the last
  track runs to real decoded EOF (`end_sample = 0`). HTOA / `INDEX 00` pregap is preserved by
  the existing `SEGMENT_*` flags, never dropped. Return `None` (whole-file fallback) when the
  sheet is malformed, has no audio tracks, or (see below) is not a single-image cue.

### 2. Cue source discovery + a production `Segmenter` (new)
`cut(path, raw)` for the audio file:
1. **Sidecar**: find a sibling `.cue` in the same folder whose single `FILE` resolves to this
   audio file — exact name, else case-insensitive, else same basename/different extension, else
   (a lone audio + lone cue in the folder) that cue. Read bytes, **decode** (below), `cue::parse`,
   pick the `CueFile` naming this image, convert. **Single-`FILE` images only**: a multi-`FILE`
   cue (one file per track) is not an image → `None` (those remain whole-file tracks).
2. **Embedded** (if no usable sidecar): read the FLAC CUESHEET block for offsets and the Vorbis
   `CUESHEET` comment (full text cue) for titles; convert with `cue: None`. If the block exists
   but no titles are available anywhere, name tracks `"Track {nn:02}"`.
3. Else `None`.

Exposed as `pub fn cue_segmenter() -> Segmenter<'static>` (or an owned builder) so the app hands
it to the scan. Sidecar wins over embedded when both exist.

### 3. Text decoding (new, small)
Decode cue bytes → `String`: strip a UTF-8 BOM; try strict UTF-8; on failure sniff with
`chardetng` and decode via `encoding_rs` (covers Windows-1252 and Shift-JIS/CP932). One helper,
unit-tested on Shift-JIS and Latin-1 fixtures. (Confirm these crates satisfy the arch-test tier
rules; both are permissively licensed, pure-ish, widely used. If a dep is disallowed, fall back
to a minimal built-in UTF-8→Latin-1 path and a Shift-JIS table — but prefer the crates.)

### 4. FLAC-embedded CUESHEET reader (new)
In `crates/soul-audio-tags/src/vorbis.rs`, handle block type `5`: parse the CUESHEET block
(RFC 9639 §8.7 — 128-byte MCN, lead-in u64, is-CD bit, track count, per-track sample offset +
number + ISRC + flags + index points; lead-out track 170/255 = end marker, 0 index points), and
map a Vorbis `CUESHEET` comment to a new owned field. Surface both so the segmenter can read
offsets from the block and titles from the comment. Offsets are already in samples (no 75-fps
conversion needed for the embedded path).

### 5. Scan wiring (new, small)
Add `scan_incremental_throttled_with(.., segmenter)` mirroring `scan_incremental_with`, so the
app's throttled scan can pass a real segmenter. `scan_incremental*` (NONE) stay for callers that
want whole-file behavior.

## PR2 — App (`soul-player-ng`)

1. **Bump the core pin** to PR1's merge commit.
2. **Scan**: call `scan_incremental_throttled_with(.., core::cue_segmenter())` at the host scan
   entry (`crates/soul-player-host`, currently plain `scan_incremental*`).
3. **Carry the segment**: add `segment: Option<TrackSegment>` (start_sample, end_sample, cue_track)
   to `TrackView` (`crates/soul-player-backend/src/types.rs`), populated from `cat.segment(id)` at
   both `Library::views_by` literals (`library.rs` ~1034 and ~1421).
4. **Playback**: branch the open path for segmented tracks to `open_track_range`. Resolve the
   `OwnedDecoder` vs `SubRange<OwnedDecoder>` return mismatch with a `PlaybackDecoder` enum
   (`Whole(OwnedDecoder)` / `Range(SubRange<OwnedDecoder>)`) that forwards the `SeekableDecoder`
   trait, OR a parallel `open_decoder_range` selected at the loader. Decide concretely in the plan;
   default = the enum (keeps concrete types, least churn). The segment's start/frames come from the
   catalog (`Catalog::segment(id)`), never the path (all virtual tracks share one file path).
5. **Display is nearly free**: virtual tracks are real catalog rows, so album/track views list them
   automatically. Verify ordering by `cue_track`/`track_no`; no new UI required for v1. A cue image's
   whole-file row is replaced by its virtual tracks (the segmenter returns a table, so no whole-file
   row is emitted). Playback is gapless within the image (same file; `SubRange` tiles exactly).

## Error handling
- Malformed/partial/no-audio-track cue → `cut` returns `None` → the image stays a single whole-file
  track (audio never dropped).
- Multi-`FILE` cue → `None` (per-track files are already whole-file tracks).
- `FILE` name/extension mismatch → resolve by basename/only-audio-file; sniff actual codec, ignore
  the declared `TYPE`.
- INDEX beyond EOF / zero-or-negative-length tracks → `ranges()` already clamps and drops; the
  converter asserts `valid_segments` (sorted, disjoint, rising `cue_track`).
- Undetectable encoding → best-effort Latin-1 so parsing still proceeds.

## Testing (TDD, e2e) — from the 25-case format matrix
**Core** (reuse `soul-audio-import/tests/segments.rs` FLAC builder + `cue_playback.rs` play harness):
sidecar single-file image N tracks (gaps-appended offsets exact); gaps-prepended (INDEX 00) seam has
no gap/overlap; HTOA preserved; 44.1 k vs 48 k boundary math exact; multi-FILE → whole-file; FILE
name/ext mismatch resolves; INDEX-beyond-EOF clamps; malformed → whole-file fallback; embedded block
without titles → `Track NN`; embedded block + Vorbis `CUESHEET` tag → titles; Shift-JIS / Latin-1 /
UTF-8-BOM decode; REM extensions captured; incremental-rescan uid stability; and a scan→index→
`open_track_range` round-trip asserting decoded region boundaries.
**App** (headless `Runtime` + a `--snap`): a seeded cue-image `MultiCatalog` lists the virtual tracks
in the album; the `TrackView.segment` field is populated; selecting track N opens `open_track_range`
with the right `(start, frames)` and plays only that slice.
Both repos keep fmt / clippy `-D warnings` / architecture-tests / CI green; signed squash PRs.

## Out of scope (v1)
Writing/editing cue sheets; non-FLAC *embedded* cue (APE/WavPack internal cues); exposing HTOA as a
separate selectable "track 00" (preserve its audio within track 1, don't drop it); honoring INDEX
02–99 sub-indexes as track boundaries.
