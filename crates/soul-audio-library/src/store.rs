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

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use soul_audio_catalog::LoudnessRec;
use soul_audio_import::{Ghost, Metadata, ScanCache, SkippedGroup, journal};

use crate::{IndexBlob, Library};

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
    /// The audio-key -> loudness stamps a rescan carries forward into the next
    /// bake (mirrors `Library::scan_many_incremental`'s `loudness` parameter).
    /// Written here starting with the rescan write method (a later task); not
    /// yet read by this skeleton.
    #[allow(dead_code)]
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
            published: true,
        });
        // Baked but not yet published, and published but never baked: neither
        // should make it into the rebuilt snapshot.
        store.sources.push(SourceState {
            root: PathBuf::from("/unpublished"),
            source_uid: 1,
            cache: ScanCache::with_source_uid(1),
            bytes: Some(soul_audio_import::empty_index().unwrap().into()),
            published: false,
        });
        store.sources.push(SourceState {
            root: PathBuf::from("/unbaked"),
            source_uid: 2,
            cache: ScanCache::with_source_uid(2),
            bytes: None,
            published: true,
        });

        store.rebuild();

        assert_eq!(store.snapshot().roots(), [published_root].as_slice());
    }
}
