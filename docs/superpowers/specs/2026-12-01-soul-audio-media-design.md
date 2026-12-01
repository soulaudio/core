# soul-audio-media: a unified visual-media subsystem in core

**Status:** design approved, pre-implementation.
**Date:** 2026-12-01.
**Repos:** CORE `soul-audio-core` (crates under `crates/`), APP `soul-player-ng` (`crates/soul-player-*`, `app/` Rune head).

## Goal

Move the "universal media retrieval" logic out of the app and into one core crate, `soul-audio-media`, so that every visual asset the UI shows (covers, scans, artist avatars, generated art, custom uploads; later PDF booklet pages and video poster frames) flows through a single, catalog-aware, enforced API. The app head becomes a thin GPU/GUI shim. This also deletes the dead `soul-audio-service` crate and collapses the ~3 duplicate cover-resolution heuristics to one.

## The two entry points (the architectural spine)

After this work a consumer (the app head, a server, a headless tool) is handed exactly two things and may use **only** these:

- **`Library` / `Repository`** (`soul-audio-library`) — all catalog **data**.
- **`MediaStore`** (`soul-audio-media`) — all visual **media**.

Enforced (arch tests + clippy, mirroring the existing `sealed_reader` test): outside these two crates there is **no** `std::fs` read of a track/image/side file, **no** `image`/`jxl` decode, **no** `IndexReader`/`CachedSource`/`MultiCatalog` construction, and **no** bespoke cover-resolution. Want data, go through `Library`; want a picture, go through `MediaStore`. `docs/ARCHITECTURE.md` states this rule.

## Naming and scope

The crate is **`soul-audio-media`**: "the library's visual media — everything that renders to displayable pixels." The test for membership is **renders-to-pixels (RGBA)**:

- **In scope now:** images — covers, scans, artist avatars, generated, custom uploads.
- **In scope later (same backbone, new request kinds + decoders behind cargo features):** PDF booklet pages (rasterize a page to an image), video poster/thumbnail frames.
- **Out of scope (separate subsystems):** lyrics (`.lrc`/`.txt`), cue sheets (the 0c cue parser), rip logs / `.nfo` / liner notes (info panel), metadata sidecars (the catalog). These are text/parse/data, not pixels. YAGNI: build only the image path now; the backbone is kind-agnostic so the rest slot in without redesign.

## The crate: `soul-audio-media` (std, StdAdapter tier)

Dependencies: `soul-audio-library` (key -> path/side resolution, catalog-aware), `soul-audio-tags` (embedded art + the shared cover-selection), `image` + `jxl-oxide` (decode; core already uses `image`), a ThumbHash implementation, and a `trait RemoteMediaSource` for HTTP (the host implements it with its blocking `reqwest` client; core stays transport-agnostic). It is desktop/server-side std; the DAP firmware never links it (firmware uses the orthogonal 1-bit `soul-audio-artbake`).

It owns, end to end: retrieval, decode->RGBA, downscale, the byte-budgeted memory cache, the content-addressed disk thumb cache, the priority worker pool, ThumbHash gen/decode, the progressive best-tier-now logic, and the custom-art store.

### The app boundary (what the app keeps)

`app/src/media/` collapses to a thin shim: take core's decoded RGBA -> `rune` `ImageCache::rgba(w,h,rgba)` -> `Image` (GPU upload); wire rune's `Waker`/`AppHandle` to core's `on_ready` notification; keep only rune's `ImageCache` (GPU-texture handles). No decode, retrieval, disk/byte cache, pool, or ThumbHash logic remains in the app. The app's GPU-handle memo is a different layer from core's decoded-pixel/disk cache, not a duplicate. The current `cache.load_mime` path (where rune decodes encoded bytes and silently fails webp/jxl) is retired in favor of core-decodes -> `cache.rgba` -- a correctness win.

## Public API (readable, universal)

```rust
let media = MediaStore::new(MediaConfig { cache_dir, custom_dir, mem_budget, workers });
media.on_ready(move || host.wake());                   // wire the UI wakeup once

// The ONE universal read -- any visual asset, any size, best tier available now:
let frame = media.get(MediaRequest::TrackCover(track_id), size);   // -> MediaFrame
let frame = media.get(MediaRequest::Scan { album, index }, size);
let frame = media.get(MediaRequest::ArtistAvatar(artist), size);

media.pump();                                          // drain finished decodes each frame
media.set_custom(MediaEntity::Album(album), &picked_file)?;        // upload custom art
media.clear_custom(MediaEntity::Album(album))?;
media.forget(&MediaRequest::AlbumCover(album));        // invalidate on change
```

- `get(request, size) -> MediaFrame` is the whole read surface. `MediaFrame { full: Option<Rgba>, placeholder: Option<Rgba> }` carries the progressive tiers (decoded full RGBA, else ThumbHash blur). `size` is the target display size (bucketed).
- `pump()` drains finished jobs, updates the core caches, and returns the finished `(key, MediaFrame)`s for the app to GPU-upload.
- `on_ready(cb)` fires `cb` from the completion side so the host wakes its UI. `pump` + `on_ready` are the entire async contract (platform-agnostic).
- `set_custom` / `clear_custom` / `forget` are the writes/invalidation.

### The request model

```rust
pub enum MediaRequest {
    TrackCover(TrackId),
    AlbumCover(AlbumRef),
    ArtistAvatar(ArtistRef),
    Scan { album: AlbumRef, index: u32 },
    Generated(u64),           // deterministic seed
    Custom(MediaEntity),
    // later: Booklet { pdf, page }, VideoPoster(..)
}
pub enum MediaEntity { Album(AlbumRef), Artist(ArtistRef) }
```

Exact id/ref types are taken from `soul-audio-library`/`soul-audio-catalog` during implementation (TrackId, and the durable album/artist refs the app already threads).

## Mechanics

### Per-request retrieval (request -> encoded bytes, via `Library`)

| Request | Resolution |
|---|---|
| `TrackCover(track)` | `path_of(track)` -> embedded front picture (`soul-audio-tags`), else external cover file (shared selection) |
| `AlbumCover(album)` | local: representative track -> as `TrackCover`; remote source: `RemoteMediaSource::fetch_cover` |
| `ArtistAvatar(artist)` | custom store first; else representative cover track's art; else `Generated` by artist seed |
| `Scan { album, index }` | album -> `SIDE_FILES` (core) -> the index-th scan image -> local `fs::read` of the core-resolved path, or `RemoteMediaSource::fetch_side` |
| `Generated(seed)` | deterministic PNG synthesis (pure, in core) |
| `Custom(entity)` | read the custom-art store by entity slug |

All path/side/album resolution goes through `Library`. No ad-hoc catalog access.

### The one cover-selection heuristic -- placed in `soul-audio-tags`

The duplicated *logic* (cover-name-stem priority -> size tiebreak) converges into one pure function in `soul-audio-tags::side`, next to its existing `classify`. `soul-audio-tags` is `#![cfg_attr(not(test), no_std)]`, so the shared function must be **pure and no-alloc** -- it does **not** touch the filesystem. It takes an already-gathered candidate list and returns the winner's index:

```rust
// in soul-audio-tags/src/side.rs (no_std, no-alloc)
pub enum Tiebreak { Smallest, Largest }
pub fn best_cover(candidates: &[(&str, u64)], tiebreak: Tiebreak) -> Option<usize>;
```

Each caller gathers candidates its own (inherently different) way and calls it:
- `soul-audio-media` at display time -- `std::fs::read_dir` of the album folder + `Scans/`-style siblings,
- `soul-audio-import` baker at bake time -- the already-walked file list (`DirFiles`).

So the fs-gathering and `Scans/`-subdir search stay in the (std) callers; only the name-priority + tiebreak heuristic -- the actual duplicated bulk -- is shared and lives in `side` next to the classifier that already knows cover/scan roles.

**Tiebreak is a parameter, not a baked-in choice.** The two callers deliberately differ on a name tie: the import baker prefers the **largest** (best-quality cover for the `art.blob`), the display path prefers the **smallest** (a front scan, not a large booklet insert). `Tiebreak` carries that; everything else is shared. This collapses the three duplicate heuristics (backend `cover_bytes`, baker `cover.rs`, dead service) to one.

### New core resolution primitive: album-uid -> AlbumId
Core today resolves only **track** uids (`Catalog::id_for_uid`); the app maps `(source_uid, album_uid) -> AlbumId` itself. `MediaStore`'s `AlbumCover`/`Scan` requests carry `(source_uid, album_uid)`, so Phase 1 **adds** an album-uid resolver to the catalog/library layer (e.g. `Catalog::album_id_for_uid(uid) -> Option<AlbumId>`, and a `Library`/`Repository` path that selects the source by `source_uid` then resolves the album), mirroring the existing track-uid machinery over the `ALBUM_UIDS` index section. This is the one genuinely new core primitive (not a lift).

### The remote seam

```rust
pub trait RemoteMediaSource: Send + Sync {
    fn fetch_cover(&self, source: SourceUid, album: AlbumUid, px: u32) -> Option<EncodedImage>;
    fn fetch_side (&self, source: SourceUid, album: AlbumUid, index: u32) -> Option<EncodedImage>;
}
```

Core defines it; the host implements it with its blocking `reqwest` client. Calls run on worker threads (blocking HTTP is fine there), so the trait is synchronous and core never pulls `reqwest`/async.

## The kind-agnostic backbone

### Non-blocking request flow
`get` never does I/O or a decode on the caller's thread:
1. Memory hit (decoded RGBA for `(request, size-bucket)`) -> return `MediaFrame { full }`.
2. Disk hit (thumb + ThumbHash sidecar for the content stamp) -> return `MediaFrame { placeholder: blur }` and enqueue a cheap disk-load.
3. Cold -> return `MediaFrame { }` (skeleton) and enqueue a full retrieve->decode job.

### Caches (core owns the expensive ones)
- **Memory:** decoded RGBA keyed by `(request, size-bucket)`, bounded by a byte budget with eviction.
- **Disk:** content-addressed, persistent: one expensive full decode -> a small downscaled thumb (quality-85) + a tiny ThumbHash sidecar, so an asset is decoded once ever across restarts. The app supplies the cache dir; core owns addressing + eviction.

### Priority worker pool
Core owns N worker threads. A job is `(key, request, size, priority)`; the caller sets priority so visible tiles decode first. A worker runs retrieve-bytes -> decode->RGBA -> downscale-to-tier -> ThumbHash -> write mem + disk -> push to a completion queue. The pool is entirely core-side.

### Progressive + notification
`MediaFrame` always carries the best tier available now; successive `get`s upgrade as jobs finish (blur-in and lower-res-first are inherent). `on_ready(cb)` wakes the host; `pump()` drains the completion queue, updates caches, and returns finished frames for GPU upload.

### Custom-art upload
`set_custom(entity, &source_file)`: validate it decodes, copy (optionally downscale/re-encode) into the custom-art store (app-supplied dir) under an entity slug, compute + store its ThumbHash, invalidate that entity's cached frames. `clear_custom(entity)` removes + invalidates. (The app's `app/src/covers.rs` store, lifted to core; app provides the dir.)

## Enforcement

- **Core arch test** (new, `sealed_reader`-style): image decode + the `image`/`jxl` deps + cover retrieval confined to `soul-audio-media` (artbake's 1-bit DAP encoder allowlisted, orthogonal); cover-selection exists only in `soul-audio-tags` (fail any re-implementation of the stem list/selection elsewhere).
- **App arch test:** the existing `app/src/arch_tests.rs` evolves from "decode confined to `app/src/media`" to "`app/src/media` is a thin shim over `MediaStore`" -- no `image`/`jxl` decode, no track/image/side `fs::read`, no bespoke cover-resolution anywhere in the app.
- **clippy** `disallowed-types/methods` in the app: ban `image`/`jxl_oxide` decode outside the thin shim, plus the already-banned `IndexReader`/`CachedSource`/`MultiCatalog`.
- **ARCHITECTURE.md:** document the two entry points (`Library` for data, `MediaStore` for media) and the no-direct-disk/decoder rule.

## Deletions and convergence (fold into Phase 1)

- Delete `soul-audio-service` (confirmed dead: no binary, no non-dev dependent, zero app references; compiles only as a default-member). Remove it from `Cargo.toml` `members`/`default-members`; update its four test references (`architecture-tests/tests/extension_lists.rs` LISTS[1], `layering.rs`'s `soul-audio-service` entry, `tiers.rs`'s tier manifest entry, `xtask/src/gate.rs`'s change-scoping map); clean three stale comments (`soul-audio-tags/Cargo.toml`, `soul-audio-desktop/src/decoder.rs`, the `differential.rs` framing).
- Converge `soul-audio-import/src/cover.rs` onto the shared `soul-audio-tags` selection.

## Out of scope

- **`.soulidx` reader cache config** -- already optimal: N=0 passthrough over the in-memory blob for desktop + remote; N>0 reserved for the not-yet-live DAP SD reader (`CardRepo<S, N>` is already generic). Nothing changes here.
- **Lyrics / cue / logs / metadata** -- separate subsystems (text/parse/data).
- **PDF / video** -- future `MediaRequest` kinds on this backbone; not built now.

## Phasing (cross-repo, PRs to main, core first)

- **Phase 1 (core PR -> soul-audio-core main):** create `soul-audio-media` (backbone + image handler + request model + remote trait + custom store); move cover-selection into `soul-audio-tags`; delete `soul-audio-service` (+ its 4 test refs + 3 comments); converge the import baker; add the core arch test + ARCHITECTURE update. Fully headless-testable.
- **Phase 2 (app PR -> soul-player-ng main):** rewire `app/src/media/` to a thin GPU shim over `MediaStore` (delete the lifted `decode/disk/pool/cache` + the retrieval in `mod.rs`); `backend::art::cover_bytes` -> gone (core owns it); wire `on_ready`->`Waker`, `pump`->GPU upload; host implements `RemoteMediaSource`; add the app arch tests + clippy bans.

Each phase gets its own implementation plan; Phase 1 merges before Phase 2 begins (mirroring #195 -> #499).

## Testing

`soul-audio-media` is fully headless-testable locally (no GPU): decode->RGBA dims/downscale; cache hit/miss/eviction; disk thumb + ThumbHash round-trip; cover-selection picks; pool completes + notifies; custom upload/clear; remote via a fake `RemoteMediaSource`. The app's GPU upload stays CI-only; the shim wiring + views stay in the app's headless tests.

## Global constraints (binding on every task)

- `CARGO_TARGET_DIR=E:/cargo-target/<worktree>` in every shell (D: is nearly full). Core worktree for this effort: `D:/dev/soulaudio/core-media`.
- Conventional Commits, **no** AI/Claude/Co-Authored-By attribution. Never `--no-verify`; never bypass signing.
- App repo bans em-dashes in commits/content (use hyphens). The `app/` workspace needs the nightly toolchain pinned in `app/rust-toolchain.toml` (run cargo from `app/`). Core uses the pinned stable (1.93.1).
- The app GPU build is CI-only; `cargo check`/`clippy`/`test` run locally. Land via PRs to `main` (squash; strict up-to-date; signed; conversations resolved; the app's required check is the aggregate "CI success").
