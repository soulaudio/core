# soul-audio-repository v1 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship a `no_std` core crate `soul-audio-repository` that is the sole sanctioned, transparently-caching, per-entity read API over `.soulidx`, and migrate the two consumers to it.

**Architecture:** A `CachedSource<S, const N>` CLOCK block cache (4 KiB frames, O(1) generation-bump invalidation, compile-time `N=0` passthrough) sits under `IndexReader`; a `Repository` context exposes per-entity vertical slices (`tracks/albums/artists/folders`) that delegate to the `Catalog` port. The raw reader is removed from consumers' dependency graphs (compiler can't name it) and the edge is pinned by `architecture-tests` + clippy + trybuild.

**Tech Stack:** Rust 2024 (rust-version 1.85), `no_std` + `embedded_io` 0.6, const generics, `cargo xtask` for CI/hooks, `trybuild` for compile-fail.

**Spec:** `docs/superpowers/specs/2026-11-29-soulidx-repository-design.md`

## Global Constraints

- Work only in worktree `D:\dev\soulaudio\core-soulidx-cache` (branch `feat/soulidx-cache`).
- **Every shell** sets `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache` (incl. before commit — hooks build). D: is nearly full.
- Commits: **Conventional Commits**, no AI/Claude/Co-Authored-By trailers. **Never** `--no-verify`; never bypass signing. Let `cargo xtask check-commit-msg` gate.
- New crate is **`no_std`**, **no global allocator on the default surface** (`alloc` behind a feature, `std` behind `std`). Edition 2024, `rust-version.workspace`, `license.workspace`, `[lints] workspace = true`.
- Tier = **Kernel** (may depend only on Kernel crates: `soul-audio-core`, `soul-audio-catalog`, `soul-audio-index`, `embedded-io`). No `std`/alloc in the default build. `architecture-tests` must keep passing.
- TDD: write the failing test, watch it fail, implement minimally, watch it pass, commit. Scoped tests: `cargo test -p soul-audio-repository`. Full gate once before the final commit: `cargo xtask ci`.

---

### Task 1: Scaffold the `soul-audio-repository` crate

**Files:**
- Create: `crates/soul-audio-repository/Cargo.toml`
- Create: `crates/soul-audio-repository/src/lib.rs`
- Modify: `Cargo.toml` (workspace `members` + `default-members`: add `"crates/soul-audio-repository"`)

**Interfaces:**
- Produces: crate `soul-audio-repository` (lib), `#![no_std]`, features `default=[]`, `alloc=[]`, `std=["alloc"]`.

- [ ] **Step 1: Write `Cargo.toml`**

```toml
[package]
name = "soul-audio-repository"
version = "0.1.0"
edition.workspace = true
rust-version.workspace = true
license.workspace = true
description = "no_std sanctioned caching, per-entity read API over the .soulidx catalog (the only way to read the index). See docs/superpowers/specs/2026-11-29-soulidx-repository-design.md."

[lints]
workspace = true

[features]
default = []
alloc = ["soul-audio-index/alloc"]
std = ["alloc"]

[dependencies]
soul-audio-core = { path = "../soul-audio-core" }
soul-audio-catalog = { path = "../soul-audio-catalog" }
soul-audio-index = { path = "../soul-audio-index" }
embedded-io = { workspace = true }
```

- [ ] **Step 2: Write `src/lib.rs` skeleton**

```rust
#![no_std]
//! The sanctioned, caching, per-entity read API over a baked `.soulidx`.
//!
//! Nothing outside this crate should read the index directly — construct a
//! [`Repository`] and go through its per-entity slices.
#[cfg(feature = "alloc")]
extern crate alloc;

mod cache;
mod invalidate;
mod repository;
mod tracks;
mod albums;
mod artists;
mod folders;

pub use cache::{CachedSource, BLOCK};
pub use invalidate::Invalidate;
pub use repository::Repository;
pub use tracks::Tracks;
pub use albums::Albums;
pub use artists::Artists;
pub use folders::Folders;
```

Create empty module files (`cache.rs`, `invalidate.rs`, `repository.rs`, `tracks.rs`, `albums.rs`, `artists.rs`, `folders.rs`) with a `//!` doc line each so `lib.rs` compiles; real content lands in later tasks. For Task 1 only, comment out the `pub use`/`mod` lines for not-yet-created items, or stub each module with the minimal public item. Simplest: create all module files now with a `// placeholder` + the minimal type alias so the whole thing builds; subsequent tasks replace bodies.

- [ ] **Step 3: Add to the workspace**

Edit the root `Cargo.toml` `[workspace] members` and `default-members` arrays: add `"crates/soul-audio-repository",` (both lists).

- [ ] **Step 4: Build**

Run: `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache cargo build -p soul-audio-repository`
Expected: builds clean.

- [ ] **Step 5: Commit**

```bash
export CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache
git add crates/soul-audio-repository Cargo.toml
git commit -m "feat(repository): scaffold no_std soul-audio-repository crate"
```

---

### Task 2: `BlockCache<const N>` — CLOCK arena (pure, no I/O)

**Files:**
- Create: `crates/soul-audio-repository/src/cache.rs` (the `BlockCache` half)
- Test: inline `#[cfg(test)]` in `cache.rs`

**Interfaces:**
- Produces:
  - `pub const BLOCK: usize = 4096;`
  - `pub(crate) struct BlockCache<const N: usize>` with:
    - `fn new() -> Self`
    - `fn get(&self, block: u64) -> Option<&[u8; BLOCK]>` — hit sets ref-bit; miss → `None`.
    - `fn put(&mut self, block: u64) -> &mut [u8; BLOCK]` — CLOCK-evict a victim, claim the frame for `block` at the current generation, return it for the caller to fill.
    - `fn invalidate_all(&mut self)` — `gen += 1` (O(1); stale frames become victims).
    - `fn invalidate_range(&mut self, lo: u64, hi: u64)` — mark frames whose block ∈ [lo,hi] invalid (v1 may bump gen if the range covers everything).
    - `fn hits(&self) -> u64`, `fn misses(&self) -> u64` (cfg(test)/metrics).

- [ ] **Step 1: Write failing tests**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn miss_then_hit() {
        let mut c = BlockCache::<4>::new();
        assert!(c.get(10).is_none());
        c.put(10).copy_from_slice(&[1u8; BLOCK]);
        assert_eq!(c.get(10).unwrap()[0], 1);
    }
    #[test] fn evicts_when_full_clock() {
        let mut c = BlockCache::<2>::new();
        for b in [1u64, 2] { c.put(b)[0] = b as u8; }
        // touch block 1 so it survives the next eviction (ref-bit set)
        let _ = c.get(1);
        c.put(3)[0] = 3;            // evicts 2 (1 had its ref-bit set)
        assert!(c.get(2).is_none());
        assert!(c.get(1).is_some());
    }
    #[test] fn invalidate_all_drops_everything_lazily() {
        let mut c = BlockCache::<4>::new();
        c.put(10)[0] = 9;
        c.invalidate_all();
        assert!(c.get(10).is_none());   // stale generation ⇒ miss
        c.put(10)[0] = 7;               // refills
        assert_eq!(c.get(10).unwrap()[0], 7);
    }
}
```

- [ ] **Step 2: Run, verify fail** — `… cargo test -p soul-audio-repository cache::tests` → FAIL (BlockCache missing).

- [ ] **Step 3: Implement `BlockCache`**

```rust
//! Fixed-capacity CLOCK block cache (no alloc). `N` = frame count.
pub const BLOCK: usize = 4096;

#[derive(Clone, Copy)]
struct Tag { block: u64, gen: u32, valid: bool, refbit: bool }

pub(crate) struct BlockCache<const N: usize> {
    frames: [[u8; BLOCK]; N],
    tags: [Tag; N],
    hand: usize,
    gen: u32,
    hits: u64,
    misses: u64,
}

impl<const N: usize> BlockCache<N> {
    pub fn new() -> Self {
        Self {
            frames: [[0u8; BLOCK]; N],
            tags: [Tag { block: 0, gen: 0, valid: false, refbit: false }; N],
            hand: 0, gen: 1, hits: 0, misses: 0,
        }
    }
    fn live(&self, i: usize) -> bool { self.tags[i].valid && self.tags[i].gen == self.gen }

    pub fn get(&self, block: u64) -> Option<&[u8; BLOCK]> {
        for i in 0..N {
            if self.live(i) && self.tags[i].block == block {
                // ref-bit set via a cell-free trick: see note — get takes &self,
                // so store refbit updates in `put`/a separate touch(). For v1,
                // expose `touch(&mut self, i)` and have CachedSource call the
                // &mut path. Simplest correct v1: make get(&mut self).
                return Some(&self.frames[i]);
            }
        }
        None
    }
    // NOTE: to keep ref-bit updates on hit, implement `get` as `&mut self`
    // (CachedSource::read is &mut self anyway). Final signature:
    //   pub fn get(&mut self, block: u64) -> Option<&[u8; BLOCK]>
    // setting tags[i].refbit = true and hits += 1 on hit.

    pub fn put(&mut self, block: u64) -> &mut [u8; BLOCK] {
        self.misses += 1;
        let victim = self.clock_victim();
        self.tags[victim] = Tag { block, gen: self.gen, valid: true, refbit: false };
        &mut self.frames[victim]
    }
    fn clock_victim(&mut self) -> usize {
        loop {
            let i = self.hand;
            self.hand = (self.hand + 1) % N;
            if !self.live(i) { return i; }            // free/stale slot
            if self.tags[i].refbit { self.tags[i].refbit = false; } // second chance
            else { return i; }
        }
    }
    pub fn invalidate_all(&mut self) { self.gen = self.gen.wrapping_add(1); if self.gen == 0 { self.hard_clear(); } }
    fn hard_clear(&mut self) { for t in &mut self.tags { t.valid = false; } self.gen = 1; }
    pub fn invalidate_range(&mut self, lo: u64, hi: u64) {
        for t in &mut self.tags { if t.valid && t.block >= lo && t.block <= hi { t.valid = false; } }
    }
    #[allow(dead_code)] pub fn hits(&self) -> u64 { self.hits }
    #[allow(dead_code)] pub fn misses(&self) -> u64 { self.misses }
}
```

Adjust `get` to `&mut self` (per the NOTE) and set `refbit`/`hits` on hit; fix the tests to `let mut c` (already). Keep `N` tiny → linear set scan is fine (fully-associative CLOCK); set-associative indexing is a later optimization, not needed for v1 correctness.

- [ ] **Step 4: Run, verify pass** — `… cargo test -p soul-audio-repository cache::tests` → PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat(repository): CLOCK block cache with generation invalidation"`

---

### Task 3: `CachedSource<S, const N>` — `embedded_io` Read+Seek over the cache

**Files:** `crates/soul-audio-repository/src/cache.rs` (the `CachedSource` half) · tests inline.

**Interfaces:**
- Consumes: `BlockCache<N>` (Task 2); `embedded_io::{Read, Seek, SeekFrom, ErrorType}`; `soul_audio_core::SeekSource`.
- Produces:
  - `pub struct CachedSource<S, const N: usize> { inner: S, pos: u64, cache: BlockCache<N> }`
  - `impl<S: SeekSource, const N: usize> CachedSource<S, N> { pub fn new(inner: S) -> Self; pub fn into_inner(self) -> S; }`
  - `impl<S, const N> embedded_io::ErrorType/Read/Seek for CachedSource<S, N>` (so it satisfies `SeekSource`'s blanket).
  - `Invalidate` impl (Task 4).
  - **Passthrough:** when `N == 0`, reads go straight to `inner` (the `BlockCache<0>` has no frames; `get` always misses, `put` is unreachable — special-case `N==0` to read directly, no copy via cache).

- [ ] **Step 1: Write failing tests** (use an in-RAM `SliceSource` as `inner`)

```rust
#[cfg(test)]
mod cs_tests {
    use super::*;
    use soul_audio_core::SliceSource;
    fn data() -> alloc::vec::Vec<u8> { (0..16384u32).map(|i| i as u8).collect() }
    #[test] fn reads_match_direct() {
        let d = data();
        let mut cs = CachedSource::<_, 8>::new(SliceSource::new(&d));
        let mut buf = [0u8; 300];
        // read across a block boundary (offset 4000..4300)
        embedded_io::Seek::seek(&mut cs, embedded_io::SeekFrom::Start(4000)).unwrap();
        embedded_io::Read::read_exact(&mut cs, &mut buf).unwrap();
        assert_eq!(buf.as_slice(), &d[4000..4300]);
    }
    #[test] fn second_read_is_cached() {
        let d = data();
        let mut cs = CachedSource::<_, 8>::new(SliceSource::new(&d));
        let mut b = [0u8; 10];
        for _ in 0..2 { embedded_io::Seek::seek(&mut cs, embedded_io::SeekFrom::Start(100)).unwrap();
            embedded_io::Read::read_exact(&mut cs, &mut b).unwrap(); }
        assert!(cs.cache_misses() <= 1); // only the first touch of block 0 missed
    }
    #[test] fn passthrough_n0_equals_direct() {
        let d = data();
        let mut cs = CachedSource::<_, 0>::new(SliceSource::new(&d));
        let mut b = [0u8; 50];
        embedded_io::Seek::seek(&mut cs, embedded_io::SeekFrom::Start(9000)).unwrap();
        embedded_io::Read::read_exact(&mut cs, &mut b).unwrap();
        assert_eq!(b.as_slice(), &d[9000..9050]);
    }
}
```
(`#![cfg_attr(test, ...)]` needs `extern crate alloc` + `std` for `Vec` in unit tests — gate these tests behind `#[cfg(all(test, feature = "std"))]` and run with `--features std`, OR use a fixed `[u8; 16384]` array to stay alloc-free. Prefer the array to keep tests no-alloc.)

- [ ] **Step 2: Run, verify fail.**

- [ ] **Step 3: Implement `CachedSource`**

```rust
use embedded_io::{ErrorType, Read, Seek, SeekFrom};
use soul_audio_core::SeekSource;

pub struct CachedSource<S, const N: usize> { inner: S, pos: u64, cache: BlockCache<N> }

impl<S: SeekSource, const N: usize> CachedSource<S, N> {
    pub fn new(inner: S) -> Self { Self { inner, pos: 0, cache: BlockCache::new() } }
    pub fn into_inner(self) -> S { self.inner }
    #[cfg(test)] pub fn cache_misses(&self) -> u64 { self.cache.misses() }
}

impl<S: SeekSource, const N: usize> ErrorType for CachedSource<S, N> { type Error = S::Error; }

impl<S: SeekSource, const N: usize> Seek for CachedSource<S, N> {
    fn seek(&mut self, from: SeekFrom) -> Result<u64, S::Error> {
        // resolve to absolute via inner (handles End/Current), cache pos
        let p = self.inner.seek(from)?; self.pos = p; Ok(p)
    }
}

impl<S: SeekSource, const N: usize> Read for CachedSource<S, N> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize, S::Error> {
        if N == 0 || out.is_empty() {
            self.inner.seek(SeekFrom::Start(self.pos))?;
            let n = self.inner.read(out)?; self.pos += n as u64; return Ok(n);
        }
        // Serve `out` block-by-block from the cache, filling misses from inner.
        let mut done = 0usize;
        while done < out.len() {
            let abs = self.pos + done as u64;
            let block = abs / BLOCK as u64;
            let within = (abs % BLOCK as u64) as usize;
            if self.cache.get(block).is_none() {
                // fill: read the whole block from inner (clamp tail at EOF)
                let base = block * BLOCK as u64;
                self.inner.seek(SeekFrom::Start(base))?;
                let frame = self.cache.put(block);
                read_fill(&mut self.inner, frame)?; // read up to BLOCK, zero-pad tail
            }
            let frame = self.cache.get(block).unwrap();
            let n = core::cmp::min(BLOCK - within, out.len() - done);
            out[done..done + n].copy_from_slice(&frame[within..within + n]);
            done += n;
        }
        self.pos += done as u64;
        Ok(done)
    }
}

// read up to BLOCK bytes into `frame`, zero-filling the remainder past EOF.
fn read_fill<S: Read>(inner: &mut S, frame: &mut [u8; BLOCK]) -> Result<(), S::Error> {
    let mut filled = 0;
    while filled < BLOCK { match inner.read(&mut frame[filled..])? { 0 => break, k => filled += k } }
    for b in &mut frame[filled..] { *b = 0; }
    Ok(())
}
```
Note: `read` may return fewer than `out.len()` only at true EOF; for `read_exact` callers that's handled by `embedded_io`'s provided `read_exact`. Verify EOF semantics match `SliceSource`.

- [ ] **Step 4: Run, verify pass.**
- [ ] **Step 5: Commit** — `git commit -m "feat(repository): CachedSource block-caching SeekSource with N=0 passthrough"`

---

### Task 4: `Invalidate` trait + forwards

**Files:** `src/invalidate.rs`; small additions to `soul-audio-index` (`reader.rs`) and `soul-audio-multicatalog` (`lib.rs`).

**Interfaces:**
- Produces:
  - `pub trait Invalidate { fn invalidate_all(&mut self); fn invalidate_range(&mut self, lo: u64, hi: u64); }`
  - `impl<S: SeekSource, const N: usize> Invalidate for CachedSource<S, N>` → calls `self.cache.invalidate_*`.
  - In `soul-audio-index`: `impl<S: Invalidate> Invalidate for IndexReader<S>` forwarding directly to the inner source — the impl lives in the index crate so it can touch `self.src` directly: `fn invalidate_all(&mut self) { self.src.get_mut().invalidate_all() }` (and `invalidate_range` likewise). No extra accessor needed.
  - `Invalidate` is defined in **`soul-audio-catalog`** (Kernel, no cycle; both `soul-audio-index` and `soul-audio-repository` already depend on it) and re-exported as `soul_audio_repository::Invalidate` (via `src/invalidate.rs` → `pub use soul_audio_catalog::Invalidate;`, surfaced by `lib.rs`).
  - **MultiCatalog: NOT in v1.** `MultiCatalog` does NOT impl `Invalidate` in v1 (would require widening its `Member = Box<dyn Catalog + Send>` to carry `Invalidate`, a broad ripple). Desktop uses `N=0` (invalidate is a no-op there) and rebuilds its `Library` on re-bake, so it doesn't need `Repository::invalidate`. Only the firmware single-reader path needs real invalidation. Deferred to a later phase if the desktop cache is ever enabled.

- [ ] Step 1–5 (TDD): test that `cs.invalidate_all()` makes a previously cached offset re-read after the backing bytes change (use a small custom test source that flips which buffer it serves after a flag, so the same offset yields new bytes); `IndexReader::with_src_mut` reaches the source; `IndexReader<CachedSource<_,0>>::invalidate_all()` is a no-op (N=0). Implement, run, commit `feat(catalog,index,repository): Invalidate trait + CachedSource/IndexReader forwards`.

> Decisions finalized: `Invalidate` lives in `soul-audio-catalog` (Kernel, no cycle), re-exported as `soul_audio_repository::Invalidate`. Only `CachedSource` (repository) and `IndexReader<S: Invalidate>` (index, forwarding via `with_src_mut`) impl it in v1. `Repository`'s `invalidate`/`reset_source` are gated on `C: Invalidate` (Task 5), so `Repository<MultiCatalog>` simply lacks those methods — the slices work for any `C: Catalog`.

---

### Task 5: `Repository` context + construction + `invalidate`

**Files:** `src/repository.rs`; tests inline (need a baked `.soulidx` fixture — reuse `soul-audio-index` test helpers / `soul-audio-import::bake` behind `std` test feature).

**Interfaces:**
- Consumes: `CachedSource` (T3), `Invalidate` (T4), `soul_audio_index::IndexReader`, `soul_audio_catalog::Catalog`.
- Produces (impls SPLIT BY BOUND so slices work for any `Catalog` and invalidate only exists when `C: Invalidate`):
  - `pub struct Repository<C: Catalog> { cat: C }`
  - `impl<C: Catalog> Repository<C> { pub fn from_catalog(cat: C) -> Self; pub fn tracks(&self)->Tracks<'_,C>; pub fn albums(&self)->Albums<'_,C>; pub fn artists(&self)->Artists<'_,C>; pub fn folders(&self)->Folders<'_,C>; }`
  - `impl<S: SeekSource, const N: usize> Repository<IndexReader<CachedSource<S, N>>> { pub fn open(src: S) -> Self // = from_catalog(IndexReader::new(CachedSource::new(src))); pub fn reset_source(&mut self, src: S) // rebuild inner reader }`
  - `impl<C: Catalog + Invalidate> Repository<C> { pub fn invalidate(&mut self) { self.cat.invalidate_all() } }` — present only for Invalidate-capable catalogs (e.g. `IndexReader<CachedSource<_, N>>`); `Repository<MultiCatalog>` simply lacks `invalidate` in v1.
- [ ] Steps 1–5 (TDD): open over a baked fixture (reuse `soul-audio-index`/`soul-audio-import` test bake helpers behind the `std` dev feature), `repo.tracks().count()` matches the fixture; `repo.invalidate()` compiles + no-ops at N=0. (Slices themselves are Tasks 6–9; Task 5 may stub `Tracks` etc. minimally or land after 6–9 — if the slice types don't exist yet, define empty `pub struct Tracks<'a, C>(&'a C);` placeholders here and flesh them out in 6–9.) Commit `feat(repository): Repository context with open/from_catalog/invalidate`.

---

### Task 6: `Tracks<'_>` slice

**Files:** `src/tracks.rs`; tests inline.

**Interfaces:**
- Produces `pub struct Tracks<'a, C: Catalog>(&'a C);` with methods mirroring the `Catalog` track surface, delegating 1:1:
  - `count() -> u32` (→ `track_count`), `by_id(TrackId) -> Result<TrackRec, CatalogError>` (→ `track`), `order_len(BrowseAxis)`, `order(BrowseAxis, u32)`, `file_name(TrackId, &mut [u8])`, `segment(TrackId)`, `track_uid`, `audio_key`, `id_for_uid`, `loudness`, `mbid`, `resolve_locator`/`resolve_locator_at`.
- [ ] Steps 1–5 (TDD): golden test — for every id in a fixture, `repo.tracks().by_id(id)` equals a direct `IndexReader::track(id)`. Commit `feat(repository): tracks vertical slice`.

### Task 7: `Albums<'_>` slice
Mirror the album surface: `count`(→`album_count`), `by_id`(→`album`), `track(AlbumId,u32)`(→`album_track`), `track_count(AlbumId)`(→`album_track_count`), `uid`, `mbid`, `disc`, `side_file`/`side_file_count`. TDD golden vs direct. Commit `feat(repository): albums vertical slice`.

### Task 8: `Artists<'_>` slice
`count`(→`artist_count`), `name(ArtistId,&mut[u8])`, `sort_name(…)`. TDD golden. Commit `feat(repository): artists vertical slice`.

### Task 9: `Folders<'_>` slice
`count`(→`folder_count`), `by_id`(→`folder`), `path(FolderId,&mut[u8])`(→`folder_path`, the expensive chain-walk). TDD golden. Commit `feat(repository): folders vertical slice`.

---

### Task 10: Enforcement — arch-tests + clippy + trybuild

**Files:**
- Modify: `crates/architecture-tests/tests/tiers.rs` (classify `soul-audio-repository = Kernel`), `tests/layering.rs` (new allowlist/rule).
- Create: `crates/architecture-tests/tests/no_raw_reader.rs` (trybuild) + `tests/compile-fail/raw_reader_outside.rs`.
- Modify: `clippy.toml` (root) — `disallowed-types`.
- Modify: `crates/architecture-tests/Cargo.toml` — add `trybuild` dev-dep.

**Interfaces:** consumes the resolved dep graph.

- [ ] **Step 1 (test):** add to `tiers.rs` the classification `"soul-audio-repository" => Kernel` and let `dependencies_flow_downward_only` cover it; in `layering.rs` add a test `only_repository_and_internal_may_dep_on_index` asserting the set of crates with a normal dep on `soul-audio-index` ⊆ `{soul-audio-repository, soul-audio-multicatalog, soul-audio-import, soul-audio-organize, architecture-tests}` (firmware is removed by Task 11; app is a different repo). Run → FAIL until Task 11 lands (firmware still deps index) — so **sequence Task 10's layering assertion to be added/flipped together with Task 11**, or land Task 10 as "repository is Kernel + clippy + trybuild" first and the index-allowlist tightening in Task 11.
- [ ] **Step 2:** `clippy.toml`:
```toml
[[disallowed-types]]
path = "soul_audio_index::IndexReader"
reason = "read the catalog via soul-audio-repository::Repository, not the raw reader"
```
- [ ] **Step 3:** trybuild compile-fail case: a file that `use soul_audio_index::IndexReader;` + constructs one in a context that should be denied by clippy/visibility; assert via `trybuild::TestCases::compile_fail`. (If cross-crate construction can't be made a hard compile error without feature-gating `new`, keep this as the clippy-driven check and document that the *hard* guarantee for consumers is "no dep on soul-audio-index".)
- [ ] **Step 4:** Run `… cargo test -p architecture-tests` → PASS. Run `… cargo clippy --workspace -- -D warnings` → clean (repository code must not trip its own disallowed-type; use an `#[allow]` with reason inside the crate boundary where it legitimately names `IndexReader`).
- [ ] **Step 5:** Commit `test(architecture): pin repository tier + forbid raw IndexReader in consumers`.

---

### Task 11: Migrate `soul-audio-firmware` to the repository

**Files:** Modify `crates/soul-audio-firmware/src/playback.rs`, `src/main.rs`, `Cargo.toml` (dep `soul-audio-repository` instead of `soul-audio-index`).

**Interfaces:**
- `locate<S: SeekSource>(repo: &Repository<IndexReader<CachedSource<S, N>>>, id: u32) -> Option<Located>` — change calls: `reader.track_count()`→`repo.tracks().count()`, `reader.track(id)`→`repo.tracks().by_id(id)`, `reader.folder_path(...)`→`repo.folders().path(...)`, `reader.file_name(id,...)`→`repo.tracks().file_name(id,...)`. Pick a device `N` (const, e.g. 32) in `main.rs` when opening `Repository::open(SdSource over /.soulidx)`.
- [ ] Steps 1–5: update code + tests (host tests already exercise `locate`/`track_count` over a seekable fixture — point them at a `Repository`); `… cargo test -p soul-audio-firmware`; **cross-build** `… cargo build -p soul-audio-firmware --target thumbv7em-none-eabihf` (the DAP target) to prove no_std/no-alloc holds; remove the now-unused `soul-audio-index` dep from firmware's `Cargo.toml`; then flip/land the Task-10 layering allowlist (firmware no longer deps index). Commit `refactor(firmware): read the card index via soul-audio-repository`.

---

### Task 12: Migrate `soul-player-ng` `Library` (separate repo)

**Files (in worktree `D:\dev\soulaudio\ng-soulidx-cache`):** Modify `crates/soul-player-backend/src/library.rs`, `crates/soul-player-backend/Cargo.toml`, root `Cargo.toml` (temp `[patch]`).

**Interfaces:**
- Replace `Mutex<MultiCatalog>` with `Mutex<Repository<MultiCatalog>>` (or wrap each member reader in `CachedSource<_, 0>` — desktop is in-RAM, so `N=0` passthrough; the win here is the API + enforcement, not the cache). All reads already funnel through `Library::cat()`; update the three `IndexReader::new(...)` sites to `CachedSource::new(...)` under the repository, and route `views*/track/path_of/...` through the repository slices.
- [ ] **Step 1:** In `ng-soulidx-cache` root `Cargo.toml` add a **dev-only** patch so the app builds against local core:
```toml
[patch."https://github.com/soulaudio/soul-audio-core"]
soul-audio-repository = { path = "../core-soulidx-cache/crates/soul-audio-repository" }
soul-audio-multicatalog = { path = "../core-soulidx-cache/crates/soul-audio-multicatalog" }
soul-audio-index = { path = "../core-soulidx-cache/crates/soul-audio-index" }
# …plus any transitively-pinned core crates the lock needs
```
- [ ] Steps 2–5: swap `library.rs` to the repository; remove the direct `soul-audio-index` dep from `soul-player-backend/Cargo.toml` (now only `soul-audio-repository` + `soul-audio-multicatalog`); `… cargo build` + `… cargo test -p soul-player-backend`; run the real-library e2e (2047 tracks / 52 albums) and confirm byte-identical + green. Commit (in the ng worktree) `refactor(backend): read catalog via soul-audio-repository`.
- [ ] **Note:** real adoption requires the core crate on `main` + a `Cargo.lock` rev bump; the `[patch]` is dev-only and must NOT be committed to `main` of the app. Track as a follow-up.

---

### Task 13: Benchmark against a real imported `.soulidx`

**Files:** Create `crates/soul-audio-repository/benches/dap_io.rs` (or extend `soul-audio-index/benches/reader.rs`).

**Interfaces:** a `MeteredSource` wrapping a `SliceSource` that counts distinct 512 B SD-blocks touched (reuse the model harness from `soul-audio-index/benches/reader.rs`), placed **under** `CachedSource<_, N>`, so measured cold-block counts replace the modeled ones.

- [ ] **Step 1:** Import the downloaded corpus to a real `.soulidx`: run the existing importer/baker over `E:\soulseek\downloads` (or reuse the organized `E:\audio-library`) → produce an index file; load its bytes into a `SliceSource`.
- [ ] **Step 2:** Bench the 5 DAP actions (mount, render-album-screen (20 rows), scroll 50 screens, jump-to-track, open-track) through `Repository::open(MeteredSource, N)` for `N ∈ {0, 16, 64, 256}`; report measured distinct SD blocks + hit ratio per action.
- [ ] **Step 3:** Assert monotonic non-increasing cold-block count as `N` grows (sanity), and that `N=0` equals the raw reader's count.
- [ ] **Step 4:** Save output to `bench-repository.txt`; note the delta vs bench-v8's model in the PR body.
- [ ] **Step 5:** Commit `bench(repository): measured DAP block-cache hit rates over a real .soulidx`.

---

## Final gate (before PR)

- [ ] `export CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache && cargo xtask ci` (full: fmt + clippy + host tests + thumbv7em cross-builds) → green.
- [ ] Update `docs/superpowers/soulidx-cache/CONTEXT.md` status; link the branch to issue #191.
- [ ] Open the core PR (`feat/soulidx-cache` → base). Keep the app's `[patch]` out of `main`.

## Self-review notes (coverage)

- Cache policy/layout/disable/invalidation → T2, T3, T4. ✓
- Repository + 4 slices → T5–T9. ✓
- Enforcement (arch-tests/clippy/trybuild) → T10 (+ allowlist flip with T11). ✓
- Firmware + app adoption → T11, T12. ✓
- Benchmark vs real corpus → T13. ✓
- Open risk: cross-crate hard-seal of `IndexReader::new` is not fully compiler-enforceable without feature-gating (feature unification caveat); mitigated by removing the dep from consumers + clippy + arch-tests. Documented in T10.
