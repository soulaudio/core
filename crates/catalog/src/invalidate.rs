//! Cache-invalidation capability for catalog readers.
pub trait Invalidate {
    /// Drop all cached state; the next read refetches fresh.
    fn invalidate_all(&mut self);
    /// Drop cached state overlapping the byte range `[lo, hi]`.
    fn invalidate_range(&mut self, lo: u64, hi: u64);
}

/// A [`Catalog`](crate::Catalog) that can also have its caches invalidated. The member type of
/// `MultiCatalog`. `as_catalog` is an explicit upcast to `&dyn Catalog`
/// (MSRV 1.85 has no trait upcasting).
pub trait CatalogInvalidate: crate::Catalog + Invalidate {
    fn as_catalog(&self) -> &dyn crate::Catalog;
}
impl<T: crate::Catalog + Invalidate> CatalogInvalidate for T {
    fn as_catalog(&self) -> &dyn crate::Catalog {
        self
    }
}

// Non-cached sources have nothing to invalidate — a no-op keeps them usable as
// `MultiCatalog` members (and keeps `IndexReader<SliceSource>: Invalidate`).
impl Invalidate for soul_audio_core::SliceSource<'_> {
    fn invalidate_all(&mut self) {}
    fn invalidate_range(&mut self, _lo: u64, _hi: u64) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_core::SliceSource;

    #[test]
    fn slice_source_is_a_noop_invalidate() {
        let mut s = SliceSource::new(&[1u8, 2, 3]);
        s.invalidate_all(); // compiles ⇒ SliceSource: Invalidate
        s.invalidate_range(0, 10);
    }
}
