// The crate is `no_std` outside tests; the baker is std-only.
use std::prelude::rust_2024::*;

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use super::BakeError;
use crate::layout::STR_ESCAPE;

/// FxHash (rustc's hasher): the memo keys are the caller's own strings, so a
/// fast non-keyed hash is fine — SipHash cost ~2x at 1M tracks.
#[derive(Default)]
struct Fx(u64);

impl Fx {
    #[inline]
    fn mix(&mut self, w: u64) {
        self.0 = (self.0.rotate_left(5) ^ w).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl Hasher for Fx {
    fn write(&mut self, bytes: &[u8]) {
        let mut c = bytes.chunks_exact(8);
        for w in &mut c {
            self.mix(u64::from_le_bytes(w.try_into().expect("8-byte chunk")));
        }
        let mut tail = [0u8; 8];
        tail[..c.remainder().len()].copy_from_slice(c.remainder());
        self.mix(u64::from_le_bytes(tail) ^ ((bytes.len() as u64) << 56));
    }
    fn write_u8(&mut self, b: u8) {
        self.mix(u64::from(b));
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

/// The string heap. `add` appends; `add_shared` dedupes (low-cardinality
/// strings only: names, album titles, subtitles, folder leaves). The empty
/// string is always `(0, 0)` — `len == 0` is the only emptiness test. The
/// memo borrows the input's strings (no per-entry allocation).
#[derive(Default)]
pub(crate) struct Heap<'a> {
    pub(crate) bytes: Vec<u8>,
    memo: HashMap<&'a str, (u32, u8), BuildHasherDefault<Fx>>,
}

impl<'a> Heap<'a> {
    pub(crate) fn with_capacity(bytes: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(bytes),
            memo: HashMap::default(),
        }
    }

    pub(crate) fn add(&mut self, s: &str) -> Result<(u32, u8), BakeError> {
        if s.is_empty() {
            return Ok((0, 0));
        }
        let off = u32::try_from(self.bytes.len()).map_err(|_| BakeError::HeapOverflow {
            len: self.bytes.len() as u64,
        })?;
        if s.len() < usize::from(STR_ESCAPE) {
            self.bytes.extend_from_slice(s.as_bytes());
            return Ok((off, s.len() as u8));
        }
        let len = u16::try_from(s.len()).map_err(|_| BakeError::StringTooLong { len: s.len() })?;
        self.bytes.extend_from_slice(&len.to_le_bytes());
        self.bytes.extend_from_slice(s.as_bytes());
        Ok((off, STR_ESCAPE))
    }

    pub(crate) fn add_shared(&mut self, s: &'a str) -> Result<(u32, u8), BakeError> {
        if s.is_empty() {
            return Ok((0, 0));
        }
        if let Some(&r) = self.memo.get(s) {
            return Ok(r);
        }
        let r = self.add(s)?;
        self.memo.insert(s, r);
        Ok(r)
    }

    /// The heap length, or `HeapOverflow` past `u32::MAX`.
    pub(crate) fn len_checked(&self) -> Result<u32, BakeError> {
        u32::try_from(self.bytes.len()).map_err(|_| BakeError::HeapOverflow {
            len: self.bytes.len() as u64,
        })
    }
}
