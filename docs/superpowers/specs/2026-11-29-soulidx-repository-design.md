# Spec: `soul-audio-repository` — sanctioned, caching, vertical-slice read layer over `.soulidx`

Status: **DRAFT for review** · 2026-11-29 · Author: core team
Context/handoff: `docs/superpowers/soulidx-cache/CONTEXT.md` (read first)
Worktree: `D:\dev\soulaudio\core-soulidx-cache` (branch `feat/soulidx-cache`, based on `feat/soulidx-v9`)

---

## 1. Summary

Introduce a new **`no_std` core crate, `soul-audio-repository`**, that is the **only sanctioned
way** to read the `.soulidx` catalog. It presents an **EF-Core-style repository API** organized as
a **vertical slice per entity** (`tracks`, `albums`, `artists`, `folders`; `playlists` later), and
transparently **caches reads** via a tunable, compile-time-disable-able block cache underneath. The
raw `IndexReader` is **sealed** so no consumer (firmware or app) can read `.soulidx` except through
this crate; the boundary is enforced by sealing + the existing `architecture-tests`.

v1 ships the repository API + block cache + enforcement, and migrates the two real consumers
(core's `soul-audio-firmware`, and `soul-player-ng`'s `Library`). The record-level identity-map
cache (the desktop CPU win) is a deliberate v2.

## 2. Goals / non-goals

**Goals**
- G1 A single typed read API over `.soulidx`, structured as per-entity vertical slices.
- G2 Transparent **read-through** caching; **tunable** capacity; **compile-time disable** at zero
  cost (low-RAM DAP).
- G3 **`no_std`, no-alloc** so core's `soul-audio-firmware` (DAP, `SdSource`) uses it unchanged in
  spirit; desktop uses the same API.
- G4 **Enforced**: consumers cannot read `.soulidx` via the raw `IndexReader` — compiler + arch
  tests.
- G5 Benchmarked against a **real imported library** (the downloaded FLAC corpus), proving the
  block cache cuts SD reads on the DAP path.

**Non-goals (v1)**
- N1 Record/identity-map caching of decoded entities (→ v2).
- N2 Write/mutation/change-tracking (the index is read-only; baking stays in `soul-audio-import`).
- N3 Playlists slice (→ later; playlists are not in `.soulidx` today — `soul-audio-playlist`).
- N4 Any change to the `.soulidx` v9 format itself.
- N5 Decode-ahead / playback buffering (separate issue — see §12).

## 3. Background (brief; full detail in CONTEXT.md §9)

- `Catalog` trait (`soul-audio-catalog/src/lib.rs:435`) is the port; both `IndexReader`
  (`soul-audio-index/src/reader.rs:132`) and `MultiCatalog` (`soul-audio-multicatalog`) implement
  it. `IndexReader<S>` does a fresh `seek`+`read_exact` per access (`reader.rs:247`) — **no cache**.
- Today this is **moot on desktop** (every reader is backed by an in-RAM `SliceSource`), and the
  desktop library is actually a live FS scan. It **only bites on the DAP** reading `.soulidx` from
  SD (`soul-audio-firmware`, `SdSource`), which is not yet driven on hardware.
- `architecture-tests` enforces crate-edge rules via `cargo_metadata` + a tier model
  (`index=Kernel`, `multicatalog=StdAdapter`, `firmware` may never depend on `StdAdapter`).

## 4. Architecture

New crate **`crates/soul-audio-repository`**, **tier = Kernel** (`no_std`, no-alloc; `alloc` behind
a feature for desktop conveniences). Dependency edges (normal, non-dev):

```
soul-audio-repository → soul-audio-index (sealed), soul-audio-catalog, soul-audio-core
soul-audio-firmware   → soul-audio-repository        (was: → soul-audio-index)
soul-audio-multicatalog→ soul-audio-repository        (members become repositories)
<app/backend>         → soul-audio-repository (+ multicatalog)   (never → soul-audio-index)
```

Two components:

- **A. `CachedSource<S, const N>`** — a `SeekSource` decorator that block-caches reads from an
  inner source `S`. This is the I/O cache (the thing bench-v8 models). `IndexReader` reads through
  it unchanged.
- **B. The repository layer** — a `Repository` context that owns an `IndexReader<CachedSource<…>>`
  (or wraps a `Catalog`) and exposes **per-entity vertical slices** with typed getters returning
  private-field newtypes.

```
            consumer code (firmware / app)
                     │  (only sees this)
        ┌────────────▼─────────────┐
        │   Repository<S, N>       │  context = EF DbContext
        │  .tracks() .albums()     │  vertical slices = DbSet<T>
        │  .artists() .folders()   │
        └────────────┬─────────────┘
                     │ read-through
        ┌────────────▼─────────────┐
        │ IndexReader<CachedSource>│  (sealed: not constructible outside this crate)
        └────────────┬─────────────┘
        ┌────────────▼─────────────┐
        │ CachedSource<S, const N> │  CLOCK, 4KiB blocks, heapless arena (N=0 ⇒ passthrough)
        └────────────┬─────────────┘
                     │
             S = SdSource | SliceSource | …
```

## 5. Component A — `CachedSource<S, const N>` (block cache)

- **Policy:** CLOCK / second-chance — one reference-bit per frame, a single hand (a `usize`), no
  ghost lists, no sketch. Robust on the scan-heavy browse pattern; no allocation.
- **Layout:** `const BLOCK: usize = 4096` (4 KiB, cluster/flash-page aligned — tunable const).
  Fixed arena = `N` frames: `[[u8; BLOCK]; N]` data + parallel `[Tag; N]` (block id + valid +
  ref-bit). Set-associative addressing; collapse to fully-associative CLOCK when `N` is tiny.
- **Read path:** `read_exact_at(off, buf)` → for each touched block id: set-lookup → hit: copy from
  frame, set ref-bit; miss: CLOCK-evict a victim, `inner.read_exact_at(block_off, frame)`, fill tag,
  copy out. Partial-block/compound reads span multiple frames.
- **Interior mutability:** the cache mutates on read, but `SeekSource` reads take `&mut self`
  already in the current trait, so the cache can hold its arena directly; where a shared `&self`
  cache is needed (repository holding it immutably), use `RefCell<Arena>` + `Cell<usize>` for the
  hand/ref-bits. **No atomics** (single-core firmware; `!Sync` is correct). Desktop multi-thread
  access stays behind the existing `Mutex<…>` in the app, so the cache itself need not be `Sync`.
- **Capacity = `const N`.** **Disable = compile-time**, two equivalent encodings (pick in impl):
  - `N = 0` specialization that monomorphizes to a direct passthrough to `inner` (no arena, no
    branch), **or**
  - a `Cache` trait with `Clock<N>` and `Passthrough` impls selected by the type parameter / a
    cargo feature. Either way **no runtime `if enabled`** — the DAP "off" build carries zero cache
    code or state.
- **no-alloc:** arena is `heapless`/fixed arrays sized by `N`; add a `no_alloc.rs` arch-test
  (mirroring `index_reader_does_not_allocate`) asserting `CachedSource` never allocates.
- **Desktop note:** with an in-RAM `SliceSource`, the block cache is pointless → desktop builds use
  `N = 0` (passthrough). Desktop's win comes from the v2 record cache. v1 still gives desktop the
  **API + enforcement** vertical slice.

### Invalidation (re-dirtying)
Cached blocks go stale when the `.soulidx` is re-baked / re-indexed or the data source changes.
The cache cannot detect external mutations itself, so invalidation is **explicit** and **O(1) +
lazy** via a **generation counter**:
- Each frame tag carries `gen: u32`; the cache holds `cur_gen: Cell<u32>`. A hit requires
  `valid && tag.gen == cur_gen`. `invalidate_all()` is just `cur_gen += 1` — **no data touched**;
  stale frames are treated as free slots (preferred CLOCK victims) and overwritten on the next
  miss, so refill is lazy and the next read returns fresh bytes. (A `u32` wrap ⇒ one full clear;
  never reached in practice.)
- API:
  - `CachedSource::invalidate_all(&self)` — generation bump (the common case: whole-index swap).
  - `CachedSource::invalidate_range(&self, off: u64, len: usize)` — targeted; v1 may fall back to
    `invalidate_all`, precise per-block eviction is a v2 refinement.
- Disabled build (`N=0` / `Passthrough`): both are no-ops (nothing cached).

### Metrics
Expose cheap counters (behind a `metrics` feature / `#[cfg(test)]`): hits, misses, cold blocks,
evictions — so bench-v8's modeled numbers can be replaced with measured ones.

## 6. Component B — the repository layer (vertical slices)

- **`Repository<S, const N>`** — the context (EF `DbContext`). Owns
  `IndexReader<CachedSource<S, N>>` (single-source / firmware) or wraps a `Catalog`
  (`MultiCatalog`) for the aggregate desktop case. Constructed by sanctioned constructors
  (`Repository::open(source)` / `Repository::from_catalog(cat)`); these are the **only** public way
  to get a reader.
- **`repo.invalidate(&self)`** — the "dirty everything" button: clears the block cache (and, in v2,
  every slice's record identity-map) so the **next read returns fresh data**. Call after a
  reindex / re-bake / data-source change. **`repo.reset_source(&mut self, source)`** handles the
  case where the backing bytes' *identity* changes (e.g. app re-bake → a new buffer): it swaps the
  source and invalidates in one call (equivalent to rebuilding the `Repository`). *(Future: auto-
  detect staleness by comparing the `.soulidx` header generation on access; v1 stays explicit.)*
- **Vertical slices** — accessor methods return borrow-scoped slice types, each a self-contained
  read API for one entity, mirroring the `Catalog` port:
  - `repo.tracks()  -> Tracks<'_>`   — `by_id`, `count`, `ordered(axis)`, `locate(path)`,
    `file_name`, duration, source/locator.
  - `repo.albums()  -> Albums<'_>`   — `by_id`, `ordered`, `track(album, i)`, `track_count`.
  - `repo.artists() -> Artists<'_>`  — `by_id`, `ordered`.
  - `repo.folders() -> Folders<'_>`  — `by_id`, `path(id)` (the expensive chain walk — prime cache
    beneficiary).
  - *(v3)* `repo.playlists()` — backed by `soul-audio-playlist`, not `.soulidx`.
- **Return types = newtypes with private fields** (`Track`, `Album`, `Artist`, `Folder`, `TrackId`,
  …) so representation can't leak and callers can't reconstruct them from raw offsets. Strings
  returned as sanctioned refs/owned per `alloc` feature.
- **Read-through** lives inside the slice getters; in v1 the caching is purely the block cache
  under the reader (slices are thin typed façades). v2 adds a per-slice identity-map
  (`BlockId/Id → Rc<Decoded>`) behind the same methods — **no API change**.
- Each slice is a **vertical slice**: its own module (`src/tracks.rs`, `albums.rs`, …), own types,
  own (future) cache policy, independently testable.

## 7. Enforcement — "nobody reads `.soulidx` except through the repository"

Layered, strongest first:

1. **Seal the raw reader (compiler guarantee).** Gate `IndexReader::new` / the `SeekSource`-based
   constructors so they are only reachable by `soul-audio-repository` — via a sealed constructor
   token or a `pub(crate)`-plus-`#[doc(hidden)]` `__internal` seam that only the repository crate
   is permitted to call, **or** move the reader behind a crate feature only `soul-audio-repository`
   enables. Net effect: downstream crates **cannot construct** an `IndexReader`.
2. **`architecture-tests` crate-edge rule.** Add to `layering.rs`/`tiers.rs`: no crate except
   `soul-audio-repository` (and, transitionally, test/bench crates) may carry a direct normal dep on
   `soul-audio-index`. Fits the existing `cargo_metadata` mechanism exactly.
3. **clippy `disallowed-types`.** Disallow `soul_audio_index::IndexReader` (and raw reader methods)
   by path in `clippy.toml`, with a `reason` → use `soul-audio-repository`. CI `-D warnings`.
4. **`trybuild` compile-fail** (close the `architecture-tests/src/lib.rs:6-9` TODO): a case that
   tries to `use`/construct the raw reader outside the crate and must fail to compile.

**Cross-repo limit:** core's arch-tests can't police `soul-player-ng`. The app's guarantee comes
from (1) — if the reader is unconstructible outside `soul-audio-repository`, the app physically
cannot bypass it — plus the app depending only on `soul-audio-repository`.

## 8. Adoption

- **core `soul-audio-firmware`** (`playback.rs`, `main.rs`): replace `use soul_audio_index::IndexReader`
  with `soul_audio_repository::Repository`; open `Repository::open(SdSource over /.soulidx)` with a
  chosen `N` (device RAM budget). `locate`/`track_count` become `repo.tracks().locate(...)` /
  `repo.tracks().count()`. Firmware stays Kernel/Firmware tier (repository is Kernel). Block cache
  **on** here.
- **`soul-player-ng`** `soul-player-backend/src/library.rs`: the 3 `IndexReader::new` sites + the
  `Mutex<MultiCatalog>` become repository-backed; every read already funnels through `Library`, so
  one change covers host + soul-server + rune. Block cache `N=0` (in-RAM). **Prereq (CONTEXT.md
  §9):** the app pins core by git rev with no `[patch]` — so for local dev add a temporary
  `[patch."https://github.com/soulaudio/soul-audio-core"]` → `D:\dev\soulaudio\core-soulidx-cache`
  in the `ng-soulidx-cache` worktree; real adoption lands after the core crate is on `main` and the
  app's lock rev is bumped.
- **`soul-listener`**: no code today (design/hardware repo). **Open item (F1):** the user expects a
  firmware repo "on GitHub … but perhaps not the reading part." The reading firmware is core's
  `soul-audio-firmware`. Action: leave `listener-soulidx-cache` parked; if/when a soul-listener
  firmware exists it consumes `soul-audio-repository` the same way. No v1 code change there.

## 9. Phasing

- **v1 (this spec):** `soul-audio-repository` crate — `CachedSource<S,N>` (CLOCK block cache,
  passthrough disable) + `Repository` + slices `tracks/albums/artists/folders` (thin typed façades)
  + sealing + arch-tests/clippy/trybuild + firmware & app migration + benchmark.
- **v2:** per-slice record identity-map (desktop CPU win); API-compatible.
- **v3:** `playlists` slice; desktop `quick_cache` feature-swap for a large backing cache.

## 10. Testing & benchmarking

- **Unit:** CLOCK correctness (eviction order, ref-bit), set-assoc mapping, partial/compound-block
  reads, `N=0` passthrough equals direct reads; slice getters vs direct `IndexReader` (golden).
- **Invalidation:** mutate the backing buffer, call `invalidate_all`/`repo.invalidate`, assert the
  next read returns the new bytes (and the miss counter moved); `invalidate_range` touches only
  overlapping blocks (v2); `N=0` invalidate is a no-op; generation gating survives many cycles.
- **no-alloc:** arch-test asserting `CachedSource` + repository read paths don't allocate.
- **arch-tests:** the new crate-edge rule; `tiers.rs` classifies `soul-audio-repository = Kernel`.
- **Benchmark (G5):** extend `soul-audio-index/benches/reader.rs` (or a new repo bench) to run the
  5 DAP actions (mount, render album screen, scroll, jump-to-track, open-track) over a **real
  imported `.soulidx`** (import the downloaded FLAC corpus at `E:\soulseek\downloads`) via a
  `CachedSource<SdSource-sim, N>` for `N ∈ {0, 16, 64, 256}`, reporting **measured** cold blocks /
  reads — replacing the current model. Confirm monotonic read reduction with N.
- **e2e:** firmware `playback` path builds + locates over the repository; app real-library e2e
  (2047 tracks / 52 albums) stays byte-identical and green.

## 11. Decisions & open items

**Resolved:** CLOCK policy; 4 KiB set-assoc heapless arena; `const N` capacity; compile-time
passthrough disable; `RefCell`/`Cell`, no atomics; new Kernel crate; repository + per-entity
vertical slices; block-cache-first (v1), identity-map (v2); firmware = core's `soul-audio-firmware`;
**explicit O(1) generation-bump invalidation** (`invalidate_all`/`invalidate_range`,
`repo.invalidate`/`reset_source`).

**Open (non-blocking):**
- O1 Crate name: proposing **`soul-audio-repository`** (slices `tracks/albums/…`). Alt:
  `soul-audio-reader`, `soul-audio-repo`. → confirm.
- O2 Sealing mechanism exact form (constructor token vs feature-gated `new`) — decide in
  implementation against the real `IndexReader::new` signature.
- O3 soul-listener firmware existence/placement (F1) — await user; does not block v1.
- O4 Base branch stays `feat/soulidx-v9` (stacked). Confirmed default.

## 12. Related (separate issue, not this spec)

Playback **decode-ahead / decoded prefetch** (the "option 2" gap: preload opens but doesn't decode
the next track ahead; relies on the 200 ms ring). Tracked as its own GitHub issue; independent of
the repository work.
