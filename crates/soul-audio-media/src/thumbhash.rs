//! ThumbHash generation and the tiny blur-placeholder decode. Direct PORT of the app's
//! `app/src/media/disk.rs` `thumbhash_of` / `placeholder_rgba` (see `git -C
//! D:/dev/soulaudio/ng-mainmerge show origin/main:app/src/media/disk.rs`).
//!
//! Ported ahead of its consumers: nothing in this crate calls into this module yet (Tasks
//! 9/15 wire it into the disk cache / `MediaStore`). Until then each function below is
//! reachable only from `#[cfg(test)]`, so each carries its own `#[allow(dead_code)]` rather
//! than a module-wide allow (only two functions here; scoping the allow per-item keeps future
//! genuinely-dead code from hiding behind it).

/// Compute a ThumbHash (~23 bytes) from straight-alpha (non-premultiplied) RGBA. The
/// `thumbhash` crate refuses an image larger than 100px per side, so the caller passes an
/// already-downscaled thumb (see `MediaCache::persist_thumb`).
#[allow(dead_code)]
pub(crate) fn thumbhash_of(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    thumbhash::rgba_to_thumb_hash(w as usize, h as usize, rgba)
}

/// Decode a ThumbHash back to a tiny RGBA (~32px long edge), the instant blurred
/// placeholder. Returns `None` for a hash the crate cannot parse (e.g. a corrupt sidecar).
#[allow(dead_code)]
pub(crate) fn placeholder_rgba(hash: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    // The crate indexes the first few header bytes unconditionally; guard the obvious
    // too-short case so a truncated hash is a miss, never a panic.
    if hash.len() < 5 {
        return None;
    }
    let (w, h, rgba) = thumbhash::thumb_hash_to_rgba(hash).ok()?;
    Some((w as u32, h as u32, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbhash_of_produces_a_non_empty_hash_for_a_16x16_rgba() {
        let (w, h) = (16u32, 16u32);
        let rgba: Vec<u8> = vec![0u8; (w * h * 4) as usize];
        let hash = thumbhash_of(&rgba, w, h);
        assert!(!hash.is_empty(), "thumbhash should be non-empty");
    }

    #[test]
    fn placeholder_rgba_decodes_a_hash_back_to_a_consistent_rgba_buffer() {
        let (w, h) = (16u32, 16u32);
        let rgba: Vec<u8> = vec![0u8; (w * h * 4) as usize];
        let hash = thumbhash_of(&rgba, w, h);
        let (pw, ph, prgba) = placeholder_rgba(&hash).expect("decodes");
        assert_eq!(prgba.len(), (pw as usize) * (ph as usize) * 4);
    }

    #[test]
    fn placeholder_rgba_returns_none_for_a_too_short_hash() {
        assert!(placeholder_rgba(&[0u8; 3]).is_none());
    }
}
