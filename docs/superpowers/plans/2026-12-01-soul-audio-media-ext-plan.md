# soul-audio-media Phase-2 Enablement Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking. Each task is executed by a FRESH implementer with ZERO prior context — every step carries the exact code it needs.

**Goal:** Add two minimal, additive capabilities to the merged `soul-audio-media` crate — an art-SOURCE provenance signal on `MediaFrame`, and a custom-art identity/migration model (`AlbumKey` + app-aligned on-disk stems + rekey) — plus a sealed one-shot local-image decode helper.

**Architecture:** `retrieve` already KNOWS where each image came from; this threads an `ArtSource` enum from `retrieve` → the decode `Completion` → `mem` (co-stored beside the `Image`) → `MediaFrame.source`, deriving a total `is_real_art()` predicate that stays correct on fresh-decode, warm-mem-hit, and cold-disk-hit paths WITHOUT any disk-format change (generated art is never disk-cached, so a disk-served thumb is always real). The custom store adopts the app's exact filename scheme (`albumuid-…` / `albumid-<fnv1a64>` / `artist-…`) and switches `open` to a directory scan so existing app-written covers are recognized in place, with `rekey_custom`/`copy_custom` for uid re-bakes.

**Tech Stack:** Rust (core 1.93.1, edition 2024, MSRV 1.85), the `image` + `jxl` crates (already present), `anyhow`, `tempfile` (dev). No GPU — `Image` is raw `{ w, h, rgba }`. Headless, `std`-only.

## Global Constraints

Every task's requirements implicitly include this section. Copy these values verbatim; do not paraphrase.

- **Build/test shell:** `CARGO_TARGET_DIR=E:/cargo-target/core-media-ext` MUST be set in EVERY shell. All commands run from the worktree root `D:/dev/soulaudio/core-media-ext`.
  - bash: prefix each command, e.g. `CARGO_TARGET_DIR=E:/cargo-target/core-media-ext cargo test -p soul-audio-media`.
  - PowerShell: run `$env:CARGO_TARGET_DIR='E:/cargo-target/core-media-ext'` once per shell first, then the `cargo` command.
- **Toolchain:** core 1.93.1, MSRV **1.85** — no API stabilized after 1.85. (`Option::is_none_or` (1.82) and let-chains (edition 2024) ARE allowed and already used in-crate.)
- **Safety:** keep `#![forbid(unsafe_code)]` at the top of every file that already has it (`custom.rs`, `store.rs`). Add NO `unsafe`.
- **Lints:** `cargo fmt --all` clean AND `cargo clippy -p soul-audio-media --all-targets -- -D warnings` clean after every task (no warnings, not just no errors).
- **Dependencies:** `cargo deny check` clean and **add NO new dependency** — especially not `dirs` (Phase 1 removed it for an MPL-2.0 transitive). Any filesystem path comes from `MediaConfig`, never resolved in-crate.
- **Sealing:** `sealed_media` and `sealed_reader` (in `crates/architecture-tests/tests/`) and the rest of `architecture-tests` stay green. Do not call `image::load_from_memory(`, `image::ImageReader::new(`, or `jxl::api::JxlDecoder::new(` anywhere outside `soul-audio-media`/`soul-audio-artbake`; inside this crate they are already allowed. Do not write `COVER_STEMS` (cover ranking stays in `soul_audio_tags::side::best_cover`).
- **Fixed magic values (from the spec — use exactly):**
  - FNV-1a64: offset basis `0xcbf2_9ce4_8422_2325`, prime `0x0000_0100_0000_01b3` (`0x100000001b3`).
  - Album stems: `AlbumKey::Uid` → `format!("albumuid-{source_uid:016x}-{album_uid:08x}")`; `AlbumKey::Path(k)` → `format!("albumid-{:016x}", fnv1a64(k))`; artist → `format!("artist-{}", slug(name))` (unchanged).
  - Caps already in-crate (do not change): `retrieve::MAX_ART_BYTES` = 40 MiB; `custom::COVER_MAX_BYTES` = 16 MiB; `decode::MAX_DECODE_BYTES` = 64 MiB.
- **`disk.rs` is UNTOUCHED** by this PR (the disk-hit totality invariant deliberately avoids a disk-format change).
- **Git:** Conventional Commits (`feat(media): …`, `test(media): …`, `refactor(media): …`, `docs(media): …`). NO AI/Claude/"Co-Authored-By"/"Generated with" lines. NEVER `--no-verify`. NEVER disable or bypass commit signing. One commit per task (the final step).
- **TDD per task:** write the failing test, RUN it and confirm it fails for the expected reason, write the minimal implementation, RUN the tests green, then commit. Never write implementation before its red test.
- **Regression rule:** every task MUST end with the FULL existing media suite green: `cargo test -p soul-audio-media`. Several Phase-1 tests need updating for the `MediaFrame.source` field, the `retrieve` return-type change, the `mem` signature change, and the `MediaEntity::Album` shape change — these are called out explicitly in the task that causes them. Updating a Phase-1 test to the new shape is part of that task, not a regression.

---

## File Structure

Seven production files are touched; `disk.rs` and all other modules are untouched.

| File | Responsibility | Touched by |
|------|----------------|-----------|
| `crates/soul-audio-media/src/request.rs` | Public request/result model. Adds `enum ArtSource`, `MediaFrame.source` + `is_real_art()`, `enum AlbumKey`, reshapes `MediaEntity::Album`. | Tasks 1, 5 |
| `crates/soul-audio-media/src/retrieve.rs` | Per-request byte retrieval. Returns `Resolved { produced, source }`; per-arm source; embedded-vs-external split; `AlbumKey` mapping in the `Custom` arm. | Tasks 2, 5 |
| `crates/soul-audio-media/src/mem.rs` | Byte-budgeted LRU of decoded images. Co-stores `Option<ArtSource>` beside each `Image`. | Task 3 |
| `crates/soul-audio-media/src/store.rs` | `MediaStore` facade. Threads `ArtSource` through `Completion`/`schedule`/`finish`/`get`/`try_disk`; `AlbumKey` mapping; adds `rekey_custom`/`copy_custom`. | Tasks 1, 2, 3, 4, 5, 7 |
| `crates/soul-audio-media/src/custom.rs` | On-disk custom-art store. `AlbumKey` keying; app-aligned stems + `fnv1a64`; directory-scan `open` (drops `index.tsv`); `rekey`/`copy`. | Tasks 5, 6, 7 |
| `crates/soul-audio-media/src/decode.rs` | Decode arbitrary bytes to RGBA. Adds sealed `pub fn decode_local_image`. | Task 8 |
| `crates/soul-audio-media/src/lib.rs` | Crate root / re-exports. Re-exports `decode_local_image`; doc-status refresh. | Tasks 8, 9 |

**Task ↔ extension map:** Tasks 1–4 = Extension 1 (art-source signal). Tasks 5–7 = Extension 2 (identity + migration + rekey). Task 8 = secondary (crop-preview decode). Task 9 = cross-cutting (migration/compat proof + docs + full green gate).

**Compile-ordering note (important):** `mem.rs`, `retrieve.rs`, and `MediaFrame` are already consumed by `store.rs`. Each task that changes a shared signature ALSO updates `store.rs`'s immediate call sites minimally (passing `None` / a provisional value) so the crate stays green at that task's commit; the REAL threading lands in Task 4. This is spelled out per task.

---

## Task 1: `ArtSource` enum, `MediaFrame.source` field, `is_real_art()`

**Files:**
- Modify: `crates/soul-audio-media/src/request.rs` (add `ArtSource`, add `MediaFrame.source`, add `is_real_art()`, update the one test that constructs `MediaFrame`)
- Modify: `crates/soul-audio-media/src/store.rs` (add `source: None,` to all seven `MediaFrame { .. }` literals so it compiles — provisional until Task 4)

**Interfaces:**
- Produces:
  - `pub enum ArtSource { Embedded, External, Remote, Custom, Generated }` with `#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]`.
  - `MediaFrame { pub full: Option<Image>, pub placeholder: Option<Image>, pub source: Option<ArtSource> }`.
  - `pub fn MediaFrame::is_real_art(&self) -> bool`.
- Consumes: nothing (first task).

**Phase-1 test that needs updating:** `request.rs::tests::display_size_and_image_carry_the_expected_fields` (its `MediaFrame { full, placeholder }` literal gains `source: None`).

- [ ] **Step 1: Write the failing test** — append to `request.rs`'s `#[cfg(test)] mod tests`:

```rust
#[test]
fn is_real_art_is_total_across_fresh_mem_and_disk_paths() {
    let img = Image {
        w: 1,
        h: 1,
        rgba: vec![0, 0, 0, 255],
    };
    // Fresh/mem real art: full present, source a real variant.
    let real = MediaFrame {
        full: Some(img.clone()),
        placeholder: None,
        source: Some(ArtSource::Embedded),
    };
    assert!(real.is_real_art());
    // Cold disk hit: full present, source None (provenance byte not on disk) -> still real.
    let disk = MediaFrame {
        full: Some(img.clone()),
        placeholder: None,
        source: None,
    };
    assert!(disk.is_real_art(), "a disk-served thumb is real even with no source byte");
    // Generated fallback: full present but source Generated -> NOT real art.
    let generated = MediaFrame {
        full: Some(img.clone()),
        placeholder: None,
        source: Some(ArtSource::Generated),
    };
    assert!(!generated.is_real_art());
    // Nothing decoded yet -> not real.
    let empty = MediaFrame {
        full: None,
        placeholder: None,
        source: None,
    };
    assert!(!empty.is_real_art());
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p soul-audio-media is_real_art_is_total_across_fresh_mem_and_disk_paths`
Expected: FAIL to COMPILE — `ArtSource` not found, and `MediaFrame` has no field `source` / no method `is_real_art`.

- [ ] **Step 3: Add `ArtSource`** — insert after the `Tier` enum in `request.rs`:

```rust
/// Where a resolved image came from. The app reads this to tell REAL art
/// (anything but `Generated`) from the deterministic generated fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArtSource {
    /// A track's embedded front picture.
    Embedded,
    /// An external cover file next to the track / in an art subdir.
    External,
    /// A `RemoteMediaSource` fetch (cover or side).
    Remote,
    /// A user-set override from the `CustomStore`.
    Custom,
    /// A deterministic generated PNG — NOT real art.
    Generated,
}
```

- [ ] **Step 4: Add the `source` field + `is_real_art()`** — replace the existing `MediaFrame` struct definition in `request.rs`:

```rust
/// A progressively-ready decode result: the placeholder is available near
/// instantly (ThumbHash or a blur), `full` fills in once the real decode (or
/// cache hit) completes. `source` carries `full`'s provenance once known.
#[derive(Clone, Debug)]
pub struct MediaFrame {
    pub full: Option<Image>,
    pub placeholder: Option<Image>,
    /// `Some(..)` once `full`'s provenance is known (a fresh decode or a warm
    /// mem hit). `None` on a cold disk hit (the provenance byte is not retained
    /// on disk) and on placeholder-only frames — `is_real_art()` stays correct
    /// regardless.
    pub source: Option<ArtSource>,
}

impl MediaFrame {
    /// Total real-vs-generated predicate, correct on EVERY path (fresh decode,
    /// warm mem hit, cold disk hit). A present `full` whose source is not
    /// `Generated` is real art; generated art ALWAYS carries `Some(Generated)`,
    /// and generated art is never disk-cached, so a disk hit (source `None`)
    /// is always real.
    #[must_use]
    pub fn is_real_art(&self) -> bool {
        self.full.is_some() && self.source != Some(ArtSource::Generated)
    }
}
```

- [ ] **Step 5: Fix the Phase-1 `MediaFrame` test literal** — in `request.rs::tests::display_size_and_image_carry_the_expected_fields`, change the `MediaFrame` construction to:

```rust
        let frame = MediaFrame {
            full: Some(img.clone()),
            placeholder: None,
            source: None,
        };
```

- [ ] **Step 6: Make `store.rs` compile** — add `source: None,` as the final field to ALL SEVEN `MediaFrame { .. }` constructions in `store.rs`. They take one of two shapes; every occurrence gets `source: None,`:

```rust
// shape A (has a full):
MediaFrame {
    full: Some(img),
    placeholder: /* existing expr */,
    source: None,
}
// shape B (no full yet):
MediaFrame {
    full: None,
    placeholder: /* existing expr */,
    source: None,
}
```

The seven sites, by function: `get` (mem hit, shape A), `resolve` (inflight branch, shape B), `resolve` (tail return, shape B), `try_disk` (shape A), `finish` (stale-guard early return, shape B), `finish` (`Ready::Failed`, shape B), `finish` (`Ready::Image`, shape A). (These `source: None` values are provisional; Task 4 sets the real source on the `get`/`finish`/`try_disk` sites.)

- [ ] **Step 7: Run the test to verify it passes**

Run: `cargo test -p soul-audio-media`
Expected: PASS — all existing tests plus `is_real_art_is_total_across_fresh_mem_and_disk_paths`.

- [ ] **Step 8: Lint**

Run: `cargo fmt --all` then `cargo clippy -p soul-audio-media --all-targets -- -D warnings`
Expected: no warnings.

- [ ] **Step 9: Commit**

```bash
git add crates/soul-audio-media/src/request.rs crates/soul-audio-media/src/store.rs
git commit -m "feat(media): add ArtSource and MediaFrame.source with is_real_art()"
```

---

## Task 2: Thread the source out of `retrieve` (`Resolved`, per-arm, embedded/external split)

**Files:**
- Modify: `crates/soul-audio-media/src/retrieve.rs` (add `Resolved`; change `retrieve` return type; per-arm source; `cover_bytes`/`track_cover` report embedded-vs-external; update all 8 inline tests)
- Modify: `crates/soul-audio-media/src/store.rs` (one line: `schedule` unwraps `.produced` — provisional until Task 4)

**Interfaces:**
- Consumes: `ArtSource` (Task 1).
- Produces:
  - `pub(crate) struct Resolved { pub produced: Produced, pub source: ArtSource }`.
  - `pub(crate) fn retrieve(req, want, max_px, lib, remote, custom) -> Resolved` (same params, new return).
  - Private helpers now carrying source: `cover_bytes(path: &Path) -> Option<(Vec<u8>, String, ArtSource)>`, `track_cover(lib, track, want) -> Resolved`.

**Phase-1 tests that need updating (ALL 8 in `retrieve.rs`):** `generated_request_renders_a_decodable_png`, `album_cover_resolves_the_external_file`, `track_cover_resolves_the_external_file_when_no_embedded_art`, `track_cover_resolves_embedded_art`, `scan_returns_the_indexed_scan_image`, `unknown_or_missing_requests_fail`, `remote_arms_resolve_when_the_album_is_not_local`, `custom_override_returns_the_stored_bytes`. Each must match on `retrieve(...).produced` instead of the bare `Produced`, and the non-`Failed` ones additionally assert the expected `source` (table below).

- [ ] **Step 1: Write the failing test** — append to `retrieve.rs`'s `#[cfg(test)] mod tests`:

```rust
#[test]
fn retrieve_reports_the_art_source_per_arm() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = build_library(tmp.path());
    let custom = CustomStore::open(tmp.path().join("custom"));
    let remote = Remote::empty();

    // Generated -> Generated.
    assert_eq!(
        retrieve(&MediaRequest::Generated(1), want(), 128, &lib, &remote, &custom).source,
        ArtSource::Generated
    );
    // Album A's track has no embedded art -> external cover.png -> External.
    let ext_id = track_id(&lib, UID_A);
    assert_eq!(
        retrieve(&MediaRequest::TrackCover(ext_id), want(), 256, &lib, &remote, &custom).source,
        ArtSource::External
    );
    // Album B's track carries an embedded picture -> Embedded.
    let emb_id = track_id(&lib, UID_B);
    assert_eq!(
        retrieve(&MediaRequest::TrackCover(emb_id), want(), 256, &lib, &remote, &custom).source,
        ArtSource::Embedded
    );
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p soul-audio-media retrieve_reports_the_art_source_per_arm`
Expected: FAIL to COMPILE — `retrieve(...).source` does not exist (`retrieve` returns `Produced`), `ArtSource` not imported.

- [ ] **Step 3: Add `ArtSource` to the imports** — in `retrieve.rs`, change the request import:

```rust
use crate::request::{ArtSource, DisplaySize, MediaEntity, MediaRequest};
```

- [ ] **Step 4: Add `Resolved` + a constructor helper** — insert just below the imports / above `retrieve` in `retrieve.rs`:

```rust
/// A [`retrieve`] result plus WHERE the image came from. `source` is meaningful
/// whenever `produced` is not `Failed`; on `Failed` it carries the inert
/// `ArtSource::Generated` default (store.rs never reads it for a failure).
pub(crate) struct Resolved {
    pub produced: Produced,
    // Read by store.rs's `schedule` in Task 4.
    #[allow(dead_code)]
    pub source: ArtSource,
}

/// Pair a `Produced` with its resolved source.
fn resolved(produced: Produced, source: ArtSource) -> Resolved {
    Resolved { produced, source }
}
```

(The `#[allow(dead_code)]` on `source` is REMOVED in Task 4 once store.rs reads it. It is required now because Task 2's only caller — store.rs — unwraps `.produced` and ignores `.source`, which would trip `-D warnings` on a never-read field.)

- [ ] **Step 5: Change `retrieve` to return `Resolved`** — replace the whole `pub(crate) fn retrieve(...) -> Produced { match req { ... } }` body. New signature returns `Resolved`; each arm wraps its source:

```rust
pub(crate) fn retrieve(
    req: &MediaRequest,
    want: DisplaySize,
    max_px: u32,
    lib: &soul_audio_library::Library,
    remote: &dyn RemoteMediaSource,
    custom: &crate::custom::CustomStore,
) -> Resolved {
    match req {
        MediaRequest::Generated(seed) => resolved(encoded_png(*seed, max_px, want), ArtSource::Generated),

        MediaRequest::TrackCover(track) => track_cover(lib, *track, want),

        MediaRequest::AlbumCover {
            source_uid,
            album_uid,
        } => match lib.album_id_for(*source_uid, *album_uid) {
            Some(album) => match lib.read(|repo| repo.albums().track(album, 0)) {
                Ok(rep) => track_cover(lib, rep, want),
                Err(_) => resolved(Produced::Failed, ArtSource::Generated),
            },
            None => resolved(
                remote_encoded(remote.fetch_cover(*source_uid, *album_uid, max_px), want),
                ArtSource::Remote,
            ),
        },

        MediaRequest::ArtistAvatar { cover_id, seed } => {
            let found = track_cover(lib, *cover_id, want);
            match found.produced {
                Produced::Failed => match seed {
                    Some(s) => resolved(encoded_png(*s, max_px, want), ArtSource::Generated),
                    None => resolved(Produced::Failed, ArtSource::Generated),
                },
                _ => found,
            }
        }

        MediaRequest::Scan {
            source_uid,
            album_uid,
            index,
        } => match lib.album_id_for(*source_uid, *album_uid) {
            Some(album) => resolved(scan_local(lib, album, *index, want), ArtSource::External),
            None => resolved(
                remote_encoded(remote.fetch_side(*source_uid, *album_uid, *index), want),
                ArtSource::Remote,
            ),
        },

        MediaRequest::Custom(entity) => {
            let path = match entity {
                MediaEntity::Album {
                    source_uid,
                    album_uid,
                } => custom.album_path(*source_uid, *album_uid),
                MediaEntity::Artist(name) => custom.artist_path(name),
            };
            match path.and_then(|p| read_art_file(&p)) {
                Some((bytes, mime)) => resolved(encoded(bytes, mime, want), ArtSource::Custom),
                None => resolved(Produced::Failed, ArtSource::Generated),
            }
        }
    }
}
```

(The `Custom` arm still matches `MediaEntity::Album { source_uid, album_uid }` — the `AlbumKey` reshape is Task 5.)

- [ ] **Step 6: Make `cover_bytes` / `track_cover` report embedded-vs-external** — replace the two existing functions in `retrieve.rs`:

```rust
/// A track's displayed cover as a [`Resolved`]: embedded front picture
/// (`Embedded`), else an external cover file (`External`), else `Failed`.
fn track_cover(lib: &soul_audio_library::Library, track: u32, want: DisplaySize) -> Resolved {
    let Some(track_path) = lib.path_of(track) else {
        return resolved(Produced::Failed, ArtSource::Generated);
    };
    match cover_bytes(&track_path) {
        Some((bytes, mime, source)) => resolved(encoded(bytes, mime, want), source),
        None => resolved(Produced::Failed, ArtSource::Generated),
    }
}

/// A track's cover bytes AND which source won: embedded front picture
/// (`Embedded`) if present, else an external cover file (`External`).
fn cover_bytes(track_path: &Path) -> Option<(Vec<u8>, String, ArtSource)> {
    if let Some((bytes, mime)) = embedded_cover(track_path) {
        return Some((bytes, mime, ArtSource::Embedded));
    }
    let p = external_cover(track_path)?;
    let (bytes, mime) = read_art_file(&p)?;
    Some((bytes, mime, ArtSource::External))
}
```

- [ ] **Step 7: Keep `store.rs` compiling** — in `store.rs::schedule`, the inner closure binds `retrieve(...)`; unwrap `.produced` (Task 4 captures the full `Resolved`). Change:

```rust
                let produced = {
                    let guard = lock(&custom);
                    retrieve(&req, size, max_px, &lib, &*remote, &guard).produced
                };
```

- [ ] **Step 8: Update the 8 Phase-1 `retrieve` tests** — in `retrieve.rs::tests`, add `ArtSource` to the test import:

```rust
    use crate::request::{ArtSource, DisplaySize, MediaEntity, MediaRequest};
```

Then in each test, bind the result and match on `.produced` (and, for the non-failure tests, assert `.source`). The uniform edit: where a test did `let got = retrieve(...); match got { Produced::Encoded { .. } => ... }`, change to `let got = retrieve(...); assert_eq!(got.source, ArtSource::<Expected>); match got.produced { Produced::Encoded { .. } => ... }`. Where a test did `matches!(retrieve(...), Produced::Failed)`, change to `matches!(retrieve(...).produced, Produced::Failed)`. Expected `source` per test:

| Test | `source` to assert |
|------|--------------------|
| `generated_request_renders_a_decodable_png` | `ArtSource::Generated` |
| `album_cover_resolves_the_external_file` | `ArtSource::External` |
| `track_cover_resolves_the_external_file_when_no_embedded_art` | `ArtSource::External` |
| `track_cover_resolves_embedded_art` | `ArtSource::Embedded` |
| `scan_returns_the_indexed_scan_image` | `ArtSource::External` |
| `custom_override_returns_the_stored_bytes` | `ArtSource::Custom` |
| `remote_arms_resolve_when_the_album_is_not_local` | cover arm `ArtSource::Remote`; side arm `ArtSource::Remote` |
| `unknown_or_missing_requests_fail` | (none — only `.produced` is `Failed`; change each `matches!` to `.produced`) |

- [ ] **Step 9: Run the tests to verify they pass**

Run: `cargo test -p soul-audio-media`
Expected: PASS — `retrieve_reports_the_art_source_per_arm` plus all updated Phase-1 tests.

- [ ] **Step 10: Lint**

Run: `cargo fmt --all` then `cargo clippy -p soul-audio-media --all-targets -- -D warnings`
Expected: no warnings (the `#[allow(dead_code)]` on `Resolved.source` suppresses the never-read-field lint).

- [ ] **Step 11: Commit**

```bash
git add crates/soul-audio-media/src/retrieve.rs crates/soul-audio-media/src/store.rs
git commit -m "feat(media): retrieve returns Resolved carrying the art source"
```

---

## Task 3: `mem.rs` co-stores `Option<ArtSource>` beside each `Image`

**Files:**
- Modify: `crates/soul-audio-media/src/mem.rs` (`ByteLru` value tuple grows a source slot; `get`/`insert` signatures; update 3 inline tests)
- Modify: `crates/soul-audio-media/src/store.rs` (three call sites: `get` destructure, `try_disk` insert, `finish` insert — provisional `None`/`_` until Task 4)

**Interfaces:**
- Consumes: `ArtSource` (Task 1).
- Produces:
  - `ByteLru::get(&mut self, k: &K) -> Option<(Image, Option<ArtSource>)>`.
  - `ByteLru::insert(&mut self, k: K, img: Image, source: Option<ArtSource>, size_bytes: usize)`.
  - `remove` and `new` signatures UNCHANGED.

**Phase-1 tests that need updating (all 3 in `mem.rs`):** `insert_over_budget_evicts_the_lru_entry_and_keeps_the_other`, `get_touches_the_entry_so_the_untouched_one_is_evicted_instead`, `remove_drops_the_entry_and_reclaims_its_bytes` — each `insert(k, img, bytes)` gains the `None` source arg: `insert(k, img, None, bytes)`. (The `get(..).is_some()/.is_none()` assertions are unaffected — they operate on the `Option` wrapper.)

- [ ] **Step 1: Write the failing test** — append to `mem.rs`'s `#[cfg(test)] mod tests`:

```rust
#[test]
fn get_returns_the_co_stored_source() {
    use crate::request::ArtSource;
    let mut lru = ByteLru::<u32>::new(100);
    lru.insert(1, img(1, 1), Some(ArtSource::Generated), 4);
    lru.insert(2, img(1, 1), None, 4);
    assert_eq!(
        lru.get(&1).map(|(_, s)| s),
        Some(Some(ArtSource::Generated)),
        "a cached generated cover reports Some(Generated) on a mem hit"
    );
    assert_eq!(
        lru.get(&2).map(|(_, s)| s),
        Some(None),
        "a cached disk-sourced image reports None"
    );
    assert!(lru.get(&3).is_none());
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p soul-audio-media get_returns_the_co_stored_source`
Expected: FAIL to COMPILE — `insert` takes 3 args not 4, and `get` returns `Option<Image>` not a tuple.

- [ ] **Step 3: Grow the value tuple + `insert`/`get`** — in `mem.rs`, add the import and edit the struct + methods:

```rust
use crate::request::{ArtSource, Image};
```

```rust
#[allow(dead_code)]
pub(crate) struct ByteLru<K: Eq + Hash + Clone> {
    map: HashMap<K, (Image, Option<ArtSource>, usize)>,
    order: VecDeque<K>, // front = least recently used
    bytes: usize,
    budget: usize,
}
```

Replace `get`:

```rust
    #[allow(dead_code)]
    pub(crate) fn get(&mut self, k: &K) -> Option<(Image, Option<ArtSource>)> {
        if let Some((img, source, _)) = self.map.get(k) {
            let img = img.clone();
            let source = *source;
            self.touch(k);
            Some((img, source))
        } else {
            None
        }
    }
```

Replace `insert`:

```rust
    #[allow(dead_code)]
    pub(crate) fn insert(&mut self, k: K, img: Image, source: Option<ArtSource>, size_bytes: usize) {
        if let Some((_, _, old)) = self.map.remove(&k) {
            self.bytes -= old;
            self.order.retain(|x| x != &k);
        }
        self.bytes += size_bytes;
        self.map.insert(k.clone(), (img, source, size_bytes));
        self.order.push_back(k);
        while self.bytes > self.budget && self.order.len() > 1 {
            if let Some(evict) = self.order.pop_front()
                && let Some((_, _, b)) = self.map.remove(&evict)
            {
                self.bytes -= b;
            }
        }
    }
```

Update `remove`'s destructure (value tuple is now 3-wide):

```rust
    #[allow(dead_code)]
    pub(crate) fn remove(&mut self, k: &K) {
        if let Some((_, _, b)) = self.map.remove(k) {
            self.bytes -= b;
            self.order.retain(|x| x != k);
        }
    }
```

- [ ] **Step 4: Update the 3 Phase-1 `mem` tests** — add the `None` source arg to every `insert` call in `mem.rs::tests` (e.g. `lru.insert(1, img(1, 1), 6);` → `lru.insert(1, img(1, 1), None, 6);`). Leave all `get`/`bytes`/`remove` assertions as-is.

- [ ] **Step 5: Keep `store.rs` compiling** — update the three `mem` call sites in `store.rs` (provisional; Task 4 wires real source):
  - In `get`, the mem-hit branch — destructure the tuple, keep `source: None` on the returned frame for now:

```rust
        if let Some((img, _source)) = self.mem.borrow_mut().get(&ck) {
            return MediaFrame {
                full: Some(img),
                placeholder: self.cached_placeholder(&ck),
                source: None,
            };
        }
```

  - In `try_disk`, the insert gains `None`:

```rust
        self.mem
            .borrow_mut()
            .insert(ck.clone(), img.clone(), None, size_bytes);
```

  - In `finish`'s `Ready::Image` arm, the insert gains `None`:

```rust
                self.mem
                    .borrow_mut()
                    .insert(ck.clone(), img.clone(), None, size_bytes);
```

- [ ] **Step 6: Run the tests to verify they pass**

Run: `cargo test -p soul-audio-media`
Expected: PASS.

- [ ] **Step 7: Lint**

Run: `cargo fmt --all` then `cargo clippy -p soul-audio-media --all-targets -- -D warnings`
Expected: no warnings.

- [ ] **Step 8: Commit**

```bash
git add crates/soul-audio-media/src/mem.rs crates/soul-audio-media/src/store.rs
git commit -m "feat(media): ByteLru co-stores the art source beside each image"
```

---

## Task 4: Thread `ArtSource` through `store.rs` (`Completion`/`schedule`/`finish`/`get`/`try_disk`)

**Files:**
- Modify: `crates/soul-audio-media/src/store.rs` (`Completion` tuple grows `ArtSource`; `schedule` captures `resolved.source`; `pump`/`finish` carry it; `get` reads it from mem; `try_disk` returns `None`; add tests)
- Modify: `crates/soul-audio-media/src/retrieve.rs` (remove the `#[allow(dead_code)]` on `Resolved.source` — now read)

**Interfaces:**
- Consumes: `ArtSource`, `MediaFrame.source`, `is_real_art()` (Task 1); `Resolved { produced, source }` (Task 2); `ByteLru::get -> Option<(Image, Option<ArtSource>)>` + `insert(.., source, ..)` (Task 3).
- Produces (crate-internal):
  - `type Completion = (CacheKey, Ready, Option<Vec<u8>>, Option<u64>, ArtSource);`
  - `fn finish(&self, ck, ready, hash, content, source: ArtSource) -> MediaFrame`.

**Phase-1 tests:** none change shape; existing store tests keep passing (they read `.full`/`.placeholder`). New tests are added.

- [ ] **Step 1: Write the failing tests** — append to `store.rs`'s `#[cfg(test)] mod tests` (reuses the module's `store_over`, `build_library`, `track_id`, `drive`, `big`):

```rust
/// A Thumb-tier request size (<= 512 device px) so the decode IS disk-cached.
fn thumb() -> DisplaySize {
    DisplaySize {
        px: 128.0,
        scale: 1.0,
    }
}

#[test]
fn fresh_decode_and_warm_mem_hit_carry_the_resolved_source() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let custom = tempfile::tempdir().unwrap();
    let store = store_over(root.path(), cache.path(), custom.path());
    // Album A: no embedded art -> external cover.png -> External.
    let req = MediaRequest::TrackCover(track_id(&store.lib, UID_A));

    let _ = store.get(req.clone(), big());
    let fresh = drive(&store, &req);
    assert_eq!(fresh.source, Some(ArtSource::External), "fresh decode carries the source");
    assert!(fresh.is_real_art());

    let hit = store.get(req, big());
    assert!(hit.full.is_some(), "second get is a warm mem hit");
    assert_eq!(hit.source, Some(ArtSource::External), "source survives in mem");
    assert!(hit.is_real_art());
}

#[test]
fn an_embedded_cover_reports_source_embedded() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let custom = tempfile::tempdir().unwrap();
    let store = store_over(root.path(), cache.path(), custom.path());
    let req = MediaRequest::TrackCover(track_id(&store.lib, UID_B));
    let _ = store.get(req.clone(), big());
    let frame = drive(&store, &req);
    assert_eq!(frame.source, Some(ArtSource::Embedded));
    assert!(frame.is_real_art());
}

#[test]
fn a_cached_generated_cover_stays_not_real_art_on_a_mem_hit() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let custom = tempfile::tempdir().unwrap();
    let store = store_over(root.path(), cache.path(), custom.path());
    let req = MediaRequest::Generated(0xA5A5_1234);

    let _ = store.get(req.clone(), big());
    let fresh = drive(&store, &req);
    assert_eq!(fresh.source, Some(ArtSource::Generated));
    assert!(!fresh.is_real_art());

    let hit = store.get(req, big());
    assert!(hit.full.is_some());
    assert_eq!(hit.source, Some(ArtSource::Generated), "a cached generated cover keeps Some(Generated)");
    assert!(!hit.is_real_art(), "it must NOT flip to real art from mem");
}

#[test]
fn cold_disk_hit_reports_real_art_with_unknown_source() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let custom = tempfile::tempdir().unwrap();
    // Store 1 persists a Thumb to the shared disk cache, then is dropped.
    let req = {
        let store = store_over(root.path(), cache.path(), custom.path());
        let r = MediaRequest::TrackCover(track_id(&store.lib, UID_A));
        let _ = store.get(r.clone(), thumb());
        let _ = drive(&store, &r);
        r
    };
    // A fresh store over the SAME cache dir: the first get is a cold DISK hit.
    let store2 = store_over(root.path(), cache.path(), custom.path());
    let frame = store2.get(req, thumb());
    let img = frame.full.expect("a disk hit serves the thumb immediately");
    assert!(img.w > 0 && img.h > 0);
    assert_eq!(frame.source, None, "a disk-served thumb drops the provenance byte");
    assert!(frame.is_real_art(), "but a disk-served thumb is still real art");
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p soul-audio-media fresh_decode_and_warm_mem_hit_carry_the_resolved_source`
Expected: FAIL — `frame.source` is `None` (store.rs still hardcodes `source: None`); `assert_eq!(fresh.source, Some(ArtSource::External))` fails. (`ArtSource` is not yet imported into `store.rs`, so this may fail to compile first — Step 3 fixes the import.)

- [ ] **Step 3: Import `ArtSource` into `store.rs`** — extend the request import:

```rust
use crate::request::{
    ArtSource, CacheKey, DisplaySize, Image, MediaEntity, MediaFrame, MediaRequest, Tier,
};
```

- [ ] **Step 4: Grow `Completion`** — in `store.rs`, change the type alias and its doc:

```rust
/// A decode that finished on the pool, waiting to be pumped. The trailing
/// [`ArtSource`] is the provenance `retrieve` resolved for this request, stored
/// beside the image in `mem` and set on the returned `MediaFrame`. On a
/// `Ready::Failed` completion it is the inert `ArtSource::Generated` default and
/// is never read.
type Completion = (CacheKey, Ready, Option<Vec<u8>>, Option<u64>, ArtSource);
```

- [ ] **Step 5: Capture the source in `schedule`** — replace the closure body's retrieve+decode section (the part Task 2 left as `.produced`) with:

```rust
            let completion = std::panic::catch_unwind(AssertUnwindSafe(move || {
                let resolved = {
                    let guard = lock(&custom);
                    retrieve(&req, size, max_px, &lib, &*remote, &guard)
                };
                let source = resolved.source;
                match decode_to_rgba(resolved.produced, max_px) {
                    Some((w, h, rgba)) => {
                        let hash = persist_thumb(&disk, tier, w, h, &rgba, disk_key);
                        (ck, Ready::Image(Image { w, h, rgba }), hash, content, source)
                    }
                    None => (ck, Ready::Failed, None, content, source),
                }
            }))
            .unwrap_or((ck_for_panic, Ready::Failed, None, content, ArtSource::Generated));
```

- [ ] **Step 6: Carry the source through `pump` + `finish`** — in `pump`, destructure the 5-tuple and pass `source` to `finish`:

```rust
                Some((ck, ready, hash, content, source)) => {
                    let req = ck.0.clone();
                    let frame = self.finish(ck, ready, hash, content, source);
                    out.push((req, frame));
                }
```

Change `finish`'s signature and the `Ready::Image` arm so the source is co-stored in mem AND set on the frame; the stale and `Failed` arms keep `source: None`:

```rust
    fn finish(
        &self,
        ck: CacheKey,
        ready: Ready,
        hash: Option<Vec<u8>>,
        content: Option<u64>,
        source: ArtSource,
    ) -> MediaFrame {
        self.inflight.borrow_mut().remove(&ck);
        let fresh = self.stamps.borrow().get(&ck.0).copied() == Some(content);
        if !fresh {
            return MediaFrame {
                full: None,
                placeholder: self.cached_placeholder(&ck),
                source: None,
            };
        }
        match ready {
            Ready::Failed => {
                self.failed.borrow_mut().insert(ck.clone());
                MediaFrame {
                    full: None,
                    placeholder: self.cached_placeholder(&ck),
                    source: None,
                }
            }
            Ready::Image(img) => {
                let size_bytes = (img.w as usize * img.h as usize * 4).max(4);
                if let Some(hash) = &hash {
                    self.build_placeholder(&ck, hash);
                }
                self.mem
                    .borrow_mut()
                    .insert(ck.clone(), img.clone(), Some(source), size_bytes);
                let placeholder = self.cached_placeholder(&ck);
                MediaFrame {
                    full: Some(img),
                    placeholder,
                    source: Some(source),
                }
            }
        }
    }
```

- [ ] **Step 7: Read the source back on a mem hit** — in `get`, use the co-stored source:

```rust
        if let Some((img, source)) = self.mem.borrow_mut().get(&ck) {
            return MediaFrame {
                full: Some(img),
                placeholder: self.cached_placeholder(&ck),
                source,
            };
        }
```

- [ ] **Step 8: `try_disk` returns `None` source** — the Task-3 provisional `insert(.., None, ..)` and `source: None` on the returned `MediaFrame` are already correct (a disk-served thumb has no provenance byte). Confirm `try_disk` ends with:

```rust
        Some(MediaFrame {
            full: Some(img),
            placeholder,
            source: None,
        })
```

- [ ] **Step 9: Remove the now-obsolete `allow` in `retrieve.rs`** — delete the `#[allow(dead_code)]` line above `pub source: ArtSource` in the `Resolved` struct (store.rs now reads it). The field becomes:

```rust
pub(crate) struct Resolved {
    pub produced: Produced,
    /// Read by store.rs's `schedule` to tag the completion.
    pub source: ArtSource,
}
```

- [ ] **Step 10: Run the tests to verify they pass**

Run: `cargo test -p soul-audio-media`
Expected: PASS — the four new Task-4 tests plus all existing tests.

- [ ] **Step 11: Lint**

Run: `cargo fmt --all` then `cargo clippy -p soul-audio-media --all-targets -- -D warnings`
Expected: no warnings.

- [ ] **Step 12: Commit**

```bash
git add crates/soul-audio-media/src/store.rs crates/soul-audio-media/src/retrieve.rs
git commit -m "feat(media): thread art source through completion, mem and MediaFrame"
```

---

## Task 5: `AlbumKey` identity model — reshape `MediaEntity::Album` and ripple through code + tests

**Files:**
- Modify: `crates/soul-audio-media/src/request.rs` (add `enum AlbumKey`; change `MediaEntity::Album { .. }` → `Album(AlbumKey)`; update test)
- Modify: `crates/soul-audio-media/src/retrieve.rs` (`Custom` arm `AlbumKey` mapping; update `custom_override_returns_the_stored_bytes` test)
- Modify: `crates/soul-audio-media/src/store.rs` (`custom_path`/`set_custom`/`clear_custom` arms; update `set_custom_album_art_…` test)
- Modify: `crates/soul-audio-media/src/custom.rs` (album methods take `&AlbumKey`; `album_stem(&AlbumKey)` with a PROVISIONAL `Path` stem; update 5 tests)

**Interfaces:**
- Produces:
  - `pub enum AlbumKey { Uid { source_uid: u64, album_uid: u32 }, Path(String) }` with `#[derive(Clone, Debug, PartialEq, Eq, Hash)]`.
  - `pub enum MediaEntity { Album(AlbumKey), Artist(String) }`.
  - `CustomStore::set_album(&mut self, key: &AlbumKey, src: &Path) -> bool`, `album_path(&self, key: &AlbumKey) -> Option<PathBuf>`, `clear_album(&mut self, key: &AlbumKey)`.
- Consumes: nothing new from earlier tasks (independent of Ext-1).

**Phase-1 tests that need updating:**
- `request.rs::tests::media_entity_distinguishes_album_and_artist`
- `retrieve.rs::tests::custom_override_returns_the_stored_bytes` (both the `set_album(SRC, UID_A, ..)` call and the `MediaEntity::Album { .. }` request)
- `store.rs::tests::set_custom_album_art_is_reflected_and_differs_from_the_derived_cover` (two `MediaEntity::Album { .. }` constructions)
- `custom.rs::tests`: `set_album_then_path_resolves_to_an_existing_file`, `clear_album_removes_it`, `a_set_album_cover_survives_a_reload`, `two_sources_same_album_uid_do_not_collide`, `rejects_a_non_image_extension_and_leaves_no_cover` (all use numeric `(1, 5)` album pairs)

- [ ] **Step 1: Write the failing test** — append to `request.rs`'s `#[cfg(test)] mod tests`:

```rust
#[test]
fn album_key_distinguishes_uid_from_path_identity() {
    let uid = MediaEntity::Album(AlbumKey::Uid {
        source_uid: 1,
        album_uid: 2,
    });
    let path = MediaEntity::Album(AlbumKey::Path("src/Artist/Album".into()));
    assert_ne!(uid, path, "a uid album and a path-identity album are distinct");
    assert_eq!(
        uid.clone(),
        MediaEntity::Album(AlbumKey::Uid {
            source_uid: 1,
            album_uid: 2,
        })
    );
    assert_ne!(uid, MediaEntity::Artist("x".into()));
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p soul-audio-media album_key_distinguishes_uid_from_path_identity`
Expected: FAIL to COMPILE — `AlbumKey` not found; `MediaEntity::Album` is a struct variant, not a tuple variant.

- [ ] **Step 3: Add `AlbumKey` and reshape `MediaEntity`** — in `request.rs`, replace the `MediaEntity` enum with:

```rust
/// How an album is identified for custom-art storage. Mirrors the app's
/// `AlbumIdentity`: a durable `.soulidx` uid pair, OR an app-supplied path key
/// for an ephemeral source (`source_uid == 0`, no minted uid). Core never
/// COMPUTES a `Path` key (that needs catalog/path knowledge it must not pull
/// in) — the app passes the string.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AlbumKey {
    Uid { source_uid: u64, album_uid: u32 },
    Path(String),
}

/// An entity the custom-art store can hold a user-set override for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MediaEntity {
    Album(AlbumKey),
    Artist(String),
}
```

- [ ] **Step 4: Fix the `request.rs` Phase-1 test** — in `media_entity_distinguishes_album_and_artist`, replace the two `MediaEntity::Album { source_uid: 1, album_uid: 2 }` literals with `MediaEntity::Album(AlbumKey::Uid { source_uid: 1, album_uid: 2 })`.

- [ ] **Step 5: Reshape `CustomStore`'s album API** — in `custom.rs`, add the import and change `album_stem` + the three album methods:

```rust
use crate::request::AlbumKey;
```

Replace `album_stem`:

```rust
/// The file stem an album's cover is stored under.
///
/// NOTE (provisional): the `Uid` prefix and the `Path` encoding are finalized to
/// the app's on-disk scheme (`albumuid-…` / `albumid-<fnv1a64>`) in Task 6. This
/// task only reshapes the key TYPE; the bytes-on-disk scheme change is Task 6.
fn album_stem(key: &AlbumKey) -> String {
    match key {
        AlbumKey::Uid {
            source_uid,
            album_uid,
        } => format!("album-{source_uid:016x}-{album_uid:08x}"),
        AlbumKey::Path(k) => format!("albumpath-{}", slug(k)),
    }
}
```

Replace the three album methods:

```rust
    /// Set the album identified by `key`'s custom cover from the image file
    /// `src`. Returns `true` iff applied.
    pub fn set_album(&mut self, key: &AlbumKey, src: &Path) -> bool {
        self.set_cover(album_stem(key), src)
    }

    /// The album identified by `key`'s custom cover path, or `None` if unset.
    pub fn album_path(&self, key: &AlbumKey) -> Option<PathBuf> {
        self.cover_path(&album_stem(key))
    }

    /// Clear the album identified by `key`'s custom cover.
    pub fn clear_album(&mut self, key: &AlbumKey) {
        self.clear_cover(&album_stem(key));
    }
```

- [ ] **Step 6: Map `AlbumKey` in `retrieve.rs`'s `Custom` arm** — change the `MediaEntity::Album` match in `retrieve`:

```rust
            let path = match entity {
                MediaEntity::Album(key) => custom.album_path(key),
                MediaEntity::Artist(name) => custom.artist_path(name),
            };
```

- [ ] **Step 7: Map `AlbumKey` in `store.rs`** — update the three match sites:

`custom_path`:

```rust
    fn custom_path(&self, entity: &MediaEntity) -> Option<PathBuf> {
        let custom = lock(&self.custom);
        match entity {
            MediaEntity::Album(key) => custom.album_path(key),
            MediaEntity::Artist(name) => custom.artist_path(name),
        }
    }
```

`set_custom` (the inner match):

```rust
            match &entity {
                MediaEntity::Album(key) => custom.set_album(key, source),
                MediaEntity::Artist(name) => custom.set_artist(name, source),
            }
```

`clear_custom` (the inner match):

```rust
            match &entity {
                MediaEntity::Album(key) => custom.clear_album(key),
                MediaEntity::Artist(name) => custom.clear_artist(name),
            }
```

- [ ] **Step 8: Update the remaining Phase-1 tests** — apply these mechanical shape fixes:
  - `custom.rs::tests`: replace every `store.set_album(s, a, &src)` with `store.set_album(&AlbumKey::Uid { source_uid: s, album_uid: a }, &src)`, every `store.album_path(s, a)` with `store.album_path(&AlbumKey::Uid { source_uid: s, album_uid: a })`, every `store.clear_album(s, a)` with `store.clear_album(&AlbumKey::Uid { source_uid: s, album_uid: a })`. (`AlbumKey` is in scope via `use super::*;` → `crate::request::AlbumKey`; if not, add `use crate::request::AlbumKey;` to the test module.) The five affected tests are listed above.
  - `retrieve.rs::tests::custom_override_returns_the_stored_bytes`: change `custom.set_album(SRC, UID_A, &src)` → `custom.set_album(&AlbumKey::Uid { source_uid: SRC, album_uid: UID_A }, &src)`, and the request `MediaEntity::Album { source_uid: SRC, album_uid: UID_A }` → `MediaEntity::Album(AlbumKey::Uid { source_uid: SRC, album_uid: UID_A })`. Add `AlbumKey` to that module's `use crate::request::{...}` line.
  - `store.rs::tests::set_custom_album_art_is_reflected_and_differs_from_the_derived_cover`: change both `MediaEntity::Album { source_uid: SRC, album_uid: UID_A }` → `MediaEntity::Album(AlbumKey::Uid { source_uid: SRC, album_uid: UID_A })`. `AlbumKey` reaches the test via `use super::*` → the top-level `crate::request::{... }` import must include `AlbumKey`; add it there.

- [ ] **Step 9: Run the tests to verify they pass**

Run: `cargo test -p soul-audio-media`
Expected: PASS — `album_key_distinguishes_uid_from_path_identity` plus all reshaped Phase-1 tests.

- [ ] **Step 10: Lint**

Run: `cargo fmt --all` then `cargo clippy -p soul-audio-media --all-targets -- -D warnings`
Expected: no warnings.

- [ ] **Step 11: Commit**

```bash
git add crates/soul-audio-media/src/request.rs crates/soul-audio-media/src/retrieve.rs crates/soul-audio-media/src/store.rs crates/soul-audio-media/src/custom.rs
git commit -m "feat(media): key custom album art by AlbumKey (uid or path identity)"
```

---

## Task 6: `custom.rs` app-aligned stems + `fnv1a64` + directory-scan `open` (drop `index.tsv`)

**Files:**
- Modify: `crates/soul-audio-media/src/custom.rs` (finalize `album_stem` to the app scheme; add `fnv1a64`; add a `load` directory scan; drop `load_index`/`write_index` and their calls; update module doc + one test comment; add recognize-in-place test)

**Interfaces:**
- Consumes: `AlbumKey` (Task 5).
- Produces (crate-internal):
  - `fn fnv1a64(s: &str) -> u64`.
  - `fn load(root: &Path) -> HashMap<String, PathBuf>` (replaces `load_index`).
  - Final stems: `AlbumKey::Uid` → `albumuid-{src:016x}-{uid:08x}`, `AlbumKey::Path(k)` → `albumid-{fnv1a64(k):016x}`.
  - `set_cover`/`clear_cover` no longer write an index (file-on-disk is the persistence).

**Phase-1 test touched:** `a_set_album_cover_survives_a_reload` — still PASSES (the scan finds the on-disk file), but its inline comment `"index.tsv was persisted and reloaded"` must be corrected to reflect the scan.

- [ ] **Step 1: Write the failing test** — append to `custom.rs`'s `#[cfg(test)] mod tests` (proves app-written files are recognized in place with NO `index.tsv`):

```rust
#[test]
fn recognizes_an_app_written_cover_in_place_without_an_index() {
    let root = tempfile::tempdir().unwrap();
    // Simulate the app's on-disk layout: a uid cover and a path-identity cover
    // written directly, with NO index.tsv present.
    let uid = AlbumKey::Uid {
        source_uid: 0xABCD_0000_0000_0001,
        album_uid: 42,
    };
    let uid_stem = format!("albumuid-{:016x}-{:08x}", 0xABCD_0000_0000_0001_u64, 42_u32);
    fs::write(root.path().join(format!("{uid_stem}.jpg")), b"bytes under the cap").unwrap();

    let path_key = "ephemeral/Artist/Album".to_string();
    let path = AlbumKey::Path(path_key.clone());
    let path_stem = format!("albumid-{:016x}", fnv1a64(&path_key));
    fs::write(root.path().join(format!("{path_stem}.png")), b"bytes under the cap").unwrap();

    let store = CustomStore::open(root.path().to_path_buf());
    let uid_hit = store.album_path(&uid).expect("uid cover recognized in place");
    assert!(uid_hit.exists());
    assert_eq!(uid_hit.file_stem().unwrap().to_str().unwrap(), uid_stem);
    let path_hit = store.album_path(&path).expect("path-identity cover recognized in place");
    assert!(path_hit.exists());
    assert_eq!(path_hit.file_stem().unwrap().to_str().unwrap(), path_stem);
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p soul-audio-media recognizes_an_app_written_cover_in_place_without_an_index`
Expected: FAIL — `fnv1a64` not found (compile), and once that is added the stems still read `album-…`/`albumpath-…` (Task-5 provisional), so `album_path` returns `None`.

- [ ] **Step 3: Add `fnv1a64`** — insert into `custom.rs` (near `slug`):

```rust
/// FNV-1a 64-bit hash of `s`, byte-identical to the app's `album_identity_key`
/// hashing so a path-identity cover written by the app is recognized in place.
/// Spec-fixed constants: offset basis `0xcbf29ce484222325`, prime `0x100000001b3`.
fn fnv1a64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
```

- [ ] **Step 4: Finalize `album_stem` to the app scheme** — replace the provisional `album_stem` from Task 5:

```rust
/// The file stem an album's cover is stored under — byte-for-byte the app's
/// scheme so existing covers are recognized IN PLACE (no re-link). A uid pair
/// is fixed-width hex (injective across sources); an ephemeral path identity is
/// the FNV-1a64 of the app-supplied key. Core no longer uses the bare `album-`
/// prefix, so it never collides with the app's legacy `album-<slug>` title files.
fn album_stem(key: &AlbumKey) -> String {
    match key {
        AlbumKey::Uid {
            source_uid,
            album_uid,
        } => format!("albumuid-{source_uid:016x}-{album_uid:08x}"),
        AlbumKey::Path(k) => format!("albumid-{:016x}", fnv1a64(k)),
    }
}
```

- [ ] **Step 5: Replace the index load with a directory scan** — in `custom.rs`, delete `load_index` and `write_index` entirely, and add `load`:

```rust
/// Load the store by SCANNING `root` (not an index): map each `<stem>.<ext>`
/// cover file to its path. Skips a stray `index.tsv`, in-flight `*.partial`
/// copies, and — because it never recurses — the app's `legacy-*` backup subdirs
/// (directories, not files). Newest mtime wins a duplicate stem. This reads the
/// app's existing `albumuid-*` / `albumid-*` / `artist-*` files directly and
/// drops the Phase-1 `stem<TAB>ext` index (which conflicted with the app's own
/// `index.tsv` format).
fn load(root: &Path) -> HashMap<String, PathBuf> {
    use std::time::SystemTime;
    let mut known: HashMap<String, PathBuf> = HashMap::new();
    let mut best: HashMap<String, SystemTime> = HashMap::new();
    let Ok(read) = fs::read_dir(root) else {
        return known;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue; // directories (incl. legacy-* backups) are skipped
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name == INDEX_FILE {
            continue; // a stray legacy index.tsv is not a cover
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if ext == PARTIAL_EXT {
            continue; // an in-flight copy, swept separately
        }
        if !COVER_EXTS.contains(&ext.to_ascii_lowercase().as_str()) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if best.get(stem).is_none_or(|&prev| mtime >= prev) {
            best.insert(stem.to_string(), mtime);
            known.insert(stem.to_string(), path);
        }
    }
    known
}
```

- [ ] **Step 6: Point `open` at the scan + drop the index writes** — change `open`:

```rust
    pub fn open(root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&root);
        sweep_partials(&root);
        let known = load(&root);
        Self { root, known }
    }
```

In `set_cover`, delete the `write_index(&self.root, &self.known);` line (the copied file on disk IS the persistence). In `clear_cover`, replace the `if self.known.remove(stem).is_some() { write_index(...); }` block with a bare removal:

```rust
    fn clear_cover(&mut self, stem: &str) {
        remove_by_stem(&self.root, stem);
        self.known.remove(stem);
    }
```

Keep the `INDEX_FILE` const (now used only by `load`'s skip check) — update its doc comment to: `/// A stray legacy index.tsv, skipped by the directory scan (core no longer reads or writes it).` Keep `PARTIAL_EXT`, `sweep_partials`, `copy_into_place`, `remove_by_stem`, `remove_by_stem_except`.

- [ ] **Step 7: Correct the module doc + the stale test comment** — in `custom.rs`:
  - Update the module-level doc block that describes `index.tsv` as the source of truth: replace the `index.tsv` layout line and the `CustomStore::open` paragraph with a note that the store loads by a directory SCAN of `<root>` (newest-stem-wins), that the file on disk is the persistence, and that `legacy-*` subdirs and a stray `index.tsv` are ignored. Remove the "Deferred (YAGNI …)" paragraph's claims that `AlbumKey`/`rekey`/`copy` are deferred (they land in Tasks 5/7).
  - In `a_set_album_cover_survives_a_reload`, change the `.expect("index.tsv was persisted and reloaded")` message to `.expect("the scan finds the on-disk cover on reload")`.

- [ ] **Step 8: Run the tests to verify they pass**

Run: `cargo test -p soul-audio-media`
Expected: PASS — `recognizes_an_app_written_cover_in_place_without_an_index` plus all custom-store tests (set/clear/reload/two-sources still green under the scan).

- [ ] **Step 9: Lint**

Run: `cargo fmt --all` then `cargo clippy -p soul-audio-media --all-targets -- -D warnings`
Expected: no warnings (no dead `load_index`/`write_index`).

- [ ] **Step 10: Commit**

```bash
git add crates/soul-audio-media/src/custom.rs
git commit -m "feat(media): adopt the app cover filename scheme and scan-based load"
```

---

## Task 7: `rekey_custom` / `copy_custom` (in-dir rename / crash-safe copy, never-overwrite, forget)

**Files:**
- Modify: `crates/soul-audio-media/src/custom.rs` (private `rekey`/`copy` on stems; public `rekey_album`/`rekey_artist`/`copy_album`/`copy_artist`; add CustomStore-level tests)
- Modify: `crates/soul-audio-media/src/store.rs` (public `rekey_custom`/`copy_custom`; add a MediaStore-level test)

**Interfaces:**
- Consumes: `AlbumKey`, `MediaEntity` (Task 5); the scan-based store (Task 6).
- Produces:
  - `CustomStore::rekey_album(&mut self, old: &AlbumKey, new: &AlbumKey) -> std::io::Result<bool>` (+ `rekey_artist`, `copy_album`, `copy_artist`).
  - `MediaStore::rekey_custom(&self, old: MediaEntity, new: MediaEntity) -> anyhow::Result<bool>` (+ `copy_custom`).
  - Semantics: returns `Ok(false)` when nothing is stored under `old` OR when `new` already has a cover (NEVER overwrites); on success moves/copies the file to the `new` stem, updates `known`, and (at the store level) `forget`s BOTH `Custom` requests.

- [ ] **Step 1: Write the failing tests** — append to `custom.rs`'s `#[cfg(test)] mod tests`:

```rust
#[test]
fn rekey_album_moves_the_cover_and_never_overwrites() {
    let root = tempfile::tempdir().unwrap();
    let src_dir = tempfile::tempdir().unwrap();
    let mut store = CustomStore::open(root.path().to_path_buf());
    let old = AlbumKey::Uid { source_uid: 1, album_uid: 5 };
    let new = AlbumKey::Uid { source_uid: 1, album_uid: 9 };
    let src = write_src(src_dir.path(), "a.jpg");
    assert!(store.set_album(&old, &src));

    assert!(store.rekey_album(&old, &new).unwrap(), "a rename applies");
    assert!(store.album_path(&old).is_none(), "the old stem is gone");
    let moved = store.album_path(&new).expect("the new stem resolves");
    assert!(moved.exists());

    // Setting old again then rekeying onto the occupied new must NOT overwrite.
    let src2 = write_src(src_dir.path(), "b.png");
    assert!(store.set_album(&old, &src2));
    assert!(!store.rekey_album(&old, &new).unwrap(), "never overwrite an occupied new stem");
    assert!(store.album_path(&old).is_some(), "the old cover is left intact");
    assert!(store.album_path(&new).is_some(), "the new cover is left intact");
}

#[test]
fn copy_album_duplicates_and_rekey_absent_is_a_noop() {
    let root = tempfile::tempdir().unwrap();
    let src_dir = tempfile::tempdir().unwrap();
    let mut store = CustomStore::open(root.path().to_path_buf());
    let old = AlbumKey::Uid { source_uid: 2, album_uid: 1 };
    let new = AlbumKey::Uid { source_uid: 2, album_uid: 2 };

    assert!(!store.rekey_album(&old, &new).unwrap(), "nothing stored -> noop false");

    let src = write_src(src_dir.path(), "a.jpg");
    assert!(store.set_album(&old, &src));
    assert!(store.copy_album(&old, &new).unwrap(), "copy applies");
    assert!(store.album_path(&old).is_some(), "copy leaves the source cover");
    assert!(store.album_path(&new).is_some(), "copy creates the destination cover");
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p soul-audio-media rekey_album_moves_the_cover_and_never_overwrites`
Expected: FAIL to COMPILE — `rekey_album`/`copy_album` do not exist.

- [ ] **Step 3: Implement the private mechanics + public wrappers** — in `custom.rs`, add inside `impl CustomStore`:

```rust
    /// In-dir RENAME of the cover stored under `old_stem` to `new_stem`. Returns
    /// `Ok(false)` if nothing is stored under `old_stem` or a cover already
    /// exists under `new_stem` (NEVER overwrites). Updates `known`.
    fn rekey(&mut self, old_stem: &str, new_stem: &str) -> std::io::Result<bool> {
        if old_stem == new_stem {
            return Ok(false);
        }
        let Some(src) = self.known.get(old_stem).cloned() else {
            return Ok(false);
        };
        if self.known.contains_key(new_stem) {
            return Ok(false);
        }
        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("jpg")
            .to_string();
        let dst = self.root.join(format!("{new_stem}.{ext}"));
        if dst.exists() {
            return Ok(false);
        }
        fs::rename(&src, &dst)?;
        self.known.remove(old_stem);
        remove_by_stem(&self.root, old_stem); // sweep any other-ext leftovers of the old stem
        self.known.insert(new_stem.to_string(), dst);
        Ok(true)
    }

    /// Crash-safe COPY of the cover under `old_stem` to `new_stem` (via
    /// `<new>.partial` then rename). Returns `Ok(false)` on an absent source or
    /// an occupied destination (NEVER overwrites). Leaves the source in place.
    fn copy(&mut self, old_stem: &str, new_stem: &str) -> std::io::Result<bool> {
        if old_stem == new_stem {
            return Ok(false);
        }
        let Some(src) = self.known.get(old_stem).cloned() else {
            return Ok(false);
        };
        if self.known.contains_key(new_stem) {
            return Ok(false);
        }
        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("jpg")
            .to_string();
        let dst = self.root.join(format!("{new_stem}.{ext}"));
        if dst.exists() {
            return Ok(false);
        }
        copy_into_place(&src, &dst)?;
        self.known.insert(new_stem.to_string(), dst);
        Ok(true)
    }

    /// Rename an album cover from `old` to `new` (e.g. a re-bake uid renumber).
    pub fn rekey_album(&mut self, old: &AlbumKey, new: &AlbumKey) -> std::io::Result<bool> {
        self.rekey(&album_stem(old), &album_stem(new))
    }

    /// Rename an artist cover from `old` to `new`.
    pub fn rekey_artist(&mut self, old: &str, new: &str) -> std::io::Result<bool> {
        self.rekey(&artist_stem(old), &artist_stem(new))
    }

    /// Copy an album cover from `old` to `new` (organize-Copy).
    pub fn copy_album(&mut self, old: &AlbumKey, new: &AlbumKey) -> std::io::Result<bool> {
        self.copy(&album_stem(old), &album_stem(new))
    }

    /// Copy an artist cover from `old` to `new`.
    pub fn copy_artist(&mut self, old: &str, new: &str) -> std::io::Result<bool> {
        self.copy(&artist_stem(old), &artist_stem(new))
    }
```

- [ ] **Step 4: Run the custom-store tests to verify they pass**

Run: `cargo test -p soul-audio-media rekey_album_moves_the_cover_and_never_overwrites copy_album_duplicates_and_rekey_absent_is_a_noop`
Expected: PASS.

- [ ] **Step 5: Write the failing MediaStore-level test** — append to `store.rs`'s `#[cfg(test)] mod tests`:

```rust
#[test]
fn rekey_custom_moves_the_cover_to_the_new_entity() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let custom = tempfile::tempdir().unwrap();
    let src_dir = tempfile::tempdir().unwrap();
    let store = store_over(root.path(), cache.path(), custom.path());

    let custom_file = src_dir.path().join("picked.png");
    std::fs::write(&custom_file, solid_png(5, 5, [200, 100, 50, 255])).unwrap();
    let old = MediaEntity::Album(AlbumKey::Uid { source_uid: SRC, album_uid: UID_A });
    let new = MediaEntity::Album(AlbumKey::Uid { source_uid: SRC, album_uid: UID_B });
    store.set_custom(old.clone(), &custom_file).expect("png accepted");

    assert!(store.rekey_custom(old, new.clone()).expect("rekey ok"), "the cover moved");

    // The NEW entity now resolves to the moved custom bytes, tagged Custom.
    let req = MediaRequest::Custom(new);
    let _ = store.get(req.clone(), big());
    let frame = drive(&store, &req);
    let img = frame.full.expect("the moved custom cover resolves under the new entity");
    assert_eq!((img.w, img.h), (5, 5));
    assert_eq!(frame.source, Some(ArtSource::Custom));
}
```

- [ ] **Step 6: Run it to verify it fails**

Run: `cargo test -p soul-audio-media rekey_custom_moves_the_cover_to_the_new_entity`
Expected: FAIL to COMPILE — `MediaStore::rekey_custom` does not exist.

- [ ] **Step 7: Implement `rekey_custom`/`copy_custom`** — in `store.rs`, add to `impl MediaStore` (near `set_custom`/`clear_custom`):

```rust
    /// Move the custom cover from `old` to `new` (e.g. a re-bake uid renumber or
    /// an in-root move). The file is renamed within the store dir, NEVER
    /// overwriting an existing `new` cover; both `Custom` requests are
    /// `forget`-ten so the next `get` re-resolves. Returns `Ok(true)` iff a file
    /// moved. `old`/`new` must be the same entity kind. Caller-thread only.
    pub fn rekey_custom(&self, old: MediaEntity, new: MediaEntity) -> anyhow::Result<bool> {
        let moved = {
            let mut custom = lock(&self.custom);
            match (&old, &new) {
                (MediaEntity::Album(o), MediaEntity::Album(n)) => custom.rekey_album(o, n)?,
                (MediaEntity::Artist(o), MediaEntity::Artist(n)) => custom.rekey_artist(o, n)?,
                _ => anyhow::bail!("rekey_custom requires matching entity kinds"),
            }
        };
        self.forget(&MediaRequest::Custom(old));
        self.forget(&MediaRequest::Custom(new));
        Ok(moved)
    }

    /// Copy the custom cover from `old` to `new` (organize-Copy), leaving `old`
    /// in place and NEVER overwriting an existing `new` cover; `forget`s both
    /// `Custom` requests. Returns `Ok(true)` iff a file was copied. `old`/`new`
    /// must be the same entity kind. Caller-thread only.
    pub fn copy_custom(&self, old: MediaEntity, new: MediaEntity) -> anyhow::Result<bool> {
        let copied = {
            let mut custom = lock(&self.custom);
            match (&old, &new) {
                (MediaEntity::Album(o), MediaEntity::Album(n)) => custom.copy_album(o, n)?,
                (MediaEntity::Artist(o), MediaEntity::Artist(n)) => custom.copy_artist(o, n)?,
                _ => anyhow::bail!("copy_custom requires matching entity kinds"),
            }
        };
        self.forget(&MediaRequest::Custom(old));
        self.forget(&MediaRequest::Custom(new));
        Ok(copied)
    }
```

- [ ] **Step 8: Run the tests to verify they pass**

Run: `cargo test -p soul-audio-media`
Expected: PASS — both new tests plus the full suite.

- [ ] **Step 9: Lint**

Run: `cargo fmt --all` then `cargo clippy -p soul-audio-media --all-targets -- -D warnings`
Expected: no warnings.

- [ ] **Step 10: Commit**

```bash
git add crates/soul-audio-media/src/custom.rs crates/soul-audio-media/src/store.rs
git commit -m "feat(media): add rekey_custom and copy_custom for custom-art identity moves"
```

---

## Task 8: `decode_local_image` crop-preview helper (sealed, synchronous, uncached)

**Files:**
- Modify: `crates/soul-audio-media/src/decode.rs` (add `pub fn decode_local_image`; add tests)
- Modify: `crates/soul-audio-media/src/lib.rs` (re-export it)

**Interfaces:**
- Consumes: `decode_any_rgba` + `Produced` (in-crate), `Image` (`request.rs`).
- Produces: `pub fn decode_local_image(path: &Path, max_px: u32) -> Option<Image>` — re-exported at the crate root.

**Phase-1 tests:** none change.

- [ ] **Step 1: Write the failing test** — append to `decode.rs`'s `#[cfg(test)] mod tests`:

```rust
#[test]
fn decode_local_image_decodes_a_file_and_downscales() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pick.png");
    let img = image::RgbaImage::from_pixel(10, 4, image::Rgba([1, 2, 3, 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    std::fs::write(&path, buf.into_inner()).unwrap();

    let out = super::decode_local_image(&path, 5).expect("a real png decodes");
    assert_eq!(out.w.max(out.h), 5, "downscaled so the longest side is max_px");
    assert_eq!(out.rgba.len(), (out.w * out.h * 4) as usize);
}

#[test]
fn decode_local_image_returns_none_for_garbage_and_missing() {
    let dir = tempfile::tempdir().unwrap();
    let junk = dir.path().join("junk.bin");
    std::fs::write(&junk, [0u8, 1, 2, 3, 4]).unwrap();
    assert!(super::decode_local_image(&junk, 256).is_none(), "non-image bytes -> None");
    assert!(
        super::decode_local_image(&dir.path().join("nope.png"), 256).is_none(),
        "a missing file -> None"
    );
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p soul-audio-media decode_local_image`
Expected: FAIL to COMPILE — `decode_local_image` not found.

- [ ] **Step 3: Add the imports + function** — in `decode.rs`, add below the existing `use soul_audio_catalog::ImageFormat;`:

```rust
use std::path::Path;

use crate::request::Image;
```

Insert `decode_local_image` just above the `#[cfg(test)]` module:

```rust
/// Decode a just-picked LOCAL image file to raw RGBA for the crop preview:
/// synchronous, uncached, off the request/pool path. Reads the file (capped at
/// [`MAX_DECODE_BYTES`]) and routes it through the sealed [`decode_any_rgba`]
/// (which auto-detects the format and downscales to `max_px`, never upscaling).
/// `None` on a missing/oversize file or undecodable bytes. Keeps ALL image
/// decode inside this crate so `sealed_media` stays green — the app has no
/// decoder of its own.
pub fn decode_local_image(path: &Path, max_px: u32) -> Option<Image> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_DECODE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    match decode_any_rgba(&bytes, "", max_px) {
        Produced::Rgba { w, h, rgba } => Some(Image { w, h, rgba }),
        _ => None,
    }
}
```

- [ ] **Step 4: Re-export from `lib.rs`** — add to `lib.rs`:

```rust
pub use decode::decode_local_image;
```

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p soul-audio-media decode_local_image`
Expected: PASS (both tests).

- [ ] **Step 6: Full suite + lint**

Run: `cargo test -p soul-audio-media` then `cargo fmt --all` then `cargo clippy -p soul-audio-media --all-targets -- -D warnings`
Expected: PASS, no warnings.

- [ ] **Step 7: Commit**

```bash
git add crates/soul-audio-media/src/decode.rs crates/soul-audio-media/src/lib.rs
git commit -m "feat(media): add sealed decode_local_image for the crop preview"
```

---

## Task 9: Migration/compat proof + doc refresh + full green gate

**Files:**
- Modify: `crates/soul-audio-media/src/custom.rs` (add the all-identities + ignore-legacy migration test)
- Modify: `crates/soul-audio-media/src/lib.rs` (refresh the `# Status` doc to mention `ArtSource`/`AlbumKey`/`decode_local_image`)
- Modify: `crates/soul-audio-media/src/request.rs` (module-doc touch-up for the new `MediaEntity`/`ArtSource`) — docs only

**Interfaces:** none new.

**Phase-1 tests:** none change (this task only ADDS a test and edits docs).

- [ ] **Step 1: Write the migration/compat test** — append to `custom.rs`'s `#[cfg(test)] mod tests` (all three app identity kinds recognized in place; residual legacy files + `legacy-*` subdirs are inert, never mistaken for a queried identity):

```rust
#[test]
fn migration_recognizes_all_app_identity_kinds_and_ignores_legacy() {
    let root = tempfile::tempdir().unwrap();

    // (1) app uid cover.
    let uid = AlbumKey::Uid { source_uid: 7, album_uid: 3 };
    fs::write(root.path().join(format!("{}.jpg", album_stem(&uid))), b"u").unwrap();
    // (2) app path-identity cover.
    let path = AlbumKey::Path("ephemeral/key".into());
    fs::write(root.path().join(format!("{}.png", album_stem(&path))), b"p").unwrap();
    // (3) app artist cover.
    fs::write(root.path().join(format!("{}.png", artist_stem("Boris"))), b"a").unwrap();
    // Residual legacy title-keyed file in the root — core must NOT surface it as
    // any queried identity (its stem is `album-<slug>`, which core never queries).
    fs::write(root.path().join("album-some-old-title.jpg"), b"legacy").unwrap();
    // A legacy backup subdir — must be ignored (the scan never recurses).
    fs::create_dir_all(root.path().join("legacy-title-keyed")).unwrap();
    fs::write(root.path().join("legacy-title-keyed/album-x.jpg"), b"inert").unwrap();
    // A stray app index.tsv — must be ignored.
    fs::write(root.path().join("index.tsv"), b"albumuid-stem\tpath_key\n").unwrap();

    let store = CustomStore::open(root.path().to_path_buf());
    assert!(store.album_path(&uid).is_some(), "uid cover recognized in place");
    assert!(store.album_path(&path).is_some(), "path-identity cover recognized in place");
    assert!(store.artist_path("Boris").is_some(), "artist cover recognized in place");
    // The legacy title file is not returned for any live identity we query.
    assert!(
        store.album_path(&AlbumKey::Path("some-old-title".into())).is_none(),
        "a legacy album-<slug> title file is inert, not a path identity"
    );
}
```

- [ ] **Step 2: Run it to verify it fails, then passes** — it should PASS immediately on the Task-6/7 implementation (it exercises only existing behavior). If so, this confirms the behavior; still run it explicitly:

Run: `cargo test -p soul-audio-media migration_recognizes_all_app_identity_kinds_and_ignores_legacy`
Expected: PASS. (If it fails, the scan's skip rules are wrong — fix `load` before proceeding; do NOT weaken the test.)

- [ ] **Step 3: Refresh `lib.rs` `# Status` doc** — update the `//! # Status` block to note Phase-2 additions: the `ArtSource` provenance signal on `MediaFrame` (`is_real_art()`), the `AlbumKey`-based custom-art identity with the app-aligned scan store and `rekey_custom`/`copy_custom`, and the `decode_local_image` crop helper. Keep it to a short paragraph; no task-number references to the plan.

- [ ] **Step 4: Touch up `request.rs` module doc** — the opening module doc lists the model's pieces; add a sentence that `MediaEntity::Album` is keyed by `AlbumKey` (durable uid or app-supplied path identity) and that `MediaFrame.source` carries the resolved `ArtSource`. Docs only.

- [ ] **Step 5: Full crate suite**

Run: `cargo test -p soul-audio-media`
Expected: PASS.

- [ ] **Step 6: Architecture + sealing gate**

Run: `cargo test -p architecture-tests`
Expected: PASS — including `sealed_media` (image decode still only in the media crates) and `sealed_reader`.

- [ ] **Step 7: Workspace lint + deny gate**

Run, in order:
- `cargo fmt --all --check` → Expected: clean (no diff).
- `cargo clippy --workspace --all-targets -- -D warnings` → Expected: no warnings.
- `cargo deny check` → Expected: clean, no new advisories/licenses/bans (confirming NO new dependency was added).

- [ ] **Step 8: Commit**

```bash
git add crates/soul-audio-media/src/custom.rs crates/soul-audio-media/src/lib.rs crates/soul-audio-media/src/request.rs
git commit -m "test(media): prove app-scheme cover migration and refresh docs"
```

---

## Self-Review

**1. Spec coverage** (each spec section → task):
- Ext-1 `enum ArtSource` + `MediaFrame.source` + `is_real_art()` → Task 1. ✓
- Ext-1 `retrieve` returns `Resolved { produced, source }` + per-arm source + embedded/external split → Task 2. ✓
- Ext-1 `mem` co-stores `Option<ArtSource>` → Task 3. ✓
- Ext-1 `Completion`/`schedule`/`finish`/`get`/`try_disk` wiring + disk-hit totality (3 paths + cached-generated) → Task 4 (tests cover fresh-decode, warm-mem-hit, cold-disk-hit-real, cached-generated). ✓ No disk-format change (disk.rs untouched — Global Constraints + Task 4 touches only store.rs/retrieve.rs). ✓
- Ext-2 `MediaEntity::Album(AlbumKey)` + `enum AlbumKey` + ripple through every existing use + `MediaRequest::Custom` matching + tests → Task 5. ✓
- Ext-2 app-aligned stems (`albumuid-`/`albumid-<fnv>`/`artist-`) + replicated FNV-1a64 + directory-scan `open` dropping `index.tsv` → Task 6. ✓
- Ext-2 `rekey_custom` (+ `copy_custom`) with in-dir rename, never-overwrite, forget → Task 7. ✓
- Secondary sealed `decode_local_image(path, max_px) -> Option<Image>` in-crate + re-export → Task 8. ✓
- Cross-cutting migration/compat test + green fmt/clippy/deny/sealed_media/sealed_reader/arch-tests → Task 9. ✓

**2. Placeholder scan:** No "TBD"/"handle edge cases"/"similar to Task N"/"write tests for the above". The one uniform mechanical edit (Task 2's 8-test `.produced` transformation) is specified with an explicit before→after rule plus a per-test source table — concrete, not a hand-wave. Every code step shows real code taken from the spec and the existing files.

**3. Type consistency across tasks:**
- `ArtSource` (Task 1) is used identically in Tasks 2 (`Resolved.source`), 3 (`ByteLru` value), 4 (`Completion`/`finish`), 7 (`frame.source == Some(ArtSource::Custom)`). ✓
- `Resolved { produced, source }` (Task 2) consumed by Task 4's `schedule` exactly (`resolved.source`, `resolved.produced`). The `#[allow(dead_code)]` added in Task 2 Step 4 is explicitly removed in Task 4 Step 9 — consistent. ✓
- `ByteLru::get -> Option<(Image, Option<ArtSource>)>` and `insert(k, img, source, size_bytes)` (Task 3) are called with that exact shape in Task 4's `get`/`finish`/`try_disk`. ✓
- `AlbumKey` (Task 5) stem form is PROVISIONAL in Task 5 (`album-…`/`albumpath-…`) and FINALIZED in Task 6 (`albumuid-…`/`albumid-<fnv1a64>`) — Task 5 Step 5 flags this explicitly so no reader mistakes the interim scheme for final. `rekey_album`/`copy_album` (Task 7) call `album_stem(key)`, so they inherit the Task-6 final scheme automatically. ✓
- `MediaStore::rekey_custom`/`copy_custom` return `anyhow::Result<bool>`; `CustomStore::rekey_album`/`copy_album` return `std::io::Result<bool>` lifted via `?` (anyhow: From<io::Error>) — consistent. ✓
- `decode_local_image(&Path, u32) -> Option<Image>` (Task 8) matches the spec signature and the re-export path. ✓

Fixes applied inline during review: none required beyond the provisional-stem flag already present in Task 5. All interfaces referenced in later tasks are defined in an earlier task.
