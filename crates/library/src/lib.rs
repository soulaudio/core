//! The sanctioned library data-access surface for std consumers (desktop,
//! server/CLI). This is the StdAdapter-tier sibling of
//! [`soul-audio-repository`](soul_audio_repository): the repository stays
//! `no_std` and read-only, so everything that needs `std` — scanning,
//! baking, aggregating multiple sources, id/locator plumbing — lives here
//! instead. [`Library`] owns the one `Repository<MultiCatalog>` the app
//! reads through, built from per-source `.soulidx` blobs via the sanctioned
//! `CachedSource` reader; no raw `IndexReader` is constructed outside the
//! repository crate.
//!
//! # Read vs. write
//!
//! The crate is split along the same line as the rest of the data-access
//! layer:
//!
//! - **Read**: [`Library::read`] hands a closure `&Repository<MultiCatalog>`
//!   under the internal lock (`MultiCatalog` is `Send` but not `Sync`, so
//!   `Library` serializes reads behind a `Mutex` and callers share
//!   `Arc<Library>`). Use the repository's slices for per-entity reads, or
//!   [`Repository::catalog`] when a projection needs the full `Catalog`
//!   trait — e.g. building a view that groups tracks by album/artist/folder.
//!   Id/locator helpers ([`Library::path_of`], [`Library::locate`],
//!   [`Library::locator_of`], [`Library::resolve_locators`],
//!   [`Library::resolve_playlist`], [`Library::duration_of`]) read the same
//!   way, under the same lock.
//! - **Write (unit-of-work)**: [`Library::scan`] / [`Library::scan_many`] /
//!   [`Library::scan_many_incremental`] are the sanctioned way to populate a
//!   `Library` from disk. Each scans the watched root(s), bakes the result
//!   via [`soul_audio_import::bake`] / [`soul_audio_import::bake_input`]
//!   (never a direct `soul-audio-index` dependency — that stays behind the
//!   repository and the importer), and reads the baked bytes back through
//!   the sanctioned `CachedSource` reader. [`Library::from_source_bytes`]
//!   skips the scan and builds straight from already-baked per-source
//!   blobs.
//!
//! # Rescan is reconstruction, not in-place invalidation
//!
//! A rescan does not mutate the existing `Repository`/`MultiCatalog` in
//! place: `scan_many` and `scan_many_incremental` each build a **brand new**
//! `Library` — fresh per-source readers over freshly baked bytes, wrapped in
//! a fresh `MultiCatalog` and `Repository`. The caller swaps the old
//! `Library` out for the new one (e.g. behind an `Arc`). This matters
//! because `IndexReader` parses a source's header/section table once at
//! construction; cache invalidation alone only refreshes block-cache
//! *content*, never structural layout (track/album/artist counts, section
//! offsets) — see [`soul-audio-repository`](soul_audio_repository) and the
//! design spec for the header-reparse caveat. Reconstruction sidesteps that
//! limitation entirely: a rescanned root always gets a freshly-parsed
//! reader.
//!
//! [`Library::scan_many_incremental`] is the warm path: files unchanged
//! since a prior [`soul_audio_import::ScanCache`] are reused rather than
//! re-read, and the result ([`IncrementalBuild`]) carries back not just the
//! new `library` but the updated per-root caches (persist them for the next
//! warm startup), detected removals/skips, the re-baked bytes, and the
//! full per-root [`RootScan`] (cache identity, moves, ghosts, relinks) the
//! host needs to persist identity **before** publishing the new `Library`.
//!
//! # Examples
//!
//! Build from already-baked bytes and read a count through the repository:
//!
//! ```no_run
//! use std::path::PathBuf;
//! use soul_audio_library::Library;
//! use soul_audio_catalog::Catalog;
//!
//! let bytes = std::fs::read("library.soulidx").unwrap().into();
//! let lib = Library::from_source_bytes(&[PathBuf::from("/music")], vec![bytes]);
//!
//! let total = lib.read(|repo| repo.catalog().track_count());
//! println!("{total} tracks");
//! ```
//!
//! The incremental rescan shape (cold scan, no prior cache):
//!
//! ```no_run
//! use std::collections::HashMap;
//! use std::path::PathBuf;
//! use std::sync::atomic::AtomicUsize;
//! use soul_audio_library::Library;
//!
//! let roots = vec![PathBuf::from("/music")];
//! let target = AtomicUsize::new(4); // live worker-count throttle, shared across roots
//! let build = Library::scan_many_incremental(
//!     &roots,
//!     &[],                 // no prior ScanCache per root => a cold scan
//!     4,                   // max worker threads
//!     &target,
//!     &mut |_progress| {}, // per-root ScanProgress callback
//!     &HashMap::new(),     // audio_key -> LoudnessRec stamps, if any are known
//! )?;
//!
//! // Persist `build.roots[i].cache` identity BEFORE swapping in the new
//! // library — identity must survive a crash between bake and publish.
//! let lib = build.library;
//! # Ok::<(), anyhow::Error>(())
//! ```
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex};

use embedded_io_adapters::std::FromStd;
use soul_audio_catalog::{Catalog, CatalogError, LoudnessRec};
use soul_audio_import::{
    CoverChoice, Move, ScanCache, ScanPhase, ScanProgress, SkippedGroup, journal,
};
use soul_audio_multicatalog::{MultiCatalog, pack, unpack};
use soul_audio_playlist::{
    CatalogTrack, PlaylistEntry, RefHit, ResolvedPlaylist, TrackLocator, TrackRef,
    resolve_locator_ids,
};
use soul_audio_repository::{CachedSource, IndexReader, Repository};

mod persist;
pub use persist::{NoopPersister, ScanStatePersister};

mod store;
pub use store::{
    CommittedRoot, LibraryStore, RelinkOutcome, RescanOutcome, StoreGhost, StoreWriteError,
};

/// Owning, in-memory `.soulidx` bytes for one source. Cloned (`Arc`) into each
/// reader's `Cursor`.
pub type IndexBlob = Arc<[u8]>;

/// Per-source cached reader over owning in-memory bytes. `N = 0` = passthrough
/// (the desktop's current cost-free setting; the seam for `N > 0` later).
type MemReader = IndexReader<CachedSource<FromStd<Cursor<IndexBlob>>, 0>>;

fn reader_for(blob: IndexBlob) -> MemReader {
    IndexReader::new(CachedSource::new(FromStd::new(Cursor::new(blob))))
}

/// Build a read-only [`Library`] snapshot from `(root, baked bytes)` entries - the
/// streaming scan's point-in-time preview. Readers are rebuilt from the IMMUTABLE blobs,
/// so the snapshot is always consistent (never a half-written index), per the
/// immutable-segment / atomic-swap discipline.
fn partial_library(entries: &[(PathBuf, IndexBlob)]) -> Library {
    let mut roots = Vec::with_capacity(entries.len());
    let mut counts = Vec::with_capacity(entries.len());
    let mut source_uids = Vec::with_capacity(entries.len());
    let mut members: Vec<Box<dyn soul_audio_catalog::CatalogInvalidate + Send>> =
        Vec::with_capacity(entries.len());
    for (root, blob) in entries {
        let reader = reader_for(blob.clone());
        roots.push(root.clone());
        counts.push(soul_audio_catalog::Catalog::track_count(&reader) as usize);
        source_uids.push(soul_audio_catalog::Catalog::source_uid(&reader));
        members.push(Box::new(reader));
    }
    Library {
        roots,
        counts,
        source_uids,
        catalog: Mutex::new(Repository::from_catalog(MultiCatalog::new(members))),
    }
}

/// A stable fingerprint of the loudness stamped across a bake's tracks: each track's audio
/// key folded with its metrics (bit-exact). Equal fingerprint means the same loudness was
/// applied, so a warm rescan can prove the baked loudness is unchanged before reusing the
/// prior bytes. Deterministic within a run (where it is compared); never persisted.
/// A cancel flag that is never set, for the non-cancellable [`scan_many_incremental`]
/// wrapper (tests + one-shot callers). The real cancellable path threads the store's flag.
static NEVER_CANCEL: AtomicBool = AtomicBool::new(false);

fn loudness_fingerprint(tracks: impl Iterator<Item = (u64, Option<LoudnessRec>)>) -> u64 {
    #[inline]
    fn mix(h: u64, v: u64) -> u64 {
        (h ^ v).wrapping_mul(0x0000_0100_0000_01b3) // FNV-1a prime
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a offset basis
    for (audio_key, loudness) in tracks {
        h = mix(h, audio_key);
        match loudness {
            Some(m) => {
                h = mix(h, 0xA5A5_A5A5);
                h = mix(h, u64::from(m.integrated_lufs.to_bits()));
                h = mix(h, u64::from(m.lra.to_bits()));
                h = mix(h, u64::from(m.true_peak_dbtp.to_bits()));
                h = mix(h, u64::from(m.plr.to_bits()));
                h = mix(h, u64::from(m.dr.to_bits()));
            }
            None => h = mix(h, 0),
        }
    }
    h
}

/// The scan-reuse fingerprint for one root: the stamped loudness folded with the
/// walk's side-file hash and [`soul_audio_import::BAKE_OUTPUT_VERSION`] (so a
/// `.soulidx` format or metadata-normalization change invalidates reuse). The
/// audio diff alone misses a side-file-only change (a new booklet scan, a
/// retouched cover, an edited cue), which still moves the bake, so reuse requires
/// both this fingerprint and an empty diff to agree. BOTH the streaming and the
/// reusing scan paths MUST compute this identically, or a full rescan and a later
/// scoped rescan disagree on the stored hash and the root re-bakes needlessly.
fn bake_fingerprint(
    tracks: impl Iterator<Item = (u64, Option<LoudnessRec>)>,
    side_hash: u64,
) -> u64 {
    (loudness_fingerprint(tracks) ^ side_hash ^ soul_audio_import::BAKE_OUTPUT_VERSION)
        .wrapping_mul(0x0000_0100_0000_01b3)
}

/// The `.soulidx` format version of `blob`, or `None` if unreadable. Lets consumers
/// check a baked blob's version without constructing a reader themselves.
#[must_use]
pub fn index_format_version(blob: &IndexBlob) -> Option<u16> {
    reader_for(blob.clone()).format_version()
}

/// Whether `blob` is the current `.soulidx` format version.
#[must_use]
pub fn index_is_current(blob: &IndexBlob) -> bool {
    reader_for(blob.clone()).is_current()
}

/// The result of [`Library::locate`]: which source a track belongs to and its
/// path relative to that source's root, e.g. for a remote source, whose
/// "root" isn't a real local directory, the relative path (not an absolute
/// local one) is what a caller needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// Index into [`Library::source_counts`]'s order, the compound id's
    /// source bits.
    pub source: usize,
    /// The file's path relative to that source's root, native components.
    pub rel: PathBuf,
}

/// Resolve a buffer-writing catalog accessor (`folder_path`/`file_name`) into
/// an owned `String`, growing the scratch buffer on
/// [`CatalogError::Truncated`]. `None` on any other read error or invalid
/// UTF-8.
fn read_string(mut f: impl FnMut(&mut [u8]) -> Result<usize, CatalogError>) -> Option<String> {
    // Stack scratch for the common case (a path/name under 256 bytes): the accessors are
    // pure re-callable reads, so only a pathologically long value spills to the heap loop
    // below. Saves a 256-byte heap alloc per call - twice per track on the locate/path_of
    // hot path (playback, art, resolve_locators over the whole catalog).
    let mut stack = [0u8; 256];
    match f(&mut stack) {
        Ok(n) => return core::str::from_utf8(&stack[..n]).ok().map(String::from),
        Err(CatalogError::Truncated) => {}
        Err(_) => return None,
    }
    let mut buf = vec![0u8; 512];
    loop {
        match f(&mut buf) {
            Ok(n) => return core::str::from_utf8(&buf[..n]).ok().map(String::from),
            Err(CatalogError::Truncated) => {
                let next = (buf.len() * 2).min(64 * 1024);
                if next == buf.len() {
                    return None;
                }
                buf.resize(next, 0);
            }
            Err(_) => return None,
        }
    }
}

/// The result of an [incremental scan](Library::scan_many_incremental): the
/// baked library plus the warm cache and deletions, carried back so the host
/// can persist the cache and warn about removals.
pub struct IncrementalBuild {
    /// The baked, aggregated library (like a full [`scan_many`](Library::scan_many), except a
    /// single-file cue image is segmented into virtual tracks here but kept whole-file by `scan_many`).
    pub library: Library,
    /// The updated [`ScanCache`] per root, **parallel to the `roots`** passed in,
    /// persist it (keyed by root path) to make the next startup a warm diff.
    pub caches: Vec<ScanCache>,
    /// Deletions detected since the prior cache, as `(root, removed file paths)`,
    /// only for roots that had any. These are genuine per-file removals (the host
    /// only scans *available* roots, so an offline drive never lands here).
    pub removed: Vec<(PathBuf, Vec<PathBuf>)>,
    /// Audio files the scan walked past without importing, as `(root, groups)`
    /// for each root that skipped any, counts per extension, with the reason.
    ///
    /// Carried out of the scan rather than dropped because a silent skip is
    /// indistinguishable from a broken scan: a user whose `.aac` rips never
    /// appear has no way to learn that this build's decoder is gated off. Shaped
    /// like [`removed`](Self::removed), per affected root, empty otherwise, so
    /// the host can surface it the same way it surfaces deletions.
    pub skipped: Vec<(PathBuf, Vec<SkippedGroup>)>,
    /// The baked `.soulidx` bytes per root, **parallel to the `roots`** passed in.
    /// Each root bakes independently, so these can be cached and later fed back to
    /// [`Library::from_source_bytes`] to rebuild an unaffected root without
    /// re-scanning it, the basis for a scoped rescan. Each is a shared
    /// [`IndexBlob`], so carrying it back and caching it costs no blob copy.
    pub bytes: Vec<IndexBlob>,
    /// The full per-root scan result, **parallel to the `roots`** passed in: the
    /// identity-bearing [`RootScan`] the host persists from. The `library`,
    /// `caches`, `bytes`, `removed` and `skipped` fields above are derived from
    /// these and kept so the host's existing destructure keeps compiling.
    pub roots: Vec<RootScan>,
}

/// One watched root's complete incremental-scan result: its baked bytes, the warm
/// [`ScanCache`] (whose identity the host persists durably **before** publishing
/// the bake), and everything the scan reconciled against the prior cache (moves,
/// new ghosts, relinks, the move-journal mark to truncate, and the cover
/// candidates to load). The `source_uid` is the root's random library id (`0`
/// only for an ephemeral scan). One per root returned by
/// [`scan_many_incremental`](Library::scan_many_incremental).
#[derive(Debug)]
pub struct RootScan {
    /// The watched folder this result is for.
    pub root: PathBuf,
    /// The root's random library id (`Catalog::source_uid`); `0` only when ephemeral.
    pub source_uid: u64,
    /// The updated warm cache: its identity is persisted durably before the bake
    /// is published; the metadata half makes the next scan a warm diff.
    pub cache: ScanCache,
    /// The baked `.soulidx` bytes for this root (shared [`IndexBlob`]) - freshly baked,
    /// OR the prior bytes reused verbatim when nothing in this root changed (see
    /// [`scan_many_incremental_reusing`](Library::scan_many_incremental_reusing)).
    pub bytes: IndexBlob,
    /// Combined fingerprint of the two bake inputs the audio diff does NOT prove unchanged:
    /// the stamped loudness (audio-key -> metrics) and the walk's side files (covers / scans
    /// / cue sheets). Carried so the next warm rescan can tell both are unchanged and reuse
    /// `bytes`. (The field name is historical; it covers loudness AND sides.)
    pub loudness_hash: u64,
    /// Files present in the prior cache but gone from disk, sorted.
    pub removed: Vec<PathBuf>,
    /// Vanished tracks matched to a new path (uid kept), sorted by new path.
    pub moves: Vec<Move>,
    /// Uids of the tracks this scan turned into ghosts (newly missing files).
    pub ghosts: Vec<u32>,
    /// Older ghosts matched to a path again: `(uid, new path)`, sorted.
    pub relinked: Vec<(u32, PathBuf)>,
    /// Move-journal entries that could not be applied (never fatal).
    pub journal_ignored: Vec<(PathBuf, PathBuf)>,
    /// The journal lines this scan read; pass to [`journal::truncate`] only
    /// **after** persisting `cache.identity()`.
    pub journal_mark: journal::Mark,
    /// Audio files the scan walked past without importing, grouped by extension.
    pub skipped: Vec<SkippedGroup>,
    /// Each album's cover candidates, best first, aligned to the baked albums.
    pub covers: Vec<Vec<CoverChoice>>,
}

/// The sanctioned library aggregate: roots + per-source track counts + the
/// cached read surface behind a `Mutex` (`MultiCatalog` is `Send` but not
/// `Sync`, so callers share `Arc<Library>` and serialize reads here).
pub struct Library {
    roots: Vec<PathBuf>,
    counts: Vec<usize>,
    /// Per-source random identity (`0` = ephemeral), captured at build time so
    /// [`resolve_playlist`](Self::resolve_playlist) can tell "source not
    /// loaded" (falls through to the fallbacks) from "source loaded but this
    /// uid is a ghost" (reports [`RefHit::Missing`], never healed) without
    /// re-deriving it from the catalog on every resolve.
    source_uids: Vec<u64>,
    catalog: Mutex<Repository<MultiCatalog>>,
}

// The desktop shares `Arc<Library>` across threads; guard that a future
// non-Send/Sync catalog member can't silently break adoption.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Library>();
};

impl Library {
    /// Build from already-baked per-source blobs (no scan). Mirrors the app's
    /// `from_source_bytes` but routes every reader through `CachedSource`.
    #[must_use]
    pub fn from_source_bytes(roots: &[PathBuf], bytes: Vec<IndexBlob>) -> Library {
        debug_assert_eq!(roots.len(), bytes.len(), "one baked index per root");
        let mut counts = Vec::with_capacity(bytes.len());
        let mut source_uids = Vec::with_capacity(bytes.len());
        let mut members: Vec<Box<dyn soul_audio_catalog::CatalogInvalidate + Send>> =
            Vec::with_capacity(bytes.len());
        for blob in bytes {
            let reader = reader_for(blob);
            counts.push(soul_audio_catalog::Catalog::track_count(&reader) as usize);
            source_uids.push(soul_audio_catalog::Catalog::source_uid(&reader));
            members.push(Box::new(reader));
        }
        Library {
            roots: roots.to_vec(),
            counts,
            source_uids,
            catalog: Mutex::new(Repository::from_catalog(MultiCatalog::new(members))),
        }
    }

    /// Scan + bake a single watched folder, read back through the shared
    /// index, the `N = 1` case of [`scan_many`](Self::scan_many).
    pub fn scan(root: &Path) -> anyhow::Result<Library> {
        Self::scan_many(&[root.to_owned()])
    }

    /// Scan + bake each watched folder (folder-isolation, tag reading, every
    /// supported format, all the importer's, shared with the DAP) via
    /// [`soul_audio_import::bake`], reading each back through the sanctioned
    /// `CachedSource` reader and aggregating them into one
    /// `Repository<MultiCatalog>`. Robustness (unreadable tags degrade,
    /// unreadable subdirs skip, symlink cycles terminate, only an unreadable
    /// root errors) is the importer's. Errors if any root fails to scan.
    pub fn scan_many(roots: &[PathBuf]) -> anyhow::Result<Library> {
        let mut counts = Vec::with_capacity(roots.len());
        let mut source_uids = Vec::with_capacity(roots.len());
        let mut members: Vec<Box<dyn soul_audio_catalog::CatalogInvalidate + Send>> =
            Vec::with_capacity(roots.len());
        for root in roots {
            let bytes: IndexBlob = soul_audio_import::bake(root)?.into();
            let reader = reader_for(bytes);
            counts.push(soul_audio_catalog::Catalog::track_count(&reader) as usize);
            source_uids.push(soul_audio_catalog::Catalog::source_uid(&reader));
            members.push(Box::new(reader));
        }
        Ok(Library {
            roots: roots.to_vec(),
            counts,
            source_uids,
            catalog: Mutex::new(Repository::from_catalog(MultiCatalog::new(members))),
        })
    }

    /// Scan + bake each watched folder **incrementally**: unchanged files are
    /// reused from `priors[i]` (the cache returned by a previous build for
    /// `roots[i]`), only new/changed files are re-read, and extraction fans out the
    /// I/O across up to `max_threads` workers while honouring a **live** `target`
    /// (shared across all roots), the host moves `target` as CPU load changes, so a
    /// scan already in flight throttles when the machine is busy and opens back up
    /// when it frees. Produces a library like [`scan_many`](Self::scan_many) for the same tree
    /// (it only changes *how much work* is done), except a single-file cue image is segmented
    /// into virtual tracks here but kept whole-file by `scan_many`, plus the updated
    /// per-root [`ScanCache`] (persist it for a warm next startup) and the
    /// deletions detected per root (for a removal warning). A missing or short
    /// `priors` entry (`priors.get(i)` is `None`) is treated as an empty cache (a
    /// cold scan of that root). Errors if any root fails to scan.
    ///
    /// `loudness` stamps any known per-track R128 loudness (keyed by the
    /// retag-stable content audio key) into the baked `.soulidx`; the metadata
    /// scan itself never computes loudness. A track with no content key
    /// (audio key `0`, an ephemeral build) is never stamped.
    ///
    /// `progress` is forwarded per root to the underlying scan, each root reports a
    /// monotonic `done/total` within its own scan phase, so with multiple roots
    /// the count restarts at each one (fine for the single-root common case; a
    /// coarse "root i of n" is a future refinement).
    pub fn scan_many_incremental(
        roots: &[PathBuf],
        priors: &[ScanCache],
        max_threads: usize,
        target: &AtomicUsize,
        progress: &mut dyn FnMut(ScanProgress),
        loudness: &HashMap<u64, LoudnessRec>,
    ) -> anyhow::Result<IncrementalBuild> {
        Self::scan_many_incremental_reusing(
            roots,
            priors,
            max_threads,
            target,
            &NEVER_CANCEL,
            progress,
            loudness,
            &[],
        )
    }

    /// Like [`scan_many_incremental`](Self::scan_many_incremental) but given each root's
    /// PRIOR baked `(bytes, loudness_hash)` (aligned with `roots`; `None` = no prior / cold).
    /// A root whose scan changed NOTHING - no file added/changed/removed, no identity
    /// move/ghost/relink, no journal line read - AND whose stamped loudness hashes the same
    /// as the prior bake reuses the prior bytes verbatim, skipping the O(n log n) index bake.
    /// This is the common watcher-noise rescan (a non-audio change inside a watched root):
    /// the walk still runs, but the rebuild/bake does not. Reuse is byte-exact - the inputs
    /// that determine the bake (the track records + the stamped loudness) are proven equal -
    /// so the published library is identical to a re-bake, just cheaper.
    #[allow(clippy::too_many_arguments)]
    pub fn scan_many_incremental_reusing(
        roots: &[PathBuf],
        priors: &[ScanCache],
        max_threads: usize,
        target: &AtomicUsize,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(ScanProgress),
        loudness: &HashMap<u64, LoudnessRec>,
        prior_bakes: &[Option<(IndexBlob, u64)>],
    ) -> anyhow::Result<IncrementalBuild> {
        let max_threads = max_threads.max(1);
        let mut counts = Vec::with_capacity(roots.len());
        let mut source_uids = Vec::with_capacity(roots.len());
        let mut members: Vec<Box<dyn soul_audio_catalog::CatalogInvalidate + Send>> =
            Vec::with_capacity(roots.len());
        let mut root_scans: Vec<RootScan> = Vec::with_capacity(roots.len());
        for (i, root) in roots.iter().enumerate() {
            let prior = priors.get(i).cloned().unwrap_or_default();
            let mut outcome = soul_audio_import::scan_incremental_throttled_with(
                root,
                &prior,
                max_threads,
                target,
                cancel,
                progress,
                soul_audio_import::cue_segmenter(),
            )?;
            // Stamp any known per-track loudness into the record so the baked `.soulidx`
            // carries it (for a rebake-persistent column); the metadata scan itself
            // never computes loudness (the deferred Tier-2 sweep does). Keyed by the
            // retag-stable AUDIO KEY (content-derived), so a measured loudness still lands on
            // a track whose file was moved/renamed or whose tags changed since. A track with
            // no content key (`audio_key == 0`, an ephemeral build) is never stamped.
            if !loudness.is_empty() {
                for t in &mut outcome.input.tracks {
                    if t.audio_key != 0
                        && let Some(m) = loudness.get(&t.audio_key)
                    {
                        t.loudness = Some(*m);
                    }
                }
            }
            let loudness_hash = bake_fingerprint(
                outcome
                    .input
                    .tracks
                    .iter()
                    .map(|t| (t.audio_key, t.loudness)),
                outcome.side_hash,
            );
            // Nothing in the root changed: no file touched, no identity reconciled, no
            // journal read -> the input is byte-identical to the prior bake's input.
            let unchanged = outcome.added.is_empty()
                && outcome.changed.is_empty()
                && outcome.removed.is_empty()
                && outcome.moves.is_empty()
                && outcome.ghosts.is_empty()
                && outcome.relinked.is_empty()
                && outcome.journal_mark.is_empty();
            // Reuse the prior bytes verbatim when the input AND the stamped loudness are both
            // proven unchanged; otherwise bake. A bake failure for a root is a scan error for
            // that root, surfaced like an unreadable root.
            let bytes: IndexBlob = match prior_bakes.get(i).and_then(Option::as_ref) {
                Some((prior_bytes, prior_hash)) if unchanged && *prior_hash == loudness_hash => {
                    prior_bytes.clone()
                }
                _ => soul_audio_import::bake_input(&outcome.input)
                    .map_err(|e| anyhow::anyhow!("bake failed for {}: {e:?}", root.display()))?
                    .into(),
            };
            // Keep the baked bytes so an unaffected root can be reused verbatim on a
            // scoped rescan; the reader and the carried-back copy SHARE one allocation
            // (cloning the `IndexBlob` is a refcount bump, not a copy of the index).
            let reader = reader_for(bytes.clone());
            // Per-member source_uid: `MultiCatalog::source_uid()` is 0 for k != 1, so
            // read it off the member before it is boxed into the aggregate.
            let source_uid = soul_audio_catalog::Catalog::source_uid(&reader);
            counts.push(soul_audio_catalog::Catalog::track_count(&reader) as usize);
            source_uids.push(source_uid);
            members.push(Box::new(reader));
            root_scans.push(RootScan {
                root: root.clone(),
                source_uid,
                cache: outcome.cache,
                bytes,
                loudness_hash,
                removed: outcome.removed,
                moves: outcome.moves,
                ghosts: outcome.ghosts,
                relinked: outcome.relinked,
                journal_ignored: outcome.journal_ignored,
                journal_mark: outcome.journal_mark,
                skipped: outcome.skipped,
                covers: outcome.covers,
            });
        }
        // The legacy `caches`/`bytes`/`removed`/`skipped` fields are derived from the
        // per-root scans so a destructure against them keeps working even though the
        // per-root `roots` field above carries the same information. `removed`/`skipped`
        // list only the roots that had any, keeping "did this scan remove/skip
        // anything?" an `is_empty()` rather than a search. (`bytes` clone is an `Arc`
        // refcount bump.)
        let caches = root_scans.iter().map(|r| r.cache.clone()).collect();
        let all_bytes = root_scans.iter().map(|r| r.bytes.clone()).collect();
        let removed = root_scans
            .iter()
            .filter(|r| !r.removed.is_empty())
            .map(|r| (r.root.clone(), r.removed.clone()))
            .collect();
        let skipped = root_scans
            .iter()
            .filter(|r| !r.skipped.is_empty())
            .map(|r| (r.root.clone(), r.skipped.clone()))
            .collect();
        Ok(IncrementalBuild {
            library: Library {
                roots: roots.to_vec(),
                counts,
                source_uids,
                catalog: Mutex::new(Repository::from_catalog(MultiCatalog::new(members))),
            },
            caches,
            removed,
            skipped,
            bytes: all_bytes,
            roots: root_scans,
        })
    }

    /// Like [`scan_many_incremental`](Self::scan_many_incremental), but
    /// STREAMING: it publishes a readable [`Library`] snapshot after each root
    /// finishes baking (via `on_partial`), so a UI can fill in folder-by-folder
    /// during a scan instead of waiting for the whole scan to complete, and it
    /// reports `progress` against ONE grand total across every root (counted up
    /// front) rather than a per-root count that restarts at each folder.
    ///
    /// The partials follow the immutable-segment / atomic-swap discipline: each is
    /// built from the already-baked, immutable per-root blobs, so a reader only ever
    /// sees a consistent point-in-time aggregate, never a half-written one. The
    /// returned [`IncrementalBuild`] is identical to the non-streaming scan's (the
    /// authoritative result the caller commits); `on_partial` is a view-only preview
    /// along the way. Within a single root this is still atomic at the folder
    /// boundary (the per-root identity reconciliation needs the folder's whole file
    /// set); finer, within-folder streaming is a separate cold-scan-only path.
    #[allow(clippy::too_many_arguments)]
    pub fn scan_many_incremental_streaming(
        roots: &[PathBuf],
        priors: &[ScanCache],
        max_threads: usize,
        target: &AtomicUsize,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(ScanProgress),
        loudness: &HashMap<u64, LoudnessRec>,
        on_partial: &mut dyn FnMut(Library),
    ) -> anyhow::Result<IncrementalBuild> {
        let max_threads = max_threads.max(1);
        // Grand total: the audio-file count across every root, up front, so the bar
        // is one combined figure that never restarts per folder (a cheap listing, no
        // tags). Per-root counts drive the running offset between folders.
        let per_root_total: Vec<usize> = roots
            .iter()
            .map(|r| soul_audio_import::audio_file_count(r))
            .collect();
        let grand_total: usize = per_root_total.iter().sum();
        let mut done_base = 0usize;

        let mut counts = Vec::with_capacity(roots.len());
        let mut source_uids = Vec::with_capacity(roots.len());
        let mut members: Vec<Box<dyn soul_audio_catalog::CatalogInvalidate + Send>> =
            Vec::with_capacity(roots.len());
        let mut root_scans: Vec<RootScan> = Vec::with_capacity(roots.len());
        for (i, root) in roots.iter().enumerate() {
            let prior = priors.get(i).cloned().unwrap_or_default();
            // Map this root's own `done`/`total` onto the ONE grand total, MONOTONICALLY:
            // the total is already known (the pre-count), so discovery (finding files)
            // holds the bar at the roots finished so far rather than counting up a second
            // denominator, and only extraction (analyzing each track) advances it. The bar
            // fills once, smoothly, to the grand total - not "count the folders, then reset
            // and count the files". Clamped so a warm root (fewer files re-read than it has)
            // never reports past the total.
            // Snapshot the folders finished so far, so a within-folder preview can publish
            // the aggregate (completed folders + this folder's current prefix).
            let done_entries: Vec<(PathBuf, IndexBlob)> = root_scans
                .iter()
                .map(|r| (r.root.clone(), r.bytes.clone()))
                .collect();
            let mut outcome = {
                let base = done_base;
                let mut global = |p: ScanProgress| {
                    let done = match p.phase {
                        ScanPhase::Discovering => base,
                        ScanPhase::Extracting => (base + p.done).min(grand_total),
                    };
                    progress(ScanProgress {
                        phase: p.phase,
                        done,
                        total: grand_total,
                    });
                };
                // Within-folder streaming: a COLD folder hands back a preview bake of the
                // tracks indexed so far; publish the aggregate (done folders + this prefix)
                // so a fresh import fills in album-by-album inside one folder. A warm folder
                // emits no previews (the import gates it), so this behaves like one-shot.
                let mut on_prefix = |bytes: Vec<u8>| {
                    let mut entries = done_entries.clone();
                    entries.push((root.clone(), bytes.into()));
                    on_partial(partial_library(&entries));
                };
                soul_audio_import::scan_incremental_throttled_streaming_with(
                    root,
                    &prior,
                    max_threads,
                    target,
                    cancel,
                    &mut global,
                    &mut on_prefix,
                    soul_audio_import::cue_segmenter(),
                )?
            };
            done_base += per_root_total[i];
            if !loudness.is_empty() {
                for t in &mut outcome.input.tracks {
                    if t.audio_key != 0
                        && let Some(m) = loudness.get(&t.audio_key)
                    {
                        t.loudness = Some(*m);
                    }
                }
            }
            let loudness_hash = bake_fingerprint(
                outcome
                    .input
                    .tracks
                    .iter()
                    .map(|t| (t.audio_key, t.loudness)),
                outcome.side_hash,
            );
            let bytes: IndexBlob = soul_audio_import::bake_input(&outcome.input)
                .map_err(|e| anyhow::anyhow!("bake failed for {}: {e:?}", root.display()))?
                .into();
            let reader = reader_for(bytes.clone());
            let source_uid = soul_audio_catalog::Catalog::source_uid(&reader);
            counts.push(soul_audio_catalog::Catalog::track_count(&reader) as usize);
            source_uids.push(source_uid);
            members.push(Box::new(reader));
            root_scans.push(RootScan {
                root: root.clone(),
                source_uid,
                cache: outcome.cache,
                bytes,
                loudness_hash,
                removed: outcome.removed,
                moves: outcome.moves,
                ghosts: outcome.ghosts,
                relinked: outcome.relinked,
                journal_ignored: outcome.journal_ignored,
                journal_mark: outcome.journal_mark,
                skipped: outcome.skipped,
                covers: outcome.covers,
            });
            // Folder-level publish: the growing aggregate including this just-finished
            // folder (its final, authoritative bytes - supersedes its last preview).
            let done_now: Vec<(PathBuf, IndexBlob)> = root_scans
                .iter()
                .map(|r| (r.root.clone(), r.bytes.clone()))
                .collect();
            on_partial(partial_library(&done_now));
        }
        let caches = root_scans.iter().map(|r| r.cache.clone()).collect();
        let all_bytes = root_scans.iter().map(|r| r.bytes.clone()).collect();
        let removed = root_scans
            .iter()
            .filter(|r| !r.removed.is_empty())
            .map(|r| (r.root.clone(), r.removed.clone()))
            .collect();
        let skipped = root_scans
            .iter()
            .filter(|r| !r.skipped.is_empty())
            .map(|r| (r.root.clone(), r.skipped.clone()))
            .collect();
        Ok(IncrementalBuild {
            library: Library {
                roots: roots.to_vec(),
                counts,
                source_uids,
                catalog: Mutex::new(Repository::from_catalog(MultiCatalog::new(members))),
            },
            caches,
            removed,
            skipped,
            bytes: all_bytes,
            roots: root_scans,
        })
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
        self.roots
            .iter()
            .cloned()
            .zip(self.counts.iter().copied())
            .collect()
    }

    /// The configured source roots, one per aggregated source (index = compound-id source bits).
    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Per-source durable `source_uid`s, parallel to `roots`/`source_counts`. Keys durable
    /// identity across rescans (a source's uid is stable even as its tracks renumber).
    #[must_use]
    pub fn source_uids(&self) -> &[u64] {
        &self.source_uids
    }

    /// Read through the Repository under the lock. The closure receives the
    /// sanctioned `&Repository<MultiCatalog>` — use its slices or
    /// `repo.catalog()` for full-`Catalog`-trait projections.
    pub fn read<R>(&self, f: impl FnOnce(&Repository<MultiCatalog>) -> R) -> R {
        let repo = self.catalog.lock().unwrap_or_else(|e| e.into_inner());
        f(&repo)
    }

    /// The absolute file path for track `id`: `roots[source] / folder.path /
    /// file_name`. The compound id's source selects the physical root; the
    /// `/`-separated, root-relative `folder.path` is re-split into native
    /// components.
    #[must_use]
    pub fn path_of(&self, id: u32) -> Option<PathBuf> {
        let located = self.locate(id)?;
        let root = self.roots.get(located.source)?;
        Some(root.join(located.rel))
    }

    /// The source index + root-relative path for track `id`, without joining
    /// it to that source's physical root, the piece [`path_of`](Self::path_of)
    /// needs before it resolves to an absolute local path, and what a remote
    /// source (whose "root" isn't a real local directory) needs instead. The
    /// compound id's source bits select the source; the `/`-separated
    /// `folder.path` is re-split into native components and joined with the
    /// file name.
    #[must_use]
    pub fn locate(&self, id: u32) -> Option<Located> {
        self.read(|repo| self.locate_in(repo.catalog(), id))
    }

    /// [`locate`](Self::locate) against an already-locked catalog, so a batch
    /// (e.g. [`resolve_playlist`](Self::resolve_playlist)'s track stream) can
    /// resolve many ids under one lock instead of re-locking per id.
    fn locate_in(&self, cat: &MultiCatalog, id: u32) -> Option<Located> {
        let (source, _) = unpack(id);
        let source = source as usize;
        // Bounds-check the source even though nothing here indexes
        // `roots`, `path_of` relies on this to reject an out-of-range id
        // the same way it always has.
        if source >= self.roots.len() {
            return None;
        }
        let t = cat.track(id).ok()?;
        // The folder path + file name are buffer-writing accessors
        // (`folder_path`/`file_name`); resolve each into an owned String.
        let rel_str = read_string(|b| cat.folder_path(t.folder, b))?;
        let name = read_string(|b| cat.file_name(id, b))?;
        let mut rel = PathBuf::new();
        if !rel_str.is_empty() {
            for seg in rel_str.split('/') {
                rel.push(seg);
            }
        }
        rel.push(&name);
        Some(Located { source, rel })
    }

    /// The absolute path of `album`'s ROOT folder (the importer's album root). For a
    /// disc-subfolder album the tracks live in `CD1/`/`CD2/` subfolders, but every side-file
    /// `name` is stored relative to THIS folder, so scan / external-cover resolution must join
    /// a side name onto the album root, NOT onto a track's own (possibly-deeper) folder.
    /// `None` for an unknown album or an out-of-range source.
    #[must_use]
    pub fn album_root_path(&self, album: u32) -> Option<PathBuf> {
        self.read(|repo| {
            // The source lives in the album's representative-track compound id (albums are
            // per-source, so track 0 pins the right source root).
            let rep = repo.albums().track(album, 0).ok()?;
            let (source, _) = unpack(rep);
            let root = self.roots.get(source as usize)?;
            let cat = repo.catalog();
            let rec = cat.album(album).ok()?;
            let rel = read_string(|b| cat.folder_path(rec.folder, b))?;
            let mut path = root.clone();
            for seg in rel.split('/').filter(|s| !s.is_empty()) {
                path.push(seg);
            }
            Some(path)
        })
    }

    /// The album-root path for the album `track` belongs to (see
    /// [`album_root_path`](Self::album_root_path)). Lets cover resolution fall back to an
    /// album-root cover file for a track that sits in a disc subfolder. `None` for an id that
    /// doesn't resolve.
    #[must_use]
    pub fn track_album_root(&self, track: u32) -> Option<PathBuf> {
        let album = self.read(|repo| repo.catalog().track(track).ok().map(|t| t.album))?;
        self.album_root_path(album)
    }

    /// A durable [`TrackLocator`] for the current track `id`: the absolute
    /// path (forward-slash normalized), independent of the volatile compound
    /// id a rescan can renumber. Playlists store this instead of the id.
    /// Every source behind this `Library` is local, so this always yields
    /// `Local` (or `None` for an id that doesn't resolve); a remote source's
    /// own locator is built by its own layer.
    #[must_use]
    pub fn locator_of(&self, id: u32) -> Option<TrackLocator> {
        let path = self.path_of(id)?;
        Some(TrackLocator::Local {
            path: path.to_string_lossy().replace('\\', "/"),
        })
    }

    /// [`locator_of`](Self::locator_of) against an already-locked catalog, so a batch
    /// (e.g. [`resolve_locators`](Self::resolve_locators)) resolves every id under ONE
    /// lock instead of re-locking the repository per track. Mirrors
    /// [`locate_in`](Self::locate_in) vs [`locate`](Self::locate).
    fn locator_in(&self, cat: &MultiCatalog, id: u32) -> Option<TrackLocator> {
        let located = self.locate_in(cat, id)?;
        let root = self.roots.get(located.source)?;
        let path = root.join(located.rel);
        Some(TrackLocator::Local {
            path: path.to_string_lossy().replace('\\', "/"),
        })
    }

    /// Resolve durable locators back to **current** track ids, surviving a
    /// rescan that renumbered them. Exact-locator (`Local` path) match only;
    /// `None` for anything that doesn't match (a missing file, a moved file,
    /// or a `Remote` locator, which this local-only `Library` can never
    /// produce or match), matched by [`TrackLocator::key`] so separator/case
    /// differences don't matter. STREAMS the catalog through the no_std
    /// [`resolve_locator_ids`], holding only the INPUT locators' keys
    /// (O(locators) memory, not O(catalog)).
    #[must_use]
    pub fn resolve_locators(&self, locs: &[TrackLocator]) -> Vec<Option<u32>> {
        // ONE repository lock for the whole catalog stream, like `resolve_playlist`. The old
        // form called `locator_of` per track, and each re-locked the `Mutex<Repository>` via
        // `path_of`/`locate` - O(catalog) lock acquire/release for a single resolve. Holding
        // one lock also gives a consistent catalog for the whole match (no mid-stream swap).
        self.read(|repo| {
            let cat = repo.catalog();
            resolve_locator_ids(
                locs,
                (0..self.counts.len()).flat_map(move |source| {
                    (0..self.counts[source] as u32).filter_map(move |local| {
                        let id = pack(source as u32, local);
                        let loc = self.locator_in(cat, id)?;
                        Some((loc.key(), id))
                    })
                }),
            )
        })
    }

    /// Resolve a playlist's `entries` into the shared [`ResolvedPlaylist`]
    /// view-model (per-entry availability, the available play context + its
    /// index map, total duration) by resolving each entry's stable
    /// [`TrackRef`] first and only then STREAMING this library's catalog for
    /// the locator / audio-key / MBID fallbacks (.soulidx v9 order). Memory is
    /// O(playlist), not O(catalog): only the playlist's own keys are held, and
    /// the per-track [`CatalogTrack`]s flow straight through without being
    /// collected.
    ///
    /// The `by_ref` closure routes a ref through
    /// [`MultiCatalog::resolve_persistent`]: a live track is
    /// [`RefHit::Live`]; a uid that a **loaded** source knows only as a ghost
    /// (the file is missing) is [`RefHit::Missing`] (rendered distinctly,
    /// with NO fallback, so a deleted track never silently heals onto a
    /// same-audio copy); anything else (source not loaded, stale
    /// `source_uid`, unknown uid) is [`RefHit::Unknown`] and falls through to
    /// the fallbacks.
    #[must_use]
    pub fn resolve_playlist(&self, entries: &[PlaylistEntry]) -> ResolvedPlaylist {
        self.read(|repo| {
            let cat = repo.catalog();
            // The `source_uid`s this library has loaded: a ref to any other
            // source is Unknown (offline), never Missing.
            let loaded: HashSet<u64> = self
                .source_uids
                .iter()
                .copied()
                .filter(|&u| u != 0)
                .collect();
            // Built once, and only when a leftover ref actually needs the
            // distinction (a fully-live or fully-offline playlist never reads
            // the ghost table).
            let mut ghosts: Option<HashSet<TrackRef>> = None;
            let by_ref = |r: TrackRef| -> RefHit {
                if let Some(id) = cat.resolve_persistent(r) {
                    return RefHit::Live(id, duration_in(cat, id));
                }
                if !loaded.contains(&r.source_uid) {
                    return RefHit::Unknown;
                }
                let table = ghosts.get_or_insert_with(|| {
                    (0..cat.ghost_count())
                        .filter_map(|i| cat.ghost_ref(i))
                        .collect()
                });
                if table.contains(&r) {
                    RefHit::Missing
                } else {
                    RefHit::Unknown
                }
            };
            let tracks = (0..self.counts.len()).flat_map(move |source| {
                (0..self.counts[source] as u32)
                    .filter_map(move |local| self.catalog_track(cat, pack(source as u32, local)))
            });
            ResolvedPlaylist::resolve_with(entries, by_ref, tracks)
        })
    }

    /// One live track as the [`resolve_playlist`](Self::resolve_playlist)
    /// fallback stream sees it: its locator key, current id, tag duration,
    /// audio key and MBID. Built under the caller's catalog lock (takes
    /// `&cat`, never re-locks).
    fn catalog_track(&self, cat: &MultiCatalog, id: u32) -> Option<CatalogTrack<String>> {
        let located = self.locate_in(cat, id)?;
        let root = self.roots.get(located.source)?;
        let path = root.join(located.rel);
        let locator_key = TrackLocator::Local {
            path: path.to_string_lossy().replace('\\', "/"),
        }
        .key();
        let audio_key = cat.audio_key(id).map(|k| k.0).filter(|&k| k != 0);
        let mbid = cat.mbid(id).map(|m| {
            let mut buf = [0u8; 36];
            m.write_text(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        });
        Some(CatalogTrack {
            locator_key,
            id,
            duration_secs: duration_in(cat, id),
            audio_key,
            mbid,
        })
    }

    /// The tag-derived duration (seconds) for `id`, if known (`> 0`). Used to
    /// fill a gap when the decoder can't report a length, keeping the
    /// progress bar consistent with the track list.
    #[must_use]
    pub fn duration_of(&self, id: u32) -> Option<f64> {
        self.read(|repo| duration_in(repo.catalog(), id))
    }

    /// Whether track `id` has any lyrics: a paired `.lrc`/`.txt` side file, or
    /// an embedded lyric tag. Cheap: catalog-only, it reads neither the audio
    /// file nor the side file (the embedded case trusts the baked flag).
    #[must_use]
    pub fn has_lyrics(&self, id: u32) -> bool {
        self.read(|repo| {
            let cat = repo.catalog();
            cat.lyrics_for(id).is_some()
                || cat
                    .track(id)
                    .is_ok_and(|t| t.flags & soul_audio_catalog::FLAG_HAS_EMBEDDED_LYRICS != 0)
        })
    }

    /// The parsed lyrics for track `id`: the paired `.lrc`/`.txt` side file
    /// (read off disk, decoded, parsed) when present, else the track's embedded
    /// lyric text. `None` when neither exists. This is the one place the library
    /// reads a side file's bytes, so `std::fs` stays local to this method.
    #[must_use]
    pub fn lyrics_for(&self, id: u32) -> Option<soul_audio_lyrics::Lyrics> {
        // 1. Sidecar: the paired side file's `/`-separated name relative to the
        // album root, resolved under one locked read. `path_of` re-locks, so it
        // runs only after this closure releases the lock (the mutex is not reentrant).
        let rel = self.read(|repo| -> Option<String> {
            let side = repo.catalog().lyrics_for(id)?;
            let mut buf = [0u8; 1024];
            let n = repo.catalog().resolve_str(side.name, &mut buf).ok()?;
            core::str::from_utf8(&buf[..n]).ok().map(str::to_owned)
        });
        // The import pairs a lyrics side file to its track by SAME FOLDER + stem, so the
        // `.lrc` sits in the track's OWN directory. `rel` (from `SideFileRec.name`) is
        // relative to the ALBUM ROOT, which for a multi-disc album is a parent of the
        // track's disc subfolder; joining `rel` whole onto the track's dir would double the
        // disc subfolder (`Box/CD1/CD1/...`). Join only the side file's FILE NAME (the last
        // `/`-component of `rel`) onto the track's directory, where the paired file actually
        // lives. Correct for both flat and disc-subfolder layouts.
        if let Some(rel) = rel
            && let Some(track_path) = self.path_of(id)
            && let Some(track_dir) = track_path.parent()
        {
            let fname = rel.rsplit('/').next().unwrap_or(rel.as_str());
            let p = track_dir.join(fname);
            if let Ok(bytes) = std::fs::read(&p) {
                let text = soul_audio_lyrics::decode_bytes(&bytes);
                let is_txt = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("txt"));
                return Some(if is_txt {
                    soul_audio_lyrics::parse_plain(&text)
                } else {
                    soul_audio_lyrics::parse_lrc(&text)
                });
            }
        }
        // 2. Embedded fallback: the track's own lyric tag, read via the owned
        // tag reader. Opened only when the catalog flags embedded lyrics, so a
        // plain track never pays a tag read. Copies the open idiom
        // `soul-audio-media`'s `embedded_cover` uses (File -> FromStd -> read_owned).
        let has_embedded = self.read(|repo| {
            repo.catalog()
                .track(id)
                .is_ok_and(|t| t.flags & soul_audio_catalog::FLAG_HAS_EMBEDDED_LYRICS != 0)
        });
        if has_embedded
            && let Some(track_path) = self.path_of(id)
            && let Ok(file) = std::fs::File::open(&track_path)
        {
            let mut src = FromStd::new(file);
            if let Ok((tags, _facts)) = soul_audio_tags::read_owned(&mut src)
                && let Some(text) = tags.lyrics_text
            {
                return Some(soul_audio_lyrics::from_embedded_text(&text));
            }
        }
        None
    }

    /// Resolve `(source_uid, album_uid)` to the current compound [`AlbumId`],
    /// or `None`. Selects the member whose `source_uid` matches (from the
    /// library's own source list), then asks it to resolve `album_uid` to a
    /// local id ([`Catalog::album_id_for_uid`]) and packs the source index into
    /// the compound id via [`MultiCatalog::album_id_for_uid_in`] — the same
    /// source-high/local-low packing track ids use. Durable across a re-bake
    /// that renumbers album ids (the uid is stable; the AlbumId is not).
    ///
    /// `None` for a `source_uid`/`album_uid` of `0`, a source this library has
    /// not loaded, a uid no album in that source carries, or a `source_uid`
    /// shared by several loaded sources (a copied root is ambiguous, so it
    /// never resolves — mirroring [`resolve_playlist`](Self::resolve_playlist)'s
    /// track refs).
    #[must_use]
    pub fn album_id_for(&self, source_uid: u64, album_uid: u32) -> Option<u32> {
        if source_uid == 0 || album_uid == 0 {
            return None;
        }
        let mut owners = self
            .source_uids
            .iter()
            .enumerate()
            .filter(|&(_, &u)| u == source_uid);
        let (source, _) = owners.next()?;
        if owners.next().is_some() {
            return None; // ambiguous: several loaded sources share this source_uid
        }
        self.read(|repo| repo.catalog().album_id_for_uid_in(source as u32, album_uid))
    }
}

/// Track `id`'s tag-derived duration (seconds) when known (`> 0`), reading
/// `cat` directly so a caller already holding the catalog lock does not
/// re-lock. The shared body of [`Library::duration_of`] and the playlist
/// resolver.
fn duration_in(cat: &MultiCatalog, id: u32) -> Option<f64> {
    let t = cat.track(id).ok()?;
    (t.duration_ms > 0).then(|| f64::from(t.duration_ms) / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bake `n` synthetic tracks to .soulidx bytes via the real baker.
    fn blob(n: u32, seed: u64) -> IndexBlob {
        let input = soul_audio_index::build::synth::synth(n, seed, false);
        soul_audio_index::build::write_index(&input).unwrap().into()
    }

    #[test]
    fn index_format_version_and_is_current_read_a_baked_blob_without_a_reader() {
        let blob = blob(2, 7);
        assert!(index_format_version(&blob).is_some());
        assert!(index_is_current(&blob));
    }

    #[test]
    fn index_format_version_and_is_current_read_an_empty_index_blob() {
        let bytes: IndexBlob = soul_audio_import::empty_index().unwrap().into();
        assert!(index_format_version(&bytes).is_some());
        assert!(index_is_current(&bytes));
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

    #[test]
    fn roots_and_source_uids_are_parallel_to_source_counts() {
        let roots = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        let lib = Library::from_source_bytes(&roots, vec![blob(3, 1), blob(5, 2)]);
        assert_eq!(lib.roots(), roots.as_slice());
        assert_eq!(lib.source_uids().len(), 2);
        assert_eq!(lib.source_uids().len(), lib.source_counts().len());
    }

    #[test]
    fn locate_and_path_of_route_a_compound_id_to_its_source_root() {
        let roots = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        let lib = Library::from_source_bytes(&roots, vec![blob(3, 1), blob(5, 2)]);

        let located0 = lib.locate(0).expect("track 0 (source 0) locates");
        assert_eq!(located0.source, 0);
        assert_eq!(
            lib.path_of(0).unwrap(),
            PathBuf::from("/a").join(&located0.rel),
            "root joined with the relative path matches path_of"
        );

        let id1 = pack(1, 0);
        let located1 = lib.locate(id1).expect("track 0 of source 1 locates");
        assert_eq!(located1.source, 1);
        assert_eq!(
            lib.path_of(id1).unwrap(),
            PathBuf::from("/b").join(&located1.rel)
        );

        // Out-of-range source (only 2 roots): rejected the same way an
        // out-of-range local id is.
        assert_eq!(lib.locate(pack(2, 0)), None);
        assert_eq!(lib.path_of(pack(2, 0)), None);
    }

    #[test]
    fn locator_of_returns_a_local_locator_whose_id_round_trips_through_pack_unpack() {
        let roots = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        let lib = Library::from_source_bytes(&roots, vec![blob(3, 1), blob(5, 2)]);

        let id = pack(1, 0);
        let located = lib.locate(id).unwrap();
        // The compound id's source/local round-trips through unpack/pack:
        // `locate` reports the same source `pack` encoded, and re-packing
        // the unpacked local half reproduces the original id.
        let (source, local) = unpack(id);
        assert_eq!(source as usize, located.source);
        assert_eq!(pack(source, local), id);

        let loc = lib.locator_of(id).expect("id resolves to a locator");
        let key = located.rel.to_string_lossy().replace('\\', "/");
        match loc {
            TrackLocator::Local { path } => assert!(path.ends_with(&key)),
            TrackLocator::Remote { .. } => panic!("expected a local locator"),
        }

        assert_eq!(lib.locator_of(pack(2, 0)), None);
    }

    /// A unique scratch directory under the OS temp dir, cleared if a
    /// previous run left it behind.
    fn tmpdir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("soul_audio_library_{}_{name}", std::process::id()));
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

    #[test]
    fn scan_many_scans_and_bakes_real_roots_and_aggregates_their_counts() {
        let root_a = tmpdir("ws3_scan_many_a");
        std::fs::write(root_a.join("a1.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root_a.join("a2.wav"), wav(48_000, 48_000)).unwrap();
        let root_b = tmpdir("ws3_scan_many_b");
        std::fs::write(root_b.join("b1.wav"), wav(48_000, 48_000)).unwrap();

        let lib = Library::scan_many(&[root_a.clone(), root_b.clone()]).unwrap();

        assert_eq!(lib.len(), 3);
        assert_eq!(
            lib.source_counts(),
            vec![(root_a.clone(), 2), (root_b.clone(), 1)]
        );
        assert_eq!(lib.roots(), [root_a, root_b].as_slice());
    }

    #[test]
    fn scan_scans_a_single_root_the_same_as_scan_many_with_one_root() {
        let root = tmpdir("ws3_scan_single");
        std::fs::write(root.join("only.wav"), wav(48_000, 48_000)).unwrap();

        let lib = Library::scan(&root).unwrap();

        assert_eq!(lib.len(), 1);
        assert_eq!(lib.source_counts(), vec![(root, 1)]);
    }

    #[test]
    fn resolve_locators_survives_a_rescan_that_renumbers_ids() {
        let root = tmpdir("ws2_rescan_renumber");
        std::fs::write(root.join("b.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("c.wav"), wav(48_000, 48_000)).unwrap();
        let blob1: IndexBlob = soul_audio_import::bake(&root).unwrap().into();
        let lib1 = Library::from_source_bytes(std::slice::from_ref(&root), vec![blob1]);
        // Find b.wav's id WITHOUT views(): scan this crate's own path_of over
        // 0..len.
        let b_id = (0..lib1.len() as u32)
            .find(|&id| lib1.path_of(id).is_some_and(|p| p.ends_with("b.wav")))
            .unwrap();
        let loc = lib1.locator_of(b_id).unwrap();

        // Insert an alphabetically-earlier file in the SAME dir: b.wav's id
        // shifts. Re-bake the same dir: same paths, renumbered ids.
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        let blob2: IndexBlob = soul_audio_import::bake(&root).unwrap().into();
        let lib2 = Library::from_source_bytes(std::slice::from_ref(&root), vec![blob2]);

        let resolved =
            lib2.resolve_locators(std::slice::from_ref(&loc))[0].expect("resolves after rescan");
        assert!(lib2.path_of(resolved).is_some_and(|p| p.ends_with("b.wav")));
        assert_ne!(resolved, b_id); // id genuinely renumbered
    }

    #[test]
    fn resolve_locators_returns_none_for_a_locator_with_no_matching_track() {
        let root = tmpdir("ws2_resolve_missing");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        let blob: IndexBlob = soul_audio_import::bake(&root).unwrap().into();
        let lib = Library::from_source_bytes(&[root], vec![blob]);
        let miss = TrackLocator::Local {
            path: "D:/nope/gone.flac".into(),
        };
        assert_eq!(lib.resolve_locators(&[miss]), vec![None]);
    }

    #[test]
    fn duration_of_reports_a_positive_tag_duration_and_none_out_of_range() {
        let root = tmpdir("ws2_duration_of");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        let blob: IndexBlob = soul_audio_import::bake(&root).unwrap().into();
        let lib = Library::from_source_bytes(&[root], vec![blob]);
        // a.wav is 48_000 frames at 48 kHz, roughly 1 s: some positive duration.
        assert!(lib.duration_of(0).is_some_and(|d| d > 0.0));
        assert_eq!(lib.duration_of(pack(1, 0)), None);
    }

    #[test]
    fn resolve_playlist_resolves_an_entry_by_locator_and_reports_total_duration() {
        let root = tmpdir("ws2_resolve_playlist");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("b.wav"), wav(48_000, 48_000)).unwrap();
        let blob: IndexBlob = soul_audio_import::bake(&root).unwrap().into();
        let lib = Library::from_source_bytes(&[root], vec![blob]);

        let a_id = (0..lib.len() as u32)
            .find(|&id| lib.path_of(id).is_some_and(|p| p.ends_with("a.wav")))
            .unwrap();
        let a_loc = lib.locator_of(a_id).unwrap();

        let entries = vec![
            soul_audio_playlist::PlaylistEntry {
                locator: a_loc,
                snapshot: soul_audio_playlist::TrackSnapshot {
                    title: "a".into(),
                    artist: String::new(),
                    album: String::new(),
                    duration_secs: 1,
                    track_no: None,
                    disc_no: None,
                },
                mbid: None,
                track_ref: None,
                audio_key: None,
            },
            soul_audio_playlist::PlaylistEntry {
                locator: TrackLocator::Local {
                    path: "D:/nope/gone.wav".into(),
                },
                snapshot: soul_audio_playlist::TrackSnapshot {
                    title: "gone".into(),
                    artist: String::new(),
                    album: String::new(),
                    duration_secs: 3,
                    track_no: None,
                    disc_no: None,
                },
                mbid: None,
                track_ref: None,
                audio_key: None,
            },
        ];

        let resolved = lib.resolve_playlist(&entries);
        assert_eq!(resolved.resolved, vec![Some(a_id), None]);
        assert_eq!(resolved.play_ids, vec![a_id]);
        // a's live duration (falling back to its 1s snapshot if unknown) +
        // the unresolved "gone" entry's 3s snapshot.
        let expected = lib.duration_of(a_id).unwrap_or(1.0) + 3.0;
        assert_eq!(resolved.total_secs, expected);
    }

    #[test]
    fn scan_many_incremental_cold_scan_bakes_a_real_root_with_an_empty_prior() {
        let root = tmpdir("ws3_incremental_cold");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("b.wav"), wav(48_000, 48_000)).unwrap();

        let target = AtomicUsize::new(1);
        let build = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[], // no priors at all => every root is treated as a cold scan
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();

        assert_eq!(build.library.len(), 2);
        assert_eq!(build.library.source_counts(), vec![(root.clone(), 2)]);
        assert_eq!(build.caches.len(), 1);
        assert_eq!(build.bytes.len(), 1);
        assert_eq!(build.roots.len(), 1);
        assert_eq!(build.roots[0].root, root);
        assert!(build.removed.is_empty());
        assert!(build.skipped.is_empty());
    }

    #[test]
    fn scan_many_incremental_warm_rescan_picks_up_additions_and_removals() {
        let root = tmpdir("ws3_incremental_warm");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        let target = AtomicUsize::new(1);

        // Cold scan: one file.
        let build0 = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(build0.library.len(), 1);

        // Warm rescan with the prior cache: add a second file, count grows,
        // nothing removed/skipped.
        std::fs::write(root.join("b.wav"), wav(48_000, 48_000)).unwrap();
        let build1 = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &build0.caches,
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(build1.library.len(), 2);
        assert!(build1.removed.is_empty());
        assert!(build1.skipped.is_empty());

        // Warm rescan again with THIS build's prior cache: remove a.wav, the
        // deletion is detected and reported both on the per-root `RootScan`
        // and the flattened `removed` field.
        std::fs::remove_file(root.join("a.wav")).unwrap();
        let build2 = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &build1.caches,
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(build2.library.len(), 1);
        assert_eq!(build2.roots[0].removed, vec![root.join("a.wav")]);
        assert_eq!(
            build2.removed,
            vec![(root.clone(), vec![root.join("a.wav")])]
        );
    }

    /// `scan_many_incremental` now wires `soul_audio_import::cue_segmenter()`
    /// (not `Segmenter::NONE`): a single-file cue image reaching the library
    /// through the production incremental scan path splits into virtual
    /// tracks, and the library's `Catalog` (`MultiCatalog`, forwarding to the
    /// per-source reader) reports each one as segmented. One 3-second WAV
    /// (`Album.wav`) plus a sidecar `Album.cue` naming 3 one-second AUDIO
    /// tracks; a single root so compound ids equal local ids (`pack(0, n) ==
    /// n`), letting `0..3` index the tracks directly.
    #[test]
    fn a_cue_image_scans_into_virtual_tracks() {
        let root = tmpdir("ws3_cue_image");
        std::fs::write(root.join("Album.wav"), wav(48_000, 3 * 48_000)).unwrap();
        std::fs::write(
            root.join("Album.cue"),
            b"FILE \"Album.wav\" WAVE\n\
              TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
              TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 00:01:00\n\
              TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 00:02:00\n",
        )
        .unwrap();

        let target = AtomicUsize::new(1);
        let build = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();

        assert_eq!(
            build.library.len(),
            3,
            "the single-file cue image splits into 3 virtual tracks, not 1 whole-file track"
        );

        build.library.read(|repo| {
            let cat = repo.catalog();
            for id in 0..3u32 {
                assert!(
                    cat.is_segmented(id),
                    "track {id} is a virtual track of the cue image"
                );
                let seg = cat
                    .segment(id)
                    .unwrap_or_else(|| panic!("track {id} reports is_segmented but no segment"));
                assert_eq!(seg.cue_track, (id + 1) as u8);
            }
            // Boundaries: 0 -> 48_000, 48_000 -> 96_000, 96_000 -> EOF (0).
            assert_eq!(
                (
                    cat.segment(0).unwrap().start_sample,
                    cat.segment(0).unwrap().end_sample
                ),
                (0, 48_000)
            );
            assert_eq!(
                (
                    cat.segment(1).unwrap().start_sample,
                    cat.segment(1).unwrap().end_sample
                ),
                (48_000, 96_000)
            );
            assert_eq!(
                (
                    cat.segment(2).unwrap().start_sample,
                    cat.segment(2).unwrap().end_sample
                ),
                (96_000, 0)
            );
        });
    }

    /// PROBE: a disc-titled cue image over an UNTAGGED WAV must bake an album
    /// named from the cue's disc TITLE/PERFORMER -- read back through the BAKED
    /// `MultiCatalog` (the full scan->bake->read path the app uses), not just
    /// the pre-bake `CatalogInput` the import-layer test checks.
    #[test]
    fn a_cue_disc_title_names_the_baked_album() {
        let root = tmpdir("ws3_cue_album_title");
        std::fs::write(root.join("Album.wav"), wav(48_000, 3 * 48_000)).unwrap();
        std::fs::write(
            root.join("Album.cue"),
            b"PERFORMER \"Test Artist\"\n\
              TITLE \"Cue Split Demo\"\n\
              FILE \"Album.wav\" WAVE\n\
              TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
              TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 00:01:00\n\
              TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 00:02:00\n",
        )
        .unwrap();

        let target = AtomicUsize::new(1);
        let build = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(build.library.len(), 3);

        build.library.read(|repo| {
            let cat = repo.catalog();
            for id in 0..3u32 {
                let t = cat.track(id).unwrap();
                let album = cat.album(t.album).unwrap();
                let mut buf = [0u8; 512];
                let n = cat.resolve_str(album.title, &mut buf).unwrap();
                assert_eq!(
                    std::str::from_utf8(&buf[..n]).unwrap(),
                    "Cue Split Demo",
                    "virtual track {id}'s baked album title must be the cue disc TITLE"
                );
                let mut abuf = [0u8; 512];
                let an = cat.artist_name(album.album_artist, &mut abuf).unwrap();
                assert_eq!(
                    std::str::from_utf8(&abuf[..an]).unwrap(),
                    "Test Artist",
                    "virtual track {id}'s baked album artist must be the cue disc PERFORMER"
                );
            }
        });
    }

    /// PROBE 2: same as above but the image lives in an album SUBFOLDER of the
    /// scan root (`root/Album/`), the exact layout the app's backend fixture
    /// uses. Isolates whether an album-root one level below the scan root loses
    /// the cue disc title in the bake.
    #[test]
    fn a_cue_disc_title_names_the_baked_album_in_a_subfolder() {
        let root = tmpdir("ws3_cue_album_title_sub");
        let album = root.join("Album");
        std::fs::create_dir(&album).unwrap();
        std::fs::write(album.join("Album.wav"), wav(48_000, 3 * 48_000)).unwrap();
        std::fs::write(
            album.join("Album.cue"),
            b"PERFORMER \"Test Artist\"\n\
              TITLE \"Cue Split Demo\"\n\
              FILE \"Album.wav\" WAVE\n\
              TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
              TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 00:01:00\n\
              TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 00:02:00\n",
        )
        .unwrap();

        let target = AtomicUsize::new(1);
        let build = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(build.library.len(), 3);

        build.library.read(|repo| {
            let cat = repo.catalog();
            let t = cat.track(0).unwrap();
            let album = cat.album(t.album).unwrap();
            let mut buf = [0u8; 512];
            let n = cat.resolve_str(album.title, &mut buf).unwrap();
            assert_eq!(
                std::str::from_utf8(&buf[..n]).unwrap(),
                "Cue Split Demo",
                "a cue image in an album subfolder must still get its disc TITLE"
            );
        });
    }

    #[test]
    fn scan_many_incremental_streaming_fills_folder_by_folder_with_one_grand_total() {
        let a = tmpdir("ws3_stream_a");
        std::fs::write(a.join("a1.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(a.join("a2.wav"), wav(48_000, 48_000)).unwrap();
        let b = tmpdir("ws3_stream_b");
        std::fs::write(b.join("b1.wav"), wav(48_000, 48_000)).unwrap();
        let roots = vec![a.clone(), b.clone()];
        let target = AtomicUsize::new(1);

        // Record each published partial's track count, and every (done, total) progress saw.
        let mut partial_lens: Vec<usize> = Vec::new();
        let mut progress_totals: Vec<usize> = Vec::new();
        let mut progress_dones: Vec<usize> = Vec::new();
        let build = Library::scan_many_incremental_streaming(
            &roots,
            &[], // cold
            1,
            &target,
            &AtomicBool::new(false),
            &mut |p| {
                progress_totals.push(p.total);
                progress_dones.push(p.done);
            },
            &HashMap::new(),
            &mut |lib| partial_lens.push(lib.len()),
        )
        .unwrap();

        // The final build is identical to the non-streaming scan.
        let target2 = AtomicUsize::new(1);
        let plain =
            Library::scan_many_incremental(&roots, &[], 1, &target2, &mut |_| {}, &HashMap::new())
                .unwrap();
        assert_eq!(build.library.len(), plain.library.len(), "3 tracks total");
        assert_eq!(build.library.source_counts(), plain.library.source_counts());

        // The library fills in as it scans, monotonically, up to 3. Folder A's tracks are
        // published (checkpoint at 2) before folder B's (final 3). With within-folder
        // previews the sequence may include intermediate counts (e.g. [1, 2, 3]); the
        // invariants are: never shrinks, folder A completes before B, ends at the full 3.
        assert!(
            partial_lens.windows(2).all(|w| w[0] <= w[1]),
            "library grows, never shrinks: {partial_lens:?}"
        );
        assert!(
            partial_lens.contains(&2),
            "folder A (2 tracks) is published before folder B: {partial_lens:?}"
        );
        assert_eq!(
            partial_lens.last(),
            Some(&3),
            "the final publish is the whole library: {partial_lens:?}"
        );

        // Every progress tick reports the SAME grand total (3 across both folders), not
        // a per-folder count that restarts at each one.
        assert!(!progress_totals.is_empty(), "progress fired");
        assert!(
            progress_totals.iter().all(|&t| t == 3),
            "one grand total across all folders: {progress_totals:?}"
        );
        // ...and `done` only ever advances (never resets between the discovery and
        // extraction phases), filling once to the grand total.
        assert!(
            progress_dones.windows(2).all(|w| w[0] <= w[1]),
            "progress is monotonic, no folders-then-files reset: {progress_dones:?}"
        );
        assert_eq!(
            progress_dones.last(),
            Some(&3),
            "the bar fills to the grand total: {progress_dones:?}"
        );
    }

    #[test]
    fn scan_many_incremental_streaming_fills_within_a_single_cold_folder() {
        let root = tmpdir("ws3_within_folder");
        // 16 tracks in ONE folder, so the cold scan emits several within-folder previews
        // (PREVIEW_STEPS ~ 8), not just a single publish at the end.
        for n in 0..16 {
            std::fs::write(root.join(format!("{n:02}.wav")), wav(48_000, 48_000)).unwrap();
        }
        let target = AtomicUsize::new(1);
        let mut partial_lens: Vec<usize> = Vec::new();
        let build = Library::scan_many_incremental_streaming(
            std::slice::from_ref(&root),
            &[], // cold
            1,
            &target,
            &AtomicBool::new(false),
            &mut |_| {},
            &HashMap::new(),
            &mut |lib| partial_lens.push(lib.len()),
        )
        .unwrap();

        assert_eq!(build.library.len(), 16, "all 16 tracks in the final build");
        // A SINGLE folder is published more than once as it fills, with intermediate
        // counts BELOW the full 16 (within-folder previews), growing monotonically to 16.
        assert!(
            partial_lens.len() > 1,
            "a single folder publishes more than once as it fills: {partial_lens:?}"
        );
        assert!(
            partial_lens.iter().any(|&n| n > 0 && n < 16),
            "within-folder previews appear below the full count: {partial_lens:?}"
        );
        assert!(
            partial_lens.windows(2).all(|w| w[0] <= w[1]),
            "previews grow monotonically, never shrink: {partial_lens:?}"
        );
        assert_eq!(
            partial_lens.last(),
            Some(&16),
            "the last publish is the whole folder: {partial_lens:?}"
        );
    }

    /// BENCHMARK: the overhead a STREAMING scan adds over a plain one - the periodic
    /// within-folder preview bakes. Two identical folders so each scan reads cold files.
    /// `SOUL_BENCH_N` sets the track count (default 1000). Prints both times + the overhead.
    #[test]
    #[ignore = "benchmark: streaming scan overhead vs non-streaming; run with --ignored --nocapture"]
    fn bench_streaming_scan_overhead() {
        let n: usize = std::env::var("SOUL_BENCH_N")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1000);
        let threads = 8;
        let make = |tag: &str| {
            let dir = tmpdir(tag);
            for i in 0..n {
                // Small headers: the scan reads metadata, not audio, so this times the
                // walk + extract + BAKE path (what streaming adds to), not decoding.
                std::fs::write(dir.join(format!("{i:06}.wav")), wav(48_000, 4_800)).unwrap();
            }
            dir
        };
        let dir_plain = make("bench_stream_plain");
        let dir_stream = make("bench_stream_streaming");

        let t = std::time::Instant::now();
        let target = AtomicUsize::new(threads);
        let plain = Library::scan_many_incremental(
            std::slice::from_ref(&dir_plain),
            &[],
            threads,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let plain_ms = t.elapsed().as_millis();

        let mut previews = 0usize;
        let t = std::time::Instant::now();
        let target2 = AtomicUsize::new(threads);
        let streamed = Library::scan_many_incremental_streaming(
            std::slice::from_ref(&dir_stream),
            &[],
            threads,
            &target2,
            &AtomicBool::new(false),
            &mut |_| {},
            &HashMap::new(),
            &mut |_| previews += 1,
        )
        .unwrap();
        let stream_ms = t.elapsed().as_millis();

        assert_eq!(plain.library.len(), n, "all tracks scanned (plain)");
        assert_eq!(streamed.library.len(), n, "streaming scans the same set");
        let overhead = if plain_ms > 0 {
            (stream_ms as f64 - plain_ms as f64) / plain_ms as f64 * 100.0
        } else {
            0.0
        };
        println!(
            "\nstreaming scan overhead (n={n} tracks, {threads} threads):\n  \
             non-streaming: {plain_ms} ms\n  \
             streaming:     {stream_ms} ms  ({previews} within-folder previews)\n  \
             overhead:      {overhead:+.1}%  ({:+} ms)\n",
            stream_ms as i128 - plain_ms as i128
        );
        let _ = std::fs::remove_dir_all(&dir_plain);
        let _ = std::fs::remove_dir_all(&dir_stream);
    }

    /// BENCHMARK: the streaming overhead on a REAL library (`SOUL_REAL_LIBRARY`, default
    /// `E:/audio-library`) - real tag extraction, not synthetic. Warms the OS file cache
    /// first so both timed scans read warm: the delta is then the preview-bake cost alone,
    /// not disk I/O. This is the number that decides whether deeper preview-bake work pays
    /// off: if real extraction dominates, the proportional streaming cost is small.
    #[test]
    #[ignore = "benchmark: streaming overhead on the real library; run with --ignored --nocapture"]
    fn bench_streaming_scan_overhead_real() {
        let root = PathBuf::from(
            std::env::var("SOUL_REAL_LIBRARY").unwrap_or_else(|_| "E:/audio-library".into()),
        );
        if !root.exists() {
            eprintln!("skip: {root:?} not present (set SOUL_REAL_LIBRARY)");
            return;
        }
        let threads = 8;
        let roots = std::slice::from_ref(&root);
        let empty = HashMap::new();
        // Warm the OS file cache so the two timed passes both read warm.
        let _ = Library::scan_many_incremental(
            roots,
            &[],
            threads,
            &AtomicUsize::new(threads),
            &mut |_| {},
            &empty,
        );

        let t = std::time::Instant::now();
        let plain = Library::scan_many_incremental(
            roots,
            &[],
            threads,
            &AtomicUsize::new(threads),
            &mut |_| {},
            &empty,
        )
        .unwrap();
        let plain_ms = t.elapsed().as_millis();

        let mut partials = 0usize;
        let t = std::time::Instant::now();
        let streamed = Library::scan_many_incremental_streaming(
            roots,
            &[],
            threads,
            &AtomicUsize::new(threads),
            &AtomicBool::new(false),
            &mut |_| {},
            &empty,
            &mut |_| partials += 1,
        )
        .unwrap();
        let stream_ms = t.elapsed().as_millis();

        let n = plain.library.len();
        assert_eq!(n, streamed.library.len(), "both scans see the same tracks");
        let overhead = if plain_ms > 0 {
            (stream_ms as f64 - plain_ms as f64) / plain_ms as f64 * 100.0
        } else {
            0.0
        };
        println!(
            "\nREAL streaming overhead ({n} tracks, {threads} threads, warm I/O):\n  \
             non-streaming: {plain_ms} ms\n  \
             streaming:     {stream_ms} ms  ({partials} partials)\n  \
             overhead:      {overhead:+.1}%  ({:+} ms)\n",
            stream_ms as i128 - plain_ms as i128
        );
    }

    #[test]
    fn scan_many_incremental_stamps_loudness_keyed_by_audio_key() {
        let root = tmpdir("ws3_incremental_loudness");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        let target = AtomicUsize::new(1);

        // First scan (no loudness known yet) to discover the track's real,
        // content-derived audio key.
        let build0 = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let audio_key = build0
            .library
            .read(|repo| repo.catalog().audio_key(0))
            .expect("a real file bakes a non-zero audio key")
            .0;
        assert_ne!(audio_key, 0);
        assert_eq!(build0.library.read(|repo| repo.catalog().loudness(0)), None);

        // Rescan with the prior cache (a warm, unchanged diff) but a loudness
        // map keyed by that audio key: the stamp must still land, proving the
        // scan rebuilds `CatalogInput` (and this method re-stamps it) even
        // when no file content changed.
        let rec = LoudnessRec {
            integrated_lufs: -14.0,
            lra: 5.0,
            true_peak_dbtp: -1.0,
            plr: 13.0,
            dr: 10.0,
        };
        let loudness = HashMap::from([(audio_key, rec)]);
        let build1 = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &build0.caches,
            1,
            &target,
            &mut |_| {},
            &loudness,
        )
        .unwrap();
        assert_eq!(
            build1.library.read(|repo| repo.catalog().loudness(0)),
            Some(rec)
        );
    }

    #[test]
    fn lyrics_for_reads_a_paired_sidecar_lrc_and_has_lyrics_tracks_it() {
        // The scan root itself is never an album root (a side file directly
        // under it is unattributed), so the track + its sidecar live in a real
        // album subfolder. The `.lrc` pairs to the track by file stem.
        let root = tmpdir("ws6_lyrics_sidecar");
        let album = root.join("Album");
        std::fs::create_dir_all(&album).unwrap();
        std::fs::write(album.join("01 Song.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(album.join("01 Song.lrc"), b"[00:01.00]Hi").unwrap();
        // A second track in the same album with NO paired lyrics.
        std::fs::write(album.join("02 Other.wav"), wav(48_000, 48_000)).unwrap();

        let lib = Library::scan(&root).unwrap();
        let song = (0..lib.len() as u32)
            .find(|&id| lib.path_of(id).is_some_and(|p| p.ends_with("01 Song.wav")))
            .expect("01 Song.wav is in the library");
        let other = (0..lib.len() as u32)
            .find(|&id| lib.path_of(id).is_some_and(|p| p.ends_with("02 Other.wav")))
            .expect("02 Other.wav is in the library");

        // The sidecar is tracked (catalog-only, no file read) and parses.
        assert!(lib.has_lyrics(song), "paired .lrc counts as lyrics");
        let lyrics = lib.lyrics_for(song).expect("the sidecar parses to lyrics");
        assert_eq!(lyrics.kind, soul_audio_lyrics::LyricsKind::LineSynced);
        assert_eq!(lyrics.lines[0].text, "Hi");
        assert_eq!(lyrics.lines[0].time_ms, Some(1000));

        // A track with neither a sidecar nor an embedded-lyrics flag has none.
        assert!(!lib.has_lyrics(other), "no sidecar, no embedded flag");
        assert!(lib.lyrics_for(other).is_none());
    }

    #[test]
    fn lyrics_for_reads_a_sidecar_in_a_disc_subfolder_of_the_album_root() {
        // A box set: the importer folds `CD1`/`CD2` into ONE album `Set`
        // (folder-pattern based, no tags needed), so a `.lrc` in `CD2` has a
        // catalog `name` RELATIVE TO THE ALBUM ROOT that carries the disc
        // subfolder (`CD2/01 Song.lrc`) - it contains a `/`. The join must use
        // only the file name against the TRACK'S own dir; the earlier
        // whole-`name` join doubled the disc folder (`Set/CD2/CD2/...`) and
        // silently found nothing. This is the case that exercises the fix.
        let root = tmpdir("ws6_lyrics_multidisc");
        let cd1 = root.join("Set").join("CD1");
        let cd2 = root.join("Set").join("CD2");
        std::fs::create_dir_all(&cd1).unwrap();
        std::fs::create_dir_all(&cd2).unwrap();
        // Distinct audio lengths so the two tracks keep distinct audio keys.
        std::fs::write(cd1.join("01 Song.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(cd2.join("01 Song.wav"), wav(48_000, 96_000)).unwrap();
        std::fs::write(cd2.join("01 Song.lrc"), b"[00:02.00]Disc two").unwrap();

        let lib = Library::scan(&root).unwrap();
        // Both discs hold `01 Song.wav`; pick each by its disc component.
        let find = |disc: &str| {
            let want = Path::new(disc).join("01 Song.wav");
            (0..lib.len() as u32)
                .find(|&id| lib.path_of(id).is_some_and(|p| p.ends_with(&want)))
                .unwrap_or_else(|| panic!("{disc}/01 Song.wav is in the library"))
        };
        let cd2_id = find("CD2");
        let cd1_id = find("CD1");

        // The CD2 sidecar loads despite the subfolder-bearing relative name.
        assert!(lib.has_lyrics(cd2_id), "CD2 sidecar counts as lyrics");
        let lyrics = lib
            .lyrics_for(cd2_id)
            .expect("the disc-subfolder sidecar parses to lyrics");
        assert_eq!(lyrics.kind, soul_audio_lyrics::LyricsKind::LineSynced);
        assert_eq!(lyrics.lines[0].text, "Disc two");
        assert_eq!(lyrics.lines[0].time_ms, Some(2000));

        // Pairing is per disc folder: CD1's track has no sidecar of its own.
        assert!(!lib.has_lyrics(cd1_id), "CD1 track has no paired sidecar");
        assert!(lib.lyrics_for(cd1_id).is_none());
    }

    #[test]
    fn lyrics_for_reads_a_plain_txt_sidecar_via_parse_plain() {
        // A stem-paired `.txt` is classified as (plain) lyrics by the importer,
        // and the `.txt` extension routes it through `parse_plain`, not LRC.
        let root = tmpdir("ws6_lyrics_txt");
        let album = root.join("Album");
        std::fs::create_dir_all(&album).unwrap();
        std::fs::write(album.join("01 Song.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(album.join("01 Song.txt"), b"plain words\nsecond line").unwrap();

        let lib = Library::scan(&root).unwrap();
        let song = (0..lib.len() as u32)
            .find(|&id| lib.path_of(id).is_some_and(|p| p.ends_with("01 Song.wav")))
            .expect("01 Song.wav is in the library");

        assert!(lib.has_lyrics(song), "paired .txt counts as lyrics");
        let lyrics = lib
            .lyrics_for(song)
            .expect("the .txt parses to plain lyrics");
        assert_eq!(lyrics.kind, soul_audio_lyrics::LyricsKind::Plain);
        assert_eq!(lyrics.lines[0].text, "plain words");
        assert!(
            lyrics.lines.iter().all(|l| l.time_ms.is_none()),
            "plain lyrics carry no timestamps"
        );
    }

    /// Minimal FLAC bytes: STREAMINFO + a VORBIS_COMMENT (last block) carrying
    /// the given `KEY=VALUE` comments - enough for the importer's tag read, no
    /// audio frames. Copied from `soul-audio-import`'s `tests/pipeline.rs`
    /// (`flac_with_comments`): no fixture builder for an embedded-lyrics FLAC is
    /// reachable cross-crate (every one is a private `#[cfg(test)]`/`tests/`
    /// helper), so the lightest viable embedded fixture is this local copy.
    fn flac_with_comments(comments: &[&str]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"fLaC");
        // STREAMINFO (type 0), 34-byte body, not last.
        v.push(0x00);
        v.extend_from_slice(&[0, 0, 34]);
        let mut si = [0u8; 34];
        let (sr, ch, bps, total): (u32, u32, u32, u64) = (44_100, 2, 16, 88_200);
        si[10] = (sr >> 12) as u8;
        si[11] = (sr >> 4) as u8;
        si[12] =
            (((sr & 0xF) as u8) << 4) | ((((ch - 1) & 0x7) as u8) << 1) | (((bps - 1) >> 4) as u8);
        si[13] = ((((bps - 1) & 0xF) as u8) << 4) | (((total >> 32) & 0xF) as u8);
        si[14] = (total >> 24) as u8;
        si[15] = (total >> 16) as u8;
        si[16] = (total >> 8) as u8;
        si[17] = total as u8;
        v.extend_from_slice(&si);
        // VORBIS_COMMENT (type 4), LAST block (0x80 | 4 = 0x84).
        let mut vc = Vec::new();
        vc.extend_from_slice(&6u32.to_le_bytes());
        vc.extend_from_slice(b"vendor");
        vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for c in comments {
            vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
            vc.extend_from_slice(c.as_bytes());
        }
        v.push(0x84);
        v.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(&vc);
        v
    }

    #[test]
    fn lyrics_for_falls_back_to_embedded_tag_when_no_sidecar() {
        // A FLAC carrying an embedded synced `LYRICS` tag and NO `.lrc` sidecar:
        // the sidecar branch finds nothing, so `lyrics_for` opens the file via
        // the owned tag reader (`read_owned`) and parses `tags.lyrics_text`.
        // This is the only coverage of the embedded path (and the reason the
        // crate depends on `soul-audio-tags`).
        let root = tmpdir("ws6_lyrics_embedded");
        let album = root.join("Album");
        std::fs::create_dir_all(&album).unwrap();
        std::fs::write(
            album.join("01 Song.flac"),
            flac_with_comments(&["ALBUM=Album", "TITLE=Song", "LYRICS=[00:03.00]Embedded hi"]),
        )
        .unwrap();

        let lib = Library::scan(&root).unwrap();
        let song = (0..lib.len() as u32)
            .find(|&id| lib.path_of(id).is_some_and(|p| p.ends_with("01 Song.flac")))
            .expect("01 Song.flac is in the library");

        // The embedded-lyrics flag is baked, so `has_lyrics` is true with no sidecar...
        assert!(lib.has_lyrics(song), "embedded LYRICS tag counts as lyrics");
        // ...and `lyrics_for` reads + parses the embedded text via `read_owned`.
        let lyrics = lib
            .lyrics_for(song)
            .expect("the embedded tag parses to lyrics");
        assert_eq!(lyrics.kind, soul_audio_lyrics::LyricsKind::LineSynced);
        assert_eq!(lyrics.lines[0].text, "Embedded hi");
        assert_eq!(lyrics.lines[0].time_ms, Some(3000));
    }
}
