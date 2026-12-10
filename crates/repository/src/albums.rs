//! Albums entity slice.

use soul_audio_catalog::{
    AlbumId, AlbumRec, Catalog, CatalogError, DiscRec, Mbid, SideFileRec, TrackId, Uid,
};

/// Read API for the album entity — a thin, 1:1 façade over [`Catalog`]'s album
/// surface, borrow-scoped to the [`Repository`](crate::Repository) that
/// produced it.
pub struct Albums<'a, C: Catalog>(&'a C);

impl<'a, C: Catalog> Albums<'a, C> {
    #[inline]
    pub(crate) fn new(cat: &'a C) -> Self {
        Self(cat)
    }

    /// Number of albums.
    #[inline]
    pub fn count(&self) -> u32 {
        self.0.album_count()
    }

    /// The album record for `id`.
    #[inline]
    pub fn by_id(&self, id: AlbumId) -> Result<AlbumRec, CatalogError> {
        self.0.album(id)
    }

    /// Tracks of `album`, in disc/track order: the `i`-th track id.
    #[inline]
    pub fn track(&self, album: AlbumId, i: u32) -> Result<TrackId, CatalogError> {
        self.0.album_track(album, i)
    }

    /// Number of tracks in `album`.
    #[inline]
    pub fn track_count(&self, album: AlbumId) -> u32 {
        self.0.album_track_count(album)
    }

    /// The album's stable uid.
    #[inline]
    pub fn uid(&self, album: AlbumId) -> Option<Uid> {
        self.0.album_uid(album)
    }

    /// MusicBrainz release id.
    #[inline]
    pub fn mbid(&self, album: AlbumId) -> Option<Mbid> {
        self.0.album_mbid(album)
    }

    /// Disc `n` (1-based) of `album`.
    #[inline]
    pub fn disc(&self, album: AlbumId, n: u16) -> Result<DiscRec, CatalogError> {
        self.0.disc(album, n)
    }

    /// Number of side files attributed to `album`.
    #[inline]
    pub fn side_file_count(&self, album: AlbumId) -> u32 {
        self.0.side_file_count(album)
    }

    /// The `i`-th side file of `album`.
    #[inline]
    pub fn side_file(&self, album: AlbumId, i: u32) -> Result<SideFileRec, CatalogError> {
        self.0.side_file(album, i)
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
    fn by_id_matches_a_direct_index_reader_for_every_album() {
        let input = synth(20, 3, true);
        let bytes = write_index(&input).unwrap();

        let repo = Repository::from_catalog(IndexReader::new(SliceSource::new(&bytes)));
        let direct = IndexReader::new(SliceSource::new(&bytes));

        let albums = repo.albums();
        assert_eq!(albums.count(), direct.album_count());
        for id in 0..albums.count() {
            assert_eq!(albums.by_id(id), direct.album(id));
            assert_eq!(albums.track_count(id), direct.album_track_count(id));
            assert_eq!(albums.uid(id), direct.album_uid(id));
            assert_eq!(albums.mbid(id), direct.album_mbid(id));
            assert_eq!(albums.side_file_count(id), direct.side_file_count(id));

            for i in 0..albums.track_count(id) {
                assert_eq!(albums.track(id, i), direct.album_track(id, i));
            }
            for i in 0..albums.side_file_count(id) {
                assert_eq!(albums.side_file(id, i), direct.side_file(id, i));
            }
            // discs 1..=disc_count (best-effort: ask one past too, expect the
            // same error either way).
            for n in 1..=3u16 {
                assert_eq!(albums.disc(id, n), direct.disc(id, n));
            }
        }
    }
}
