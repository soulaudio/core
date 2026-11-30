# WS2 — `soul-audio-library` crate (read side) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Create a new StdAdapter-tier crate `soul-audio-library` that owns the sanctioned library state — `Mutex<Repository<MultiCatalog>>` built through `soul-audio-repository`'s `CachedSource` — and exposes the id/locator plumbing + a `read(|repo| …)` accessor the desktop app currently hand-rolls in `soul-player-backend::Library`. Read side only (construction from already-baked bytes + queries); the write/rescan unit-of-work is WS3.

**Architecture:** The crate holds `roots`/`counts` + `catalog: Mutex<Repository<MultiCatalog>>`. Members are `IndexReader<CachedSource<FromStd<Cursor<Arc<[u8]>>>, 0>>` built via `soul_audio_repository::{IndexReader, CachedSource}` (NO direct `soul-audio-index` dep — the arch-test allowlist forbids it). Locator/playlist types reuse `soul_audio_playlist`. The app will later (WS4) make its `Library` a thin shell over this and build `TrackView`s through `read(|repo| …)`.

**Tech Stack:** Rust edition 2024, MSRV 1.85, `std`. Deps: `soul-audio-repository` (Kernel), `soul-audio-multicatalog` (StdAdapter), `soul-audio-catalog` (Kernel), `soul-audio-playlist` (NoStdAlloc, feature `std`/`serde` as the app uses), `embedded-io-adapters` (`std` feature, for `FromStd`). Baking deps (`soul-audio-import`) arrive in WS3.

## Global Constraints

- `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache` in EVERY cargo/shell invocation (D: is nearly full).
- Work in worktree `D:\dev\soulaudio\core-soulidx-cache`, branch `feat/repository-v2`.
- Conventional Commits, NO AI/Claude/Co-Authored-By attribution anywhere.
- Never `--no-verify`; never bypass hooks/signing. Fix real issues if a hook fails.
- `soul-audio-library` is **StdAdapter** tier. It must NOT take a direct normal dependency on `soul-audio-index` (enforced by `architecture-tests/tests/layering.rs::index_is_only_reached_through_the_repository_or_internal_bakers`). Reach `IndexReader`/`CachedSource` only via `soul_audio_repository::{IndexReader, CachedSource}` (both re-exported).
- `architecture-tests` must stay green (both `tiers.rs` and `layering.rs`).
- fmt + `clippy --all-targets -- -D warnings` clean on the new crate.
- Port the app logic **faithfully** (behavior-preserving) from `D:\dev\soulaudio\ng-soulidx-cache` (branch `feat/soulidx-cache`) `crates/soul-player-backend/src/library.rs` at the cited line numbers — read it read-only; do NOT modify the app repo.

**Porting source (read-only):** `D:\dev\soulaudio\ng-soulidx-cache\crates\soul-player-backend\src\library.rs` — `Located` struct @281; `from_source_bytes` @708; `len` @735; `is_empty` @741; `source_counts` @747; `path_of` @986; `locate` @1000; `locator_of` @1037; `resolve_locators` @1084; `resolve_playlist` @1112; `duration_of` @1181. The app stores `catalog: Mutex<MultiCatalog>` and calls `MultiCatalog` methods directly; in the crate the field is `Mutex<Repository<MultiCatalog>>`, so take `let repo = self.catalog.lock().unwrap(); let cat = repo.catalog();` and port the body against `cat: &MultiCatalog` (its inherent methods `persistent_ref`/`resolve_persistent`/`resolve_locator_in`/`journal_source`/`ghost_ref` + the `Catalog` trait + `soul_audio_multicatalog::{pack, unpack}` are all reachable).

---

### Task 1: Crate scaffold + `Repository::catalog()` accessor + construction

**Files:**
- Create: `crates/soul-audio-library/Cargo.toml`
- Create: `crates/soul-audio-library/src/lib.rs`
- Modify: `Cargo.toml` (workspace `members` + `default-members` — add `"crates/soul-audio-library"`)
- Modify: `crates/soul-audio-repository/src/repository.rs` (add `catalog()` accessor)
- Modify: `crates/architecture-tests/tests/tiers.rs` (MANIFEST: add `("soul-audio-library", Tier::StdAdapter)`)

**Interfaces:**
- Consumes: `soul_audio_repository::{Repository, CachedSource, IndexReader}`; `soul_audio_multicatalog::MultiCatalog`; `embedded_io_adapters::std::FromStd`.
- Produces:
  - `soul_audio_repository::Repository::catalog(&self) -> &C` (new).
  - `pub type IndexBlob = std::sync::Arc<[u8]>;`
  - `pub struct Library { roots: Vec<PathBuf>, counts: Vec<usize>, catalog: Mutex<Repository<MultiCatalog>> }`
  - `pub fn Library::from_source_bytes(roots: &[PathBuf], bytes: Vec<IndexBlob>) -> Library`
  - `pub fn Library::len(&self) -> usize`, `is_empty(&self) -> bool`, `source_counts(&self) -> Vec<(PathBuf, usize)>`
  - `pub fn Library::read<R>(&self, f: impl FnOnce(&Repository<MultiCatalog>) -> R) -> R`

- [ ] **Step 1: Add `Repository::catalog()` accessor.** In `crates/soul-audio-repository/src/repository.rs`, inside `impl<C: Catalog> Repository<C>` (the block starting ~line 18), add:

```rust
    /// Borrow the underlying catalog. The read surface is the slice accessors
    /// (`tracks`/`albums`/…); this escape hatch exists for std consumers whose
    /// projections need the full `Catalog` trait (e.g. `resolve_str`,
    /// `genre_name`, ordered iteration) or a concrete aggregate's inherent
    /// methods. Still goes through the Repository — the point of the seal is
    /// that no reader is *constructed* outside this crate, not that every read
    /// is a slice call.
    #[inline]
    #[must_use]
    pub fn catalog(&self) -> &C {
        &self.cat
    }
```

Run: `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache cargo test -p soul-audio-repository` → still green (no behavior change; additive).

- [ ] **Step 2: Register the crate.** In workspace `Cargo.toml`, add `"crates/soul-audio-library"` to BOTH `members` (around line 25) and `default-members` (around line 48). In `crates/architecture-tests/tests/tiers.rs`, add `("soul-audio-library", Tier::StdAdapter),` to `MANIFEST` right after the `("soul-audio-multicatalog", Tier::StdAdapter),` line.

- [ ] **Step 3: Write `Cargo.toml`** for the new crate:

```toml
[package]
name = "soul-audio-library"
version = "0.1.0"
edition = "2024"
rust-version = "1.85"
description = "Sanctioned desktop/server library data-access: owns Repository<MultiCatalog> + id/locator plumbing (read side)."

[dependencies]
soul-audio-repository = { path = "../soul-audio-repository", features = ["std"] }
soul-audio-multicatalog = { path = "../soul-audio-multicatalog" }
soul-audio-catalog = { path = "../soul-audio-catalog", features = ["std"] }
soul-audio-playlist = { path = "../soul-audio-playlist", features = ["std"] }
embedded-io-adapters = { workspace = true, features = ["std"] }

[dev-dependencies]
soul-audio-import = { path = "../soul-audio-import" }
```

(The `soul-audio-import` dev-dep lets tests bake fixtures via `soul_audio_import::bake`/`scan` without the crate taking a normal `soul-audio-index` dep. Verify the exact feature names on `soul-audio-playlist`/`soul-audio-catalog` against their `Cargo.toml`; use what exists — `std` is expected.)

- [ ] **Step 4: Write the failing construction test** in `crates/soul-audio-library/src/lib.rs` (`#[cfg(test)] mod tests`). Bake two tiny real fixtures with the importer and build a `Library` from their bytes:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    // Bake `n` synthetic tracks to .soulidx bytes via the real baker.
    fn blob(n: u32, seed: u64) -> IndexBlob {
        let input = soul_audio_index::build::synth::synth(n, seed, false);
        soul_audio_index::build::write_index(&input).unwrap().into()
    }

    #[test]
    fn from_source_bytes_aggregates_counts() {
        let roots = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        let lib = Library::from_source_bytes(&roots, vec![blob(3, 1), blob(5, 2)]);
        assert_eq!(lib.len(), 8);
        assert!(!lib.is_empty());
        assert_eq!(
            lib.source_counts(),
            vec![(PathBuf::from("/a"), 3), (PathBuf::from("/b"), 5)]
        );
        // read accessor reaches the aggregate through the Repository
        let total = lib.read(|repo| repo.catalog().track_count());
        assert_eq!(total, 8);
    }
}
```

NOTE: the test uses `soul_audio_index::build::{synth, write_index}` — that pulls `soul-audio-index` in as a **dev-dependency** only (add `soul-audio-index = { path = "../soul-audio-index", features = ["build"] }` under `[dev-dependencies]` if `soul-audio-import` doesn't already re-expose `synth`). A dev-dep does NOT violate the `layering.rs` allowlist (it checks normal deps only) — confirm by running the arch-tests in Step 7. If you prefer zero `soul-audio-index` dev-dep, bake from a temp dir via `soul_audio_import::bake(path)` instead.

- [ ] **Step 5: Run the test, verify it fails** (`Library`/`from_source_bytes` not defined).
Run: `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache cargo test -p soul-audio-library`
Expected: FAIL (unresolved `Library`).

- [ ] **Step 6: Implement** `src/lib.rs`:

```rust
//! Sanctioned desktop/server library data-access (read side). Owns the one
//! `Repository<MultiCatalog>` the app reads through, built from per-source
//! `.soulidx` blobs via the sanctioned `CachedSource` reader. No raw
//! `IndexReader` is constructed outside this crate.
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use embedded_io_adapters::std::FromStd;
use soul_audio_multicatalog::MultiCatalog;
use soul_audio_repository::{CachedSource, IndexReader, Repository};

/// Owning, in-memory `.soulidx` bytes for one source. Cloned (`Arc`) into each
/// reader's `Cursor`.
pub type IndexBlob = Arc<[u8]>;

/// Per-source cached reader over owning in-memory bytes. `N = 0` = passthrough
/// (the desktop's current cost-free setting; the seam for `N > 0` later).
type MemReader = IndexReader<CachedSource<FromStd<Cursor<IndexBlob>>, 0>>;

fn reader_for(blob: IndexBlob) -> MemReader {
    IndexReader::new(CachedSource::new(FromStd::new(Cursor::new(blob))))
}

/// The sanctioned library aggregate: roots + per-source track counts + the
/// cached read surface behind a `Mutex` (`MultiCatalog` is `Send` but not
/// `Sync`, so callers share `Arc<Library>` and serialize reads here).
pub struct Library {
    roots: Vec<PathBuf>,
    counts: Vec<usize>,
    catalog: Mutex<Repository<MultiCatalog>>,
}

impl Library {
    /// Build from already-baked per-source blobs (no scan). Mirrors the app's
    /// `from_source_bytes` but routes every reader through `CachedSource`.
    #[must_use]
    pub fn from_source_bytes(roots: &[PathBuf], bytes: Vec<IndexBlob>) -> Library {
        let mut counts = Vec::with_capacity(bytes.len());
        let mut members: Vec<Box<dyn soul_audio_catalog::CatalogInvalidate + Send>> =
            Vec::with_capacity(bytes.len());
        for blob in bytes {
            let reader = reader_for(blob);
            counts.push(soul_audio_catalog::Catalog::track_count(&reader) as usize);
            members.push(Box::new(reader));
        }
        Library {
            roots: roots.to_vec(),
            counts,
            catalog: Mutex::new(Repository::from_catalog(MultiCatalog::new(members))),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.counts.iter().sum()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn source_counts(&self) -> Vec<(PathBuf, usize)> {
        self.roots.iter().cloned().zip(self.counts.iter().copied()).collect()
    }

    /// Read through the Repository under the lock. The closure receives the
    /// sanctioned `&Repository<MultiCatalog>` — use its slices or
    /// `repo.catalog()` for full-`Catalog`-trait projections.
    pub fn read<R>(&self, f: impl FnOnce(&Repository<MultiCatalog>) -> R) -> R {
        let repo = self.catalog.lock().unwrap_or_else(|e| e.into_inner());
        f(&repo)
    }
}
```

Confirm `Catalog::track_count` is the right call (match the app's `reader.track_count()`; `soul_audio_catalog::Catalog` is in scope via the dep). If `MultiCatalog::new` panics above `MAX_SOURCES` (16), that matches the app's contract — leave it.

- [ ] **Step 7: Run the full gate.**
Run: `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache cargo test -p soul-audio-library` → PASS.
Run: `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache cargo test -p architecture-tests` → GREEN (classifies the new crate; confirms no illegal `soul-audio-index` normal-dep edge).
Run: `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache cargo clippy -p soul-audio-library -p soul-audio-repository --all-targets -- -D warnings` → clean.
Run: `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache cargo fmt` then confirm only intended files changed.

- [ ] **Step 8: Commit.**
```
feat(library): soul-audio-library read-side scaffold — Repository<MultiCatalog> holder + from_source_bytes
```

---

### Task 2: Id/locator plumbing — `Located`, `path_of`, `locate`, `locator_of`

**Files:**
- Modify: `crates/soul-audio-library/src/lib.rs`

**Interfaces:**
- Consumes: Task 1's `Library` + `read`/`catalog`; `soul_audio_multicatalog::{pack, unpack}`; `soul_audio_playlist::TrackLocator`.
- Produces: `pub struct Located { … }` (port fields verbatim from app @281); `Library::path_of(&self, id: u32) -> Option<PathBuf>`; `Library::locate(&self, id: u32) -> Option<Located>`; `Library::locator_of(&self, id: u32) -> Option<TrackLocator>`.

- [ ] **Step 1: Write failing tests.** Port the app's own coverage for these (read the app tests near these methods for the exact expectations) — minimally: build a 2-source `Library` (reuse the `blob` helper), assert `path_of`/`locate` route a compound id to the correct root, and `locator_of(id)` → `resolve`-able `TrackLocator` whose source/local round-trips through `unpack`/`pack`. Write the assertions FIRST; run; verify they fail.

- [ ] **Step 2: Port `Located` (@281) + the three methods (@986/@1000/@1037)** into `impl Library`, adapting field access: replace the app's `self.catalog.lock().unwrap()` (a `MultiCatalog`) with `let repo = self.catalog.lock()…; let cat = repo.catalog();` and keep the rest verbatim (`self.roots`, `self.counts`, `unpack(id)`, `cat.persistent_ref(...)`, `cat.resolve_locator_in(...)`, etc.). If `Located` references app-only types, substitute the core equivalent or inline the field; keep the public shape the app expects so WS4 can re-export it.

- [ ] **Step 3: Run** `cargo test -p soul-audio-library` → PASS; `clippy … -D warnings` clean.

- [ ] **Step 4: Commit.**
```
feat(library): port id/locator plumbing (path_of, locate, locator_of)
```

---

### Task 3: Resolution — `resolve_locators`, `resolve_playlist`, `duration_of` + renumber-survival test

**Files:**
- Modify: `crates/soul-audio-library/src/lib.rs`

**Interfaces:**
- Consumes: Task 2; `soul_audio_playlist::{PlaylistEntry, ResolvedPlaylist, resolve_locator_ids}`.
- Produces: `Library::resolve_locators(&self, locs: &[TrackLocator]) -> Vec<Option<u32>>`; `Library::resolve_playlist(&self, entries: &[PlaylistEntry]) -> ResolvedPlaylist`; `Library::duration_of(&self, id: u32) -> Option<f64>`.

- [ ] **Step 1: Write the failing renumber-survival test.** Port the app's `resolve_locators_survives_a_rescan_that_renumbers_ids` (app `library.rs` ~@779 on the pre-adoption baseline; find the current one on the branch) into the crate: build a `Library`, capture a track's `locator_of(id)`, rebuild a DIFFERENT-ordered `Library` (swap the two source blobs so ids renumber), `resolve_locators(&[locator])` → the NEW id for the same durable track. Assert the resolved id's `path_of` matches the original track's path. Run; verify fail.

- [ ] **Step 2: Port `resolve_locators` (@1084), `resolve_playlist` (@1112), `duration_of` (@1181)** — same `repo.catalog()` adaptation. `resolve_locators` streams `(0..counts.len()) × (0..local)` → `pack(source, local)` into `soul_audio_playlist::resolve_locator_ids` exactly as the app does; preserve the `(source, local)` ordering (the renumber-survival contract depends on it).

- [ ] **Step 3: Run** `cargo test -p soul-audio-library` (all pass, incl. renumber-survival) + `cargo test -p architecture-tests` (green) + `clippy --all-targets -- -D warnings` clean + `cargo fmt`.

- [ ] **Step 4: Commit.**
```
feat(library): port locator/playlist resolution + duration, prove renumber survival
```

---

## Self-review (coverage vs WS2 goal)
- New StdAdapter crate, workspace member + MANIFEST, no direct `soul-audio-index` normal dep → Task 1. ✓
- `Repository::catalog()` escape hatch for full-trait projections → Task 1. ✓
- Sanctioned `CachedSource` construction (N=0 parity with the app) → Task 1. ✓
- Read side of the app's `Library` surface (`from_source_bytes`/`len`/`is_empty`/`source_counts`/`path_of`/`locate`/`locator_of`/`resolve_locators`/`resolve_playlist`/`duration_of`) ported behavior-preserving → Tasks 1–3. ✓
- `read(|repo| …)` accessor for WS4 view-building → Task 1. ✓
- Renumber-survival contract proven in core → Task 3. ✓
- Write-side (`scan_many`/`scan_many_incremental` + invalidation) → WS3 (not here). ✓
- Open: confirm exact `soul-audio-playlist`/`soul-audio-catalog` feature names + whether `Located` has app-only fields (resolve at Task 2 against the real source).
