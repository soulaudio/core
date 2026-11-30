# WS8 — `LibraryStore`: the owned catalog-write lifecycle (core) Implementation Plan

> REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Build CORE-FIRST (additive); the host migration is a later, separate phase (checkpoint before it).

**Goal:** Add a stateful `LibraryStore` to `soul-audio-library` that OWNS the catalog-write lifecycle currently duplicated in `soul-player-host` (the `source_bytes`+`caches` maps, `merge_scoped_bytes`, persist-before-publish, and the raw `soul_audio_import::{purge_ghosts, relink}` calls). The store holds per-source `{bytes, ScanCache, source_uid}` + an immutable `Arc<Library>` read snapshot, rebuilt on each committed mutation. This phase is CORE-ONLY and additive — nothing in the app is touched yet.

**Architecture:** `LibraryStore` is `Send` (held behind the host's one `Mutex` later); the read `Library` snapshot stays `Send + Sync` and immutable (reconstruction model preserved — no mutable `Library`). `ScanStatePersister` moves into core so the store can persist identity; the store takes `&dyn ScanStatePersister` per write call (never holds it — the host keeps the `Arc` binding the storage location). Remote sources stay host-side; the store exposes `source_bytes()` for the host to build the remote aggregate.

**Tech Stack:** Rust edition 2024, MSRV 1.85, std. No new crate deps (uses existing `soul-audio-import`, `soul-audio-catalog`, `soul-audio-repository`, `soul-audio-multicatalog` + std). Carrier types (`ScanCache`/`Identity`/`Metadata`/`ScanProgress`/`SkippedGroup`/`journal::Mark`/`Ghost`) come from `soul_audio_import`; `LoudnessRec` from `soul_audio_catalog`.

## Global Constraints
- `CARGO_TARGET_DIR=E:/cargo-target/core-soulidx-cache` in EVERY cargo/shell invocation.
- Worktree `D:\dev\soulaudio\core-soulidx-cache`, branch `feat/repository-v2`.
- Conventional Commits, NO AI/Claude/Co-Authored-By attribution. Never `--no-verify`. **NO em-dashes anywhere** (the downstream app repo bans them; keep it consistent — use `-`).
- `architecture-tests` must stay green (incl. `sealed_reader.rs` — the store builds readers via the sanctioned `Library`/`from_source_bytes`/`scan_many_incremental`, NOT raw `IndexReader::new`; `soul-audio-library` is already allowlisted there).
- fmt + `clippy --all-targets -- -D warnings` clean on the touched crates.
- Port the host logic FAITHFULLY (behavior-preserving) from `D:\dev\soulaudio\ng-soulidx-cache\crates\soul-player-host\src\lib.rs` at the cited lines - read it read-only; do NOT modify the app repo.

**Reference design:** the full design (verified signatures + port map + risks) is this plan's basis. Host bodies to port: `rescan_build` @1360-1733, `merge_scoped_bytes` @144-172, `purge_ghosts` @3129-3164, `relink_ghost` @3214-3300, `seed_caches` @1883, `caches_snapshot` @1894, `ghosts` @3166-3195 (all `soul-player-host/src/lib.rs`). `ScanStatePersister`+`NoopPersister` @`soul-player-backend/src/library.rs:86-130`. Core `scan_many_incremental`+`RootScan` @`soul-audio-library/src/lib.rs:216-446`. Importer `purge_ghosts`/`relink`/`scan_incremental_throttled` @`soul-audio-import/src/lib.rs:2308,2338,1506`.

---

### Task 1: Move `ScanStatePersister` + `NoopPersister` into `soul-audio-library`

**Files:** Create `crates/soul-audio-library/src/persist.rs`; modify `crates/soul-audio-library/src/lib.rs` (add `mod persist; pub use persist::{ScanStatePersister, NoopPersister};`).

**Interfaces — Produces** (copy signatures VERBATIM from `soul-player-backend/src/library.rs:86-130`; carrier types are `soul_audio_import::{Identity, Metadata, ScanCache}`):
```rust
pub trait ScanStatePersister: Send + Sync {
    fn persist_identity(&self, root: &std::path::Path, identity: &Identity) -> std::io::Result<()>;
    fn persist_metadata(&self, root: &std::path::Path, metadata: &Metadata);
    fn retire(&self, _root: &std::path::Path) {}
    fn load_prior(&self, _root: &std::path::Path) -> Option<ScanCache> { None }
    fn recorded_source_uid(&self, _root: &std::path::Path) -> Option<u64> { None }
}
pub struct NoopPersister;
impl ScanStatePersister for NoopPersister { /* all defaults */ }
```
(Keep the real doc comments. Confirm the exact `Identity`/`Metadata` import paths from `soul_audio_import`.)

- [ ] Step 1: Write a trivial test (`NoopPersister::persist_identity` returns Ok; `load_prior` returns None). RED (module missing).
- [ ] Step 2: Create `persist.rs` with the trait + `NoopPersister`, wire `mod`/`pub use` in lib.rs. GREEN.
- [ ] Step 3: `cargo test -p soul-audio-library` + `cargo test -p architecture-tests` green; clippy + fmt clean.
- [ ] Step 4: Commit `feat(library): ScanStatePersister trait + NoopPersister (moved to core for the store)`.

NOTE: the backend keeps its OWN copy for now (Phase 3 switches it to re-export this). Do NOT touch the app.

---

### Task 2: `LibraryStore` skeleton - types, construction, accessors

**Files:** Create `crates/soul-audio-library/src/store.rs`; modify lib.rs (`mod store; pub use store::{LibraryStore, RescanOutcome, CommittedRoot, RelinkOutcome, StoreWriteError, StoreGhost};`).

**Interfaces — Produces:**
```rust
pub struct LibraryStore { /* sources: Vec<SourceState>, snapshot: Arc<Library>, last_loudness: Arc<HashMap<u64, LoudnessRec>> */ }
struct SourceState { root: PathBuf, source_uid: u64, cache: ScanCache, bytes: Option<IndexBlob>, published: bool }

impl LibraryStore {
    #[must_use] pub fn new() -> LibraryStore;                       // no sources, empty snapshot (from_source_bytes(&[], vec![]))
    pub fn seed_caches(&mut self, caches: HashMap<PathBuf, ScanCache>); // host seed_caches @1883; SourceState{cache, bytes:None, published:false}
    #[must_use] pub fn snapshot(&self) -> Arc<Library>;            // clone the Arc
    #[must_use] pub fn source_bytes(&self) -> Vec<(PathBuf, IndexBlob)>; // (root, bytes) for sources holding Some(bytes), configured order
    #[must_use] pub fn caches_snapshot(&self) -> HashMap<PathBuf, ScanCache>; // host caches_snapshot @1894
    #[must_use] pub fn ghosts(&self) -> Vec<StoreGhost>;          // {root, source_uid, ghost: Ghost} per source, host ghosts @3166
}
pub struct StoreGhost { pub root: PathBuf, pub source_uid: u64, pub ghost: soul_audio_import::Ghost }
// Outcome types (fields per the design; define them here even though rescan/relink fill them in Tasks 3-4):
pub struct RescanOutcome { pub snapshot: Arc<Library>, pub committed: Vec<CommittedRoot>, pub not_saved: Vec<(PathBuf,String)>, pub removed: Vec<(PathBuf,Vec<PathBuf>)>, pub skipped: Vec<(PathBuf,Vec<SkippedGroup>)>, pub truncate_marks: Vec<(PathBuf, journal::Mark)>, pub metadata: Vec<(PathBuf, Metadata)>, pub stale: bool }
pub struct CommittedRoot { pub root: PathBuf, pub source_uid: u64, pub identity_reset: bool, pub missing: usize, pub moved: usize, pub relinked: usize }
pub struct RelinkOutcome { pub uid: u32, pub displaced: Option<u32>, pub snapshot: Arc<Library> }
pub enum StoreWriteError { UnknownGhost(u32), UnknownPath(PathBuf), UidInUse(PathBuf), UnknownRoot(PathBuf), NotSaved(String), NotPublished }
```
Confirm `Ghost`/`SkippedGroup`/`journal::Mark`/`Metadata` are reachable from `soul_audio_import` (they are - used by `RootScan`/`ScanCache`). `snapshot` rebuild helper (private): `fn rebuild(&mut self) { let pubs: Vec<_> = self.sources.iter().filter(|s| s.published && s.bytes.is_some()).collect(); self.snapshot = Arc::new(Library::from_source_bytes(&roots, bytes)); }`.

- [ ] Step 1: Write failing tests: `new()` → `snapshot().read(|r| r.catalog().track_count()) == 0`, `source_bytes().is_empty()`; `seed_caches` populates caches_snapshot. RED.
- [ ] Step 2: Implement the struct + types + construction + accessors + private `rebuild`. GREEN.
- [ ] Step 3: Gate green (library + arch-tests + clippy + fmt).
- [ ] Step 4: Commit `feat(library): LibraryStore skeleton - source state, outcome types, accessors`.

---

### Task 3: `LibraryStore::rescan` - absorb `rescan_build` + `merge_scoped_bytes`

**Files:** modify `crates/soul-audio-library/src/store.rs`.

**Interfaces — Produces:**
```rust
pub fn rescan(&mut self,
    to_scan: &[PathBuf], configured: &HashSet<PathBuf>, affected: Option<&HashSet<PathBuf>>,
    loudness: &HashMap<u64, LoudnessRec>, max_threads: usize, target: &AtomicUsize,
    progress: &mut dyn FnMut(ScanProgress), still_current: &dyn Fn() -> bool,
    persister: &dyn ScanStatePersister,
) -> anyhow::Result<RescanOutcome>;
```
Port `rescan_build` @1360-1733 faithfully, adapting the two host maps → `self.sources`:
- compute `rescan_mask` from `affected` + `self.sources[r].bytes.is_some()` (was `source_bytes.contains_key`);
- gather priors: `self.sources[r].cache` else `persister.load_prior(r)` else `ScanCache::default()`;
- `Library::scan_many_incremental(rescan_roots, &priors, max_threads, target, progress, loudness)?`;
- **stale bail**: if `!still_current()` before persisting → return `RescanOutcome { stale: true, snapshot: self.snapshot.clone(), ..empty }`, commit nothing;
- per `RootScan`: `identity_reset = persister.recorded_source_uid(root) != Some(source_uid)`; `persister.persist_identity(root, cache.identity())` → Ok: write fresh `bytes`/`cache`/`source_uid` into the `SourceState` (create it if new); Err: keep prior `bytes` (or `soul_audio_import::empty_index()?.into()` if None), push to `not_saved`;
- set `published` = (root in `to_scan`); for roots in `to_scan` NOT rescanned (reused), keep their existing `bytes` (that is where `merge_scoped_bytes` dissolves - the store already holds them);
- retire + drop `SourceState`s whose root not in `configured` (call `persister.retire(root)`);
- rebuild `self.snapshot` ONCE at the end from the published subset;
- fill `RescanOutcome` (committed/not_saved/removed/skipped/truncate_marks/metadata) from the `RootScan`s.

- [ ] Step 1: Failing tests: (a) full rescan over 2 real temp-dir roots → snapshot len = sum; (b) scoped rescan (affected = one root) reuses the other's bytes (no re-scan) and the snapshot still has both; (c) persist_identity failure (a test persister returning Err for one root) holds that root to prior bytes + lists it in `not_saved`; (d) a de-configured root is retired (persister.retire called) + dropped from the snapshot; (e) `still_current` returning false → `stale: true`, snapshot unchanged. Use a test `ScanStatePersister` recording calls. RED.
- [ ] Step 2: Implement `rescan`. GREEN.
- [ ] Step 3: Gate green.
- [ ] Step 4: Commit `feat(library): LibraryStore::rescan - owns the scan/bake/merge/persist unit-of-work`.

---

### Task 4: `LibraryStore::purge_ghosts` + `relink`

**Files:** modify `crates/soul-audio-library/src/store.rs`.

**Interfaces — Produces:**
```rust
pub fn purge_ghosts(&mut self, root: &Path, uids: &[u32], persister: &dyn ScanStatePersister) -> Result<usize, StoreWriteError>;
pub fn relink(&mut self, root: &Path, ghost_uid: u32, path: &Path, persister: &dyn ScanStatePersister) -> Result<RelinkOutcome, StoreWriteError>;
```
- `purge_ghosts` (host @3129-3164): find the `SourceState` for `root` (`UnknownRoot` if none); clone its cache; `soul_audio_import::purge_ghosts(&mut cache, uids)`; `persister.persist_identity(root, cache.identity())` → Ok: store the edited cache, return count; Err: roll back (discard the clone), `StoreWriteError::NotSaved`. FAITHFUL: NO rebake/snapshot change (ghosts are served from the cache, not baked bytes).
- `relink` (host @3244-3300 cache-edit/persist/rebake core; the fs-probe/under-root/pre-scan guards STAY in the host - this method assumes `path` is already a live track in the cache): find `SourceState` (`UnknownRoot`); clone cache; `soul_audio_import::relink(&mut cache, ghost_uid, path)` mapping `RelinkError` → `StoreWriteError::{UnknownGhost,UnknownPath,UidInUse}`; `persister.persist_identity` → Err: roll back + `NotSaved`; Ok: store edited cache, REBAKE just this source via `Library::scan_many_incremental(&[root], &[cache.clone()], 1, &AtomicUsize::new(0), &mut |_| {}, &self.last_loudness)?`, update that `SourceState.bytes`/`source_uid`, rebuild snapshot; if the rebuilt snapshot can't resolve `path`→uid return `NotPublished`; else `RelinkOutcome { uid, displaced, snapshot }`.

- [ ] Step 1: Failing tests: (a) purge removes a ghost from the cache + persists (count>0), rollback on persist-Err leaves the cache unchanged; (b) relink an existing ghost to a live file → RelinkOutcome.uid matches, snapshot resolves the path, persist-Err rolls back; (c) `UnknownRoot` for an unconfigured root. Build ghosts via a scan that drops a file (reuse Task 3 fixtures). RED.
- [ ] Step 2: Implement. GREEN.
- [ ] Step 3: Gate green.
- [ ] Step 4: Commit `feat(library): LibraryStore purge_ghosts + relink (cache edit, persist, rollback, rebake)`.

---

## Self-review (coverage vs design)
- Store owns per-source {bytes, cache, source_uid} as one Vec (kills the host's two parallel maps) → Task 2. ✓
- ScanStatePersister in core, taken per-call → Task 1 + used in Tasks 3-4. ✓
- rescan absorbs rescan_build + merge_scoped_bytes + persist-before-publish + retire; merge dissolves → Task 3. ✓
- purge_ghosts (faithful, no rebake) + relink (rebake one source) via store methods → Task 4. ✓
- Immutable Arc<Library> snapshot, rebuilt per mutation (actor-swap preserved) → Task 2 rebuild + Tasks 3-4. ✓
- Remote stays host-side; store exposes source_bytes() → Task 2. ✓
- NOT in this phase (host migration): backend::Library → Arc<inner>+from_core; host delegates to the store; remove backend raw re-export; enforce write-side clippy ban. → Phase 3 (after checkpoint).
- Open (follow-ups, flagged): rebake-on-purge for immediate baked-bytes consistency; relink loudness from last_loudness vs live.
