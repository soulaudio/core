//! Sanctioned desktop/server library data-access (read side). Owns the one
//! `Repository<MultiCatalog>` the app reads through, built from per-source
//! `.soulidx` blobs via the sanctioned `CachedSource` reader. No raw
//! `IndexReader` is constructed outside this crate.
use std::collections::HashSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use embedded_io_adapters::std::FromStd;
use soul_audio_catalog::{Catalog, CatalogError};
use soul_audio_multicatalog::{MultiCatalog, pack, unpack};
use soul_audio_playlist::{
    CatalogTrack, PlaylistEntry, RefHit, ResolvedPlaylist, TrackLocator, TrackRef,
    resolve_locator_ids,
};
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
    let mut buf = vec![0u8; 256];
    loop {
        match f(&mut buf) {
            Ok(n) => return String::from_utf8(buf[..n].to_vec()).ok(),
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
        resolve_locator_ids(
            locs,
            (0..self.counts.len()).flat_map(move |source| {
                (0..self.counts[source] as u32).filter_map(move |local| {
                    let id = pack(source as u32, local);
                    let loc = self.locator_of(id)?;
                    Some((loc.key(), id))
                })
            }),
        )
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
}
