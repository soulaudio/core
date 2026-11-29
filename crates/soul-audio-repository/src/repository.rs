//! The main repository API.

use soul_audio_catalog::Catalog;
use soul_audio_core::SeekSource;
use soul_audio_index::IndexReader;

use crate::cache::CachedSource;
use crate::{Albums, Artists, Folders, Invalidate, Tracks};

/// The sanctioned entry point onto a baked `.soulidx`: wraps any [`Catalog`]
/// and hands out per-entity read slices ([`Tracks`], [`Albums`], [`Artists`],
/// [`Folders`]). Nothing outside this crate should read the index directly —
/// construct a `Repository` and go through its slices.
pub struct Repository<C: Catalog> {
    cat: C,
}

impl<C: Catalog> Repository<C> {
    /// Wrap an already-constructed catalog (e.g. a `MultiCatalog`).
    #[inline]
    pub fn from_catalog(cat: C) -> Self {
        Self { cat }
    }

    /// The track slice.
    #[inline]
    pub fn tracks(&self) -> Tracks<'_, C> {
        Tracks::new(&self.cat)
    }

    /// The album slice.
    #[inline]
    pub fn albums(&self) -> Albums<'_, C> {
        Albums::new(&self.cat)
    }

    /// The artist slice.
    #[inline]
    pub fn artists(&self) -> Artists<'_, C> {
        Artists::new(&self.cat)
    }

    /// The folder slice.
    #[inline]
    pub fn folders(&self) -> Folders<'_, C> {
        Folders::new(&self.cat)
    }

    /// Borrow the underlying catalog. The read surface is the slice accessors
    /// (`tracks`/`albums`/…); this escape hatch exists for std consumers whose
    /// projections need the full `Catalog` trait (e.g. `resolve_str`,
    /// `genre_name`, ordered iteration) or a concrete aggregate's inherent
    /// methods. Still goes through the Repository — the point of the seal is
    /// that no reader is *constructed* outside this crate, not that every read
    /// is a slice call.
    #[inline]
    #[must_use]
    pub fn catalog(&self) -> &C {
        &self.cat
    }
}

impl<S: SeekSource, const N: usize> Repository<IndexReader<CachedSource<S, N>>> {
    /// Open a `.soulidx` reader over `src`, read-through-cached by an
    /// `N`-frame block cache (`N = 0` is a zero-cost passthrough).
    ///
    /// The cache is an inline `N × 4 KiB` array (see [`CachedSource`]): a
    /// large `N` (e.g. `N = 256` ≈ 1 MiB) must be heap- or static-allocated,
    /// never held in a stack-local `Repository`, to avoid a stack overflow.
    #[inline]
    pub fn open(src: S) -> Self {
        Self::from_catalog(IndexReader::new(CachedSource::new(src)))
    }

    /// Rebuild the reader over a new source (e.g. after a re-bake), discarding
    /// the old reader and its cache.
    #[inline]
    pub fn reset_source(&mut self, src: S) {
        self.cat = IndexReader::new(CachedSource::new(src));
    }
}

impl<C: Catalog + Invalidate> Repository<C> {
    /// Drop all cached state; the next read refetches fresh. Call after a
    /// reindex / re-bake / data-source change.
    #[inline]
    pub fn invalidate(&mut self) {
        self.cat.invalidate_all();
    }
}

#[cfg(test)]
mod tests {
    use soul_audio_catalog::Catalog as _;
    use soul_audio_core::SliceSource;
    use soul_audio_index::IndexReader;
    use soul_audio_index::build::synth::synth;
    use soul_audio_index::build::write_index;

    use super::Repository;
    use crate::CachedSource;

    #[test]
    fn open_at_n0_matches_the_fixtures_track_count() {
        let input = synth(20, 1, true);
        let bytes = write_index(&input).unwrap();

        let repo: Repository<IndexReader<CachedSource<SliceSource<'_>, 0>>> =
            Repository::open(SliceSource::new(&bytes));
        let direct = IndexReader::new(SliceSource::new(&bytes));

        assert_eq!(repo.tracks().count(), direct.track_count());
        assert_eq!(repo.albums().count(), direct.album_count());
        assert_eq!(repo.artists().count(), direct.artist_count());
        assert_eq!(repo.folders().count(), direct.folder_count());
    }

    #[test]
    fn invalidate_compiles_and_is_a_harmless_no_op_at_n0() {
        let input = synth(5, 2, false);
        let bytes = write_index(&input).unwrap();

        let mut repo: Repository<IndexReader<CachedSource<SliceSource<'_>, 0>>> =
            Repository::open(SliceSource::new(&bytes));
        repo.invalidate();
        assert_eq!(repo.tracks().count(), 5);
    }

    #[test]
    fn reset_source_rebuilds_over_a_new_source() {
        let a = write_index(&synth(3, 1, false)).unwrap();
        let b = write_index(&synth(7, 2, false)).unwrap();

        let mut repo: Repository<IndexReader<CachedSource<SliceSource<'_>, 0>>> =
            Repository::open(SliceSource::new(&a));
        assert_eq!(repo.tracks().count(), 3);

        repo.reset_source(SliceSource::new(&b));
        assert_eq!(repo.tracks().count(), 7);
    }

    #[test]
    fn from_catalog_wraps_any_catalog_directly() {
        let input = synth(4, 9, false);
        let bytes = write_index(&input).unwrap();

        let repo = Repository::from_catalog(IndexReader::new(SliceSource::new(&bytes)));
        assert_eq!(repo.tracks().count(), 4);
    }
}
