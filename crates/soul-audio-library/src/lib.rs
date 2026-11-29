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
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_catalog::Catalog;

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
