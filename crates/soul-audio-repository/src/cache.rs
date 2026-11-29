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
