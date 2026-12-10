//! `LibraryStore`: the stateful write-side owner of a [`Library`] snapshot.
//!
//! Where [`Library`] is an immutable aggregate built once from already-baked
//! per-source bytes, `LibraryStore` is the long-lived handle a host keeps
//! across rescans: it owns each configured source's [`ScanCache`] (warm-scan
//! identity + metadata) and the last bytes baked for it, and rebuilds the
//! published [`Library`] snapshot from whichever sources are currently
//! published. This task establishes the shape only — construction, seeding
//! and read-only accessors, plus the private snapshot-rebuild helper. The
//! write methods that actually mutate source state (`rescan`, `purge_ghosts`,
//! `relink`) land in later tasks; their outcome/error types are defined here
//! so the crate compiles against the full planned surface from the start.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use soul_audio_catalog::LoudnessRec;
use soul_audio_import::{Ghost, Metadata, ScanCache, ScanProgress, SkippedGroup, journal};

use crate::{IncrementalBuild, IndexBlob, Library, ScanStatePersister};

/// One configured source's write-side state: its warm [`ScanCache`] (identity
/// and metadata, carried across rescans), the last bytes baked for it (`None`
/// until a scan has run), and whether those bytes are currently part of the
/// published [`Library`] snapshot. A source with `bytes: None` or
/// `published: false` is held (e.g. seeded from a prior session, or offline)
/// without contributing to the snapshot.
struct SourceState {
    root: PathBuf,
    source_uid: u64,
    cache: ScanCache,
    bytes: Option<IndexBlob>,
    /// Combined fingerprint of the current `bytes`' loudness AND side files (covers / scans /
    /// cue sheets); 0 = unknown. A later warm rescan that changes nothing and whose loudness
    /// and side files both match this reuses `bytes` instead of re-baking. In-memory only: a
    /// fresh process re-bakes once.
    loudness_hash: u64,
    /// Whether these bytes are part of the published snapshot. Set by the
    /// write methods (`rescan`/`relink`, later tasks) and read by
    /// [`LibraryStore::rebuild`]; only `seed_caches` (always `false`) and
    /// `rebuild`'s own tests touch it in this skeleton.
    #[allow(dead_code)]
    published: bool,
}

/// The stateful owner of a host's configured sources: each source's warm
/// [`ScanCache`], the last loudness map stamped into a bake, and the
/// published [`Library`] snapshot rebuilt from whichever sources currently
/// have published bytes. Not `Sync` on its own merit — the host holds it
/// behind a `Mutex` (see the `Send` guard below) — but every read it hands
/// out (`snapshot()`, `source_bytes()`, etc.) is a cheap `Arc`/`Vec` clone
/// that outlives the lock.
pub struct LibraryStore {
    sources: Vec<SourceState>,
    snapshot: Arc<Library>,
    /// The audio-key -> loudness stamps the last [`rescan`](Self::rescan) carried
    /// into its bake (mirrors `Library::scan_many_incremental`'s `loudness`
    /// parameter). Retained so a [`relink`](Self::relink) rebake restamps loudness
    /// without the caller re-threading it.
    last_loudness: Arc<HashMap<u64, LoudnessRec>>,
}

// The host holds `LibraryStore` behind a `Mutex`; guard that nothing added
// here (e.g. a future non-Send member) silently breaks that.
const _: fn() = || {
    fn a<T: Send>() {}
    a::<LibraryStore>();
};

/// One source's ghost (a vanished, unmatched track), tagged with the root and
/// durable `source_uid` it came from so a caller can route a relink/purge
/// request back to the right source. Returned by [`LibraryStore::ghosts`].
#[derive(Debug, Clone, PartialEq)]
pub struct StoreGhost {
    pub root: PathBuf,
    pub source_uid: u64,
    pub ghost: Ghost,
}

/// The result of a rescan (added in a later task): the fresh published
/// snapshot, per-root commit summaries, and everything the host needs to
/// persist or surface (save failures, removals, skips, journal marks to
/// truncate, re-extractable metadata to persist) and whether the result is
/// already stale by the time it was produced (a concurrent write raced it).
pub struct RescanOutcome {
    pub snapshot: Arc<Library>,
    pub committed: Vec<CommittedRoot>,
    pub not_saved: Vec<(PathBuf, String)>,
    pub removed: Vec<(PathBuf, Vec<PathBuf>)>,
    pub skipped: Vec<(PathBuf, Vec<SkippedGroup>)>,
    pub truncate_marks: Vec<(PathBuf, journal::Mark)>,
    pub metadata: Vec<(PathBuf, Metadata)>,
    pub stale: bool,
}

/// One root's commit summary within a [`RescanOutcome`]: its durable
/// `source_uid`, whether its identity was reset (the durable record was lost
/// and a fresh namespace was minted), and counts of tracks found missing,
/// moved, or relinked by this rescan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedRoot {
    pub root: PathBuf,
    pub source_uid: u64,
    pub identity_reset: bool,
    pub missing: usize,
    pub moved: usize,
    pub relinked: usize,
}

/// The result of relinking a ghost to a path (added in a later task): the
/// uid it was relinked as, the uid it displaced (if the path already held a
/// live track), and the freshly rebuilt published snapshot.
pub struct RelinkOutcome {
    pub uid: u32,
    pub displaced: Option<u32>,
    pub snapshot: Arc<Library>,
}

/// Why a write-side request (added in a later task) could not be carried
/// out: an unknown ghost/path/root, a path already in use by a live track, a
/// save that failed (carrying the failure reason), or a request against a
/// source that is not currently published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreWriteError {
    UnknownGhost(u32),
    UnknownPath(PathBuf),
    UidInUse(PathBuf),
    UnknownRoot(PathBuf),
    NotSaved(String),
    NotPublished,
}

impl LibraryStore {
    /// An empty store: no configured sources, and a snapshot built from zero
    /// sources (`Library::from_source_bytes(&[], vec![])`).
    #[must_use]
    pub fn new() -> LibraryStore {
        LibraryStore {
            sources: Vec::new(),
            snapshot: Arc::new(Library::from_source_bytes(&[], Vec::new())),
            last_loudness: Arc::new(HashMap::new()),
        }
    }

    /// Seed the store with each root's previously-persisted [`ScanCache`]
    /// (identity + metadata), e.g. on startup before the first rescan. Each
    /// seeded source starts with no baked bytes and unpublished — it
    /// contributes nothing to the snapshot until a rescan bakes and
    /// publishes it.
    pub fn seed_caches(&mut self, caches: HashMap<PathBuf, ScanCache>) {
        for (root, cache) in caches {
            let source_uid = cache.source_uid();
            self.sources.push(SourceState {
                root,
                source_uid,
                cache,
                bytes: None,
                loudness_hash: 0,
                published: false,
            });
        }
    }

    /// The currently published [`Library`] snapshot (a cheap `Arc` clone).
    #[must_use]
    pub fn snapshot(&self) -> Arc<Library> {
        self.snapshot.clone()
    }

    /// `(root, bytes)` for each source currently holding baked bytes,
    /// configured order, regardless of whether it is published — the basis
    /// for persisting a scoped rescan's output.
    #[must_use]
    pub fn source_bytes(&self) -> Vec<(PathBuf, IndexBlob)> {
        self.sources
            .iter()
            .filter_map(|s| s.bytes.clone().map(|bytes| (s.root.clone(), bytes)))
            .collect()
    }

    /// Each configured source's current [`ScanCache`], keyed by root — the
    /// basis for persisting warm-scan state across a session.
    #[must_use]
    pub fn caches_snapshot(&self) -> HashMap<PathBuf, ScanCache> {
        self.sources
            .iter()
            .map(|s| (s.root.clone(), s.cache.clone()))
            .collect()
    }

    /// Every source's ghosts (vanished, unmatched tracks), each tagged with
    /// the root and durable `source_uid` it belongs to.
    #[must_use]
    pub fn ghosts(&self) -> Vec<StoreGhost> {
        self.sources
            .iter()
            .flat_map(|s| {
                s.cache
                    .ghosts()
                    .iter()
                    .cloned()
                    .map(move |ghost| StoreGhost {
                        root: s.root.clone(),
                        source_uid: s.source_uid,
                        ghost,
                    })
            })
            .collect()
    }

    /// Rebuild [`snapshot`](Self::snapshot) from every source that is both
    /// published and currently holds baked bytes, in configured order. A
    /// source that is unpublished (not yet committed) or has no bytes yet
    /// (seeded but never scanned) is simply left out of the aggregate — it
    /// stays held in `sources` for its cache/identity, just absent from the
    /// read-side view until it publishes.
    #[allow(dead_code)]
    fn rebuild(&mut self) {
        let published: Vec<&SourceState> = self
            .sources
            .iter()
            .filter(|s| s.published && s.bytes.is_some())
            .collect();
        let roots: Vec<PathBuf> = published.iter().map(|s| s.root.clone()).collect();
        let bytes: Vec<IndexBlob> = published
            .iter()
            .map(|s| s.bytes.clone().expect("filtered to Some above"))
            .collect();
        self.snapshot = Arc::new(Library::from_source_bytes(&roots, bytes));
    }

    /// Whether the store currently holds baked bytes for `root`.
    fn has_bytes(&self, root: &Path) -> bool {
        self.sources
            .iter()
            .any(|s| s.root.as_path() == root && s.bytes.is_some())
    }

    /// Insert or update the source for `root` with fresh `source_uid`/`cache`/
    /// `bytes`, preserving its `published` flag (set later by the publish pass).
    /// A new source is appended; the publish/retire/reorder passes fix ordering.
    fn upsert_source(
        &mut self,
        root: PathBuf,
        source_uid: u64,
        cache: ScanCache,
        bytes: Option<IndexBlob>,
        loudness_hash: u64,
    ) {
        if let Some(s) = self.sources.iter_mut().find(|s| s.root == root) {
            s.source_uid = source_uid;
            s.cache = cache;
            s.bytes = bytes;
            s.loudness_hash = loudness_hash;
        } else {
            self.sources.push(SourceState {
                root,
                source_uid,
                cache,
                bytes,
                loudness_hash,
                published: false,
            });
        }
    }

    /// Rescan the configured sources, owning the whole unit-of-work: decide which
    /// roots to re-read (full vs scoped), scan + bake them, persist each root's
    /// identity BEFORE publishing it (holding a persist-failed root to its prior
    /// bytes), reuse unaffected roots' bytes verbatim, retire de-configured roots,
    /// and rebuild the published snapshot once at the end.
    ///
    /// `to_scan` is the enabled + reachable subset of `configured`, in configured
    /// order (the host does that filtering). `affected` is `None` for a full
    /// rescan, `Some` for a scoped (watcher-driven) one. `still_current` is checked
    /// right before persisting: if it returns `false` the result is discarded and
    /// nothing is mutated (a concurrent config change raced this scan).
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    pub fn rescan(
        &mut self,
        to_scan: &[PathBuf],
        configured: &HashSet<PathBuf>,
        affected: Option<&HashSet<PathBuf>>,
        loudness: &HashMap<u64, LoudnessRec>,
        max_threads: usize,
        target: &AtomicUsize,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(ScanProgress),
        still_current: &dyn Fn() -> bool,
        persister: &dyn ScanStatePersister,
    ) -> anyhow::Result<RescanOutcome> {
        let (rescan_roots, priors) = self.prep_rescan(to_scan, affected, persister);
        let prior_bakes = self.prior_bakes_for(&rescan_roots);
        let build = Library::scan_many_incremental_reusing(
            &rescan_roots,
            &priors,
            max_threads,
            target,
            cancel,
            progress,
            loudness,
            &prior_bakes,
        )?;
        self.commit_build(
            build,
            to_scan,
            configured,
            loudness,
            still_current,
            persister,
        )
    }

    /// Each root's prior baked `(bytes, loudness_hash)` for `roots`, so a warm rescan that
    /// changes nothing can reuse them instead of re-baking. `None` for a root the store has
    /// no baked bytes for yet (a first scan). Aligned with `roots`.
    fn prior_bakes_for(&self, roots: &[PathBuf]) -> Vec<Option<(IndexBlob, u64)>> {
        roots
            .iter()
            .map(|root| {
                self.sources
                    .iter()
                    .find(|s| s.root == *root)
                    .and_then(|s| s.bytes.clone().map(|b| (b, s.loudness_hash)))
            })
            .collect()
    }

    /// STREAMING [`rescan`](Self::rescan): forwards the scan's growing [`Library`]
    /// snapshots to `on_partial` as each root finishes baking, so the host can publish a
    /// library that fills in folder-by-folder, and reports `progress` against one grand
    /// total across all roots. The commit (persist-identity, publish, rebuild) and the
    /// returned [`RescanOutcome`] are IDENTICAL to a plain `rescan` - the partials are a
    /// view-only preview along the way.
    ///
    /// Streaming is used only for a FULL rescan (`affected == None`): a scoped rescan
    /// touches a subset, so a partial would momentarily shrink the published library to
    /// just the rescanned roots. A scoped rescan falls back to the one-shot scan.
    #[allow(clippy::too_many_arguments)]
    pub fn rescan_streaming(
        &mut self,
        to_scan: &[PathBuf],
        configured: &HashSet<PathBuf>,
        affected: Option<&HashSet<PathBuf>>,
        loudness: &HashMap<u64, LoudnessRec>,
        max_threads: usize,
        target: &AtomicUsize,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(ScanProgress),
        on_partial: &mut dyn FnMut(Library),
        still_current: &dyn Fn() -> bool,
        persister: &dyn ScanStatePersister,
    ) -> anyhow::Result<RescanOutcome> {
        let (rescan_roots, priors) = self.prep_rescan(to_scan, affected, persister);
        let build = if affected.is_none() {
            Library::scan_many_incremental_streaming(
                &rescan_roots,
                &priors,
                max_threads,
                target,
                cancel,
                progress,
                loudness,
                on_partial,
            )?
        } else {
            // A scoped rescan is the watcher path, where a no-change root can reuse its bytes.
            let prior_bakes = self.prior_bakes_for(&rescan_roots);
            Library::scan_many_incremental_reusing(
                &rescan_roots,
                &priors,
                max_threads,
                target,
                cancel,
                progress,
                loudness,
                &prior_bakes,
            )?
        };
        self.commit_build(
            build,
            to_scan,
            configured,
            loudness,
            still_current,
            persister,
        )
    }

    /// Steps 1-2 of a rescan: which configured roots to actually re-read (a full rescan
    /// reads all of `to_scan`; a scoped one reads only the affected roots plus any the
    /// store has no bytes for yet), and the prior [`ScanCache`] for each (the store's
    /// warm cache, else the persister's durable prior, else a cold default).
    fn prep_rescan(
        &self,
        to_scan: &[PathBuf],
        affected: Option<&HashSet<PathBuf>>,
        persister: &dyn ScanStatePersister,
    ) -> (Vec<PathBuf>, Vec<ScanCache>) {
        let rescan_roots: Vec<PathBuf> = to_scan
            .iter()
            .filter(|root| match affected {
                None => true,
                Some(aff) => aff.contains(*root) || !self.has_bytes(root.as_path()),
            })
            .cloned()
            .collect();
        let priors: Vec<ScanCache> = rescan_roots
            .iter()
            .map(|root| {
                self.sources
                    .iter()
                    .find(|s| &s.root == root)
                    .map(|s| s.cache.clone())
                    .or_else(|| persister.load_prior(root))
                    .unwrap_or_default()
            })
            .collect();
        (rescan_roots, priors)
    }

    /// Steps 4-8 of a rescan: stale bail, persist-identity-before-publish per root, then
    /// publish / retire / rebuild the snapshot. Shared by [`rescan`](Self::rescan) and
    /// [`rescan_streaming`](Self::rescan_streaming) so both commit identically.
    fn commit_build(
        &mut self,
        build: IncrementalBuild,
        to_scan: &[PathBuf],
        configured: &HashSet<PathBuf>,
        loudness: &HashMap<u64, LoudnessRec>,
        still_current: &dyn Fn() -> bool,
        persister: &dyn ScanStatePersister,
    ) -> anyhow::Result<RescanOutcome> {
        // 4. Stale bail BEFORE any mutation: a concurrent config change raced this
        //    scan, so discard it and commit nothing.
        if !still_current() {
            return Ok(RescanOutcome {
                snapshot: self.snapshot.clone(),
                committed: Vec::new(),
                not_saved: Vec::new(),
                removed: Vec::new(),
                skipped: Vec::new(),
                truncate_marks: Vec::new(),
                metadata: Vec::new(),
                stale: true,
            });
        }

        // 5. Persist-identity-before-publish, per rescanned root.
        let mut committed = Vec::new();
        let mut not_saved = Vec::new();
        let mut removed = Vec::new();
        let mut skipped = Vec::new();
        let mut truncate_marks = Vec::new();
        let mut metadata = Vec::new();
        for rs in build.roots {
            // A reset means the root was still on record with a DIFFERENT uid
            // (its durable identity was lost and a fresh namespace was minted). A
            // never-seen root (`None`) is a first scan, NOT a reset - mirror the
            // host's `is_some_and`, not a bare `!= Some(..)` which misreads `None`.
            let identity_reset = persister
                .recorded_source_uid(&rs.root)
                .is_some_and(|recorded| recorded != rs.source_uid);
            match persister.persist_identity(&rs.root, rs.cache.identity()) {
                Ok(()) => {
                    if !rs.removed.is_empty() {
                        removed.push((rs.root.clone(), rs.removed.clone()));
                    }
                    if !rs.skipped.is_empty() {
                        skipped.push((rs.root.clone(), rs.skipped.clone()));
                    }
                    // Only a root that actually read journal lines has a mark to
                    // truncate (the host guards this; an empty mark is a no-op we
                    // must not surface).
                    if !rs.journal_mark.is_empty() {
                        truncate_marks.push((rs.root.clone(), rs.journal_mark.clone()));
                    }
                    metadata.push((rs.root.clone(), rs.cache.metadata().clone()));
                    committed.push(CommittedRoot {
                        root: rs.root.clone(),
                        source_uid: rs.source_uid,
                        identity_reset,
                        missing: rs.ghosts.len(),
                        moved: rs.moves.len(),
                        relinked: rs.relinked.len(),
                    });
                    self.upsert_source(
                        rs.root,
                        rs.source_uid,
                        rs.cache,
                        Some(rs.bytes),
                        rs.loudness_hash,
                    );
                }
                Err(e) => {
                    not_saved.push((rs.root.clone(), e.to_string()));
                    // Hold the last saved state (persist failed, so the fresh uids are
                    // NOT durable and must not be published): an existing source keeps
                    // its prior bytes + cache + uid untouched, falling back to empty
                    // bytes only if it never baked any; a brand-new root is held as an
                    // empty source with a DEFAULT cache (never the scan's un-persisted
                    // fresh identity), matching the host's `prior.unwrap_or_default()`.
                    if let Some(i) = self.sources.iter().position(|s| s.root == rs.root) {
                        if self.sources[i].bytes.is_none() {
                            self.sources[i].bytes = Some(soul_audio_import::empty_index()?.into());
                        }
                    } else {
                        let cache = ScanCache::default();
                        let source_uid = cache.source_uid();
                        self.sources.push(SourceState {
                            root: rs.root.clone(),
                            source_uid,
                            cache,
                            bytes: Some(soul_audio_import::empty_index()?.into()),
                            loudness_hash: 0,
                            published: false,
                        });
                    }
                }
            }
        }

        // 6. Publish: a source contributes to the snapshot iff its root is in
        //    `to_scan` (reused, unaffected roots keep their existing bytes).
        let to_scan_set: HashSet<&PathBuf> = to_scan.iter().collect();
        for s in &mut self.sources {
            s.published = to_scan_set.contains(&s.root);
        }

        // 7. Retire + drop any source whose root is no longer configured.
        let mut i = 0;
        while i < self.sources.len() {
            if configured.contains(&self.sources[i].root) {
                i += 1;
            } else {
                persister.retire(&self.sources[i].root);
                self.sources.remove(i);
            }
        }

        // 8. Order published sources by `to_scan` (snapshot = configured order),
        //    then rebuild the snapshot once.
        self.sources.sort_by_key(|s| {
            to_scan
                .iter()
                .position(|r| r == &s.root)
                .unwrap_or(usize::MAX)
        });
        // Retain this rescan's loudness so a later relink rebake restamps it.
        self.last_loudness = Arc::new(loudness.clone());
        self.rebuild();

        Ok(RescanOutcome {
            snapshot: self.snapshot.clone(),
            committed,
            not_saved,
            removed,
            skipped,
            truncate_marks,
            metadata,
            stale: false,
        })
    }

    /// Forget the ghosts `uids` in `root`: mutate the retained [`ScanCache`],
    /// persist the shrunken identity, roll back on a persist failure. This does
    /// NOT rebake or republish - ghosts are served from the cache, not the baked
    /// bytes, so the snapshot is unaffected (the baked index still carries the
    /// ghost row until the next rescan). Returns how many ghosts were removed.
    ///
    /// # Errors
    /// [`StoreWriteError::UnknownRoot`] if `root` is not a configured source;
    /// [`StoreWriteError::NotSaved`] if persisting the edited identity failed
    /// (the cache is left unchanged).
    pub fn purge_ghosts(
        &mut self,
        root: &Path,
        uids: &[u32],
        persister: &dyn ScanStatePersister,
    ) -> Result<usize, StoreWriteError> {
        let idx = self
            .sources
            .iter()
            .position(|s| s.root.as_path() == root)
            .ok_or_else(|| StoreWriteError::UnknownRoot(root.to_path_buf()))?;
        if uids.is_empty() {
            return Ok(0);
        }
        let mut cache = self.sources[idx].cache.clone();
        let count = soul_audio_import::purge_ghosts(&mut cache, uids);
        if count == 0 {
            // Nothing matched: no identity change, so no persist (matches the host).
            return Ok(0);
        }
        persister
            .persist_identity(root, cache.identity())
            .map_err(|e| StoreWriteError::NotSaved(e.to_string()))?;
        self.sources[idx].cache = cache;
        Ok(count)
    }

    /// Give the live track at `path` the identity of ghost `ghost_uid` (a
    /// move/rename the scan could not match on its own): mutate the retained
    /// [`ScanCache`], persist (rolling back on failure), rebake just this source
    /// from the edited cache, and rebuild the snapshot. The caller must already
    /// have scanned `path` into the source (it must be a live track).
    ///
    /// # Errors
    /// [`StoreWriteError::UnknownRoot`] if `root` is not a configured source;
    /// `UnknownGhost`/`UnknownPath`/`UidInUse` from the relink itself;
    /// [`StoreWriteError::NotSaved`] on a persist failure (cache unchanged);
    /// [`StoreWriteError::NotPublished`] if the rebaked snapshot does not resolve
    /// `path` (e.g. the source is not currently published).
    pub fn relink(
        &mut self,
        root: &Path,
        ghost_uid: u32,
        path: &Path,
        persister: &dyn ScanStatePersister,
    ) -> Result<RelinkOutcome, StoreWriteError> {
        let idx = self
            .sources
            .iter()
            .position(|s| s.root.as_path() == root)
            .ok_or_else(|| StoreWriteError::UnknownRoot(root.to_path_buf()))?;
        let mut cache = self.sources[idx].cache.clone();
        let displaced =
            soul_audio_import::relink(&mut cache, ghost_uid, path).map_err(|e| match e {
                soul_audio_import::RelinkError::UnknownGhost(u) => StoreWriteError::UnknownGhost(u),
                soul_audio_import::RelinkError::UnknownPath(p) => StoreWriteError::UnknownPath(p),
                soul_audio_import::RelinkError::UidInUse(p) => StoreWriteError::UidInUse(p),
            })?;
        persister
            .persist_identity(root, cache.identity())
            .map_err(|e| StoreWriteError::NotSaved(e.to_string()))?;
        // Rebake just this source from the edited cache (the identity is already
        // durable, so the bake's own persist is a no-op success).
        let loudness = Arc::clone(&self.last_loudness);
        let roots = [root.to_path_buf()];
        let build = Library::scan_many_incremental(
            &roots,
            std::slice::from_ref(&cache),
            1,
            &AtomicUsize::new(0),
            &mut |_| {},
            &loudness,
        )
        .map_err(|e| StoreWriteError::NotSaved(e.to_string()))?;
        let rs = build
            .roots
            .into_iter()
            .next()
            .ok_or(StoreWriteError::NotPublished)?;
        self.sources[idx].cache = rs.cache;
        self.sources[idx].source_uid = rs.source_uid;
        self.sources[idx].bytes = Some(rs.bytes);
        self.rebuild();
        // The relinked track must resolve in the republished snapshot: a source
        // that is not currently published rebakes its bytes but stays out of the
        // aggregate, so the relink would not actually be visible.
        let relinked = soul_audio_catalog::TrackRef {
            source_uid: self.sources[idx].source_uid,
            uid: ghost_uid,
        };
        if self
            .snapshot
            .read(|repo| repo.catalog().resolve_persistent(relinked).is_none())
        {
            return Err(StoreWriteError::NotPublished);
        }
        Ok(RelinkOutcome {
            uid: ghost_uid,
            displaced,
            snapshot: self.snapshot.clone(),
        })
    }
}

impl Default for LibraryStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_catalog::Catalog;

    #[test]
    fn new_has_an_empty_snapshot_and_no_source_bytes() {
        let store = LibraryStore::new();
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 0);
        assert!(store.source_bytes().is_empty());
    }

    #[test]
    fn seed_caches_populates_caches_snapshot() {
        let mut store = LibraryStore::new();
        let root = PathBuf::from("/music");
        let mut caches = HashMap::new();
        caches.insert(root.clone(), ScanCache::with_source_uid(42));

        store.seed_caches(caches);

        let snapshot = store.caches_snapshot();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot.get(&root).map(ScanCache::source_uid), Some(42));
    }

    #[test]
    fn seeded_sources_contribute_no_bytes_and_no_snapshot_until_published() {
        let mut store = LibraryStore::new();
        let root = PathBuf::from("/music");
        let mut caches = HashMap::new();
        caches.insert(root, ScanCache::with_source_uid(7));

        store.seed_caches(caches);

        assert!(store.source_bytes().is_empty());
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 0);
    }

    #[test]
    fn ghosts_are_empty_for_a_fresh_cache() {
        let mut store = LibraryStore::new();
        let mut caches = HashMap::new();
        caches.insert(PathBuf::from("/music"), ScanCache::with_source_uid(1));
        store.seed_caches(caches);

        assert!(store.ghosts().is_empty());
    }

    #[test]
    fn rebuild_includes_only_sources_that_are_both_published_and_baked() {
        let mut store = LibraryStore::new();
        let published_root = PathBuf::from("/music");
        let bytes: IndexBlob = soul_audio_import::empty_index().unwrap().into();
        store.sources.push(SourceState {
            root: published_root.clone(),
            source_uid: 99,
            cache: ScanCache::with_source_uid(99),
            bytes: Some(bytes),
            loudness_hash: 0,
            published: true,
        });
        // Baked but not yet published, and published but never baked: neither
        // should make it into the rebuilt snapshot.
        store.sources.push(SourceState {
            root: PathBuf::from("/unpublished"),
            source_uid: 1,
            cache: ScanCache::with_source_uid(1),
            bytes: Some(soul_audio_import::empty_index().unwrap().into()),
            loudness_hash: 0,
            published: false,
        });
        store.sources.push(SourceState {
            root: PathBuf::from("/unbaked"),
            source_uid: 2,
            cache: ScanCache::with_source_uid(2),
            bytes: None,
            loudness_hash: 0,
            published: true,
        });

        store.rebuild();

        assert_eq!(store.snapshot().roots(), [published_root].as_slice());
    }

    // --- rescan ---------------------------------------------------------

    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    /// A [`ScanStatePersister`] that records every `persist_identity`/`retire`
    /// call and can be told to fail `persist_identity` for a given set of
    /// roots, so a test can drive the held-back (persist-failed) path.
    #[derive(Default)]
    struct RecordingPersister {
        fail: HashSet<PathBuf>,
        persisted: Mutex<Vec<PathBuf>>,
        retired: Mutex<Vec<PathBuf>>,
    }

    impl RecordingPersister {
        fn failing(roots: &[PathBuf]) -> RecordingPersister {
            RecordingPersister {
                fail: roots.iter().cloned().collect(),
                ..RecordingPersister::default()
            }
        }
        fn persisted_roots(&self) -> Vec<PathBuf> {
            self.persisted.lock().unwrap().clone()
        }
        fn retired_roots(&self) -> Vec<PathBuf> {
            self.retired.lock().unwrap().clone()
        }
    }

    impl ScanStatePersister for RecordingPersister {
        fn persist_identity(
            &self,
            root: &std::path::Path,
            _identity: &soul_audio_import::Identity,
        ) -> std::io::Result<()> {
            self.persisted.lock().unwrap().push(root.to_path_buf());
            if self.fail.contains(root) {
                Err(std::io::Error::other("persist boom"))
            } else {
                Ok(())
            }
        }
        fn persist_metadata(&self, _root: &std::path::Path, _metadata: &Metadata) {}
        fn retire(&self, root: &std::path::Path) {
            self.retired.lock().unwrap().push(root.to_path_buf());
        }
    }

    /// A unique scratch directory under the OS temp dir, cleared if a previous
    /// run left it behind.
    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "soul_audio_library_store_{}_{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A minimal valid PCM WAV of `frames` stereo frames at `rate` (silence):
    /// enough for the importer to bake a real track out of it.
    fn wav(rate: u32, frames: u32) -> Vec<u8> {
        let channels: u16 = 2;
        let bits: u16 = 16;
        let block_align = channels * bits / 8;
        let byte_rate = rate * u32::from(block_align);
        let data_len = frames * u32::from(block_align);
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(b"fmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&byte_rate.to_le_bytes());
        v.extend_from_slice(&block_align.to_le_bytes());
        v.extend_from_slice(&bits.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        v.resize(v.len() + data_len as usize, 0);
        v
    }

    fn configured_set(roots: &[PathBuf]) -> HashSet<PathBuf> {
        roots.iter().cloned().collect()
    }

    fn bytes_for(store: &LibraryStore, root: &PathBuf) -> IndexBlob {
        store
            .source_bytes()
            .into_iter()
            .find(|(r, _)| r == root)
            .map(|(_, b)| b)
            .expect("root has baked bytes")
    }

    #[test]
    fn rescan_full_over_two_roots_aggregates_both_counts() {
        let root_a = tmpdir("rescan_full_a");
        std::fs::write(root_a.join("a1.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root_a.join("a2.wav"), wav(48_000, 48_000)).unwrap();
        let root_b = tmpdir("rescan_full_b");
        std::fs::write(root_b.join("b1.wav"), wav(48_000, 48_000)).unwrap();

        let mut store = LibraryStore::new();
        let to_scan = vec![root_a.clone(), root_b.clone()];
        let configured = configured_set(&to_scan);
        let target = AtomicUsize::new(1);
        let persister = RecordingPersister::default();

        let out = store
            .rescan(
                &to_scan,
                &configured,
                None,
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &|| true,
                &persister,
            )
            .unwrap();

        assert!(!out.stale);
        // snapshot track count == sum of both roots (2 + 1).
        assert_eq!(out.snapshot.read(|r| r.catalog().track_count()), 3);
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 3);
        // published in to_scan order.
        assert_eq!(store.snapshot().roots(), to_scan.as_slice());
        assert_eq!(out.committed.len(), 2);
        assert!(out.not_saved.is_empty());
        // both roots had their identity persisted before publish.
        assert_eq!(persister.persisted_roots().len(), 2);
    }

    #[test]
    fn rescan_scoped_reuses_the_unaffected_roots_bytes() {
        let root_a = tmpdir("rescan_scoped_a");
        std::fs::write(root_a.join("a1.wav"), wav(48_000, 48_000)).unwrap();
        let root_b = tmpdir("rescan_scoped_b");
        std::fs::write(root_b.join("b1.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root_b.join("b2.wav"), wav(48_000, 48_000)).unwrap();

        let mut store = LibraryStore::new();
        let to_scan = vec![root_a.clone(), root_b.clone()];
        let configured = configured_set(&to_scan);
        let target = AtomicUsize::new(1);

        // Full scan to populate both roots.
        store
            .rescan(
                &to_scan,
                &configured,
                None,
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &|| true,
                &RecordingPersister::default(),
            )
            .unwrap();
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 3);
        let root_b_before = bytes_for(&store, &root_b);

        // Add a file to root_a, scoped rescan of only root_a: root_b is reused.
        std::fs::write(root_a.join("a2.wav"), wav(48_000, 48_000)).unwrap();
        let affected: HashSet<PathBuf> = [root_a.clone()].into_iter().collect();
        let persister = RecordingPersister::default();
        let out = store
            .rescan(
                &to_scan,
                &configured,
                Some(&affected),
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &|| true,
                &persister,
            )
            .unwrap();

        // Only root_a was re-scanned (persisted); root_b was never touched.
        assert_eq!(persister.persisted_roots(), vec![root_a.clone()]);
        // Snapshot still carries both roots, with root_a's new file (2 + 2).
        assert_eq!(out.snapshot.read(|r| r.catalog().track_count()), 4);
        assert_eq!(store.snapshot().roots(), to_scan.as_slice());
        // root_b's bytes are the SAME allocation, reused verbatim.
        let root_b_after = bytes_for(&store, &root_b);
        assert!(
            Arc::ptr_eq(&root_b_after, &root_b_before),
            "root_b bytes reused verbatim (same Arc)"
        );
    }

    #[test]
    fn rescan_reuses_an_affected_root_whose_scan_changed_nothing() {
        let root = tmpdir("rescan_nochange");
        std::fs::write(root.join("a1.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("a2.wav"), wav(48_000, 48_000)).unwrap();
        let mut store = LibraryStore::new();
        let to_scan = vec![root.clone()];
        let configured = configured_set(&to_scan);
        let target = AtomicUsize::new(1);
        let affected: HashSet<PathBuf> = [root.clone()].into_iter().collect();
        let scan = |store: &mut LibraryStore,
                    aff: Option<&HashSet<PathBuf>>,
                    loud: &HashMap<u64, LoudnessRec>| {
            store
                .rescan(
                    &to_scan,
                    &configured,
                    aff,
                    loud,
                    1,
                    &target,
                    &AtomicBool::new(false),
                    &mut |_| {},
                    &|| true,
                    &RecordingPersister::default(),
                )
                .unwrap();
        };

        // Bake it once.
        scan(&mut store, None, &HashMap::new());
        let before = bytes_for(&store, &root);

        // A SCOPED rescan of the same root that finds NOTHING changed reuses the bytes
        // verbatim (the watcher-noise case) - no re-bake.
        scan(&mut store, Some(&affected), &HashMap::new());
        assert!(
            Arc::ptr_eq(&bytes_for(&store, &root), &before),
            "an affected-but-unchanged root reuses its bytes (no re-bake)"
        );

        // A real change re-bakes (a different allocation + the new track).
        std::fs::write(root.join("a3.wav"), wav(48_000, 48_000)).unwrap();
        scan(&mut store, Some(&affected), &HashMap::new());
        let changed = bytes_for(&store, &root);
        assert!(
            !Arc::ptr_eq(&changed, &before),
            "a changed root re-bakes (new bytes)"
        );
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 3);

        // A loudness change on an otherwise-unchanged root re-bakes (the baked loudness
        // column differs), and repeating with the SAME loudness reuses again.
        let key = store
            .snapshot()
            .read(|r| r.catalog().audio_key(0))
            .expect("track 0 has an audio key")
            .0;
        let loud: HashMap<u64, LoudnessRec> = [(
            key,
            LoudnessRec {
                integrated_lufs: -9.0,
                lra: 5.0,
                true_peak_dbtp: -1.0,
                plr: 8.0,
                dr: 10.0,
            },
        )]
        .into_iter()
        .collect();
        scan(&mut store, Some(&affected), &loud);
        let with_loud = bytes_for(&store, &root);
        assert!(
            !Arc::ptr_eq(&with_loud, &changed),
            "a loudness change on an unchanged root re-bakes"
        );
        scan(&mut store, Some(&affected), &loud);
        assert!(
            Arc::ptr_eq(&bytes_for(&store, &root), &with_loud),
            "a repeat with the same loudness reuses again"
        );

        // A side-file-only change (a new cover/scan, SAME audio + loudness) must re-bake:
        // the audio diff is empty, but a baked side input (the walk's side files) moved.
        let pre_side = bytes_for(&store, &root);
        std::fs::write(root.join("front.jpg"), b"jpeg").unwrap();
        scan(&mut store, Some(&affected), &loud);
        assert!(
            !Arc::ptr_eq(&bytes_for(&store, &root), &pre_side),
            "a side-file-only change re-bakes (the audio diff alone would wrongly reuse)"
        );
    }

    /// Regression: a full (STREAMING) rescan and a later scoped (REUSING) rescan
    /// must compute an identical reuse fingerprint. Both now go through
    /// `bake_fingerprint`; before that unification the streaming path stored a
    /// differently-derived hash, so a no-change scoped rescan after a manual
    /// Rescan always mismatched and re-baked needlessly.
    #[test]
    fn streaming_then_scoped_nochange_rescan_reuses_bytes() {
        let root = tmpdir("rescan_stream_then_scoped");
        std::fs::write(root.join("a1.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("a2.wav"), wav(48_000, 48_000)).unwrap();
        let mut store = LibraryStore::new();
        let to_scan = vec![root.clone()];
        let configured = configured_set(&to_scan);
        let target = AtomicUsize::new(1);
        let affected: HashSet<PathBuf> = [root.clone()].into_iter().collect();

        // Full/manual rescan through the STREAMING path (affected: None).
        store
            .rescan_streaming(
                &to_scan,
                &configured,
                None,
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &mut |_| {},
                &|| true,
                &RecordingPersister::default(),
            )
            .unwrap();
        let before = bytes_for(&store, &root);

        // A scoped rescan that finds nothing changed must REUSE (not re-bake),
        // which only holds if the streaming path stored the same fingerprint the
        // reusing path computes.
        store
            .rescan(
                &to_scan,
                &configured,
                Some(&affected),
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &|| true,
                &RecordingPersister::default(),
            )
            .unwrap();
        assert!(
            Arc::ptr_eq(&bytes_for(&store, &root), &before),
            "streaming-baked then scoped-unchanged must reuse (the two paths must agree on the fingerprint)"
        );
    }

    #[test]
    fn rescan_persist_failure_holds_prior_bytes_and_lists_not_saved() {
        let root_a = tmpdir("rescan_fail_a");
        std::fs::write(root_a.join("a1.wav"), wav(48_000, 48_000)).unwrap();
        let root_b = tmpdir("rescan_fail_b");
        std::fs::write(root_b.join("b1.wav"), wav(48_000, 48_000)).unwrap();

        let mut store = LibraryStore::new();
        let to_scan = vec![root_a.clone(), root_b.clone()];
        let configured = configured_set(&to_scan);
        let target = AtomicUsize::new(1);

        // First successful scan: both committed, both single-track.
        store
            .rescan(
                &to_scan,
                &configured,
                None,
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &|| true,
                &RecordingPersister::default(),
            )
            .unwrap();
        let prior_b = bytes_for(&store, &root_b);
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 2);

        // Add a file to root_b, then rescan with a persister that fails root_b.
        std::fs::write(root_b.join("b2.wav"), wav(48_000, 48_000)).unwrap();
        let failing = RecordingPersister::failing(std::slice::from_ref(&root_b));
        let out = store
            .rescan(
                &to_scan,
                &configured,
                None,
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &|| true,
                &failing,
            )
            .unwrap();

        // root_b held back: listed in not_saved, keeps its prior bytes.
        assert_eq!(out.not_saved.len(), 1);
        assert_eq!(out.not_saved[0].0, root_b);
        let held_b = bytes_for(&store, &root_b);
        assert!(
            Arc::ptr_eq(&held_b, &prior_b),
            "root_b retains its last saved bytes"
        );
        // Only root_a committed.
        assert_eq!(out.committed.len(), 1);
        assert_eq!(out.committed[0].root, root_a);
        // Published library still reflects root_b's OLD count (b2.wav not live): 2.
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 2);
    }

    #[test]
    fn rescan_retires_and_drops_a_deconfigured_root() {
        let root_a = tmpdir("rescan_retire_a");
        std::fs::write(root_a.join("a1.wav"), wav(48_000, 48_000)).unwrap();
        let root_b = tmpdir("rescan_retire_b");
        std::fs::write(root_b.join("b1.wav"), wav(48_000, 48_000)).unwrap();

        let mut store = LibraryStore::new();
        let both = vec![root_a.clone(), root_b.clone()];
        let target = AtomicUsize::new(1);
        store
            .rescan(
                &both,
                &configured_set(&both),
                None,
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &|| true,
                &RecordingPersister::default(),
            )
            .unwrap();
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 2);

        // Reconfigure to only root_a: root_b is de-configured.
        let only_a = vec![root_a.clone()];
        let persister = RecordingPersister::default();
        store
            .rescan(
                &only_a,
                &configured_set(&only_a),
                None,
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &|| true,
                &persister,
            )
            .unwrap();

        // root_b retired durably, dropped from the store, gone from the snapshot.
        assert_eq!(persister.retired_roots(), vec![root_b.clone()]);
        assert!(store.source_bytes().iter().all(|(r, _)| *r != root_b));
        assert_eq!(store.snapshot().roots(), only_a.as_slice());
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 1);
    }

    #[test]
    fn rescan_stale_bails_without_mutating_anything() {
        let root_a = tmpdir("rescan_stale_a");
        std::fs::write(root_a.join("a1.wav"), wav(48_000, 48_000)).unwrap();

        let mut store = LibraryStore::new();
        let to_scan = vec![root_a.clone()];
        let configured = configured_set(&to_scan);
        let target = AtomicUsize::new(1);

        store
            .rescan(
                &to_scan,
                &configured,
                None,
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &|| true,
                &RecordingPersister::default(),
            )
            .unwrap();
        let snapshot_before = store.snapshot();
        let bytes_before = store.source_bytes();

        // A concurrent config change makes this result stale: bail, commit nothing.
        let persister = RecordingPersister::default();
        let out = store
            .rescan(
                &to_scan,
                &configured,
                None,
                &HashMap::new(),
                1,
                &target,
                &AtomicBool::new(false),
                &mut |_| {},
                &|| false,
                &persister,
            )
            .unwrap();

        assert!(out.stale);
        assert!(out.committed.is_empty());
        assert!(out.not_saved.is_empty());
        assert!(out.removed.is_empty());
        assert!(out.metadata.is_empty());
        // Nothing was persisted or retired.
        assert!(persister.persisted_roots().is_empty());
        assert!(persister.retired_roots().is_empty());
        // The handed-back snapshot is the UNCHANGED prior one; store state intact.
        assert!(Arc::ptr_eq(&out.snapshot, &snapshot_before));
        assert!(Arc::ptr_eq(&store.snapshot(), &snapshot_before));
        assert_eq!(store.source_bytes(), bytes_before);
    }

    #[test]
    fn a_cancelled_rescan_aborts_the_scan_and_commits_nothing() {
        let root = tmpdir("rescan_cancel");
        for n in 0..4 {
            std::fs::write(root.join(format!("{n}.wav")), wav(48_000, 48_000)).unwrap();
        }
        let mut store = LibraryStore::new();
        let to_scan = vec![root.clone()];
        let configured = configured_set(&to_scan);
        let target = AtomicUsize::new(1);
        // Cancel BEFORE the scan: the extractor stops at its first poll, so the scan
        // returns an error and nothing is baked or published (the library stays empty).
        let cancel = AtomicBool::new(true);
        let result = store.rescan(
            &to_scan,
            &configured,
            None,
            &HashMap::new(),
            1,
            &target,
            &cancel,
            &mut |_| {},
            &|| true,
            &RecordingPersister::default(),
        );
        assert!(result.is_err(), "a cancelled scan aborts with an error");
        assert_eq!(
            store.snapshot().read(|r| r.catalog().track_count()),
            0,
            "nothing was committed"
        );

        // With the cancel cleared, the same rescan completes normally.
        let cancel = AtomicBool::new(false);
        store
            .rescan(
                &to_scan,
                &configured,
                None,
                &HashMap::new(),
                1,
                &target,
                &cancel,
                &mut |_| {},
                &|| true,
                &RecordingPersister::default(),
            )
            .unwrap();
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 4);
    }

    // --- purge_ghosts / relink ------------------------------------------

    /// Scan `root` once, then delete `gone` and rescan so `gone` becomes a
    /// ghost. Returns the store and the ghost's uid.
    fn store_with_a_ghost(root: &Path, gone: &str) -> (LibraryStore, u32) {
        let mut store = LibraryStore::new();
        let to_scan = vec![root.to_path_buf()];
        let conf = configured_set(&to_scan);
        let target = AtomicUsize::new(1);
        let run = |store: &mut LibraryStore| {
            store
                .rescan(
                    &to_scan,
                    &conf,
                    None,
                    &HashMap::new(),
                    1,
                    &target,
                    &AtomicBool::new(false),
                    &mut |_| {},
                    &|| true,
                    &RecordingPersister::default(),
                )
                .unwrap();
        };
        run(&mut store);
        std::fs::remove_file(root.join(gone)).unwrap();
        run(&mut store);
        let uid = store.ghosts().first().expect("a ghost appeared").ghost.uid;
        (store, uid)
    }

    #[test]
    fn purge_ghosts_removes_the_ghost_and_persists() {
        let root = tmpdir("purge_root");
        std::fs::write(root.join("keep.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("gone.wav"), wav(44_100, 44_100)).unwrap();
        let (mut store, ghost_uid) = store_with_a_ghost(&root, "gone.wav");
        assert_eq!(store.ghosts().len(), 1);

        let persister = RecordingPersister::default();
        let n = store.purge_ghosts(&root, &[ghost_uid], &persister).unwrap();
        assert_eq!(n, 1);
        assert!(store.ghosts().is_empty());
        assert_eq!(persister.persisted_roots(), vec![root.clone()]);
    }

    #[test]
    fn purge_ghosts_rolls_back_on_persist_failure() {
        let root = tmpdir("purge_fail_root");
        std::fs::write(root.join("keep.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("gone.wav"), wav(44_100, 44_100)).unwrap();
        let (mut store, ghost_uid) = store_with_a_ghost(&root, "gone.wav");

        let failing = RecordingPersister::failing(std::slice::from_ref(&root));
        let err = store
            .purge_ghosts(&root, &[ghost_uid], &failing)
            .unwrap_err();
        assert!(matches!(err, StoreWriteError::NotSaved(_)));
        // Rolled back: the ghost is still present.
        assert_eq!(store.ghosts().len(), 1);
    }

    #[test]
    fn relink_gives_a_ghost_to_a_live_file_and_republishes() {
        let root = tmpdir("relink_root");
        std::fs::write(root.join("orig.wav"), wav(48_000, 48_000)).unwrap();
        let mut store = LibraryStore::new();
        let to_scan = vec![root.clone()];
        let conf = configured_set(&to_scan);
        let target = AtomicUsize::new(1);
        let run = |store: &mut LibraryStore| {
            store
                .rescan(
                    &to_scan,
                    &conf,
                    None,
                    &HashMap::new(),
                    1,
                    &target,
                    &AtomicBool::new(false),
                    &mut |_| {},
                    &|| true,
                    &RecordingPersister::default(),
                )
                .unwrap();
        };
        run(&mut store);
        // Replace orig.wav with a different-content file: orig ghosts, moved is
        // a distinct live track (different content avoids auto move-matching).
        std::fs::remove_file(root.join("orig.wav")).unwrap();
        std::fs::write(root.join("moved.wav"), wav(44_100, 44_100)).unwrap();
        run(&mut store);
        let ghost_uid = store.ghosts().first().expect("orig ghosted").ghost.uid;

        let out = store
            .relink(
                &root,
                ghost_uid,
                &root.join("moved.wav"),
                &RecordingPersister::default(),
            )
            .unwrap();
        assert_eq!(out.uid, ghost_uid);
        // moved.wav held its own fresh uid before the relink: it is displaced.
        assert!(out.displaced.is_some());
        // Still exactly one live track (moved.wav, now under the relinked id).
        assert_eq!(store.snapshot().read(|r| r.catalog().track_count()), 1);
    }

    #[test]
    fn relink_and_purge_report_unknown_root() {
        let mut store = LibraryStore::new();
        let other = PathBuf::from("/not/configured");
        assert!(matches!(
            store
                .purge_ghosts(&other, &[1], &RecordingPersister::default())
                .unwrap_err(),
            StoreWriteError::UnknownRoot(_)
        ));
        assert!(matches!(
            store.relink(
                &other,
                1,
                Path::new("/x.wav"),
                &RecordingPersister::default()
            ),
            Err(StoreWriteError::UnknownRoot(_))
        ));
    }
}
