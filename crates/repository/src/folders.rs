//! Folders entity slice.

use soul_audio_catalog::{Catalog, CatalogError, FolderId, FolderRec};

/// Read API for the folder entity — a thin, 1:1 façade over [`Catalog`]'s
/// folder surface, borrow-scoped to the [`Repository`](crate::Repository)
/// that produced it.
pub struct Folders<'a, C: Catalog>(&'a C);

impl<'a, C: Catalog> Folders<'a, C> {
    #[inline]
    pub(crate) fn new(cat: &'a C) -> Self {
        Self(cat)
    }

    /// Number of folders.
    #[inline]
    pub fn count(&self) -> u32 {
        self.0.folder_count()
    }

    /// The folder record for `id`.
    #[inline]
    pub fn by_id(&self, id: FolderId) -> Result<FolderRec, CatalogError> {
        self.0.folder(id)
    }

    /// Resolve a folder's root-relative path (`/`-separated) into `buf`;
    /// returns bytes written. The expensive chain-walk: a prime cache
    /// beneficiary.
    #[inline]
    pub fn path(&self, id: FolderId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        self.0.folder_path(id, buf)
    }
}

#[cfg(test)]
mod tests {
    use soul_audio_catalog::Catalog as _;
    use soul_audio_core::SliceSource;
    use soul_audio_index::IndexReader;
    use soul_audio_index::build::synth::synth;
    use soul_audio_index::build::write_index;

    use crate::Repository;

    #[test]
    fn by_id_and_path_match_a_direct_index_reader_for_every_folder() {
        let input = synth(30, 5, true);
        let bytes = write_index(&input).unwrap();

        let repo = Repository::from_catalog(IndexReader::new(SliceSource::new(&bytes)));
        let direct = IndexReader::new(SliceSource::new(&bytes));

        let folders = repo.folders();
        assert_eq!(folders.count(), direct.folder_count());
        for id in 0..folders.count() {
            assert_eq!(folders.by_id(id), direct.folder(id));

            let mut a = [0u8; 1024];
            let mut b = [0u8; 1024];
            assert_eq!(folders.path(id, &mut a), direct.folder_path(id, &mut b));
            assert_eq!(a, b);
        }
    }
}
