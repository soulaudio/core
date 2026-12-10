//! Content identity keys: a track's **audio key** (survives renames, moves and
//! retags) and a side file's **content key**. Bit 63 of an audio key says which
//! kind it is; `0` means "no key".

use core::hash::Hasher;
use std::path::Path;

use embedded_io::{ErrorType, Read, Seek, SeekFrom};
use soul_audio_core::SeekSource;
use soul_audio_tags::StreamFacts;
use twox_hash::XxHash3_64;

/// Bit 63 set: the key is the first 8 bytes of the FLAC STREAMINFO MD5.
pub const KIND_FLAC_MD5: u64 = 1 << 63;

/// Upper bound on how many audio bytes the MD5-less fallback hashes per file.
/// Without this, a scan of many large MD5-less files (e.g. FLACs encoded with
/// no STREAMINFO MD5) reads every file's whole audio stream — tens of GB over a
/// large library, an I/O-bound first scan that looks hung. The first
/// `KEY_SPAN` bytes of compressed audio, folded with the total audio span (so a
/// shared leading prefix plus a different length still keys apart), uniquely
/// identify a track in practice and stay stable across a retag.
const KEY_SPAN: u64 = 1 << 20; // 1 MiB

pub(crate) fn key_from_md5(md5: &[u8; 16]) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&md5[..8]);
    KIND_FLAC_MD5 | (u64::from_be_bytes(b) & !KIND_FLAC_MD5)
}

fn nonzero(v: u64) -> u64 {
    if v == 0 { 1 } else { v }
}

/// The audio key of `src` (`len` bytes): the FLAC MD5 when present, else
/// XXH3-64 (seed 0) over [`soul_audio_tags::payload::audio_regions`]. `0` when
/// the audio cannot be located or read, or is empty (an empty payload would
/// give every such file the same key). Streams through a [`Buffered`] window,
/// so the many small reads of a page / chunk walk cost few syscalls.
///
/// **The derivation is part of the identity schema** (see
/// `IDENTITY_VERSION`): persisted identities hold keys computed by it, and a
/// move is recognised by comparing them with fresh ones. Changing it leaves
/// unmoved files on the same-path duration fallback and loses moves made
/// across the change, unless a migration rewrites the recorded keys.
pub(crate) fn audio_key<S: SeekSource>(src: &mut S, len: u64, facts: &StreamFacts) -> u64 {
    if let Some(md5) = &facts.flac_md5 {
        return key_from_md5(md5);
    }
    let mut src = Buffered::new(src);
    let mut regions: Vec<(u64, u64)> = Vec::new();
    let found = soul_audio_tags::payload::audio_regions(&mut src, len, &mut |o, l| {
        match regions.last_mut() {
            Some((lo, ll)) if *lo + *ll == o => *ll += l, // adjacent: one region
            _ => regions.push((o, l)),
        }
    });
    if found.is_err() || regions.is_empty() {
        return 0;
    }
    hash_audio_regions_capped(&mut src, &regions)
}

/// Hash a track's audio into a 63-bit key, reading **at most [`KEY_SPAN`] bytes**
/// so the cost is O(1) per file rather than O(file size). The total audio span
/// is folded in first, so two tracks that share a leading prefix (a common intro
/// or silence) but differ in length still key apart. A track whose audio is
/// `<= KEY_SPAN` is hashed in full (only the leading span write is added vs. the
/// pre-cap key). Returns `0` on a seek/read error (treated as "no key").
fn hash_audio_regions_capped<S: Read + Seek>(src: &mut S, regions: &[(u64, u64)]) -> u64 {
    let mut h = XxHash3_64::with_seed(0);
    let total_span: u64 = regions.iter().map(|(_, l)| *l).sum();
    h.write(&total_span.to_le_bytes());
    let mut buf = vec![0u8; 1 << 18];
    let mut budget = KEY_SPAN;
    'regions: for &(off, mut left) in regions {
        if src.seek(SeekFrom::Start(off)).is_err() {
            return 0;
        }
        while left > 0 {
            if budget == 0 {
                break 'regions;
            }
            let want = left.min(budget);
            let n = usize::try_from(want).map_or(buf.len(), |l| l.min(buf.len()));
            if src.read_exact(&mut buf[..n]).is_err() {
                return 0;
            }
            h.write(&buf[..n]);
            left -= n as u64;
            budget -= n as u64;
        }
    }
    nonzero(h.finish() & !KIND_FLAC_MD5)
}

/// A read window over a seekable source whose seeks stay inside the window
/// when they can (std's `BufReader` drops its buffer on every seek, which is
/// exactly the region walk's access pattern). The inner source is only
/// re-positioned when it is not already where the next read starts; reads at
/// least as large as the window bypass it.
struct Buffered<'a, S> {
    inner: &'a mut S,
    buf: Vec<u8>,
    /// File offset of `buf[0]`; `filled` bytes are valid.
    start: u64,
    filled: usize,
    /// Logical position.
    pos: u64,
    /// Where the inner source is positioned, when known.
    inner_pos: Option<u64>,
}

impl<'a, S: SeekSource> Buffered<'a, S> {
    const WINDOW: usize = 1 << 16;

    fn new(inner: &'a mut S) -> Self {
        Self {
            inner,
            buf: vec![0; Self::WINDOW],
            start: 0,
            filled: 0,
            pos: 0,
            inner_pos: None,
        }
    }

    fn inner_at(&mut self, pos: u64) -> Result<(), S::Error> {
        if self.inner_pos != Some(pos) {
            self.inner.seek(SeekFrom::Start(pos))?;
            self.inner_pos = Some(pos);
        }
        Ok(())
    }
}

impl<S: SeekSource> ErrorType for Buffered<'_, S> {
    type Error = S::Error;
}

impl<S: SeekSource> Read for Buffered<'_, S> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize, Self::Error> {
        if out.is_empty() {
            return Ok(0);
        }
        let in_window = self.pos >= self.start && self.pos < self.start + self.filled as u64;
        if !in_window {
            self.inner_at(self.pos)?;
            if out.len() >= self.buf.len() {
                let n = self.inner.read(out)?;
                self.pos += n as u64;
                self.inner_pos = Some(self.pos);
                return Ok(n);
            }
            let n = self.inner.read(&mut self.buf)?;
            self.start = self.pos;
            self.filled = n;
            self.inner_pos = Some(self.pos + n as u64);
            if n == 0 {
                return Ok(0);
            }
        }
        let at = (self.pos - self.start) as usize;
        let n = out.len().min(self.filled - at);
        out[..n].copy_from_slice(&self.buf[at..at + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl<S: SeekSource> Seek for Buffered<'_, S> {
    fn seek(&mut self, to: SeekFrom) -> Result<u64, Self::Error> {
        self.pos = match to {
            SeekFrom::Start(p) => p,
            SeekFrom::Current(d) => self.pos.saturating_add_signed(d),
            SeekFrom::End(_) => {
                let p = self.inner.seek(to)?;
                self.inner_pos = Some(p);
                p
            }
        };
        Ok(self.pos)
    }
}

/// The audio key of a **virtual track** (a segment of an image file):
/// XXH3-64 (seed 0) of `image_key` ‖ `start_sample` (both little-endian),
/// bit 63 cleared (it is not a FLAC MD5), never `0`. Deterministic, so a
/// moved image's virtual tracks keep their keys and a ghost of one relinks by
/// key. `0` when the image has no key (a key derived from "unknown" would be
/// shared by every keyless image). Part of the identity schema like
/// [`audio_key`].
pub(crate) fn segment_key(image_key: u64, start_sample: u64) -> u64 {
    if image_key == 0 {
        return 0;
    }
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&image_key.to_le_bytes());
    b[8..].copy_from_slice(&start_sample.to_le_bytes());
    nonzero(twox_hash::XxHash3_64::oneshot_with_seed(0, &b) & !KIND_FLAC_MD5)
}

/// XXH3-64 of a whole file (side-file identity). Never `0`.
pub fn content_key(path: &Path) -> std::io::Result<u64> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path)?;
    let mut h = XxHash3_64::with_seed(0);
    let mut buf = vec![0u8; 1 << 18];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.write(&buf[..n]);
    }
    Ok(nonzero(h.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_core::SliceSource;

    #[test]
    fn buffered_reads_match_the_source_at_any_seek() {
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let mut inner = SliceSource::new(&data);
        let mut b = Buffered::new(&mut inner);
        let mut small = [0u8; 27];
        let mut big = vec![0u8; 100_000];
        for &(off, use_big) in &[
            (0u64, false),
            (10, false),
            (65_530, false),
            (3, true),
            (150_000, false),
            (40, false),
            (199_990, false),
        ] {
            b.seek(SeekFrom::Start(off)).unwrap();
            let o = off as usize;
            if use_big {
                b.read_exact(&mut big).unwrap();
                assert_eq!(&big[..], &data[o..o + big.len()]);
            } else {
                let n = small.len().min(data.len() - o);
                b.read_exact(&mut small[..n]).unwrap();
                assert_eq!(&small[..n], &data[o..o + n]);
            }
        }
        assert_eq!(b.seek(SeekFrom::Current(-5)).unwrap(), 199_995);
        assert_eq!(b.read(&mut small).unwrap(), 5);
        assert_eq!(b.read(&mut small).unwrap(), 0);
    }

    #[test]
    fn segment_keys_are_derived_from_the_image_key_and_the_start() {
        let k = segment_key(KIND_FLAC_MD5 | 5, 0);
        assert_ne!(k, 0);
        assert_eq!(k & KIND_FLAC_MD5, 0, "never the FLAC-MD5 kind");
        assert_eq!(k, segment_key(KIND_FLAC_MD5 | 5, 0), "deterministic");
        assert_ne!(k, segment_key(KIND_FLAC_MD5 | 5, 588));
        assert_ne!(k, segment_key(KIND_FLAC_MD5 | 6, 0));
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&7u64.to_le_bytes());
        b[8..].copy_from_slice(&9u64.to_le_bytes());
        let mut h = XxHash3_64::with_seed(0);
        h.write(&b);
        assert_eq!(segment_key(7, 9), nonzero(h.finish() & !KIND_FLAC_MD5));
        assert_eq!(segment_key(0, 9), 0, "no image key, no segment key");
    }

    #[test]
    fn md5_key_sets_the_kind_bit_and_keeps_63_bits() {
        assert_eq!(key_from_md5(&[0xFF; 16]), u64::MAX);
        assert_eq!(key_from_md5(&[0; 16]), KIND_FLAC_MD5);
        let mut m = [0u8; 16];
        m[7] = 1;
        assert_eq!(key_from_md5(&m), KIND_FLAC_MD5 | 1);
    }

    #[test]
    fn audio_key_hash_caps_the_read_and_folds_the_total_span() {
        let span = KEY_SPAN as usize;
        // Two sources identical for the first KEY_SPAN bytes, differing after.
        let a: Vec<u8> = (0..2 * span).map(|i| (i % 251) as u8).collect();
        let mut b = a.clone();
        for x in b[span..].iter_mut() {
            *x ^= 0xFF;
        }
        let whole = [(0u64, (2 * span) as u64)];
        let ka = hash_audio_regions_capped(&mut SliceSource::new(&a), &whole);
        let kb = hash_audio_regions_capped(&mut SliceSource::new(&b), &whole);
        assert_ne!(ka, 0);
        assert_eq!(ka, kb, "bytes past KEY_SPAN must not affect the key (cap)");
        assert_eq!(ka & KIND_FLAC_MD5, 0, "never the FLAC-MD5 kind");

        // Same leading prefix but a different total span keys apart.
        let longer: Vec<u8> = (0..2 * span + 64).map(|i| (i % 251) as u8).collect();
        let whole_longer = [(0u64, (2 * span + 64) as u64)];
        let kc = hash_audio_regions_capped(&mut SliceSource::new(&longer), &whole_longer);
        assert_ne!(ka, kc, "the total audio span is folded into the key");

        // A sub-cap region is hashed in full and is deterministic.
        let small = vec![1u8, 2, 3, 4, 5];
        let rs = [(0u64, 5u64)];
        assert_eq!(
            hash_audio_regions_capped(&mut SliceSource::new(&small), &rs),
            hash_audio_regions_capped(&mut SliceSource::new(&small), &rs),
        );
    }
}
