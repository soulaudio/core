# soul-audio-media — Core PR #2 Design Spec (Phase 2 enablement)

Status: DESIGN ONLY. No implementation here. Targets the merged `soul-audio-media`
crate (`e815770` on core `main`), worktree `D:/dev/soulaudio/core-media/crates/soul-audio-media/`.

## Goal

Add the two capabilities the `soul-player-ng` "Phase 2" rewire onto `MediaStore`
needs but that Phase 1 deliberately left out, as MINIMAL, additive changes that keep
the Phase-1 API working:

1. **Art-SOURCE signal** — let the app tell REAL embedded/external/remote/custom art
   from a GENERATED fallback, non-blockingly, for playlist-cover classification
   (`art_confirmed`) and the queue-rail refresh (`art_generation`). Core already
   KNOWS the source inside `retrieve.rs`; it just never surfaces it.
2. **Custom-art identity + migration** — replace the app's `CoverStore` in full:
   support BOTH durable-uid albums AND ephemeral-source (`source_uid == 0`)
   path-identity albums, plus artists by name, AND migrate existing users' covers so
   none are orphaned.

Plus a secondary call: the crop-dialogue decode of an unsaved local file.

Global constraints carried throughout: core 1.93.1 / MSRV 1.85; StdAdapter /
desktop-only; keep `#![forbid(unsafe_code)]`; fmt + clippy `-D warnings` clean;
`cargo-deny` clean with **NO new deps** (no reintroduction of `dirs` — the app supplies
all paths via `MediaConfig`); `sealed_media` + `sealed_reader` stay green; Conventional
Commits, signed, no attribution.

---

## Extension 1 — the art-SOURCE signal

### What the app needs (grounded)

App source (`app/src/media/mod.rs`): the worker's `produce()` returns
`(Produced, Option<bool>)` where the trailing bool is `Some(true)` = embedded picture,
`Some(false)` = generated fallback, `None` = "no embedded-picture question" (Custom /
Generated / Scan / AlbumCover). `schedule` records that bit into
`art_present: Arc<Mutex<BoundedCache<u32, bool>>>` keyed by track/cover id, read
non-blocking by `art_present_cached(id)` / `art_confirmed(...)` on the UI thread
(`views/playlists.rs:59`). A separate `generation: Cell<u64>` is bumped in `finish`
on every landed decode and folded into the queue rail's memoized row version
(`views/queue.rs:553`).

Two observations that shape the design:
- The app STRICTLY needs only **real-vs-generated**. The richer provenance
  (embedded / external / remote / custom) is unused today.
- `generation` is a pure app-side counter — the Phase-2 wrapper can bump its own
  counter on every `pump()` result with no core involvement. **Core only needs to
  surface the per-request source;** it need not reproduce the generation counter.

### Chosen signal shape — `enum ArtSource`, surfaced on `MediaFrame`

```rust
// request.rs — new public type
/// Where a resolved image came from. The app reads this to tell REAL art
/// (anything but `Generated`) from the deterministic generated fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArtSource {
    Embedded,   // a track's embedded front picture
    External,   // an external cover file next to the track / in an art subdir
    Remote,     // a RemoteMediaSource fetch (cover or side)
    Custom,     // a user-set override from the CustomStore
    Generated,  // a deterministic generated PNG (NOT real art)
}
```

`MediaFrame` gains one additive field:

```rust
#[derive(Clone, Debug)]
pub struct MediaFrame {
    pub full: Option<Image>,
    pub placeholder: Option<Image>,
    pub source: Option<ArtSource>,   // NEW: Some(..) once `full`'s provenance is known
}

impl MediaFrame {
    /// Total real-vs-generated predicate, correct on EVERY path (fresh decode,
    /// warm mem hit, cold disk hit). A present `full` whose source is not
    /// `Generated` is real art; generated art ALWAYS carries `Some(Generated)`.
    #[must_use]
    pub fn is_real_art(&self) -> bool {
        self.full.is_some() && self.source != Some(ArtSource::Generated)
    }
}
```

**Why the enum over a bare `is_generated: bool`.** The app needs only real-vs-generated
TODAY, which `is_real_art()` answers from the enum. The enum is one byte, `Copy`, and
future-proofs a "remote"/"custom" badge or a scans-provenance view at near-zero cost.
The decisive subtlety is the **disk-hit totality** argument (below): a bool and the enum
behave identically there as long as the real-vs-generated question is derived, not stored
— so the enum costs nothing extra and buys the richer surface. Call made: ship the enum.

**Why a field on `MediaFrame`, not a tuple element or a side query.** The requirement is
that the signal be available BOTH on a freshly-`pump()`ed completion AND on a later
mem-hit `get()`. `MediaFrame` is the one value both paths already return, so a field on it
covers both with a single change — no parallel map keyed by request (which would need its
own eviction coordination), no widening of `pump()`'s `Vec<(MediaRequest, MediaFrame)>`.
It is additive for field-access callers; it does break Phase-1 struct-literal
constructions of `MediaFrame`, but those are all internal to the crate (the app, the only
external consumer, is not merged yet), so a clean field addition is acceptable per the
brief. Internal constructors get `source: None` / the resolved source.

### The disk-hit totality invariant (the load-bearing detail — FLAG)

Generated art is **never disk-cached**: `stamp_for(Generated)` returns `None`, so
`disk_key` is `None`, so `persist_thumb` is a no-op and `try_disk` never serves it. That
gives a clean invariant: **a disk-served thumb is ALWAYS real art.** Therefore:

- `finish` (fresh decode) sets `source = Some(<resolved source>)` — full provenance.
- `get` mem hit returns the `Option<ArtSource>` co-stored in `mem` (see below) — a cached
  Generated cover correctly reports `Some(Generated)`; a cached real cover reports its
  real source.
- `try_disk` (cold disk hit) sets `source = None` — provenance byte is NOT retained on
  disk, so the EXACT real variant is unknown, but `is_real_art()` still returns `true`
  because `full.is_some()` and `source != Some(Generated)`.

So `is_real_art()` is **total and correct on all three paths with no disk-format change**.
This is the reason the signal must be *derived* via `is_real_art()` rather than the app
reading a raw `source == None` as "unknown": on a disk hit `source` is `None` yet the art
IS real. JUDGMENT CALL TO REVIEW: on a cold disk hit the app learns only "real", not
"embedded vs external vs remote vs custom". That is fine for every current consumer (all
want real-vs-generated). If a future feature needs exact provenance on a cold disk hit,
the fix is a 1-byte provenance tag in the disk thumb header — deferred, and flagged here.

### Data flow: carrying the source from `retrieve` to the completion

`retrieve()` currently returns `Produced`. Change it to return the source alongside:

```rust
// retrieve.rs
pub(crate) struct Resolved {
    pub produced: Produced,
    pub source: ArtSource,   // meaningful whenever `produced` is not Failed
}
pub(crate) fn retrieve(...) -> Resolved
```

Per-arm source assignment (all already determined where each arm resolves):
- `Generated(seed)` → `Generated`.
- `TrackCover` → `Embedded` or `External` (see `cover_bytes` change) or Failed.
- `AlbumCover` local → whatever `track_cover` reports (`Embedded`/`External`); remote →
  `Remote`.
- `ArtistAvatar{cover_id, seed}` → `track_cover` result (`Embedded`/`External`), else the
  seed fallback → `Generated`.
- `Scan` local → `External`; remote → `Remote`.
- `Custom` → `Custom` (or Failed when unset).

`cover_bytes`/`track_cover` must report which of embedded-vs-external won:
`cover_bytes(path) -> Option<(Vec<u8>, String, ArtSource)>` (embedded picture →
`Embedded`, external file → `External`). Mechanical.

`store.rs` wiring:
- `Completion` grows one element:
  `type Completion = (CacheKey, Ready, Option<Vec<u8>>, Option<u64>, ArtSource);`
  The worker's `schedule` job captures `resolved.source` and pushes it (on the panic /
  decode-failure fallback path, push `ArtSource::Generated` is WRONG — push the arm's
  source or, for a hard failure where there is no `full`, any value, since `Ready::Failed`
  produces no `full` and `source` is never read; use `ArtSource::Generated` as the inert
  default only on `Ready::Failed`). Keep it simple: carry `resolved.source` on success,
  and on the `catch_unwind` panic fallback use the same inert default as `Ready::Failed`.
- `mem` co-stores the source (see Extension-1 mem change).
- `finish` sets `MediaFrame.source`:
  - `Ready::Image(img)` → `Some(source)`, and inserts `(img, Some(source))` into `mem`.
  - `Ready::Failed` → `source: None` (no `full`).
- `get` mem hit → `source` read back from `mem`.
- `try_disk` → inserts `(img, None)` into `mem` and returns `source: None`.
- `resolve`/placeholder-only returns keep `source: None`.

### `mem.rs` change (co-store the source)

`ByteLru`'s value becomes `(Image, Option<ArtSource>, usize)`:

```rust
map: HashMap<K, (Image, Option<ArtSource>, usize)>,
fn get(&mut self, k: &K) -> Option<(Image, Option<ArtSource>)>
fn insert(&mut self, k: K, img: Image, source: Option<ArtSource>, size_bytes: usize)
```

Co-storing (not a parallel map) is required for correctness: a cached **Generated** cover
must keep reporting `Some(Generated)` on a mem hit, else `is_real_art()` would wrongly
flip to `true` for a cached generated cover. Co-storing also means eviction drops the
source with the image automatically (a parallel map would grow unbounded and skip
ByteLru's internal eviction).

### How the app consumes it (informational — not core work)

The Phase-2 wrapper keeps its own `art_present: HashMap<u32, bool>` and `generation`
counter. On each `pump()` result for a `TrackCover(id)` / `ArtistAvatar{cover_id,..}`
request it records `art_present[id] = frame.is_real_art()` and bumps `generation`. The
`art_confirmed` scheduling behaviour (schedule-then-answer-false-for-now) is pure app
orchestration over `MediaStore::get`. Core surfaces only `MediaFrame.source` /
`is_real_art()`.

### Backward-compat summary (Ext 1)

Additive `ArtSource` type and `MediaFrame.source` field; `retrieve` return type and the
internal `Completion`/`mem` signatures change but are all crate-private. No public
*method* signature changes (`get`/`pump`/`set_custom`/… unchanged). `MediaConfig`
unchanged. `disk.rs` UNTOUCHED.

---

## Extension 2 — custom-art identity + migration (full CoverStore replacement)

### What the app's `CoverStore` does (grounded, `app/src/covers.rs`)

- Album by durable uid → stem `albumuid-{source_uid:016x}-{album_uid:08x}`.
- Album for an ephemeral source (`source_uid == 0`, no minted uid) → path identity
  `AlbumIdentity::Path(key)` → stem `albumid-{fnv1a64(key):016x}` (FNV-1a64 of the
  host-computed `album_identity_key`).
- Artist by name → stem `artist-{slug}` (identical to core Phase 1).
- Legacy pre-v9 covers: title-keyed `album-{slug}` and path-keyed `albumid-{fnv}`,
  ADOPTED to the uid stem over time; retired to `legacy-title-keyed/` / `legacy-albumid/`
  backup dirs with per-dir `adopted.tsv` ledgers.
- `index.tsv` = `albumuid-stem<TAB>path_key` — the reattach-by-path hint after an
  identity reset re-mints `source_uid`.
- Operations: `set_*`/`clear_*`/`*_cover_path`, `rekey_album_cover` (in-root move / uid
  renumber), `copy_album_cover` (organize-Copy), `reattach_by_path` (post-reset),
  `adopt_identity_covers` + `note_album_identity` (legacy migration),
  `has_legacy_album_covers`.

### Core Phase-1 `CustomStore` and the three on-disk conflicts

Core keys albums by `(source_uid, album_uid)` → stem **`album-{src:016x}-{uid:08x}`**,
artists `artist-{slug}`, and persists `index.tsv` = **`stem<TAB>ext`**, loading from THAT
index rather than a directory scan. Pointed at the app's `<config>/covers` dir as-is this
is **broken** in three ways:

1. **Album stem prefix differs** — core `album-` vs app `albumuid-`. Existing uid covers
   would be unrecognized (orphaned).
2. **Legacy namespace collision** — core's `album-` prefix collides with the app's legacy
   title-keyed `album-<slug>` files.
3. **`index.tsv` format conflict** — SAME filename, incompatible meaning: core parses
   `stem<TAB>ext`, app wrote `albumuid-stem<TAB>path_key`. Core would misread each app
   line's `path_key` as an extension and synthesize bogus `<stem>.<path_key>` paths.

### Chosen identity model — `MediaEntity::Album(AlbumKey)`

```rust
// request.rs
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AlbumKey {
    Uid { source_uid: u64, album_uid: u32 },
    Path(String),   // app-supplied `album_identity_key` for an ephemeral source
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MediaEntity {
    Album(AlbumKey),   // was: Album { source_uid, album_uid }
    Artist(String),
}
```

This mirrors the app's proven `AlbumIdentity` exactly, so both durable-uid and
ephemeral-source path covers are first-class ONGOING cases (not just migration). Core
stays free of catalog/path knowledge: it never *computes* a `Path` key (that needs
`soul_player_host::album_identity_key`, which must not be pulled in, and no `dirs`); the
app passes the string. The variant-shape change to `MediaEntity::Album` is breaking, but
only crate-internal callers + the unmerged app consume it — acceptable.

### Core stem scheme — ADOPT THE APP'S, byte-for-byte

`custom.rs` changes its stems to match the app so existing files are recognized IN PLACE:

```rust
fn album_stem(key: &AlbumKey) -> String {
    match key {
        AlbumKey::Uid { source_uid, album_uid } =>
            format!("albumuid-{source_uid:016x}-{album_uid:08x}"),
        AlbumKey::Path(k) => format!("albumid-{:016x}", fnv1a64(k)),
    }
}
fn artist_stem(name: &str) -> String { format!("artist-{}", slug(name)) }  // unchanged
```

Core replicates `fnv1a64` as a 2-line pure helper (FNV-1a64 is spec-fixed: offset
`0xcbf29ce484222325`, prime `0x100000001b3`) — no dep, byte-identical to the app's
filenames. This also sidesteps conflict (2): core no longer uses the bare `album-` prefix,
so it never collides with legacy `album-<slug>` title files.

### Core load — switch to a DIRECTORY SCAN (resolves conflict 3)

Replace `CustomStore::open`'s `index.tsv`-driven load with the app's proven directory-scan
`load()`: scan `<root>`, map each `<stem>.<ext>` to its path (skipping `index.tsv`,
`*.partial`, and the `legacy-*` subdirs; newest file wins a duplicate stem), sweep
`.partial` leftovers. This (a) reads the app's existing `albumuid-*` / `albumid-*` /
`artist-*` files directly with zero re-link, and (b) **eliminates the `index.tsv` format
conflict** because core no longer reads `index.tsv` as `stem<TAB>ext`. Deletion/`clear`
semantics come from the scan naturally (a cleared cover's file is gone), matching the app
— so core drops its Phase-1 `stem<TAB>ext` index entirely.

### Migration — OWNED BY THE APP, via the existing `set_custom` (minimal core surface)

Because core now reads the app's exact stems from the SAME dir, the primary covers need
**no migration at all** — just configuration:

- `MediaConfig.custom_dir` points at the SAME `<config>/covers` dir the app's
  `covers_dir()` used (app passes `config::soul_player_dir()/covers`). Uid, path, and
  artist covers are recognized in place. **Re-point, not re-link.**

The ONLY actively-migrated data is the residual legacy `album-<slug>` title covers and any
unadopted `albumid-<fnv>` path covers. `set_custom` IS the adoption primitive — it
validates and copies a source file to the entity's stem. So the app does a bounded,
idempotent, one-time migration at startup using knowledge only IT has (the catalog that
maps a legacy file to the live album identity):

```text
for each legacy file in <config>/covers:
    resolve the album identity/identities it belongs to (catalog lookup)   # app-side
    MediaStore::set_custom(MediaEntity::Album(AlbumKey::Uid{..}), legacy_file)  # core copy
    (optionally) move the legacy file into a backup subdir                 # app or skip
```

This mirrors the app's existing `adopt_identity_covers` but expresses it as ordinary
`set_custom` calls — **core gains NO bespoke `adopt`/`import` API**, no ledger, no
backup-dir machinery. Core guarantees no orphan by (1) recognizing primary stems in place
and (2) accepting the app's adoption `set_custom` calls. On-disk compatibility concern is
explicitly met: same dir + identical stem scheme ⇒ re-point for the common case;
differing-scheme legacy files are re-LINKED by the app's one-time `set_custom`, not merely
re-pointed.

JUDGMENT CALL TO REVIEW: this leaves the legacy backup-dir/ledger bookkeeping behind. The
app either (a) keeps a tiny one-time sweep that moves adopted legacy files aside (no core
surface), or (b) leaves them in the `legacy-*` subdirs, which core's scan already ignores,
so they are inert. Recommend (b) unless the maintainer wants the dir cleaned — the covers
survive either way.

### `rekey` — YES, core needs it (uid changes on re-bake)

Core keys by uid, and the uid CHANGES on an in-root move / re-bake renumber — the exact
reason the app has `rekey_album_cover`, and it has a LIVE caller (`state_ops.rs`), so this
is ongoing, not legacy. Add:

```rust
// MediaStore
pub fn rekey_custom(&self, old: MediaEntity, new: MediaEntity) -> anyhow::Result<bool>;
// optional sibling for organize-Copy:
pub fn copy_custom(&self, old: MediaEntity, new: MediaEntity) -> anyhow::Result<bool>;
```

backed by `CustomStore::rekey`/`copy`: an in-dir rename (rekey) or crash-safe copy (copy)
of the old stem's file to the new stem, **never overwriting an existing new-stem cover**,
updating `known`, then `forget`-ing both `Custom` requests so the next `get` re-resolves.
Core provides the file mechanics; the app provides the old/new identity pairing (knowledge
core lacks), exactly as today. This handles both the in-root move and the re-bake uid
renumber: whenever a bake assigns a new `album_uid`, the app calls `rekey_custom(old, new)`
with the identities it reconciles, so the `albumuid-<old>` file follows to
`albumuid-<new>` instead of orphaning.

### `reattach_by_path` — collapse into app-driven `rekey`/`copy` (drop core's index)

The post-identity-reset reattach needs a uid-stem→path_key index (the app's `index.tsv`).
Rather than port that index into core, observe that the app OWNS path identities (from its
catalog / `.soulidx`). On a reset the app recomputes which new uid identity each album maps
to and issues `rekey_custom`/`copy_custom(old_uid_entity, new_uid_entity)` for each — the
same primitives, no separate core reattach API and no core `index.tsv`. JUDGMENT CALL TO
REVIEW: this works as long as the app can recompute the old→new mapping at reset time
(it can, from the catalog). The ONE scenario it does not cover is a reattach that must
survive an app restart with no in-memory mapping — for that the app persists its own
identity map (it already has `.soulidx`); core does not grow a persisted path index. If
the maintainer prefers core own the reattach index, that is a larger surface and is
explicitly deferred/flagged here.

### App call-site mapping (informational)

- `set_cover`/`clear_cover` → `MediaStore::set_custom`/`clear_custom(MediaEntity)`
  (already auto-`forget`s).
- `cover_path` → the app's wrapper reads back via `MediaStore::get(Custom(entity))` as it
  does for everything else (no new query needed); if a raw path is still wanted, keep the
  Phase-1 `album_path`/`artist_path` accessors adapted to `AlbumKey`.
- `rekey` / `copy` → `rekey_custom` / `copy_custom`.
- `adopt_identity_covers` / `reattach_by_path` → one-time `set_custom` / `rekey_custom`
  sequences driven by app identity knowledge.

### Backward-compat summary (Ext 2)

`MediaEntity::Album` variant shape changes (crate-internal + unmerged app only). New
public methods `rekey_custom`/`copy_custom` are additive. `set_custom`/`clear_custom`
signatures are unchanged (they take `MediaEntity`). `CustomStore::open` behavior changes
(scan vs index) but its public method set is a superset. `MediaConfig` unchanged.

---

## Secondary — crop-preview decode of an unsaved local file

`artwork_crop.rs` decodes a just-picked file (live pan/zoom, `Tier::Full`, never cached,
no `MediaEntity` yet). The app can no longer decode it itself: Phase 2 deletes the app's
`decode.rs`, and `sealed_media`/`sealed_reader` forbid view/app-side image decode. So
**core should add a tiny sealed one-shot decode helper**:

```rust
// decode.rs (sealed) + re-exported from lib.rs
pub fn decode_local_image(path: &Path, max_px: u32) -> Option<Image>;
```

Synchronous, uncached, off the request/pool path: read the file (reuse the crate's size
cap), route through the sealed `decode_any_rgba` + `downscale_rgba`, hand back raw
`Image{w,h,rgba}` for the app to upload. RECOMMENDATION: a free function (needs no store
state), not a `MediaStore` method — most minimal and directly testable. This keeps ALL
decode inside the crate (satisfies `sealed_media`), and matches the one-shot modal nature
(the dialogue decodes once per file-pick, then pans/zooms the already-decoded texture).
JUDGMENT CALL TO REVIEW: it is synchronous. Decoding a full-res pick on the UI thread can
jank; if that matters the app runs `decode_local_image` on its own thread and uploads on
completion (app orchestration, no extra core surface). Do NOT add an ephemeral
`MediaRequest::LocalFile(PathBuf)` variant — that reintroduces the path-keyed
`CustomCover(PathBuf)` caching core deliberately dropped.

---

## Every core file touched

1. `request.rs` — add `enum ArtSource`; add `MediaFrame.source` + `is_real_art()`; change
   `MediaEntity::Album` to `Album(AlbumKey)` + add `enum AlbumKey`. (`pub use request::*`
   re-exports the new types automatically.)
2. `retrieve.rs` — return `Resolved { produced, source }`; per-arm source;
   `cover_bytes`/`track_cover` report embedded-vs-external; `Custom` arm maps `AlbumKey`
   → path.
3. `custom.rs` — `AlbumKey`-based keying; app-aligned stems (`albumuid-`/`albumid-<fnv>`/
   `artist-`); internal `fnv1a64`; directory-scan `open` (drop `stem<TAB>ext` index);
   `set`/`clear`/`path` take `AlbumKey`; add `rekey`/`copy`.
4. `store.rs` — thread `ArtSource` through `Completion`, `schedule`, `finish`, `get`,
   `try_disk`; `custom_path`/`stamp_for` map `AlbumKey`; add `rekey_custom`/`copy_custom`;
   set `MediaFrame.source` on all return paths.
5. `mem.rs` — `ByteLru` value `(Image, Option<ArtSource>, usize)`; `get`/`insert` signature
   updates.
6. `decode.rs` — add sealed `decode_local_image(path, max_px) -> Option<Image>`.
7. `lib.rs` — re-export `decode_local_image` (and confirm `ArtSource`/`AlbumKey` flow out
   via `request::*`).

`disk.rs` is intentionally UNTOUCHED (the disk-hit totality invariant avoids a format
change). 7 files.

## Estimated task count for Core PR #2

~9 tasks:
1. `ArtSource` + `MediaFrame.source` + `is_real_art()` (request.rs) + tests.
2. Thread source through `retrieve` (per-arm + embedded/external split) + tests.
3. `mem.rs` co-store `Option<ArtSource>` + tests.
4. `store.rs` source wiring across `Completion`/`finish`/`get`/`try_disk` + tests
   (fresh-decode / warm-mem-hit / cold-disk-hit-real / cached-generated).
5. `AlbumKey` identity model (request.rs + retrieve/store/custom mapping) + tests.
6. `custom.rs` directory-scan load + app-aligned stems + `fnv1a64` + tests
   (recognize an existing app-layout covers dir in place).
7. `rekey_custom` / `copy_custom` (store + custom) + tests (rename, never-overwrite,
   forget).
8. `decode_local_image` crop-preview helper (decode.rs + lib.rs) + test.
9. Migration-validation test + docs/module-comment updates; green fmt / clippy -D /
   cargo-deny / `sealed_media` / `sealed_reader`.

(Tasks 1-4 are Extension 1; 5-7 Extension 2; 8 secondary; 9 cross-cutting.)

## Open judgment calls to review (consolidated)

- **A. Enum vs bool for the art source.** Chose `ArtSource` (richer, future-proof, same
  disk-hit behaviour as a bool via `is_real_art()`). If you want strictly-minimal, a
  `source: Option<ArtSource>` collapsed to `is_generated: bool` is a drop-in — but the
  enum costs ~nothing.
- **B. Cold disk hit loses exact provenance** (`source == None`, real-vs-generated still
  total). Acceptable for all current consumers; exact provenance on a disk hit would need
  a 1-byte disk-header tag (deferred).
- **C. Migration owned by the app via `set_custom`** (no core `adopt`/`import` API). Relies
  on `custom_dir` = the same `<config>/covers` dir + the app-aligned stem scheme. Legacy
  backup-dir/ledger cleanup is dropped (inert `legacy-*` subdirs ignored by core's scan).
- **D. `reattach_by_path` collapses into app-driven `rekey`/`copy`** (no core `index.tsv`).
  Needs the app to recompute old→new identity at reset time (it can). Core growing a
  persisted path index is the larger alternative, deferred.
- **E. Crop preview is a synchronous sealed free fn** `decode_local_image`. If UI-thread
  jank matters, the app threads it itself.
