# WS3 — `soul-audio-library` write side (rescan unit-of-work) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task.

**Goal:** Move the portable write-side of the desktop app's `Library` (scan → bake → build catalog) into `soul-audio-library`, so the crate owns catalog *production* as well as reads. Add the `soul_audio_import::bake_input` seam so the crate bakes WITHOUT a direct `soul-audio-index` dependency. The host's rescan *orchestration* (caches map, source_bytes, merge, persist-identity, set_library, remote re-fold, progress broadcast) stays in the host and will call these methods in WS4.

**Architecture:** `soul-audio-library` gains `scan`/`scan_many`/`scan_many_incremental` + the `IncrementalBuild`/`RootScan` result types. Non-incremental baking uses the existing `soul_audio_import::bake(root)`; the incremental path uses a NEW `soul_audio_import::bake_input(&CatalogInput)`. Rescan is RECONSTRUCTION (produce a fresh `Library` with new readers) — no in-place `invalidate()` (the app already works this way; in-place can't surface structural changes anyway, per the WS1 header-reparse finding).

**Tech Stack:** Rust edition 2024, MSRV 1.85, std. New normal deps on `soul-audio-library`: `soul-audio-import` (StdAdapter; already in the index-allowlist) + `anyhow`. `soul-audio-import` already deps `soul-audio-index` (feature `build`), so `bake_input` adds no new edge there.

## Global Constraints

- `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache` in EVERY cargo/shell invocation.
- Worktree `D:\dev\soulaudio\core-soulidx-cache`, branch `feat/repository-v2`.
- Conventional Commits, NO AI/Claude/Co-Authored-By attribution. Never `--no-verify`.
- `soul-audio-library` must STILL NOT take a direct normal dep on `soul-audio-index` (the `layering.rs::index_is_only_reached_through_the_repository_or_internal_bakers` test must stay green). All baking goes via `soul-audio-import`.
- `architecture-tests` green; fmt + `clippy --all-targets -- -D warnings` clean.
- Behavior-preserving ports from `D:\dev\soulaudio\ng-soulidx-cache` (branch `feat/soulidx-cache`) `crates\soul-player-backend\src\library.rs` — read-only; don't modify the app.

**Port source (read-only):** app `library.rs`: `scan` @554, `scan_many` @564, `scan_many_incremental` @601-699, `IncrementalBuild` @43-74, `RootScan` @84-112, loudness-stamp @629-637, the direct `write_index` bake @640.

---

### Task 1: `soul_audio_import::bake_input` seam

**Files:**
- Modify: `crates/soul-audio-import/src/lib.rs`

**Interfaces:**
- Produces: `pub fn bake_input(input: &CatalogInput) -> std::io::Result<Vec<u8>>` in `soul-audio-import`.

- [ ] **Step 1: Write the failing test** (in `soul-audio-import`'s test module): scan a temp dir of real files to a `CatalogInput` (via `scan(root)` or build a small `CatalogInput`), call `bake_input(&input)`, assert the bytes are a non-empty valid index (e.g. `IndexReader::new` over them reports the expected `track_count`), and assert `bake_input(&scan(root)?)` yields bytes byte-identical to `bake(root)?` for the same root (proves it's the same baker). Run; verify fail (fn missing).

- [ ] **Step 2: Implement** next to `bake` (@798). `bake`'s body is `Ok(soul_audio_index::build::write_index(&scan(root)?)?)`; `bake_input` is the already-have-the-input variant:
```rust
/// Bake an already-built (and possibly caller-mutated, e.g. loudness-stamped)
/// `CatalogInput` to `.soulidx` bytes. The `CatalogInput`-first counterpart of
/// [`bake`], for callers that scanned incrementally and hold the input already.
pub fn bake_input(input: &CatalogInput) -> std::io::Result<Vec<u8>> {
    Ok(soul_audio_index::build::write_index(input)
        .map_err(|e| std::io::Error::other(format!("bake failed: {e:?}")))?)
}
```
Match the crate's existing error-conversion style for `write_index`'s `BakeError` — mirror how `bake` (@798-800) converts it (if `bake` uses `?` via a `From<BakeError>` impl, use the same; otherwise `std::io::Error::other` as above). Confirm `CatalogInput` is in scope (it's imported at lib.rs:113-115).

- [ ] **Step 3: Run** `cargo test -p soul-audio-import bake_input` → PASS; `cargo clippy -p soul-audio-import --all-targets -- -D warnings` clean.

- [ ] **Step 4: Commit** — `feat(import): bake_input — bake an already-built CatalogInput to index bytes`

---

### Task 2: Port `scan` / `scan_many` into `soul-audio-library`

**Files:**
- Modify: `crates/soul-audio-library/Cargo.toml` (add normal deps `soul-audio-import`, `anyhow`)
- Modify: `crates/soul-audio-library/src/lib.rs`

**Interfaces:**
- Produces: `Library::scan(root: &Path) -> anyhow::Result<Library>`; `Library::scan_many(roots: &[PathBuf]) -> anyhow::Result<Library>`.

- [ ] **Step 1: Add deps** to `crates/soul-audio-library/Cargo.toml` `[dependencies]`: `soul-audio-import = { path = "../soul-audio-import" }` and `anyhow = "1"` (use the workspace version if one exists — check root `Cargo.toml`). This replaces the Task-3(WS2) dev-dep on `soul-audio-import` with a normal dep (remove the dev-dep line if it duplicates).

- [ ] **Step 2: Write the failing test** — bake two real temp-dir roots (write a couple of WAV files each via the same `wav`/`tmpdir` helpers used by the WS2 renumber test), then `Library::scan_many(&[root_a, root_b])`, assert `len()` = total tracks, `source_counts()` routes each root's count. Run; verify fail.

- [ ] **Step 3: Port `scan` (@554) and `scan_many` (@564)** into `impl Library`. `scan` delegates to `scan_many(&[root.to_owned()])`. `scan_many` loops per root: `let bytes: IndexBlob = soul_audio_import::bake(root)?.into();` then build the reader exactly as `from_source_bytes` does (`IndexReader::new(CachedSource::new(FromStd::new(Cursor::new(bytes))))`), push `counts`/`source_uids`/`members`, and return `Ok(Library { roots: roots.to_vec(), counts, source_uids, catalog: Mutex::new(Repository::from_catalog(MultiCatalog::new(members))) })`. Keep the `anyhow::Result` return. Reuse the private `reader_for` helper if present.

- [ ] **Step 4: Run** `cargo test -p soul-audio-library` (all pass) + `cargo test -p architecture-tests` (green — soul-audio-import is now a NORMAL dep; confirm `layering.rs` still passes because the LIBRARY itself still has no direct `soul-audio-index` normal dep) + `clippy --all-targets -- -D warnings` clean + `cargo fmt`.

- [ ] **Step 5: Commit** — `feat(library): port scan/scan_many (bake via soul-audio-import)`

---

### Task 3: Port `IncrementalBuild`/`RootScan` + `scan_many_incremental`

**Files:**
- Modify: `crates/soul-audio-library/src/lib.rs`

**Interfaces:**
- Produces:
  - `pub struct IncrementalBuild { pub library: Library, pub caches: Vec<ScanCache>, pub removed: Vec<(PathBuf, Vec<PathBuf>)>, pub skipped: Vec<(PathBuf, Vec<SkippedGroup>)>, pub bytes: Vec<IndexBlob>, pub roots: Vec<RootScan> }`
  - `pub struct RootScan { … exact app field set @84-112 … }`
  - `Library::scan_many_incremental(roots: &[PathBuf], priors: &[ScanCache], max_threads: usize, target: &AtomicUsize, progress: &mut dyn FnMut(ScanProgress), loudness: &HashMap<u64, LoudnessRec>) -> anyhow::Result<IncrementalBuild>`

- [ ] **Step 1: Resolve field-type origins.** `IncrementalBuild`/`RootScan` fields reference `ScanCache`, `ScanProgress`, `Move`, `CoverChoice`, `SkippedGroup`, `journal::Mark`. Confirm EACH is re-exported/public from `soul-audio-import` (grep its `lib.rs` for `pub use`/`pub struct`). Import them from `soul_audio_import`. If ANY is app-local (not in soul-audio-import), STOP and report it — it must either move to core first or the field type is reconsidered. (Expectation from the map: all come from `soul-audio-import`'s `ScanOutcome`.)

- [ ] **Step 2: Note the signature change (loudness).** The app takes `loudness: &HashMap<u64, TrackLoudness>` where `TrackLoudness` is an APP type. The crate takes `loudness: &HashMap<u64, soul_audio_catalog::LoudnessRec>` instead (LoudnessRec is `Copy`). WS4 will map the app's `TrackLoudness` → `LoudnessRec` at the call site. The stamp loop becomes:
```rust
if !loudness.is_empty() {
    for t in &mut outcome.input.tracks {
        if t.audio_key != 0 && let Some(m) = loudness.get(&t.audio_key) {
            t.loudness = Some(*m);
        }
    }
}
```
(`for t in &mut outcome.input.tracks` infers `t` — do NOT name `TrackInput`/`CatalogInput`; that would need a soul-audio-index dep. If a type annotation is unavoidable, check whether soul-audio-import re-exports it and use that path.)

- [ ] **Step 3: Write the failing test** — bake a real temp-dir root once (cold scan via `scan_many_incremental` with an empty `ScanCache` prior), assert the returned `IncrementalBuild.library.len()` matches the files; add a file, scan again with the prior cache, assert the new count + that `removed`/`skipped` behave. Use a `LoudnessRec` map keyed by a real `audio_key` and assert the stamp lands (`read(|repo| repo.catalog().loudness(id))`). Run; verify fail.

- [ ] **Step 4: Port `IncrementalBuild` (@43-74), `RootScan` (@84-112), and `scan_many_incremental` (@601-699)** verbatim EXCEPT: (a) the loudness type change (Step 2); (b) replace the direct `soul_audio_index::build::write_index(&outcome.input)` bake (@640) with `soul_audio_import::bake_input(&outcome.input)` (Task 1); (c) build readers via the crate's `reader_for`. Keep EVERY `IncrementalBuild`/`RootScan` field name + type identical to the app so the host (WS4) destructures them unchanged.

- [ ] **Step 5: Run** `cargo test -p soul-audio-library` (all pass) + `cargo test -p architecture-tests` (green — still no direct soul-audio-index normal dep on the library) + `clippy --all-targets -- -D warnings` clean + `cargo fmt`.

- [ ] **Step 6: Commit** — `feat(library): port incremental rescan UoW (scan_many_incremental + IncrementalBuild/RootScan) via bake_input`

---

## Self-review (coverage vs WS3 goal)
- `bake_input` seam → Task 1. ✓ (lets the library bake without a direct soul-audio-index dep)
- `scan`/`scan_many` in the crate → Task 2. ✓
- Incremental rescan UoW + result types in the crate → Task 3. ✓
- Loudness stamp preserved, retargeted to the core `LoudnessRec` type → Task 3. ✓
- No in-place invalidate (reconstruction) — intentional, matches app + WS1 finding. ✓
- Host boundary (`scan_many_incremental`/`from_source_bytes` signatures) kept stable for WS4 (modulo the loudness map type) → Tasks 2/3. ✓
- Enforcement: library still has no direct soul-audio-index normal dep (bakes via import) → Tasks 2/3 arch-test gate. ✓
- Open: field-type origins (Step 1 of Task 3) — resolve against the real soul-audio-import surface; and confirm `anyhow` workspace version.
