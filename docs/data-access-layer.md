# The data-access layer: `soul-audio-repository` + `soul-audio-library`

This is the usage guide for the sealed read/write-UoW stack over `.soulidx`.
For the design rationale (why it's shaped this way, the workstreams that
built it, what's deliberately out of scope), see the design spec:
[`2026-11-29-repository-v2-data-access-design.md`](superpowers/specs/2026-11-29-repository-v2-data-access-design.md).

## The three layers

```
Repository<MultiCatalog>                     <- soul-audio-library's read surface (std)
   MultiCatalog: Catalog + Invalidate            merges sources, owns an orders/ranks memo
      members: Vec<Box<dyn CatalogInvalidate + Send>>
         = IndexReader<CachedSource<S, N>>        <- per-source block cache (no_std)

Repository<IndexReader<CachedSource<S, N>>>   <- soul-audio-repository's single-source surface
                                                   (firmware; also what soul-audio-library's
                                                   members are, before MultiCatalog merges them)
```

1. **`IndexReader<CachedSource<S, N>>`** (`soul-audio-repository`, Kernel tier,
   `no_std`) — one source's cached reader. `IndexReader` parses a `.soulidx`
   header/section table once at construction and implements the `Catalog`
   trait over it; `CachedSource<S, N>` sits underneath, block-caching reads
   from the underlying `SeekSource` `S`.
2. **`MultiCatalog`** (`soul-audio-multicatalog`, StdAdapter) — merges several
   `IndexReader<CachedSource<S, N>>` members (one per watched root/source)
   into one compound-id address space, with its own lazily-built
   orders/ranks merge memo.
3. **`Repository<C>`** (`soul-audio-repository`) — the sealed read surface
   wrapping either shape of `C: Catalog` (a single `IndexReader`, for the
   firmware, or a `MultiCatalog`, for `soul-audio-library`) and handing out
   per-entity slices. `soul-audio-library`'s `Library` owns the
   `Mutex<Repository<MultiCatalog>>` that desktop/server consumers actually
   talk to.

## How to read

### Through the slices

`Repository::tracks()` / `.albums()` / `.artists()` / `.folders()` return
thin, 1:1 façades (`Tracks`, `Albums`, `Artists`, `Folders`) over the
corresponding `Catalog` methods — `count()`, `by_id(id)`, and the
entity-specific accessors (`Tracks::order`/`order_len` for pre-sorted browse
axes, `Tracks::resolve_locator`, `Albums::track`/`disc`/`side_file`,
`Folders::path`, …). Prefer these for anything that is naturally
per-entity: they're the sanctioned, narrow surface.

```rust,no_run
use soul_audio_core::SliceSource;
use soul_audio_repository::{CachedSource, IndexReader, Repository};

let bytes = std::fs::read("library.soulidx").unwrap();
let repo: Repository<IndexReader<CachedSource<SliceSource<'_>, 0>>> =
    Repository::open(SliceSource::new(&bytes));

let tracks = repo.tracks();
if tracks.count() > 0 {
    let first = tracks.by_id(0).unwrap();
    println!("track 0: {} ms", first.duration_ms);
}
```

### Through the escape hatch: `Repository::catalog()`

Some reads need the full `Catalog` trait rather than one entity's slice:
ordered iteration across entities, `resolve_str`/`genre_name` string-heap
lookups, or an aggregate's own inherent methods (e.g.
`MultiCatalog::resolve_persistent`, `ghost_count`/`ghost_ref`). For these,
`Repository::catalog()` borrows the underlying `&C` directly.

This is *not* a bypass of the seal — the seal is about **construction**
(nothing outside `soul-audio-repository` builds a raw `IndexReader`), not
about every read going through a slice method. `soul-audio-library`'s
std view-building code uses `catalog()` for exactly this reason: building a
`TrackView` (or any grouped/joined projection) needs cross-entity reads that
don't fit a single entity's slice, and resolving a playlist entry
(`Library::resolve_playlist`) needs `MultiCatalog::resolve_persistent` and
the ghost table directly.

```rust,ignore
let total = lib.read(|repo| repo.catalog().track_count());
```

## How to rescan

`soul-audio-library::Library` is the write-side unit-of-work. There is no
in-place mutation of an existing `Library`/`Repository`/`MultiCatalog` — a
rescan **reconstructs**:

- `Library::scan(root)` / `Library::scan_many(roots)` — scan each watched
  root, bake it (`soul_audio_import::bake`), and build a fresh `Library`
  from the result. Use for a cold/full (re)scan.
- `Library::scan_many_incremental(roots, priors, max_threads, target, progress, loudness)`
  — the warm path: unchanged files are reused from each root's prior
  `ScanCache` (`priors[i]`; a missing/short entry is treated as an empty,
  cold-scan cache), only changed files are re-read, and extraction fans out
  across up to `max_threads` workers throttled by a live, shared `target`.
  Baking routes through `soul_audio_import::bake_input` (the already-built
  `CatalogInput`), not the `soul_audio_index` baker directly — like
  `scan_many`, `soul-audio-library` never depends on `soul-audio-index`.
  Returns an [`IncrementalBuild`]: the new `library`, the per-root updated
  `caches` (persist for the next warm startup), detected `removed`/`skipped`
  files, the re-baked `bytes`, and the full per-root `RootScan`s (cache
  identity, moves, ghosts, relinks, the journal mark to truncate, cover
  candidates) — **persist each root's cache identity before publishing the
  new `library`**, so identity survives a crash between bake and publish.
- `Library::from_source_bytes(roots, bytes)` — skip scanning entirely and
  build straight from already-baked per-source `.soulidx` blobs (e.g.
  `IncrementalBuild::bytes`, cached from a prior run, to rebuild an
  unaffected root without re-scanning it).

Every one of these returns (or is) a **new** `Library`, with a brand-new
`MultiCatalog` over brand-new `IndexReader<CachedSource<S, N>>` members. The
caller swaps the old `Library` for the new one (typically behind an `Arc`).
Track ids can and do renumber across a rescan; callers that need identity
across the swap use `Library::locator_of`/`resolve_locators` (durable
path-based locators) rather than carrying raw ids forward.

```rust,no_run
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use soul_audio_library::Library;

let roots = vec![PathBuf::from("/music")];
let target = AtomicUsize::new(4); // live worker-count throttle, shared across roots
let build = Library::scan_many_incremental(
    &roots,
    &[],                 // no prior ScanCache per root => a cold scan
    4,                   // max worker threads
    &target,
    &mut |_progress| {}, // per-root ScanProgress callback
    &HashMap::new(),     // audio_key -> LoudnessRec stamps, if any are known
)?;

// Persist build.roots[i].cache identity BEFORE swapping in the new library.
let lib = build.library;
# Ok::<(), anyhow::Error>(())
```

## Cache tuning

`CachedSource<S, const N: usize>` block-caches reads from a `SeekSource` `S`
through a fixed-capacity CLOCK (second-chance) cache of `N` frames, `BLOCK`
(4 KiB) bytes each:

- **`N = 0` is a zero-cost passthrough.** A zero-frame cache has no frames to
  serve from, so reads go straight to the inner source with no copy. This is
  the desktop's current setting at every construction site
  (`soul-audio-library`'s `MemReader` type alias) — `N > 0` is a seam left
  open for later, not yet exercised in production.
- **`N > 0`** holds an *inline* `N x 4 KiB` frame array — `CachedSource` is
  not heap-backed. A large `N` (the doc comment's own example: `N = 256`,
  ~1 MiB) must be heap- or static-allocated, never held in a stack-local
  `Repository`, to avoid a stack overflow.
- **Invalidation is O(1) and lazy.** `invalidate_all` bumps a generation
  counter rather than scanning/clearing every frame; a frame whose
  generation is stale is treated as a miss on its next lookup and reclaimed
  by CLOCK on a later `put`. `invalidate_range(lo, hi)` (byte-addressed; the
  cache converts to block indices internally) marks only the frames
  overlapping `[lo, hi]`.
- **`MultiCatalog::invalidate_*` fans out** to every member's
  `invalidate_*` and also clears its own orders/ranks merge memo, so a
  re-merged browse order reflects fresh member data.

### The content-refresh-not-structural caveat

`IndexReader::new` parses the `.soulidx` header and section table **once**,
at construction. `IndexReader`'s `Invalidate` impl only forwards to the
underlying source's cache invalidation — it never re-parses the header. So:

- `invalidate_all`/`invalidate_range` correctly refresh **record content**
  behind an unchanged layout (e.g. a tag was rewritten in place, loudness was
  stamped into an existing record) — this is what `Repository::invalidate`
  and `MultiCatalog::invalidate_*` give you.
- They do **not** pick up a **structural** change — a different track/album/
  artist count, moved section offsets — because that lives in the header the
  reader already parsed and cached in its own fields, not in a cacheable
  block.

This is why a rescan in `soul-audio-library` is reconstruction rather than
`invalidate()`: `scan_many`/`scan_many_incremental`/`from_source_bytes` all
build fresh `IndexReader`s (via `reader_for`), so a structurally-changed
root always gets a freshly-parsed header. `Repository::invalidate` and
`CachedSource`'s O(1) invalidation remain correct and useful for the
content-only case; they are not a substitute for reconstruction when the
index's shape itself changed.

## Enforcement

`soul-audio-repository` is the only sanctioned way to read a `.soulidx`.
This is machine-enforced, not just documented convention, by
`crates/architecture-tests/tests/layering.rs`:

- `index_is_only_reached_through_the_repository_or_internal_bakers` asserts
  that only `soul-audio-repository` (the sanctioned reader),
  `soul-audio-multicatalog`, `soul-audio-import`, and `soul-audio-organize`
  (the std bakers that *write* the format) may take a direct normal
  dependency on `soul-audio-index`. Any other crate — notably
  `soul-audio-firmware` — must reach the index only through
  `soul-audio-repository`.
- `index_sits_on_core_and_catalog_only` / `index_reader_has_no_art_build_deps`
  keep `soul-audio-index` itself lean (no_std/no-alloc-capable, no art/build
  deps leaking into the reader).

`soul-audio-library` does not add its own `soul-audio-index` dependency —
it reaches the index exclusively through `soul-audio-repository`
(`CachedSource`/`IndexReader`, re-exported) and bakes through
`soul_audio_import::bake`/`bake_input`, never `soul-audio-index`'s baker
directly.
