//! Tracks entity slice.

use soul_audio_catalog::{
    AudioKey, BrowseAxis, Catalog, CatalogError, LoudnessRec, Mbid, Segment, TrackId, TrackRec, Uid,
};

/// Read API for the track entity — a thin, 1:1 façade over [`Catalog`]'s track
/// surface, borrow-scoped to the [`Repository`](crate::Repository) that
/// produced it.
pub struct Tracks<'a, C: Catalog>(&'a C);

impl<'a, C: Catalog> Tracks<'a, C> {
    #[inline]
    pub(crate) fn new(cat: &'a C) -> Self {
        Self(cat)
    }

    /// Number of tracks.
    #[inline]
    pub fn count(&self) -> u32 {
        self.0.track_count()
    }

    /// The track record for `id`.
    #[inline]
    pub fn by_id(&self, id: TrackId) -> Result<TrackRec, CatalogError> {
        self.0.track(id)
    }

    /// Length of a pre-sorted browse axis.
    #[inline]
    pub fn order_len(&self, axis: BrowseAxis) -> u32 {
        self.0.order_len(axis)
    }

    /// The `i`-th track id along a pre-sorted browse axis.
    #[inline]
    pub fn order(&self, axis: BrowseAxis, i: u32) -> Result<TrackId, CatalogError> {
        self.0.order(axis, i)
    }

    /// Resolve track `id`'s file name (leaf, with extension) into `buf`;
    /// returns bytes written.
    #[inline]
    pub fn file_name(&self, id: TrackId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        self.0.file_name(id, buf)
    }

    /// The sample range of a virtual track; `None` for a track that plays its
    /// whole file.
    #[inline]
    pub fn segment(&self, id: TrackId) -> Option<Segment> {
        self.0.segment(id)
    }

    /// The track's stable uid (survives moves/retags).
    #[inline]
    pub fn track_uid(&self, id: TrackId) -> Option<Uid> {
        self.0.track_uid(id)
    }

    /// The track's audio content key.
    #[inline]
    pub fn audio_key(&self, id: TrackId) -> Option<AudioKey> {
        self.0.audio_key(id)
    }

    /// The current track id of a uid.
    #[inline]
    pub fn id_for_uid(&self, uid: Uid) -> Option<TrackId> {
        self.0.id_for_uid(uid)
    }

    /// Baked R128 loudness, `None` when not analyzed.
    #[inline]
    pub fn loudness(&self, id: TrackId) -> Option<LoudnessRec> {
        self.0.loudness(id)
    }

    /// MusicBrainz recording id.
    #[inline]
    pub fn mbid(&self, id: TrackId) -> Option<Mbid> {
        self.0.mbid(id)
    }

    /// Resolve a durable locator key to its current track id.
    #[inline]
    pub fn resolve_locator(&self, key: &str) -> Option<TrackId> {
        self.0.resolve_locator(key)
    }

    /// [`resolve_locator`](Self::resolve_locator) with a segment.
    #[inline]
    pub fn resolve_locator_at(&self, key: &str, segment: Option<u8>) -> Option<TrackId> {
        self.0.resolve_locator_at(key, segment)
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
    fn by_id_matches_a_direct_index_reader_for_every_track() {
        let input = synth(20, 1, true);
        let bytes = write_index(&input).unwrap();

        let repo = Repository::from_catalog(IndexReader::new(SliceSource::new(&bytes)));
        let direct = IndexReader::new(SliceSource::new(&bytes));

        let tracks = repo.tracks();
        assert_eq!(tracks.count(), direct.track_count());
        for id in 0..tracks.count() {
            assert_eq!(tracks.by_id(id), direct.track(id));
            assert_eq!(tracks.track_uid(id), direct.track_uid(id));
            assert_eq!(tracks.audio_key(id), direct.audio_key(id));
            assert_eq!(tracks.mbid(id), direct.mbid(id));
            assert_eq!(tracks.loudness(id), direct.loudness(id));
            assert_eq!(tracks.segment(id), direct.segment(id));

            let mut a = [0u8; 256];
            let mut b = [0u8; 256];
            assert_eq!(tracks.file_name(id, &mut a), direct.file_name(id, &mut b));
            assert_eq!(a, b);
        }
    }

    #[test]
    fn order_and_id_for_uid_match_direct() {
        use soul_audio_catalog::BrowseAxis;

        let input = synth(15, 7, true);
        let bytes = write_index(&input).unwrap();

        let repo = Repository::from_catalog(IndexReader::new(SliceSource::new(&bytes)));
        let direct = IndexReader::new(SliceSource::new(&bytes));

        let tracks = repo.tracks();
        for axis in [
            BrowseAxis::Title,
            BrowseAxis::ArtistAlbumTrack,
            BrowseAxis::Album,
            BrowseAxis::Folder,
            BrowseAxis::Genre,
        ] {
            assert_eq!(tracks.order_len(axis), direct.order_len(axis));
            for i in 0..tracks.order_len(axis) {
                assert_eq!(tracks.order(axis, i), direct.order(axis, i));
            }
        }

        for id in 0..tracks.count() {
            if let Some(uid) = tracks.track_uid(id) {
                assert_eq!(tracks.id_for_uid(uid), direct.id_for_uid(uid));
            }
        }
    }
}
