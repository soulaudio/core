# .soulidx v9: lean layout, move-proof identity, side files (Phase 0a, soul-audio-core)

Status: draft for review · 2026-11-26 · base: soul-audio-core main `ebe37b2`
Inputs: benchmark assessment of v8 (scratchpad `soulidx-assessment.md`, Ryzen 7 7735U, real 2,047-track library +
synthetic 10k/100k/1M), web research on library identity (Roon, Navidrome, beets/filetote, Jellyfin, Plex, CAA),
a survey of 743k Soulseek paths (64k album folders) for side-file conventions.

## 1. Goals
1. **Leanest footprint that scales**: ~~≤ 122 B/track~~ at 1M with every v9 feature present (v8: 225 B/track, 215 MiB);
   ≤ 92 B/track for the device core. A random track stays 1 block on the DAP; a cold 20-row screen ~~≤ 8 blocks~~ (v8: 12).
   (The ≤ 122 B/track and ≤ 8-block figures were set on uniform reader-bench data and are **superseded by the §5
   "Amended 2026-11-27" gate**: ≤ 135 B/track full and a ≤ 16-block cold screen on the realistic synthetic library — the
   single normative statement; ≤ 8 blocks stays gated on the uniform data only.)
2. **Move-proof identity**: a moved/renamed/retagged file keeps its identity, so user data keyed on it survives.
   Unmatched missing tracks become **ghosts** (kept, never auto-purged).
3. **Side files indexed**: scans, PDF booklets, info (txt/nfo/log/cue) and lyrics are records with a kind and a role,
   attached to their album (lyrics: to their track), so UIs, filters and remote clients need no disk walk.
4. **Fast, frugal builds**: re-bake at 1M ≤ 2 s CPU and ≤ 250 MB peak (v8: 6.7 s, 1,007 MB); warm rescan with zero
   changes opens no file and does no per-album discovery work (v8: as slow as a cold scan on HDD); it still lists every
   folder — the cost is bounded by the stamp-gated side cache and the walk-based cover choice, not by folder-mtime gating
   (see §4); MultiCatalog merge ≤ 2 s at 1M/k=4 (v8: 8 s).
5. **Fail loudly at limits** (no silent masking): heap/offset/id overflow is a bake error.

Non-goals (later phases): app consumers re-keyed to uids, Missing-files UI, watcher rename events, organizer journal
writes, server side-file/thumbnail endpoints (0b); scans gallery/viewer, JXL/TIFF decode, thumbnail cache (1);
info panel (2); lyrics display (3); online scrapers (not planned yet); delta/incremental index segments (reserved only).

## 2. Format overview (all little-endian; no_std/no-alloc reader preserved; exact-version reader as today)
- **Header** (fixed, 64 B): magic `SIDX`, `format_version = 9`, `flags`, **id width** `w` (2 or 3 bytes; 3 when any
  entity count > 65,535; a 4-byte width is reserved for > 16,777,215 tracks), `offset width` (4; 5 reserved),
  entity counts, `source_uid: u64` (random per library root, minted once and kept by the scan cache), heap offset/len,
  and the offset + entry count of the **section directory**.
- **Section directory**: entries `{tag: u16, flags: u16, off: u32, len: u32}`. Required sections have fixed tags;
  optional sections are present only when non-empty. Unknown tags are skipped (forward-compatible additive sections
  within v9; a layout change still bumps the version). Replaces the reserved, never-used `extended_off`.
- **String heap**: UTF-8. `StrRef` is **5 B** = u32 off + u8 len (len 255 = escape: real length is a u16 at `off`, string
  follows). Measured max string length 159 B, so the escape is rare.

### 2.1 Required sections
| section | layout | notes |
|---|---|---|
| tracks | fixed rows ≤ **31 B** at w = 3 (28 B as listed + reserve), **baked in Artist→Album→Disc→Track order** (AAT order is the identity permutation) | title StrRef 5; name template u8 (0 = literal name, then StrRef 5 in a sparse `literal names` section); album/artist/folder id (w each); genre u16; disc u8; track_no u16; duration_ms u32; sample-rate code u8; bit depth/channels u8; codec u8; flags u8 (has-embedded-art, has-embedded-lyrics, embedded-lyrics-synced, loudness-present) |
| albums | fixed rows | title, album_artist, year, **first_track, track_count** (replaces album runs), disc_count, **first_disc, first_side, side_count**, art id |
| discs | fixed rows per album disc | disc_no u8, subtitle StrRef (moved off the track row) |
| artists / genres / folders | as v8, folder = **parent id + leaf StrRef** | front-coding NOT used (breaks O(1)) |
| orders | Title, Album, Folder, Genre axes as w-byte ids; locator order = folders sorted by normalized path, names searched within a folder | AAT axis removed (identity) |

**File-name templates**: name template ids encode `{disc-}{NN} - {sanitized title}.{ext}` and a few common variants
(`NN. Title`, `NN Title`, `D-NN Title`); the bake renders the template and stores it only if it **round-trips byte-exactly**
to the real file name, else template 0 = literal StrRef. Sanitization is the organizer's own (shared function), tested
on `:`/`?`/`*`/fullwidth/CJK/trailing-dot names. Expected: ~42 B/track saved.

### 2.2 Optional sections (present only when used)
| section | row | purpose |
|---|---|---|
| uids | u32 per track, same order as tracks | stable track identity within `source_uid` |
| audio keys | 8 B per track | content identity (see §3) |
| mbids | sparse: (track id w, 16 B binary recording MBID) sorted by id; album MBIDs likewise | lookups by MBID; v8 stored 36-char text |
| loudness | 5×i16 (0.01 dB) per analyzed track, sparse by id | v8 spent 20 B on every track |
| side files | 33 B rows sorted by album, + name StrRef | §4 |
| ghosts | ~30 B + name StrRef | §3.4 |
| journal | old/new locator pairs (bounded, last 1,024) | §3.3, informational after apply |
| segments | 2w + 12 B per virtual track, sparse by track id: start_sample u40, end_sample u40 (0 = end of file), cue side file (w: index within the track's album side files, so it never outgrows w; all-ones = none), cue TRACK u8, flags u8 (pregap-in-previous, htoa, data-track-skipped) | cue images (§4.1); present only when the library has image+cue albums |
| delta (reserved) | — | tag reserved; no reader/writer in v9 |

Projected size (synthetic distribution, E): 10k 1.16 MiB · 100k 11.6 MiB · **1M 116 MiB** (all sections) · device core 88 MiB.
Real library: ~95 B/track (v8 203).

## 3. Identity
### 3.1 Keys
- **uid**: u32, minted monotonically per library root (`source_uid`), never reused; global identity = (source_uid, uid).
  The next-uid counter and the uid of every path live in the **ScanCache** (already serialized by the desktop head).
- **audio key** (8 B): kind bit + 63 bits. FLAC: first 8 B of STREAMINFO MD5 when non-zero (free, no decode).
  Otherwise / zero MD5: xxh3-64 over the **audio payload bytes** (tag blocks/ID3/APE/Vorbis comments skipped, so
  retagging never changes it), computed in the same read as tags. Collision math at 1M: 64-bit ≈ 2.7e-8 expected pairs;
  matches always also require equal duration (±1 frame) and, on ties, the closest locator.
- **side-file key**: xxh3-64 of file bytes, computed lazily (only on a candidate match or when a consumer asks).
- **album uid**: u32 from the same counter, minted per album identity (album root + title + MB album id, as today) and
  kept in the ScanCache. On a scan, an album whose identity is new inherits the uid of the vanished album that the
  **majority of its tracks** came from (by track uid); otherwise it gets a fresh uid. So an album folder moved or renamed
  as a whole keeps its uid; a partial move keeps it with the larger part. Consumers key album data by album uid (0b).
  Albums get an optional `album uids` section (u32 per album).

### 3.2 Reconciliation on scan (importer)
1. Walk + stat (as today; every folder is listed on every scan). Path whose stamp (size, mtime) is unchanged → reuse
   cached record, uid, audio key; side-file header facts are reused by stamp too; **no per-album discovery**: covers are
   chosen from the walk's side files (fixes the warm-rescan slowness: a warm rescan opens no file).
2. Changed/new paths are read (tags + audio key in one pass).
3. Leftovers: `missing` (in cache, not on disk) × `new` (on disk, not in cache). Match in order, each a one-to-one
   assignment: (a) **journal** entries from the organizer (exact old→new), (b) audio key + duration, (c) MB recording id
   + duration, (d) same folder + same file stem with a different extension (format change). A match is a **move**:
   new path takes the old uid; a `Moved{uid, old, new}` event is reported.
4. Remaining `missing` become **ghosts**; remaining `new` get fresh uids.
5. A ghost whose key/MBID reappears later is **relinked** (uid restored) by the same matching in later scans.

### 3.3 Move journal
`soul_audio_import::journal::record(root, &[(old_rel, new_rel)])` appends to a small journal file next to the scan cache
(written by our organizer in 0b, by anyone else via the API). The next scan applies it first and truncates it. The baked
`journal` section keeps the last ≤ 1,024 applied moves for remote clients/diagnostics.

### 3.4 Ghosts
Ghost row: uid, audio key, last folder id + name, last-seen timestamp (u32 s), reason (missing / unreadable), title/
artist/album snapshot StrRefs. Ghosts are excluded from every order/axis and from counts; listed via
`Catalog::ghosts()`. Never auto-purged; `purge_ghosts(uids)` and `relink(ghost_uid, path)` are explicit importer APIs.

## 4. Side files
- **Discovery**: during the walk, non-audio files in an album root and its subfolders (scan dirs: `Scans`, `Scan`, `BK`,
  `Booklet`, `Artwork(s)`, `Art`, `Covers`, `Cover`, `Images`, `Pics`, `*dpi*`; disc folders) are attributed to the album
  root (same rule as `album_root`, incl. "Disc CD 01"). Files shared by several albums (common parent) are attributed to
  none (as the organizer's `SharedAlbumRoot`).
- **Kinds**: image (jpg/jpeg/png/webp/gif/bmp/tif/tiff/jxl/avif/heic), pdf, info (txt/nfo/log/cue/m3u/m3u8/accurip/
  sfv/md5/ffp), lyrics (lrc/elrc paired to a track by stem; txt only when stem-paired).
- **Role** (CAA vocabulary): front, back, booklet, medium (disc/cd), tray, obi, spine, inlay/liner, sticker, poster,
  matrix, box, other; from file name keywords + folder (survey frequency: cover, booklet, back, folder, front, obi, tray,
  page, cd/disc, spine, case, insert, sticker, inside, box, poster, matrix, inlay). `folder.*`/`cover.*` → front.
  Info subtype: txt, nfo, eac-log, xld-log, cue (detected by header line). Lyrics: synced flag (has `[mm:ss` tags),
  word-sync flag (`<mm:ss`).
- **Row (33 B)**: album id (w), name StrRef (5, relative to album root), kind u8, role u8, disc u8 (from folder or name),
  size u40, mtime u32 s, content key 8 B (0 = not yet computed), width u16, height u16, format u8 (image) / page count
  (pdf) / track id (lyrics) in a union.
- **Image dimensions** read from headers only (no decode): jpeg SOF, png IHDR, webp VP8/VP8L/VP8X, gif LSD, bmp, tiff
  IFD, jxl SizeHeader. Unknown → 0×0.
- **Classifier** moves from `soul-audio-organize/src/side.rs` into a shared crate module (`soul-audio-tags::side` or a new
  `soul-audio-sidefiles`), used by both the importer and the organizer (one source of truth).
- **Cover choice** (existing `cover.rs`) becomes a query over the walk's side files (the v8 precedence, kept exactly:
  embedded → album-root cover name → album `Scans/Front*` → disc folder cover name → disc `Scans/Front*` → parent cover
  name inside the root; largest wins, equal sizes by upper-cased name as NTFS lists them). It yields ordered candidates,
  one per level with a winner; the bytes are read lazily (`load_covers`, first readable candidate), so the importer no
  longer rescans folders or opens tracks for covers.
- **No folder-mtime gating**: every folder is listed on every scan. Gating (reusing an unchanged audio-less folder's
  listing) was implemented and dropped: it measured +21% slower on a warm walk of the real library, served stale
  side-file stamps, dimensions and cover choices after an in-place rewrite (NTFS does not bump a folder's mtime when a
  file inside is rewritten), and duplicated the per-file side cache. Warm-rescan cost is bounded by the stamp-gated side
  cache (no header re-read) and the walk-based cover choice (no folder rescan, no file open).

### 4.1 Cue images (single-file albums, core issue #57): index support in v9, feature in Phase 0c
Survey: of ~2,500 Soulseek folders with a `.cue`, ~2,225 are per-track rips (cue = informational side file), 90 are
single-file images (69 flac, 18 wav, 2 ape, 1 tta), 174 have 2–3 audio files (often one image per disc).
v9 makes the **format and identity** cue-ready so Phase 0c (parser, encodings, embedded CUESHEET, engine gapless segment
playback, organizer image handling) needs no new format version:
- **Virtual tracks** are ordinary track rows (title/artist/track_no/disc from the cue, duration = segment length) whose
  file is the shared image; a `segments` row gives the sample range. A track without a segments row plays the whole file.
  CD frames are 1/75 s → exact integer sample offsets at 44.1/48/88.2/96/176.4/192 kHz.
- **Locators** become (folder, name, segment): `resolve_locator_at(key, segment)` takes an optional segment number
  (the cue TRACK number; `resolve_locator(key)` = whole-file tracks only); the locator order sorts by (normalized path, segment). All virtual tracks share one literal name StrRef
  (stored once). The image file itself is never also listed as a whole-file track.
- **Identity**: a virtual track's audio key = xxh3(image audio key ‖ start_sample); its uid is minted like any track.
  Reconciliation matches a moved image by the image key, then carries each segment's uid by (image key, start_sample),
  so moving/renaming image+cue keeps every virtual track's identity. Editing the cue so that a start_sample changes makes
  that segment a new identity unless matched by (image key, cue TRACK number) as a fallback.
- **Side files**: the `.cue` row gets subtype `cue-image` (drives tracks; the row's union holds the first virtual track
  id and the count) vs `cue-info` (rip record). Embedded CUESHEET (FLAC block / tag) produces the same segments with no
  cue side file (cue side-file id = none).
- **Scan cache / journal**: cache entries are per file; an image entry stores its parsed segment table (start/end/title
  per segment) and the segment uids, so an unchanged image+cue (both stamps unchanged) is not re-parsed. The journal
  records file moves only; segments follow their file.
- **v9 deliverables (0a)**: segments section writer/reader, segment-aware locators and `resolve_locator`, segment identity
  in reconciliation, cue side-file subtypes, cache fields, and `Catalog::segment(track) -> Option<Segment>`; tested with a
  hand-built segment table (no cue parser yet). **0c deliverables**: cue parsing (TRACK/INDEX 00/01/PERFORMER/TITLE/
  REM GENRE/DATE/ISRC/multiple FILE), text-encoding detection (Shift-JIS/GBK/CP1252), embedded CUESHEET, gapless segment
  playback without decoder reopen, pregap policy (INDEX 00 gap belongs to the previous track; optional HTOA), organizer
  treats image+cue as one unit (album-template name, FILE rewritten by the existing rewriter).

## 5. Build performance
- Sort keys as `(u64 collation prefix, id)` with a tie-break compare, instead of `Vec<Vec<u8>>` per track; parallel sort of
  the 4 axes; streamed writer (sections written as produced, temp file + atomic rename).
- MultiCatalog: k = 1 fast path (no merge); merge via k-way heap over each source's pre-sorted orders using the same u64
  prefixes; StrRef/id packing checks bounds and errors instead of masking.
- _Original uniform-data budgets — **superseded by the Amended 2026-11-27 note below**; kept only as "the numbers above"
  that note refers to._ Benches (`cargo xtask bench-check`, generous margins to avoid flakiness) targeted: 1M bake ≤ 2 s and
  peak ≤ 250 MB (measured with a counting allocator); 100k bake ≤ 250 ms; 1M MultiCatalog k=4 ≤ 2 s; DAP model: cold
  screen ~~≤ 8 blocks~~, random track 1 block; index size per track ~~≤ 125 B~~ at 1M synthetic.
- **Amended 2026-11-27 (user decision): the gate is the realistic synthetic library** (`build::synth`: the assessment's
  distribution — feat. artists, CJK and long titles, multi-disc albums, MBIDs, loudness, side files, ghosts), not the
  uniform reader-bench data the numbers above were set on. On realistic data the uniform-data targets are not
  reachable without format work, so the budgets become:
  - cold 20-row Album screen at 1M: **≤ 16 blocks** (absolute cap) **and never worse than v8 on the same data** —
    v8 was baked once from a v8 port of the generator (base `ad1b171`, identical data fingerprint) and recorded: first
    screen 14, mean over 500 start rows 17.13 (v9: 12 and 14.77); **≤ 8 blocks stays gated on the uniform data**
    (v9: 8, v8: 10);
  - index size: **≤ 135 B/track** at 1M realistic synthetic with every section (measured 124.8; the device core,
    without uids/keys/side files, is reported); the **real library is gated at ≤ 100 B/track** by
    `cargo xtask real-lib-check` (measured 88.3);
  - unchanged: 1M in-memory bake ≤ 3000 ms (2 s × 1.5), 100k ≤ 375 ms, streamed 1M peak ≤ 250 MB, 1M k=4 merge
    ≤ 3000 ms, random track ≤ 1.1 blocks; added: k=1 merge ≤ 250 ms, warm rescan opens 0 files / reads 0 side headers,
    to-file bake byte-equal to the in-memory one (loose 15 s limit).
  - `bench-check` is its own CI job (pushes and PRs to `main`), not part of `cargo xtask ci`.

## 6. API changes (consumers: ng in Phase 0b, firmware)
- `Catalog`: `track_uid(id)`, `audio_key(id)`, `segment(id)`, `id_for_uid(uid)` (binary search over a uid→id permutation section),
  `mbid(id)`, `disc(album, n)`, `side_files(album)`, `lyrics_for(track)`, `ghosts()`; `track_count()` excludes ghosts.
  TrackIds remain dense positions (AAT order) and are **not stable across bakes**: persistent references must use uids.
- Importer: `ScanOutcome` gains `moves`, `ghosts`, `relinked`; `journal::record`; `purge_ghosts`, `relink`.
- MultiCatalog: packs (source, uid) for persistent refs; StrRef packing errors on overflow.

## 7. Migration
v8 indexes read as empty (exact-version), as today; the desktop re-scans. First v9 scan: the v8-era ScanCache has paths
but no uids/keys, so every file gets a fresh uid and its audio key is computed once (keys come with the tag read).
Consumers migrate path-keyed data to uids in 0b using the scan's path→uid map (exposed by the outcome).

## 8. Testing
- RED-first unit tests per section (layout sizes pinned with compile-time asserts; round-trip bake→read for every field;
  width 2 vs 3; StrRef escape; templates round-trip incl. exceptions; overflow errors).
- Reconciliation e2e on temp dirs: rename, move across folders, move + retag, retag only, format change (flac→ogg same
  stem), duplicate audio (two equal files), ghost then reappear (relink), journal-driven move, organizer-style album move.
- Side files: survey-derived fixture tree (Scans/BK/Artwork, obi/tray/booklet names, jxl/tif headers, eac log, cue,
  synced lrc, shared parent → unattributed, disc folders).
- Real-library check: bake E:\audio-library (read-only) and assert size/track ≤ 100 B, all 139 side files attributed,
  52 albums.
- Benchmarks with budgets (§5) in CI; no_std/no-alloc reader stays covered by the existing no_alloc tests.

## 9. Dependencies
`twox-hash` 2.1 (XXH3-64, **MIT**; `xxhash-rust` is BSL-1.0, which `deny.toml` does not allow) for audio/side-file keys, std side only; image header parsing is
hand-written (no decoder deps in core). No new deps in the no_std reader.

## 10. Risks
- Template sanitization drift across taggers → literal fallback guarantees correctness; only savings vary.
- AAT record order makes TrackIds unstable → all persistent consumers must move to uids (0b) before ng ships v9.
- Hashing audio payload for non-FLAC adds read cost on first v9 scan (one extra pass over audio bytes, I/O bound);
  mitigated by reading in the same open as tags and only for new/changed files.
- Side-file walking adds stat calls (from the listing itself); warm rescans stay cheap through stamp-gated header reads and
  the walk-based cover choice (folder-mtime gating was measured slower and stale, §4).
