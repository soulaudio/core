# Spec: Repository v2 — the sole, sealed library data-access layer

Status: **DRAFT for review** · 2026-11-29 · branch `feat/repository-v2` (off `feat/soulidx-v9`, which contains v1 `soul-audio-repository`)
Builds on: `docs/superpowers/specs/2026-11-29-soulidx-repository-design.md` (v1)

---

## 1. Summary & motivation

v1 shipped `soul-audio-repository` (the sealed, caching, per-entity read API) — **but nothing in production reads through it.** The desktop app (`soul-player-backend::Library`) holds a raw `Mutex<MultiCatalog>`, hand-rolls readers at **5 sites**, bakes `.soulidx` via `soul-audio-index::build` directly at **3 sites**, spreads `pack`/`unpack` compound-id math across **~10 call sites**, imports `IndexReader` straight from `soul-audio-index`, and invalidates purely by throwing the whole reader away and rebuilding. Only the firmware uses the repository. So the "sanctioned single read path" is a hollow, bypassed facade — the v1 debt.

v2 makes the repository **actually be the layer**: the single, enforced, sealed data-access path for the library — **reads AND indexing/rescanning** — with invalidation wired through it, media (art) reads designed in, and the duplication removed.

## 2. Goals / non-goals

**Goals**
- G1 One sealed read surface: all library reads go through `Repository`'s slices; nothing constructs a raw `IndexReader`.
- G2 Indexing/rescanning is a first-class part of the layer: one write-side **unit-of-work** owns scan→bake→persist→swap→**invalidate**.
- G3 Caches invalidate correctly on reindex (per-source block caches + the aggregate merge memo), wired so it's correct at any `N`.
- G4 **Hard** enforcement: the raw reader is unconstructible outside the repository (compiler + clippy + trybuild + arch-test).
- G5 Media (art) reads are designed in as a cached surface over `art.blob`, implemented in a phase coordinated with the live artwork branches.
- G6 Remove the duplication: the 5 reader sites, 3 baking sites, the `pack/unpack` spread, the dead v1 Repository, the two `Library` types.
- G7 Documented (crate rustdoc + a usage guide).

**Non-goals (v2)**
- N1 The decoded-record / identity-map cache (the EF-Core "L1 object cache") — a later phase; v2 earns the Repository's keep by making it the enforced single path + lifecycle owner.
- N2 In-place-only invalidation / flipping desktop to `N>0` block caching — kept behind the wired-but-reconstruction model.
- N3 Image decode / thumbnail / crop / hover / gallery — stays in the app's render tier.
- N4 Changing the `.soulidx` v9 or `art.blob` formats.

## 3. Architecture

```
┌─ soul-audio-library  (NEW crate, StdAdapter tier — the write-side unit-of-work) ─┐
│   state: roots · per-root ScanCache · source_bytes · the read aggregate · art   │
│   write: rescan(hints) = scan → bake → persist-identity → swap → invalidate     │
│   read:  catalog() → Repository<MultiCatalog>   (the ONE catalog read surface)  │
│   media: art(album, buf) → cached ArtStore over art.blob   (phased)             │
└──────────────────────────────────────────────────────────────────────────────────┘
          │ reads through
   Repository<MultiCatalog>                 ← sealed slice API (tracks/albums/artists/folders)
      MultiCatalog: Catalog + Invalidate    ← NOW cache-aware; fans invalidation to members
         members: Vec<Box<dyn Catalog + Invalidate + Send>>
            = IndexReader<CachedSource<S, N>>   (per-source block cache, repo-built)
         + orders/ranks merge memo (cleared on invalidate)
   Repository<IndexReader<CachedSource<S, N>>>   ← single-source surface (firmware, unchanged)
```

**Why this shape (and why it isn't an antipattern):** three layers, each one responsibility — per-source read+block-cache (`IndexReader<CachedSource>`), multi-source merge (`MultiCatalog` + its order memo), sealed read surface (`Repository`). Caching is **per-source** because each source is a separate index file — correct, not a smell. The Repository holds no cache itself in v2; it earns its layer as the **enforced single path + lifecycle/invalidation owner** (and gains a real object cache in the later record-cache phase, at which point it becomes a true EF-Core-style context rather than a facade). The write-side can't live in the `no_std`/Kernel repository (scan+bake are std) — hence the sibling StdAdapter `soul-audio-library`.

## 4. Workstreams (each its own plan→build; ordered)

### WS1 — `MultiCatalog` cache-aware + `Invalidate` (core)
- Widen the member type to `type Member = Box<dyn CatalogInvalidate + Send>` where `trait CatalogInvalidate: Catalog + Invalidate {}` + blanket impl.
- `impl Invalidate for MultiCatalog`: `invalidate_all` → fan out to every member + **clear its own `Cache { orders, ranks }` memo**; `invalidate_range` likewise (members + memo).
- `MultiCatalog::new` constructors updated to take `Invalidate`-capable members.
- Tests: construct a 2-source MultiCatalog over cached readers; mutate a backing buffer; `invalidate_all`; assert both per-source reads AND a re-merged order reflect fresh data.
- Tier: `soul-audio-multicatalog` stays StdAdapter; it already deps `soul-audio-catalog` (where `Invalidate` lives).

### WS2 — `soul-audio-library` crate, read side (core)
- New StdAdapter crate `crates/soul-audio-library`; add to workspace + `tiers.rs` MANIFEST (StdAdapter).
- Holds `catalog: Mutex<Repository<MultiCatalog>>` built from **repo-sanctioned** per-source readers (one constructor replaces the 5 hand-rolled sites). All catalog reads exposed through the `Repository` slices.
- Centralize `pack`/`unpack` behind the library/MultiCatalog boundary (callers get `TrackRef`/typed ids, not compound-id math).
- Deps: `soul-audio-repository` (Kernel read), `soul-audio-multicatalog` (StdAdapter), `soul-audio-import` (StdAdapter scan/bake), `soul-audio-catalog`.

### WS3 — `soul-audio-library` write side, the unit-of-work (core)
- Absorb `Library::scan_many(_incremental)` + the host's `rescan_build` body into `fn rescan(&mut self, hints) -> RescanResult`: scan affected roots (`soul-audio-import::scan_incremental_throttled`) → **one** baking entry point → persist-identity-**before**-publish (preserve the ordering contract) → rebuild/swap the aggregate → `self.catalog.invalidate()`.
- Owns the per-root `ScanCache` map + `source_bytes` cache (moved out of the host).
- Emits the `IdRemap` for the live-queue swap (keep the single funnel to the actor + UI).
- Tests: incremental rescan over fixtures changes counts; identity persisted before publish; invalidate called; byte-reuse for unaffected roots.

### WS4 — App adoption (ng repo)
- `soul-player-backend::Library` becomes a thin shell over `soul-audio-library` (or is replaced by it); all ~23 read methods route through the Repository slices; the 5 reader sites + 3 direct-bake sites + raw `MultiCatalog` disappear.
- Host `rescan_build` delegates to `library.rescan(...)`.
- Remove the app's direct `use soul_audio_index::IndexReader`. (`soul-audio-index` dep may remain only if still needed for the baker via `soul-audio-import`; prefer the app depends on `soul-audio-library`, not `-index`.)
- Verify: `cargo test -p soul-player-backend` green; behavior-preserving.

### WS5 — Hard enforcement (core + app)
- Seal `IndexReader::new`: only `soul-audio-repository` may construct it (a crate-feature `__internal-construct` that only the repository enables, or a sealed constructor token). Drop the public `pub use soul_audio_index::IndexReader` re-export (or make it `#[doc(hidden)]` + a sealed newtype that only the library builds).
- clippy `disallowed-types` on `soul_audio_index::IndexReader` for consumer crates; add `trybuild` compile-fail proving a consumer can't construct one.
- arch-test: only `{soul-audio-repository, soul-audio-library, multicatalog, import, organize}` may dep `soul-audio-index`; nobody else.

### WS6 — Media / art reads, coordinated phase (core + app)
- First-class cached `ArtStore` read surface: the library holds a **second** `CachedSource` over `art.blob` (art is a separate source → its own per-source cache), exposed as `library.art(album_art_id, buf)` / an `art()` slice, invalidated by the same `rescan` UoW.
- App: replace `backend/art.rs` disk-per-request `cover_bytes` with the baked+cached repo read where a baked cover exists (keep the external-file fallback for sources with no baked art).
- **Sequence with the live artwork branches** (`feat/artwork-*`, `…smtc-art`, `warm-startup`) — land after/with them to avoid merge collisions; coordinate before starting WS6 implementation.

### WS7 — Documentation
- Crate-level rustdoc on `soul-audio-repository` (read surface) + `soul-audio-library` (data-access + UoW) + the art surface; a usage guide under `docs/`.

## 5. Decisions (resolved with user 2026-11-29)
- Write-side = **new `soul-audio-library` crate** (reusable by app/CLI/server; keeps the repository pure `no_std`).
- Invalidation = **reconstruction + wire `invalidate()`** (correct now at `N=0`; already correct when desktop flips `N>0`). In-place-only deferred.
- Record/identity-map cache = **later phase** (not v2).
- Media = **designed in (this spec), implemented as a coordinated phase** (WS6).
- `MultiCatalog` member widening to `Catalog + Invalidate` is accepted (all aggregate members are cached readers).

## 6. Risks
- R1 `MultiCatalog` is `!Sync`; the member widening must not change its threading contract (reads stay behind the app's `Mutex`).
- R2 persist-identity-before-publish + journal-truncate-after ordering must be preserved verbatim when moving `rescan_build` (uid-reuse hazard).
- R3 The `IdRemap` swap carries queue-remap responsibility — the UoW swap is not a bare pointer replace.
- R4 Dual catalog holders (host `inner.library` + actor `TrackSource`) must stay a single funnel through the UoW.
- R5 `soul-audio-repository`/`soul-audio-library` are local worktree deps not yet on git `main`; new crates must land on the branch + `tiers.rs` MANIFEST or arch-tests fail.
- R6 WS6 races the hot artwork branches — coordinate, don't collide.

## 7. Testing & enforcement
- Per-WS TDD; `architecture-tests` extended (WS1 Invalidate fan-out proof; WS5 the index-dep allowlist + trybuild; WS2 the new crate tier).
- Behavior-preserving check on WS4 (`soul-player-backend` suite green).
- No-alloc discipline unaffected (the write side is std; the read side stays `no_std`).

## 8. Open items
- WS5 exact sealing mechanism (feature-gate vs constructor token) — decide against the real `IndexReader::new` at implementation.
- WS6 start gated on artwork-branch coordination.
- **WS3 header-reparse (surfaced in WS1 final review):** `IndexReader::new` parses the header/section table once; `invalidate()` only drops the block cache and never re-parses. So a member re-baked with a changed track count / section layout is **not** picked up by `invalidate()` alone — only record *content* bytes refresh. WS3's rescan unit-of-work must therefore **reconstruct/reopen the reader on a structural rescan** (not rely on `invalidate()`), or `IndexReader::invalidate` must be extended to re-parse the header. `MultiCatalog::invalidate` is correct for its content-refresh + memo-rebuild contract; this is the index layer's limitation. Decide the mechanism when building WS3.

## 9. Reality reconciliation (2026-11-29, after mapping the live app)

Mapping the **actual** app branch `feat/soulidx-cache` (worktree `D:\dev\soulaudio\ng-soulidx-cache`, ~28.7k lines ahead of `origin/main`) corrected several premises in §3–§6 above. Decision (user, 2026-11-29): **do full v2 including the app.**

- **App already adopted `CachedSource`** (commit `7ee04ab`): `type MemReader = IndexReader<CachedSource<FromStd<Cursor<IndexBlob>>, 0>>` (`IndexBlob = Arc<[u8]>`), **N=0 passthrough** at all 3 construction sites. So "route reads through the sanctioned cache" is already done — what remains is routing through `Repository`/a library crate and sealing the raw `IndexReader`.
- **Still-open gaps:** app still `use soul_audio_index::IndexReader` + builds `IndexReader::new` RAW at 3 sites in `soul-player-backend/src/library.rs`; still deps `soul-audio-index` directly; uses `Mutex<MultiCatalog>` not `Repository`; no `soul-audio-library` crate.
- **No `IdRemap`/journal/persist-identity (corrects R2/R3/R4):** identity survives a renumbering rescan via `Library::locator_of` (id→durable absolute-path locator) + `resolve_locators` (re-resolve against the new catalog). The queue is **not** auto-remapped; callers re-resolve via locators. WS3 preserves THIS contract — it does not invent a journal/IdRemap. `set_library` swaps the `Arc<dyn TrackSource>` resolver and clears the remote-aware aggregate.
- **View-oriented facade (corrects §3 read shape):** `Library` exposes `views()/views_by(axis) -> Vec<TrackView>` and id/locator plumbing — **no** per-entity `album()/artist()/folder()` reads; grouping is client-side. `TrackView` (`backend/src/types.rs`) carries host concerns (`remote_source`, `loudness`, `Arc<str>` interning) → **stays in the app.**
- **`soul-audio-library` design (supersedes §4 WS2/WS3 API sketch):** new StdAdapter crate holding `Mutex<Repository<MultiCatalog>>` + `roots`/`counts`; exposes construction (sanctioned `CachedSource`, N configurable, default 0), id/locator plumbing (`locate/path_of/locator_of/resolve_locators/resolve_playlist/source_counts/len/is_empty/duration_of`), write-side rescan UoW (`scan_many`/`scan_many_incremental`/`from_source_bytes` + invalidation), and a `read(|repo: &Repository<MultiCatalog>| …)` accessor so the app builds `TrackView`s **through** the Repository slices. Baking routes through a NEW thin `soul-audio-import::bake_input(&CatalogInput) -> Result<Vec<u8>, _>` so the crate needn't dep `soul-audio-index` directly (keeps `INDEX_DIRECT_DEP_ALLOWLIST` tight).
- **WS6 ≈ integration, not greenfield:** the media/scans/thumbnail subsystem already exists on `feat/soulidx-cache`. WS6 becomes "route the baked-art reads through the library's cached art surface where one exists," assessed against that subsystem — not a from-scratch build.
- **Branch strategy:** core work on `feat/repository-v2`; **app work on a NEW worktree/branch off `feat/soulidx-cache`** (never the existing `ng-soulidx-cache` checkout). App adopts the new crate by repointing its `soul-audio-*` path/patch deps at the core checkout that carries `soul-audio-library`.
- **Corrected site counts:** 3 reader-construction sites + 2 direct-bake sites + 1 `use soul_audio_index::IndexReader` + 8 prod `pack`/`unpack` sites — all but the pack/unpack enumerations concentrated in `library.rs`.
