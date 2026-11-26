// The crate is `no_std` outside tests; the baker is std-only.
use std::prelude::rust_2024::*;

use std::collections::HashMap;

use super::BakeError;
use crate::layout::STR_ESCAPE;

/// The string heap. `add` appends; `add_shared` dedupes (low-cardinality
/// strings only: names, album titles, subtitles, folder leaves). The empty
/// string is always `(0, 0)` — `len == 0` is the only emptiness test.
#[derive(Default)]
pub(crate) struct Heap {
    pub(crate) bytes: Vec<u8>,
    memo: HashMap<String, (u32, u8)>,
}

impl Heap {
    pub(crate) fn with_capacity(bytes: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(bytes),
            memo: HashMap::new(),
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

    pub(crate) fn add_shared(&mut self, s: &str) -> Result<(u32, u8), BakeError> {
        if s.is_empty() {
            return Ok((0, 0));
        }
        if let Some(&r) = self.memo.get(s) {
            return Ok(r);
        }
        let r = self.add(s)?;
        self.memo.insert(s.to_owned(), r);
        Ok(r)
    }

    /// The heap length, or `HeapOverflow` past `u32::MAX`.
    pub(crate) fn len_checked(&self) -> Result<u32, BakeError> {
        u32::try_from(self.bytes.len()).map_err(|_| BakeError::HeapOverflow {
            len: self.bytes.len() as u64,
        })
    }
}
