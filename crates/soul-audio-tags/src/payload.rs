//! The byte regions of a file that hold its ENCODED AUDIO, tag blocks excluded,
//! so a retag never changes them. The importer hashes them into the audio key.
//!
//! Rules: FLAC (also behind an ID3v2 prefix) = after the last metadata block to
//! the trailing tags; MP3 / ADTS / WavPack / unknown = after a leading ID3v2 to
//! before the trailing tags (ID3v1, APEv2, Lyrics3v2, any order); WAV `data`; AIFF `SSND` samples; DSF `data`; DFF `DSD `/`DST `; CAF
//! `data` (after the edit count); MP4 every top-level `mdat` payload; Ogg the
//! bodies of every page from the first page whose granule is neither 0 nor -1
//! (header packets — tags — carry granule 0 or -1); Matroska the frame data of
//! every SimpleBlock / Block in the `Cluster`s of the first `Segment` (block
//! headers and cluster timecodes excluded: a tag remux may re-time them; an
//! unknown-size cluster ends at the next top-level element).
//!
//! What this does NOT exclude: an MP3's Xing/LAME info frame is the first audio
//! frame and is hashed (a VBR-header fixer changes the key); in a chained Ogg
//! file only the first stream's header pages are skipped (later links' header
//! and tag pages are hashed).
//!
//! Zero-length regions are never reported. Hostile sizes saturate instead of
//! wrapping, so a malformed file ends the walk rather than panicking or looping.

use embedded_io::SeekFrom;
use soul_audio_core::SeekSource;

use crate::TagError;
use crate::locate::{self, Container, read_full};
use crate::util::read_exact;

fn read_at<S: SeekSource>(src: &mut S, off: u64, buf: &mut [u8]) -> Result<(), TagError> {
    src.seek(SeekFrom::Start(off)).map_err(|_| TagError::Io)?;
    read_exact(src, buf)
}

/// Visit `(offset, len)` of every audio region of `src` (`len` = file length),
/// in file order. Reads from offset 0 whatever the cursor position.
pub fn audio_regions<S: SeekSource>(
    src: &mut S,
    len: u64,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    let visit = &mut |o: u64, l: u64| {
        if l > 0 {
            visit(o, l);
        }
    };
    src.seek(SeekFrom::Start(0)).map_err(|_| TagError::Io)?;
    match locate::sniff(src)? {
        Container::Flac => flac(src, 0, len, visit),
        Container::Wav => chunks(src, len, 12, false, visit),
        Container::Aiff => chunks(src, len, 12, true, visit),
        Container::Dsf => dsf(src, len, visit),
        Container::Dff => dff(src, len, visit),
        Container::Caf => caf(src, len, visit),
        Container::Mp4 => mp4(src, len, visit),
        Container::Ogg => ogg(src, len, visit),
        Container::Matroska => matroska(src, len, visit),
        Container::Id3 | Container::Adts | Container::WavPack | Container::Unknown => {
            let start = id3v2_len(src)?;
            let mut magic = [0u8; 4];
            src.seek(SeekFrom::Start(start)).map_err(|_| TagError::Io)?;
            if read_full(src, &mut magic)? == 4 && &magic == b"fLaC" {
                return flac(src, start, len, visit); // an ID3v2-prefixed FLAC
            }
            let end = trailing_tags_start(src, start, len)?;
            if end > start {
                visit(start, end - start);
            }
            Ok(())
        }
    }
}

fn id3v2_len<S: SeekSource>(src: &mut S) -> Result<u64, TagError> {
    let mut h = [0u8; 10];
    src.seek(SeekFrom::Start(0)).map_err(|_| TagError::Io)?;
    if read_full(src, &mut h)? < 10 || &h[..3] != b"ID3" {
        return Ok(0);
    }
    let size = h[6..10]
        .iter()
        .fold(0u64, |a, &b| (a << 7) | u64::from(b & 0x7F));
    Ok(10 + size + if h[5] & 0x10 != 0 { 10 } else { 0 })
}

/// Where the trailing tags begin (`len` when there are none): ID3v1, APEv2
/// (with or without its header) and Lyrics3v2 are stripped from the end in any
/// order and number until none matches, never below `start`.
fn trailing_tags_start<S: SeekSource>(src: &mut S, start: u64, len: u64) -> Result<u64, TagError> {
    let mut end = len;
    loop {
        let room = end.saturating_sub(start);
        if room >= 128 {
            let mut t = [0u8; 3];
            read_at(src, end - 128, &mut t)?;
            if &t == b"TAG" {
                end -= 128;
                continue;
            }
        }
        if room >= 32 {
            let mut f = [0u8; 32];
            read_at(src, end - 32, &mut f)?;
            if &f[..8] == b"APETAGEX" {
                // Size counts the items + footer; a header (flag bit 31) adds 32.
                let size = u64::from(u32::from_le_bytes([f[12], f[13], f[14], f[15]]));
                let flags = u32::from_le_bytes([f[20], f[21], f[22], f[23]]);
                let total = size + if flags & 0x8000_0000 != 0 { 32 } else { 0 };
                if size >= 32 && total <= room {
                    end -= total;
                    continue;
                }
            }
        }
        if room >= 15 {
            // Lyrics3v2: "LYRICSBEGIN" ... then a 6-digit size and "LYRICS200".
            let mut f = [0u8; 15];
            read_at(src, end - 15, &mut f)?;
            if &f[6..] == b"LYRICS200" && f[..6].iter().all(u8::is_ascii_digit) {
                let n = f[..6]
                    .iter()
                    .fold(0u64, |a, &d| a * 10 + u64::from(d - b'0'));
                if n >= 11 && n + 15 <= room {
                    let mut b = [0u8; 11];
                    read_at(src, end - 15 - n, &mut b)?;
                    if &b == b"LYRICSBEGIN" {
                        end -= n + 15;
                        continue;
                    }
                }
            }
        }
        return Ok(end);
    }
}

/// FLAC whose `fLaC` magic sits at `base` (0, or after an ID3v2 prefix).
fn flac<S: SeekSource>(
    src: &mut S,
    base: u64,
    len: u64,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    let mut pos = base + 4;
    loop {
        let mut h = [0u8; 4];
        read_at(src, pos, &mut h)?;
        pos += 4 + u64::from(u32::from_be_bytes([0, h[1], h[2], h[3]]));
        if h[0] & 0x80 != 0 {
            break;
        }
        if pos >= len {
            return Err(TagError::Malformed);
        }
    }
    let end = trailing_tags_start(src, pos, len)?;
    if end > pos {
        visit(pos, end - pos);
    }
    Ok(())
}

/// RIFF (`le`) / IFF (`be`) chunk walk from `start`: WAV `data`, AIFF `SSND`.
fn chunks<S: SeekSource>(
    src: &mut S,
    len: u64,
    start: u64,
    big_endian: bool,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    let mut pos = start;
    while pos + 8 <= len {
        let mut h = [0u8; 8];
        read_at(src, pos, &mut h)?;
        let sz = [h[4], h[5], h[6], h[7]];
        let size = u64::from(if big_endian {
            u32::from_be_bytes(sz)
        } else {
            u32::from_le_bytes(sz)
        });
        let body = pos + 8;
        match (&h[..4], big_endian) {
            (b"data", false) => visit(body, size.min(len - body)),
            (b"SSND", true) if size >= 8 => {
                let mut o = [0u8; 4];
                read_at(src, body, &mut o)?;
                let offset = u64::from(u32::from_be_bytes(o));
                let start = body + 8 + offset;
                visit(start, (body + size).min(len).saturating_sub(start));
            }
            _ => {}
        }
        pos = body + size + (size & 1);
    }
    Ok(())
}

fn dsf<S: SeekSource>(
    src: &mut S,
    len: u64,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    let mut pos = 0u64;
    while pos.saturating_add(12) <= len {
        let mut h = [0u8; 12];
        read_at(src, pos, &mut h)?;
        let size = u64::from_le_bytes(h[4..12].try_into().expect("8 bytes"));
        if size < 12 {
            return Err(TagError::Malformed);
        }
        if &h[..4] == b"data" {
            visit(pos + 12, (size - 12).min(len - pos - 12));
            return Ok(());
        }
        pos = pos.saturating_add(size);
    }
    Ok(())
}

fn dff<S: SeekSource>(
    src: &mut S,
    len: u64,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    let mut pos = 16u64; // "FRM8" + u64 size + "DSD "
    while pos.saturating_add(12) <= len {
        let mut h = [0u8; 12];
        read_at(src, pos, &mut h)?;
        let size = u64::from_be_bytes(h[4..12].try_into().expect("8 bytes"));
        if &h[..4] == b"DSD " || &h[..4] == b"DST " {
            visit(pos + 12, size.min(len - pos - 12));
        }
        pos = (pos + 12).saturating_add(size).saturating_add(size & 1);
    }
    Ok(())
}

fn caf<S: SeekSource>(
    src: &mut S,
    len: u64,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    let mut pos = 8u64;
    while pos.saturating_add(12) <= len {
        let mut h = [0u8; 12];
        read_at(src, pos, &mut h)?;
        let raw = i64::from_be_bytes(h[4..12].try_into().expect("8 bytes"));
        let body = pos + 12;
        let size = u64::try_from(raw).unwrap_or(len - body); // -1 = to end of file
        if &h[..4] == b"data" && size >= 4 {
            visit(body + 4, (size - 4).min(len.saturating_sub(body + 4)));
        }
        pos = body.saturating_add(size);
    }
    Ok(())
}

fn mp4<S: SeekSource>(
    src: &mut S,
    len: u64,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    let mut pos = 0u64;
    while pos.saturating_add(8) <= len {
        let mut h = [0u8; 16];
        read_at(src, pos, &mut h[..8])?;
        let (size, hdr) = match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) {
            0 => (len - pos, 8),
            1 => {
                read_at(src, pos + 8, &mut h[8..16])?;
                (
                    u64::from_be_bytes(h[8..16].try_into().expect("8 bytes")),
                    16,
                )
            }
            s => (u64::from(s), 8),
        };
        if size < hdr {
            return Err(TagError::Malformed);
        }
        if &h[4..8] == b"mdat" {
            visit(pos + hdr, (size - hdr).min(len - pos - hdr));
        }
        pos = pos.saturating_add(size);
    }
    Ok(())
}

fn ogg<S: SeekSource>(
    src: &mut S,
    len: u64,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    let (mut pos, mut audio) = (0u64, false);
    let mut lacing = [0u8; 255];
    while pos + 27 <= len {
        let mut h = [0u8; 27];
        read_at(src, pos, &mut h)?;
        if &h[..4] != b"OggS" {
            break;
        }
        let granule = i64::from_le_bytes(h[6..14].try_into().expect("8 bytes"));
        let nseg = usize::from(h[26]);
        read_exact(src, &mut lacing[..nseg])?;
        let body: u64 = lacing[..nseg].iter().map(|&b| u64::from(b)).sum();
        audio |= granule != 0 && granule != -1;
        let start = pos + 27 + nseg as u64;
        if audio {
            visit(start, body.min(len.saturating_sub(start)));
        }
        pos = start + body;
    }
    Ok(())
}

/// An EBML variable-length integer at `pos`: `(value, byte length, all-ones)`.
/// `keep_marker` keeps the length marker bit (element ids do; sizes do not).
fn vint<S: SeekSource>(
    src: &mut S,
    pos: u64,
    keep_marker: bool,
) -> Result<(u64, u64, bool), TagError> {
    let mut b = [0u8; 8];
    read_at(src, pos, &mut b[..1])?;
    let n = b[0].leading_zeros() as usize + 1;
    if n > 8 {
        return Err(TagError::Malformed);
    }
    read_exact(src, &mut b[1..n])?;
    let mut v = u64::from(if keep_marker {
        b[0]
    } else {
        b[0] & 0xFFu8.checked_shr(n as u32).unwrap_or(0)
    });
    for &x in &b[1..n] {
        v = (v << 8) | u64::from(x);
    }
    let mask = u64::MAX >> (64 - 7 * n as u32);
    Ok((v, n as u64, !keep_marker && v & mask == mask))
}

/// Matroska top-level (Segment child) element ids, plus the EBML header and a
/// chained Segment: any of these ends an unknown-size Cluster.
fn is_top_level(id: u64) -> bool {
    matches!(
        id,
        0x114D_9B74 // SeekHead
            | 0x1549_A966 // Info
            | 0x1654_AE6B // Tracks
            | 0x1C53_BB6B // Cues
            | 0x1941_A469 // Attachments
            | 0x1043_A770 // Chapters
            | 0x1254_C367 // Tags
            | 0x1F43_B675 // Cluster
            | 0x1A45_DFA3 // EBML header
            | 0x1853_8067 // Segment
    )
}

/// Where an unknown-size element whose children start at `p` ends: at the
/// first top-level id, or `end` (also when a child's own size is unknown).
fn unknown_end<S: SeekSource>(src: &mut S, mut p: u64, end: u64) -> Result<u64, TagError> {
    while p < end {
        let (id, il, _) = vint(src, p, true)?;
        if is_top_level(id) {
            return Ok(p);
        }
        let (size, sl, unknown) = vint(src, p + il, false)?;
        if unknown {
            return Ok(end);
        }
        p = p + il + sl + size;
    }
    Ok(end)
}

/// Visit the frame data of every SimpleBlock / BlockGroup Block among the
/// Cluster children in `[p, end)`. Block headers (track, relative timecode,
/// flags) and the Cluster's Timecode / Position / PrevSize are skipped: a remux
/// that only rewrites tags may still re-time or move clusters.
fn cluster_frames<S: SeekSource>(
    src: &mut S,
    mut p: u64,
    end: u64,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    const SIMPLE_BLOCK: u64 = 0xA3;
    const BLOCK_GROUP: u64 = 0xA0;
    const BLOCK: u64 = 0xA1;
    while p < end {
        let (id, il, _) = vint(src, p, true)?;
        let (size, sl, unknown) = vint(src, p + il, false)?;
        if unknown {
            return Ok(()); // an unknown-size child: cannot find its end
        }
        let data = p + il + sl;
        let stop = (data + size).min(end);
        if id == SIMPLE_BLOCK {
            block_frame(src, data, stop, visit)?;
        } else if id == BLOCK_GROUP {
            let mut q = data;
            while q < stop {
                let (gid, gil, _) = vint(src, q, true)?;
                let (gsize, gsl, gunknown) = vint(src, q + gil, false)?;
                if gunknown {
                    break;
                }
                let gdata = q + gil + gsl;
                if gid == BLOCK {
                    block_frame(src, gdata, (gdata + gsize).min(stop), visit)?;
                }
                q = gdata + gsize;
            }
        }
        p = data + size;
    }
    Ok(())
}

/// A (Simple)Block body in `[data, stop)`: track number vint, i16 relative
/// timecode, flags byte, then the (possibly laced) frame data.
fn block_frame<S: SeekSource>(
    src: &mut S,
    data: u64,
    stop: u64,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    if data >= stop {
        return Ok(());
    }
    let (_, tl, _) = vint(src, data, false)?;
    let frames = data + tl + 3;
    if stop > frames {
        visit(frames, stop - frames);
    }
    Ok(())
}

fn matroska<S: SeekSource>(
    src: &mut S,
    len: u64,
    visit: &mut dyn FnMut(u64, u64),
) -> Result<(), TagError> {
    const SEGMENT: u64 = 0x1853_8067;
    const CLUSTER: u64 = 0x1F43_B675;
    let mut pos = 0u64;
    while pos < len {
        let (id, il, _) = vint(src, pos, true)?;
        let (size, sl, unknown) = vint(src, pos + il, false)?;
        let data = pos + il + sl;
        if id != SEGMENT {
            if unknown {
                return Ok(());
            }
            pos = data + size;
            continue;
        }
        let seg_end = if unknown { len } else { (data + size).min(len) };
        let mut p = data;
        while p < seg_end {
            let (cid, cil, _) = vint(src, p, true)?;
            let (csize, csl, cunknown) = vint(src, p + cil, false)?;
            let body = p + cil + csl;
            let next = if cunknown {
                if cid != CLUSTER {
                    return Ok(()); // an unknown-size non-cluster: cannot skip it
                }
                unknown_end(src, body, seg_end)?
            } else {
                (body + csize).min(seg_end)
            };
            if cid == CLUSTER {
                cluster_frames(src, body, next, visit)?;
            }
            p = next;
        }
        return Ok(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_core::SliceSource;
    use std::vec::Vec;

    fn audio_bytes(b: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        audio_regions(&mut SliceSource::new(b), b.len() as u64, &mut |o, l| {
            out.extend_from_slice(&b[o as usize..(o + l) as usize]);
        })
        .unwrap();
        out
    }

    fn flac(comment: &[u8], frames: &[u8]) -> Vec<u8> {
        let mut v = b"fLaC".to_vec();
        v.extend_from_slice(&[0x00, 0, 0, 34]);
        v.extend_from_slice(&[0u8; 34]);
        v.push(0x84); // VORBIS_COMMENT, last
        v.extend_from_slice(&(comment.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(comment);
        v.extend_from_slice(frames);
        v
    }

    #[test]
    fn flac_frames_survive_a_retag_and_an_id3v1_trailer() {
        let a = flac(b"short", b"FRAMES-0123456789");
        let mut b = flac(
            b"a much longer comment block after a retag",
            b"FRAMES-0123456789",
        );
        assert_eq!(audio_bytes(&a), b"FRAMES-0123456789");
        b.extend_from_slice(b"TAG");
        b.extend_from_slice(&[0u8; 125]);
        assert_eq!(audio_bytes(&b), b"FRAMES-0123456789");
    }

    fn id3v2(body_len: usize) -> Vec<u8> {
        let mut v = b"ID3\x04\x00\x00".to_vec();
        let n = body_len as u32;
        v.extend_from_slice(&[
            (n >> 21) as u8 & 0x7F,
            (n >> 14) as u8 & 0x7F,
            (n >> 7) as u8 & 0x7F,
            n as u8 & 0x7F,
        ]);
        v.extend_from_slice(&std::vec![0u8; body_len]);
        v
    }

    fn apev2_footer(items_len: u32) -> Vec<u8> {
        let mut f = b"APETAGEX".to_vec();
        f.extend_from_slice(&2000u32.to_le_bytes());
        f.extend_from_slice(&(items_len + 32).to_le_bytes()); // size incl. footer, excl. header
        f.extend_from_slice(&0u32.to_le_bytes()); // item count
        f.extend_from_slice(&0x8000_0000u32.to_le_bytes()); // has a header
        f.extend_from_slice(&[0u8; 8]);
        f
    }

    #[test]
    fn mp3_strips_id3v2_apev2_and_id3v1() {
        let frames = [0xFFu8, 0xFB, 0x90, 0x00, 1, 2, 3, 4];
        let mut a = id3v2(10);
        a.extend_from_slice(&frames);
        let mut b = id3v2(300);
        b.extend_from_slice(&frames);
        b.extend_from_slice(&[0u8; 32 + 7]); // APEv2 header + 7 bytes of items
        b.extend_from_slice(&apev2_footer(7));
        b.extend_from_slice(b"TAG");
        b.extend_from_slice(&[0u8; 125]);
        assert_eq!(audio_bytes(&a), frames);
        assert_eq!(audio_bytes(&b), frames);
    }

    fn riff(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut body = b"WAVE".to_vec();
        for (id, data) in chunks {
            body.extend_from_slice(*id);
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(data);
            if data.len() % 2 == 1 {
                body.push(0);
            }
        }
        let mut v = b"RIFF".to_vec();
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(&body);
        v
    }

    #[test]
    fn wav_hashes_only_the_data_chunk() {
        let a = riff(&[(b"fmt ", &[0u8; 16]), (b"data", b"PCMPCM")]);
        let b = riff(&[
            (b"fmt ", &[0u8; 16]),
            (b"LIST", b"INFOINAM\x05\x00\x00\x00title\x00"),
            (b"data", b"PCMPCM"),
        ]);
        assert_eq!(audio_bytes(&a), b"PCMPCM");
        assert_eq!(audio_bytes(&b), b"PCMPCM");
    }

    fn mp4(moov_len: usize) -> Vec<u8> {
        let mut v = std::vec![0, 0, 0, 16];
        v.extend_from_slice(b"ftypM4A \0\0\0\0");
        v.extend_from_slice(&((8 + moov_len) as u32).to_be_bytes());
        v.extend_from_slice(b"moov");
        v.extend_from_slice(&std::vec![0u8; moov_len]);
        v.extend_from_slice(&(8u32 + 5).to_be_bytes());
        v.extend_from_slice(b"mdat");
        v.extend_from_slice(b"AUDIO");
        v
    }

    #[test]
    fn mp4_hashes_mdat_payloads() {
        assert_eq!(audio_bytes(&mp4(20)), b"AUDIO");
        assert_eq!(audio_bytes(&mp4(900)), b"AUDIO");
    }

    fn ogg_page(granule: i64, seq: u32, body: &[u8]) -> Vec<u8> {
        let mut p = b"OggS\0\0".to_vec();
        p.extend_from_slice(&granule.to_le_bytes());
        p.extend_from_slice(&1u32.to_le_bytes()); // serial
        p.extend_from_slice(&seq.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes()); // crc (unchecked)
        p.push(1);
        p.push(body.len() as u8);
        p.extend_from_slice(body);
        p
    }

    #[test]
    fn ogg_skips_header_pages_and_ignores_sequence_numbers() {
        let mut a = ogg_page(0, 0, b"OpusHead");
        a.extend(ogg_page(0, 1, b"OpusTags short"));
        a.extend(ogg_page(960, 2, b"packet-1"));
        a.extend(ogg_page(-1, 3, b"continued"));
        let mut b = ogg_page(0, 0, b"OpusHead");
        b.extend(ogg_page(-1, 1, b"OpusTags much longer, spans"));
        b.extend(ogg_page(0, 2, b"pages"));
        b.extend(ogg_page(960, 3, b"packet-1"));
        b.extend(ogg_page(-1, 4, b"continued"));
        assert_eq!(audio_bytes(&a), b"packet-1continued");
        assert_eq!(audio_bytes(&b), b"packet-1continued");
    }

    /// A Cluster (known size, or unknown when `None`) holding a Timecode, a
    /// Position and the given children.
    fn mkv_cluster(timecode: u8, position: u8, children: &[u8], known: bool) -> Vec<u8> {
        let mut body = std::vec![0xE7, 0x81, timecode, 0xA7, 0x81, position];
        body.extend_from_slice(children);
        let mut c = std::vec![0x1F, 0x43, 0xB6, 0x75];
        c.push(if known { 0x80 | body.len() as u8 } else { 0xFF });
        c.extend_from_slice(&body);
        c
    }

    /// SimpleBlock: track 1 (`81`), relative timecode `rt`, flags `80`, frame.
    fn simple_block(rt: u8, frame: &[u8]) -> Vec<u8> {
        let mut b = std::vec![0xA3, 0x80 | (4 + frame.len()) as u8, 0x81, 0, rt, 0x80];
        b.extend_from_slice(frame);
        b
    }

    /// BlockGroup: a Block (track 1, timecode `rt`, flags 0) + a ReferenceBlock.
    fn block_group(rt: u8, frame: &[u8]) -> Vec<u8> {
        let mut blk = std::vec![0xA1, 0x80 | (4 + frame.len()) as u8, 0x81, 0, rt, 0];
        blk.extend_from_slice(frame);
        blk.extend_from_slice(&[0xFB, 0x81, 0x05]);
        let mut g = std::vec![0xA0, 0x80 | blk.len() as u8];
        g.extend_from_slice(&blk);
        g
    }

    fn mkv_children() -> Vec<u8> {
        let mut c = simple_block(0, b"abc");
        c.extend_from_slice(&block_group(20, b"de"));
        c
    }

    #[test]
    fn matroska_hashes_block_frames_only() {
        // EBML header (id 1A45DFA3, size 0x80|4), Segment (18538067, size 0x80|N):
        // a Tags element (1254C367) then a Cluster.
        let build = |tags: &[u8], timecode: u8, position: u8| {
            let cluster = mkv_cluster(timecode, position, &mkv_children(), true);
            let mut seg_body = std::vec![0x12, 0x54, 0xC3, 0x67, 0x80 | tags.len() as u8];
            seg_body.extend_from_slice(tags);
            seg_body.extend_from_slice(&cluster);
            let mut v = std::vec![0x1A, 0x45, 0xDF, 0xA3, 0x84, 0, 0, 0, 0];
            v.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80 | seg_body.len() as u8]);
            v.extend_from_slice(&seg_body);
            v
        };
        assert_eq!(audio_bytes(&build(b"t", 0, 10)), b"abcde");
        // A remux re-times clusters and moves them: timecode / position differ.
        assert_eq!(audio_bytes(&build(b"much longer tags", 7, 25)), b"abcde");
    }

    #[test]
    fn matroska_unknown_size_cluster_ends_at_the_next_top_level_element() {
        // A live-written file: unknown-size Segment and Clusters (size 0xFF),
        // then trailing Tags. The tags must not leak into the audio bytes.
        let build = |tags: &[u8]| {
            let mut v = std::vec![0x1A, 0x45, 0xDF, 0xA3, 0x80];
            v.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0xFF]);
            v.extend_from_slice(&mkv_cluster(0, 0, &simple_block(0, b"ab"), false));
            v.extend_from_slice(&mkv_cluster(1, 0, &simple_block(0, b"c"), false));
            v.extend_from_slice(&[0x12, 0x54, 0xC3, 0x67, 0x80 | tags.len() as u8]);
            v.extend_from_slice(tags);
            v
        };
        assert_eq!(audio_bytes(&build(b"t")), b"abc");
        assert_eq!(audio_bytes(&build(b"much longer tags")), b"abc");
    }

    #[test]
    fn hostile_sizes_neither_panic_nor_loop() {
        let mut dsf = b"DSD ".to_vec();
        dsf.extend_from_slice(&28u64.to_le_bytes());
        dsf.extend_from_slice(&[0u8; 16]);
        dsf.extend_from_slice(b"fmt ");
        dsf.extend_from_slice(&u64::MAX.to_le_bytes());
        let mut dff = b"FRM8".to_vec();
        dff.extend_from_slice(&0u64.to_be_bytes());
        dff.extend_from_slice(b"DSD FVER");
        dff.extend_from_slice(&u64::MAX.to_be_bytes());
        let mut mp4 = std::vec![0, 0, 0, 16];
        mp4.extend_from_slice(b"ftypM4A \0\0\0\0");
        mp4.extend_from_slice(&[0, 0, 0, 1]);
        mp4.extend_from_slice(b"free");
        mp4.extend_from_slice(&u64::MAX.to_be_bytes());
        let mut caf = b"caff\0\x01\0\0data".to_vec();
        caf.extend_from_slice(&10i64.to_be_bytes()); // declares more than the file holds
        for f in [&dsf, &dff, &mp4, &caf] {
            let mut n = 0;
            let _ = audio_regions(&mut SliceSource::new(f), f.len() as u64, &mut |_, l| {
                assert!(l > 0, "no empty regions");
                n += 1;
            });
            assert_eq!(n, 0);
        }
    }

    #[test]
    fn reads_from_the_start_whatever_the_cursor() {
        use embedded_io::Seek;
        let a = flac(b"c", b"FRAMES");
        let mut src = SliceSource::new(&a);
        src.seek(SeekFrom::Start(20)).unwrap();
        let mut got = Vec::new();
        audio_regions(&mut src, a.len() as u64, &mut |o, l| got.push((o, l))).unwrap();
        assert_eq!(got, [(a.len() as u64 - 6, 6)]);
    }

    #[test]
    fn matroska_eight_byte_sizes_parse() {
        // ffmpeg / mkvmerge write 8-byte (`01 ..`) EBML, Segment and Void sizes.
        let cluster = mkv_cluster(0, 0, &mkv_children(), true);
        let build = |void: usize, tags: &[u8]| {
            let mut seg = std::vec![0xEC, 0x01, 0, 0, 0, 0, 0, 0, void as u8];
            seg.extend_from_slice(&std::vec![0u8; void]);
            seg.extend_from_slice(&[0x12, 0x54, 0xC3, 0x67, 0x80 | tags.len() as u8]);
            seg.extend_from_slice(tags);
            seg.extend_from_slice(&cluster);
            // EBML header, 8-byte size 4: one EBMLVersion child (42 86 81 01).
            let mut v = std::vec![0x1A, 0x45, 0xDF, 0xA3, 0x01, 0, 0, 0, 0, 0, 0, 4];
            v.extend_from_slice(&[0x42, 0x86, 0x81, 0x01]);
            v.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0, 0, 0, 0, 0, 0]);
            v.push(seg.len() as u8);
            v.extend_from_slice(&seg);
            v
        };
        assert_eq!(audio_bytes(&build(3, b"t")), b"abcde");
        assert_eq!(audio_bytes(&build(40, b"much longer tags")), b"abcde");
    }

    fn apev2(items_len: usize) -> Vec<u8> {
        let mut t = b"APETAGEX".to_vec(); // header: same layout, bit 29 = "this is the header"
        t.extend_from_slice(&2000u32.to_le_bytes());
        t.extend_from_slice(&(items_len as u32 + 32).to_le_bytes());
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(&0xA000_0000u32.to_le_bytes());
        t.extend_from_slice(&[0u8; 8]);
        t.extend_from_slice(&std::vec![7u8; items_len]);
        t.extend_from_slice(&apev2_footer(items_len as u32));
        t
    }

    fn id3v1() -> Vec<u8> {
        let mut t = b"TAG".to_vec();
        t.extend_from_slice(&[b'x'; 125]);
        t
    }

    fn lyrics3v2(body: &[u8]) -> Vec<u8> {
        let mut t = b"LYRICSBEGIN".to_vec();
        t.extend_from_slice(body);
        let n = t.len();
        t.extend_from_slice(std::format!("{n:06}").as_bytes());
        t.extend_from_slice(b"LYRICS200");
        t
    }

    #[test]
    fn trailing_tags_strip_in_any_order() {
        let frames = [0xFFu8, 0xFB, 0x90, 0x00, 9, 8, 7, 6, 5];
        let tails: [Vec<Vec<u8>>; 4] = [
            std::vec![id3v1(), apev2(11)], // mutagen: APEv2 after ID3v1
            std::vec![apev2(5), id3v1()],  // classic: APEv2 then ID3v1
            std::vec![lyrics3v2(b"IND0000210"), id3v1()],
            std::vec![apev2(3), lyrics3v2(b"LYR00005hello"), id3v1(), apev2(9)],
        ];
        for tail in tails {
            let mut f = frames.to_vec();
            for t in &tail {
                f.extend_from_slice(t);
            }
            assert_eq!(audio_bytes(&f), frames);
            let mut g = id3v2(40);
            g.extend_from_slice(&f);
            assert_eq!(audio_bytes(&g), frames);
        }
    }

    #[test]
    fn id3v2_prefixed_flac_excludes_its_metadata_blocks() {
        let mut a = id3v2(20);
        a.extend_from_slice(&flac(b"short", b"FRAMES-42"));
        let mut b = id3v2(500);
        b.extend_from_slice(&flac(b"a retagged, much longer comment", b"FRAMES-42"));
        b.extend_from_slice(&id3v1());
        assert_eq!(audio_bytes(&a), b"FRAMES-42");
        assert_eq!(audio_bytes(&b), b"FRAMES-42");
    }
}
