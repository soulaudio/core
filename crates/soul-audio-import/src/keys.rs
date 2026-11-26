//! Content identity keys: a track's **audio key** (survives renames, moves and
//! retags) and a side file's **content key**. Bit 63 of an audio key says which
//! kind it is; `0` means "no key".

use core::hash::Hasher;
use std::path::Path;

use embedded_io::SeekFrom;
use soul_audio_core::SeekSource;
use soul_audio_tags::StreamFacts;
use twox_hash::XxHash3_64;

/// Bit 63 set: the key is the first 8 bytes of the FLAC STREAMINFO MD5.
pub const KIND_FLAC_MD5: u64 = 1 << 63;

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
/// give every such file the same key).
pub(crate) fn audio_key<S: SeekSource>(src: &mut S, len: u64, facts: &StreamFacts) -> u64 {
    if let Some(md5) = &facts.flac_md5 {
        return key_from_md5(md5);
    }
    let mut regions: Vec<(u64, u64)> = Vec::new();
    let found = soul_audio_tags::payload::audio_regions(src, len, &mut |o, l| regions.push((o, l)));
    if found.is_err() || regions.is_empty() {
        return 0;
    }
    let mut h = XxHash3_64::with_seed(0);
    let mut buf = vec![0u8; 1 << 18];
    for (off, mut left) in regions {
        if src.seek(SeekFrom::Start(off)).is_err() {
            return 0;
        }
        while left > 0 {
            let n = usize::try_from(left).map_or(buf.len(), |l| l.min(buf.len()));
            if src.read_exact(&mut buf[..n]).is_err() {
                return 0;
            }
            h.write(&buf[..n]);
            left -= n as u64;
        }
    }
    nonzero(h.finish() & !KIND_FLAC_MD5)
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

    #[test]
    fn md5_key_sets_the_kind_bit_and_keeps_63_bits() {
        assert_eq!(key_from_md5(&[0xFF; 16]), u64::MAX);
        assert_eq!(key_from_md5(&[0; 16]), KIND_FLAC_MD5);
        let mut m = [0u8; 16];
        m[7] = 1;
        assert_eq!(key_from_md5(&m), KIND_FLAC_MD5 | 1);
    }
}
