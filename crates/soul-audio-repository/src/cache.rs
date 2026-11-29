//! Caching infrastructure for the repository.
//!
//! Fixed-capacity CLOCK block cache (no alloc). `N` = frame count.
#![allow(dead_code)]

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
    hits: u64,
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
            hits: 0,
            misses: 0,
        }
    }

    fn live(&self, i: usize) -> bool {
        self.tags[i].valid && self.tags[i].generation == self.generation
    }

    /// Looks up `block`. On a hit, sets the frame's ref-bit and counts a hit.
    pub fn get(&mut self, block: u64) -> Option<&[u8; BLOCK]> {
        for i in 0..N {
            if self.live(i) && self.tags[i].block == block {
                self.tags[i].refbit = true;
                self.hits += 1;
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
    pub fn hits(&self) -> u64 {
        self.hits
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
