//! A byte-budgeted LRU of decoded images. PORT of the app's `app/src/media/cache.rs`
//! `ByteLru<K>` (see `git -C D:/dev/soulaudio/ng-mainmerge show
//! origin/main:app/src/media/cache.rs`).
//!
//! Adaptation from the app source: the cached value is this crate's `Image` (raw
//! RGBA, `request.rs`), not `rune::Image` — this crate stays headless/GPU-free.
//! `get` therefore clones the whole `Image` (including its `Vec<u8>` pixel buffer)
//! on a hit rather than cloning a cheap GPU-texture handle; acceptable for Phase 1
//! per the task brief, but a cost later callers (the pool/`MediaStore`, Tasks 14-15)
//! should keep in mind on a hot path.
//!
//! Unlike a count-bounded FIFO, this evicts the least-recently-*used* entry once
//! total decoded bytes exceed `budget`, because a 256px thumb and a 2048px viewer
//! page differ ~64x in bytes.
//!
//! Ported ahead of its consumers: nothing in this crate calls into this module yet
//! (Tasks 14/15 wire it into the pool / `MediaStore`). Until then each public item
//! is reachable only from `#[cfg(test)]`, so each carries its own
//! `#[allow(dead_code)]` rather than a module-wide allow.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::hash::Hash;

use crate::request::{ArtSource, Image};

#[allow(dead_code)]
pub(crate) struct ByteLru<K: Eq + Hash + Clone> {
    map: HashMap<K, (Image, Option<ArtSource>, usize)>,
    order: VecDeque<K>, // front = least recently used
    bytes: usize,
    budget: usize,
}

impl<K: Eq + Hash + Clone> ByteLru<K> {
    #[allow(dead_code)]
    pub(crate) fn new(budget_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            budget: budget_bytes.max(1),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn get(&mut self, k: &K) -> Option<(Image, Option<ArtSource>)> {
        if let Some((img, source, _)) = self.map.get(k) {
            let img = img.clone();
            let source = *source;
            self.touch(k);
            Some((img, source))
        } else {
            None
        }
    }

    #[allow(dead_code)]
    pub(crate) fn insert(
        &mut self,
        k: K,
        img: Image,
        source: Option<ArtSource>,
        size_bytes: usize,
    ) {
        if let Some((_, _, old)) = self.map.remove(&k) {
            self.bytes -= old;
            self.order.retain(|x| x != &k);
        }
        self.bytes += size_bytes;
        self.map.insert(k.clone(), (img, source, size_bytes));
        self.order.push_back(k);
        while self.bytes > self.budget && self.order.len() > 1 {
            if let Some(evict) = self.order.pop_front()
                && let Some((_, _, b)) = self.map.remove(&evict)
            {
                self.bytes -= b;
            }
        }
    }

    /// Drop one entry (if present), reclaiming its bytes.
    #[allow(dead_code)]
    pub(crate) fn remove(&mut self, k: &K) {
        if let Some((_, _, b)) = self.map.remove(k) {
            self.bytes -= b;
            self.order.retain(|x| x != k);
        }
    }

    fn touch(&mut self, k: &K) {
        self.order.retain(|x| x != k);
        self.order.push_back(k.clone());
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic `w*h*4`-byte RGBA image; no randomness, no decode.
    fn img(w: u32, h: u32) -> Image {
        Image {
            w,
            h,
            rgba: vec![0u8; (w * h * 4) as usize],
        }
    }

    #[test]
    fn insert_over_budget_evicts_the_lru_entry_and_keeps_the_other() {
        let mut lru = ByteLru::<u32>::new(10); // budget: 10 bytes
        lru.insert(1, img(1, 1), None, 6); // 6 bytes
        lru.insert(2, img(1, 1), None, 6); // 6+6=12 > 10 -> evict key 1 (LRU)
        assert!(
            lru.get(&1).is_none(),
            "first-inserted entry must be evicted once the budget is exceeded"
        );
        assert!(lru.get(&2).is_some(), "second entry survives");
        assert!(lru.bytes() <= 10);
    }

    #[test]
    fn get_touches_the_entry_so_the_untouched_one_is_evicted_instead() {
        let mut lru = ByteLru::<u32>::new(10); // budget: 10 bytes
        lru.insert(1, img(1, 1), None, 4); // key 1: 4 bytes
        lru.insert(2, img(1, 1), None, 4); // key 2: 4 bytes; total 8, within budget
        assert!(lru.get(&1).is_some(), "both entries fit before touching");

        // Touch key 1 so it becomes most-recently-used; key 2 is now the LRU victim.
        let _ = lru.get(&1);
        lru.insert(3, img(1, 1), None, 4); // total would be 12 > 10 -> evict ONE entry

        assert!(
            lru.get(&2).is_none(),
            "untouched key must be the one evicted"
        );
        assert!(lru.get(&1).is_some(), "touched key survives the eviction");
        assert!(lru.get(&3).is_some(), "newly inserted key survives");
    }

    #[test]
    fn remove_drops_the_entry_and_reclaims_its_bytes() {
        let mut lru = ByteLru::<u32>::new(10); // budget: 10 bytes
        lru.insert(1, img(1, 1), None, 6); // 6 of 10 bytes used

        // Inserting another 6-byte entry now would exceed budget (12 > 10) and evict key 1.
        lru.remove(&1);
        assert!(lru.get(&1).is_none(), "removed entry is gone");
        assert_eq!(lru.bytes(), 0, "remove reclaims the entry's bytes");

        // With key 1's bytes reclaimed, a second 6-byte entry now fits without evicting
        // anything (nothing else is present to evict).
        lru.insert(2, img(1, 1), None, 6);
        assert!(
            lru.get(&2).is_some(),
            "insert after remove fits without needing to evict"
        );
        assert_eq!(lru.bytes(), 6);
    }

    #[test]
    fn get_returns_the_co_stored_source() {
        use crate::request::ArtSource;
        let mut lru = ByteLru::<u32>::new(100);
        lru.insert(1, img(1, 1), Some(ArtSource::Generated), 4);
        lru.insert(2, img(1, 1), None, 4);
        assert_eq!(
            lru.get(&1).map(|(_, s)| s),
            Some(Some(ArtSource::Generated)),
            "a cached generated cover reports Some(Generated) on a mem hit"
        );
        assert_eq!(
            lru.get(&2).map(|(_, s)| s),
            Some(None),
            "a cached disk-sourced image reports None"
        );
        assert!(lru.get(&3).is_none());
    }
}
