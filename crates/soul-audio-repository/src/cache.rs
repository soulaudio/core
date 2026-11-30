//! Caching infrastructure for the repository.
//!
//! Fixed-capacity CLOCK block cache (no alloc). `N` = frame count.

/// Fixed block size, in bytes, cached per frame.
pub const BLOCK: usize = 4096;

#[derive(Clone, Copy)]
struct Tag {
    block: u64,
    generation: u32,
    valid: bool,
    refbit: bool,
}

/// A fixed-capacity, fully-associative CLOCK (second-chance) block cache.
///
/// Pure, no-I/O: callers fill frames returned by [`BlockCache::put`] and read
/// them back via [`BlockCache::get`]. `N` is the frame count; linear scans
/// over `N` are fine since `N` is kept small by callers.
pub(crate) struct BlockCache<const N: usize> {
    frames: [[u8; BLOCK]; N],
    tags: [Tag; N],
    hand: usize,
    generation: u32,
    misses: u64,
}

impl<const N: usize> BlockCache<N> {
    pub fn new() -> Self {
        Self {
            frames: [[0u8; BLOCK]; N],
            tags: [Tag {
                block: 0,
                generation: 0,
                valid: false,
                refbit: false,
            }; N],
            hand: 0,
            generation: 1,
            misses: 0,
        }
    }

    fn live(&self, i: usize) -> bool {
        self.tags[i].valid && self.tags[i].generation == self.generation
    }

    /// Looks up `block`. On a hit, sets the frame's ref-bit.
    pub fn get(&mut self, block: u64) -> Option<&[u8; BLOCK]> {
        for i in 0..N {
            if self.live(i) && self.tags[i].block == block {
                self.tags[i].refbit = true;
                return Some(&self.frames[i]);
            }
        }
        None
    }

    /// CLOCK-evicts a victim frame, claims it for `block` at the current
    /// generation, and returns it for the caller to fill.
    pub fn put(&mut self, block: u64) -> &mut [u8; BLOCK] {
        self.misses += 1;
        let victim = self.clock_victim();
        self.tags[victim] = Tag {
            block,
            generation: self.generation,
            valid: true,
            refbit: false,
        };
        &mut self.frames[victim]
    }

    fn clock_victim(&mut self) -> usize {
        loop {
            let i = self.hand;
            self.hand = (self.hand + 1) % N;
            if !self.live(i) {
                return i; // free/stale slot
            }
            if self.tags[i].refbit {
                self.tags[i].refbit = false; // second chance
            } else {
                return i;
            }
        }
    }

    /// Invalidates every frame in O(1) by bumping the generation; stale
    /// frames become victims lazily on the next `put`.
    pub fn invalidate_all(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.hard_clear();
        }
    }

    fn hard_clear(&mut self) {
        for t in &mut self.tags {
            t.valid = false;
        }
        self.generation = 1;
    }

    /// Marks frames whose block falls in `[lo, hi]` invalid.
    pub fn invalidate_range(&mut self, lo: u64, hi: u64) {
        for t in &mut self.tags {
            if t.valid && t.block >= lo && t.block <= hi {
                t.valid = false;
            }
        }
    }

    #[allow(dead_code)]
    pub fn misses(&self) -> u64 {
        self.misses
    }
}

use embedded_io::{ErrorType, Read, Seek, SeekFrom};
use soul_audio_core::SeekSource;

/// An `embedded_io::{Read, Seek}` decorator that block-caches reads from an
/// inner seekable source `S` through a [`BlockCache<N>`].
///
/// `N == 0` is a zero-cost passthrough: reads go straight to `inner` with no
/// copy through the cache (a `BlockCache<0>` has no frames to serve from).
///
/// The cache holds an inline `N × 4 KiB` frame array (`BlockCache<N>` is not
/// heap-backed). A large `N` (e.g. `N = 256` ≈ 1 MiB) must be heap- or
/// static-allocated — never stack-allocated as a local — to avoid a stack
/// overflow.
pub struct CachedSource<S, const N: usize> {
    inner: S,
    pos: u64,
    cache: BlockCache<N>,
}

impl<S: SeekSource, const N: usize> CachedSource<S, N> {
    /// Wraps `inner`, starting at its current position with an empty cache.
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            pos: 0,
            cache: BlockCache::new(),
        }
    }

    /// Unwraps `self`, discarding the cache and returning the inner source.
    pub fn into_inner(self) -> S {
        self.inner
    }

    #[cfg(test)]
    pub fn cache_misses(&self) -> u64 {
        self.cache.misses()
    }
}

impl<S: SeekSource, const N: usize> ErrorType for CachedSource<S, N> {
    type Error = S::Error;
}

impl<S: SeekSource, const N: usize> Seek for CachedSource<S, N> {
    fn seek(&mut self, from: SeekFrom) -> Result<u64, S::Error> {
        // Resolve `from` to an absolute position via `inner` (it alone knows
        // the stream length for `End`/`Current`), then cache that position.
        let p = self.inner.seek(from)?;
        self.pos = p;
        Ok(p)
    }
}

impl<S: SeekSource, const N: usize> Read for CachedSource<S, N> {
    /// Assumes in-bounds reads, as [`IndexReader`](soul_audio_index::IndexReader)
    /// guarantees by bounds-checking every access: a block fill zero-pads a
    /// partial final block's tail, and a read extending past EOF returns a
    /// fully-populated (zero-padded) buffer rather than a short count —
    /// correct for the catalog reader, but not general `Read`-EOF semantics.
    fn read(&mut self, out: &mut [u8]) -> Result<usize, S::Error> {
        if N == 0 || out.is_empty() {
            self.inner.seek(SeekFrom::Start(self.pos))?;
            let n = self.inner.read(out)?;
            self.pos += n as u64;
            return Ok(n);
        }
        // Serve `out` block-by-block from the cache, filling misses from `inner`.
        let mut done = 0usize;
        while done < out.len() {
            let abs = self.pos + done as u64;
            let block = abs / BLOCK as u64;
            let within = (abs % BLOCK as u64) as usize;
            if self.cache.get(block).is_none() {
                // Fill: read the whole block from `inner` (zero-pad past EOF).
                let base = block * BLOCK as u64;
                self.inner.seek(SeekFrom::Start(base))?;
                let frame = self.cache.put(block);
                read_fill(&mut self.inner, frame)?;
            }
            let frame = self.cache.get(block).unwrap();
            let n = core::cmp::min(BLOCK - within, out.len() - done);
            out[done..done + n].copy_from_slice(&frame[within..within + n]);
            done += n;
        }
        self.pos += done as u64;
        Ok(done)
    }
}

impl<S: SeekSource, const N: usize> crate::Invalidate for CachedSource<S, N> {
    fn invalidate_all(&mut self) {
        self.cache.invalidate_all();
    }
    fn invalidate_range(&mut self, lo: u64, hi: u64) {
        // `Invalidate::invalidate_range` is documented in bytes; `BlockCache`
        // matches on block index, so convert before forwarding.
        self.cache
            .invalidate_range(lo / BLOCK as u64, hi / BLOCK as u64);
    }
}

/// Reads up to `BLOCK` bytes into `frame`, zero-filling the remainder past EOF.
fn read_fill<S: Read>(inner: &mut S, frame: &mut [u8; BLOCK]) -> Result<(), S::Error> {
    let mut filled = 0;
    while filled < BLOCK {
        match inner.read(&mut frame[filled..])? {
            0 => break,
            k => filled += k,
        }
    }
    for b in &mut frame[filled..] {
        *b = 0;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn miss_then_hit() {
        let mut c = BlockCache::<4>::new();
        assert!(c.get(10).is_none());
        c.put(10).copy_from_slice(&[1u8; BLOCK]);
        assert_eq!(c.get(10).unwrap()[0], 1);
    }
    #[test]
    fn evicts_when_full_clock() {
        let mut c = BlockCache::<2>::new();
        for b in [1u64, 2] {
            c.put(b)[0] = b as u8;
        }
        // touch block 1 so it survives the next eviction (ref-bit set)
        let _ = c.get(1);
        c.put(3)[0] = 3; // evicts 2 (1 had its ref-bit set)
        assert!(c.get(2).is_none());
        assert!(c.get(1).is_some());
    }
    #[test]
    fn invalidate_all_drops_everything_lazily() {
        let mut c = BlockCache::<4>::new();
        c.put(10)[0] = 9;
        c.invalidate_all();
        assert!(c.get(10).is_none()); // stale generation ⇒ miss
        c.put(10)[0] = 7; // refills
        assert_eq!(c.get(10).unwrap()[0], 7);
    }
}

#[cfg(test)]
mod cs_tests {
    use super::*;
    use soul_audio_core::SliceSource;

    // Fixed-size backing bytes — stays no-alloc (no `alloc::vec::Vec`).
    fn data() -> [u8; 16384] {
        core::array::from_fn(|i| i as u8)
    }

    #[test]
    fn reads_match_direct() {
        let d = data();
        let mut cs = CachedSource::<_, 8>::new(SliceSource::new(&d));
        let mut buf = [0u8; 300];
        // read across a block boundary (offset 4000..4300)
        embedded_io::Seek::seek(&mut cs, embedded_io::SeekFrom::Start(4000)).unwrap();
        embedded_io::Read::read_exact(&mut cs, &mut buf).unwrap();
        assert_eq!(buf.as_slice(), &d[4000..4300]);
    }

    #[test]
    fn second_read_is_cached() {
        let d = data();
        let mut cs = CachedSource::<_, 8>::new(SliceSource::new(&d));
        let mut b = [0u8; 10];
        for _ in 0..2 {
            embedded_io::Seek::seek(&mut cs, embedded_io::SeekFrom::Start(100)).unwrap();
            embedded_io::Read::read_exact(&mut cs, &mut b).unwrap();
        }
        assert!(cs.cache_misses() <= 1); // only the first touch of block 0 missed
    }

    #[test]
    fn passthrough_n0_equals_direct() {
        let d = data();
        let mut cs = CachedSource::<_, 0>::new(SliceSource::new(&d));
        let mut b = [0u8; 50];
        embedded_io::Seek::seek(&mut cs, embedded_io::SeekFrom::Start(9000)).unwrap();
        embedded_io::Read::read_exact(&mut cs, &mut b).unwrap();
        assert_eq!(b.as_slice(), &d[9000..9050]);
    }
}

#[cfg(test)]
mod invalidate_tests {
    use super::*;
    use core::cell::Cell;
    use embedded_io::{ErrorKind, ErrorType, Read, Seek, SeekFrom};

    /// Shared flip flag a [`SwitchSource`] reads through, held outside it so a
    /// test can flip which buffer it serves while it is wrapped (and owned) by
    /// a [`CachedSource`].
    struct Switch(Cell<bool>);

    impl Switch {
        fn new() -> Self {
            Self(Cell::new(false))
        }
        fn flip(&self) {
            self.0.set(true);
        }
    }

    /// A fixed-size test `SeekSource` that serves buffer `a` until its
    /// [`Switch`] is flipped, then buffer `b` — same offsets, different bytes,
    /// so a cache that doesn't invalidate keeps handing back `a`'s bytes.
    struct SwitchSource<'a> {
        switch: &'a Switch,
        a: [u8; BLOCK],
        b: [u8; BLOCK],
        pos: u64,
    }

    impl<'a> SwitchSource<'a> {
        fn new(switch: &'a Switch, a: [u8; BLOCK], b: [u8; BLOCK]) -> Self {
            Self {
                switch,
                a,
                b,
                pos: 0,
            }
        }

        fn active(&self) -> &[u8; BLOCK] {
            if self.switch.0.get() {
                &self.b
            } else {
                &self.a
            }
        }
    }

    impl ErrorType for SwitchSource<'_> {
        type Error = ErrorKind;
    }

    impl Read for SwitchSource<'_> {
        fn read(&mut self, out: &mut [u8]) -> Result<usize, Self::Error> {
            let data = *self.active();
            let start = self.pos as usize;
            if start >= data.len() {
                return Ok(0);
            }
            let n = (data.len() - start).min(out.len());
            out[..n].copy_from_slice(&data[start..start + n]);
            self.pos += n as u64;
            Ok(n)
        }
    }

    impl Seek for SwitchSource<'_> {
        fn seek(&mut self, from: SeekFrom) -> Result<u64, Self::Error> {
            let len = BLOCK as i64;
            let target = match from {
                SeekFrom::Start(n) => n as i64,
                SeekFrom::Current(n) => self.pos as i64 + n,
                SeekFrom::End(n) => len + n,
            };
            if target < 0 {
                return Err(ErrorKind::InvalidInput);
            }
            self.pos = target as u64;
            Ok(self.pos)
        }
    }

    #[test]
    fn invalidate_all_forces_a_refetch_after_the_source_flips() {
        let switch = Switch::new();
        let mut cs =
            CachedSource::<_, 8>::new(SwitchSource::new(&switch, [0xAAu8; BLOCK], [0xBBu8; BLOCK]));
        let mut buf = [0u8; 4];

        // First read caches block 0 from buffer A.
        Seek::seek(&mut cs, SeekFrom::Start(0)).unwrap();
        Read::read_exact(&mut cs, &mut buf).unwrap();
        assert_eq!(buf, [0xAA; 4]);

        // The source now serves B, but the cached block still holds A's bytes.
        switch.flip();
        Seek::seek(&mut cs, SeekFrom::Start(0)).unwrap();
        Read::read_exact(&mut cs, &mut buf).unwrap();
        assert_eq!(buf, [0xAA; 4], "stale cached block must still read A");

        // Invalidating drops the cache; the next read refetches from B.
        <CachedSource<_, 8> as crate::Invalidate>::invalidate_all(&mut cs);
        Seek::seek(&mut cs, SeekFrom::Start(0)).unwrap();
        Read::read_exact(&mut cs, &mut buf).unwrap();
        assert_eq!(buf, [0xBB; 4], "invalidated block must refetch B");
    }

    #[test]
    fn index_reader_invalidate_over_a_passthrough_cache_is_a_harmless_no_op() {
        use soul_audio_core::SliceSource;
        use soul_audio_index::IndexReader;

        let bytes = [0u8; 64];
        let mut r = IndexReader::new(CachedSource::<_, 0>::new(SliceSource::new(&bytes)));
        <IndexReader<_> as crate::Invalidate>::invalidate_all(&mut r);
        <IndexReader<_> as crate::Invalidate>::invalidate_range(&mut r, 0, 10);
    }
}
