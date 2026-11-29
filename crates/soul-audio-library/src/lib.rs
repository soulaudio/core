//! Sanctioned desktop/server library data-access (read side). Owns the one
//! `Repository<MultiCatalog>` the app reads through, built from per-source
//! `.soulidx` blobs via the sanctioned `CachedSource` reader. No raw
//! `IndexReader` is constructed outside this crate.
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use embedded_io_adapters::std::FromStd;
use soul_audio_catalog::{Catalog, CatalogError};
use soul_audio_multicatalog::{MultiCatalog, unpack};
use soul_audio_playlist::TrackLocator;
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
        self.roots
            .iter()
            .cloned()
            .zip(self.counts.iter().copied())
            .collect()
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
        self.read(|repo| {
            let cat = repo.catalog();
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
        })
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_multicatalog::pack;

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
}
