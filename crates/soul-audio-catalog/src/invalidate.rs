//! Cache-invalidation capability for catalog readers.
pub trait Invalidate {
    /// Drop all cached state; the next read refetches fresh.
    fn invalidate_all(&mut self);
    /// Drop cached state overlapping the byte range `[lo, hi]`.
    fn invalidate_range(&mut self, lo: u64, hi: u64);
}
