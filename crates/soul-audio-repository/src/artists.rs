//! Artists entity slice.

use soul_audio_catalog::{ArtistId, Catalog, CatalogError};

/// Read API for the artist entity — a thin, 1:1 façade over [`Catalog`]'s
/// artist surface, borrow-scoped to the [`Repository`](crate::Repository)
/// that produced it.
pub struct Artists<'a, C: Catalog>(&'a C);

impl<'a, C: Catalog> Artists<'a, C> {
    #[inline]
    pub(crate) fn new(cat: &'a C) -> Self {
        Self(cat)
    }

    /// Number of artists.
    #[inline]
    pub fn count(&self) -> u32 {
        self.0.artist_count()
    }

    /// Resolve an artist's display name into `buf`; returns bytes written.
    #[inline]
    pub fn name(&self, id: ArtistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        self.0.artist_name(id, buf)
    }

    /// Resolve an artist's sort-name into `buf`; returns bytes written.
    #[inline]
    pub fn sort_name(&self, id: ArtistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        self.0.artist_sort_name(id, buf)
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
    fn name_and_sort_name_match_a_direct_index_reader_for_every_artist() {
        let input = synth(25, 4, true);
        let bytes = write_index(&input).unwrap();

        let repo = Repository::from_catalog(IndexReader::new(SliceSource::new(&bytes)));
        let direct = IndexReader::new(SliceSource::new(&bytes));

        let artists = repo.artists();
        assert_eq!(artists.count(), direct.artist_count());
        for id in 0..artists.count() {
            let mut a = [0u8; 256];
            let mut b = [0u8; 256];
            assert_eq!(artists.name(id, &mut a), direct.artist_name(id, &mut b));
            assert_eq!(a, b);

            let mut a = [0u8; 256];
            let mut b = [0u8; 256];
            assert_eq!(
                artists.sort_name(id, &mut a),
                direct.artist_sort_name(id, &mut b)
            );
            assert_eq!(a, b);
        }
    }
}
