//! The core-owned, versioned byte format of a persisted [`Identity`]
//! ([`Identity::encode`] / [`Identity::decode`]).
//!
//! The identity is the one piece of scan state that must never be lost or
//! misread (user data hangs off its uids), so its bytes are owned here, next
//! to the schema history, instead of by whichever serde format a head picks:
//! a non-self-describing format cannot add a defaulted field, and a
//! self-describing one is several times larger at 1M tracks.
//!
//! Layout (integers little-endian):
//!
//! ```text
//! magic    8 B   "SOULIDTY"
//! version  u32   IDENTITY_VERSION of the body (fixed position in every version)
//! -- v1 --
//! len      u64   body length in bytes
//! check    u64   XXH3-64 (seed 0) of the body
//! body     len B
//! ```
//!
//! The header itself is not checksummed: a damaged magic reads as
//! [`IdentityDecodeError::NotAnIdentity`], a damaged version as
//! `NewerVersion` / `UnknownVersion` (so a head keeps the bytes rather than
//! discarding them), a damaged length or checksum as `Corrupt`.
//!
//! v1 body: varints (LEB128) for counts and integers, except the audio keys
//! (random 64-bit values: fixed 8 B); strings are `varint len + UTF-8`; paths
//! are `tag u8 + varint len + bytes` (tag 0 = UTF-8, 1 = Windows UTF-16 units
//! (2 B each), 2 = Unix raw bytes), so a non-UTF-8 path round-trips on the
//! platform that wrote it. Live tracks are written in path order, so the
//! same identity always encodes to the same bytes (a head can skip a write
//! when nothing changed).
//!
//! ```text
//! source_uid, next_uid, max_issued
//! n_tracks, n x { path, uid, album_uid, audio_key 8B, duration_ms, mbid,
//!                 title, artist, album,
//!                 n_segments, n x { uid, start_sample, cue_track u8,
//!                                   duration_ms, title, artist } }
//! n_ghosts, n x { uid, album_uid, audio_key 8B, duration_ms, mbid, path,
//!                 missing_since_s, reason u8, title, artist, album,
//!                 cue_track (0 = none | 1 + u8), image_key 8B }
//! n_moves,  n x { old, new }
//! ```
//!
//! **Versioning** (rules at [`IDENTITY_VERSION`]). [`Identity::decode`]
//! reads every version it knows and migrates it to the current schema; a
//! version newer than [`IDENTITY_VERSION`] (or one never written) is an
//! error, never a silent discard. `testdata/identity-v1.bin` pins the v1
//! bytes.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::PathBuf;

use soul_audio_catalog::GhostReason;
use twox_hash::XxHash3_64;

use crate::{Ghost, IDENTITY_VERSION, Identity, SegmentIdentity, TrackIdentity};

/// The first 8 bytes of every encoded identity.
pub const IDENTITY_MAGIC: [u8; 8] = *b"SOULIDTY";

/// Magic + version: the part of the header every version shares.
const PREFIX_LEN: usize = 12;
/// The v1 header: prefix + body length + checksum.
const V1_HEADER_LEN: usize = PREFIX_LEN + 16;

/// Why [`Identity::decode`] refused its input. Every variant means "this is
/// not an identity this build can use": the identity is gone for this run
/// (never patched together from other state), but a head should keep the
/// bytes aside (back them up rather than overwrite them), above all for
/// [`NewerVersion`](Self::NewerVersion), which a newer build still reads.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IdentityDecodeError {
    /// Too short for the header, or the magic is wrong (not an identity).
    NotAnIdentity,
    /// Written by a newer build ([`IDENTITY_VERSION`] `found` >
    /// `supported`): upgrade to read it.
    NewerVersion { found: u32, supported: u32 },
    /// A version number no build ever wrote (`0`).
    UnknownVersion(u32),
    /// The body is truncated, extended or fails its checksum.
    Corrupt,
    /// The checksum matched but the body does not parse (a bug, or crafted
    /// input): what was wrong.
    Malformed(&'static str),
}

impl fmt::Display for IdentityDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnIdentity => f.write_str("not a library identity file"),
            Self::NewerVersion { found, supported } => write!(
                f,
                "library identity version {found} is newer than this build supports ({supported})"
            ),
            Self::UnknownVersion(v) => write!(f, "unknown library identity version {v}"),
            Self::Corrupt => f.write_str("library identity is truncated or corrupt"),
            Self::Malformed(what) => write!(f, "malformed library identity: {what}"),
        }
    }
}

impl std::error::Error for IdentityDecodeError {}

impl Identity {
    /// Encode this identity in the current [`IDENTITY_VERSION`] format (see
    /// the module docs). Deterministic: equal identities encode to equal
    /// bytes. Persist the result atomically and durably (temp file, fsync,
    /// rename) before publishing a bake that carries its uids.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let body = self.encode_body_v1();
        let mut out = Vec::with_capacity(V1_HEADER_LEN + body.len());
        out.extend_from_slice(&IDENTITY_MAGIC);
        out.extend_from_slice(&IDENTITY_VERSION.to_le_bytes());
        out.extend_from_slice(&(body.len() as u64).to_le_bytes());
        out.extend_from_slice(&XxHash3_64::oneshot_with_seed(0, &body).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// Decode bytes written by [`Self::encode`] of this or any older build,
    /// migrating older versions to the current schema. Never panics, and
    /// allocates no more than the input can describe.
    ///
    /// # Errors
    /// [`IdentityDecodeError`]: not an identity, a newer (or never written)
    /// version, or truncated / corrupt / malformed input.
    pub fn decode(bytes: &[u8]) -> Result<Identity, IdentityDecodeError> {
        let (magic, rest) = bytes
            .split_first_chunk::<8>()
            .ok_or(IdentityDecodeError::NotAnIdentity)?;
        if *magic != IDENTITY_MAGIC {
            return Err(IdentityDecodeError::NotAnIdentity);
        }
        let (version, rest) = rest
            .split_first_chunk::<4>()
            .ok_or(IdentityDecodeError::NotAnIdentity)?;
        match u32::from_le_bytes(*version) {
            v if v > IDENTITY_VERSION => Err(IdentityDecodeError::NewerVersion {
                found: v,
                supported: IDENTITY_VERSION,
            }),
            // The current version. An older one gets its own arm here,
            // decoding its body and migrating the result.
            1 => decode_body_v1(checked_body_v1(rest)?),
            v => Err(IdentityDecodeError::UnknownVersion(v)),
        }
    }

    /// The v1 body. FROZEN with [`decode_body_v1`]: every struct is
    /// destructured exhaustively, so a new field fails to compile here (and
    /// in the decoder's struct literals) until it gets a new version.
    fn encode_body_v1(&self) -> Vec<u8> {
        let Identity {
            source_uid,
            next_uid,
            tracks,
            ghosts,
            moves_log,
            max_issued,
        } = self;
        let mut w = Writer(Vec::with_capacity(64 + tracks.len() * 96));
        w.varint(*source_uid);
        w.varint(u64::from(*next_uid));
        w.varint(u64::from(*max_issued));

        // Raw OS-string order: cheap (byte compare) and deterministic.
        // `Path::cmp` (component-wise) was most of the encode time at 1M.
        let mut tracks: Vec<_> = tracks.iter().collect();
        tracks.sort_unstable_by(|a, b| a.0.as_os_str().cmp(b.0.as_os_str()));
        w.varint(tracks.len() as u64);
        for (path, t) in tracks {
            let TrackIdentity {
                uid,
                album_uid,
                audio_key,
                duration_ms,
                mbid,
                title,
                artist,
                album,
                segments,
            } = t;
            w.path(path);
            w.varint(u64::from(*uid));
            w.varint(u64::from(*album_uid));
            w.fixed(*audio_key);
            w.varint(u64::from(*duration_ms));
            w.str(mbid);
            w.str(title);
            w.str(artist);
            w.str(album);
            w.varint(segments.len() as u64);
            for seg in segments {
                let SegmentIdentity {
                    uid,
                    start_sample,
                    cue_track,
                    duration_ms,
                    title,
                    artist,
                } = seg;
                w.varint(u64::from(*uid));
                w.varint(*start_sample);
                w.0.push(*cue_track);
                w.varint(u64::from(*duration_ms));
                w.str(title);
                w.str(artist);
            }
        }

        w.varint(ghosts.len() as u64);
        for g in ghosts {
            let Ghost {
                uid,
                album_uid,
                audio_key,
                duration_ms,
                mbid,
                path,
                missing_since_s,
                reason,
                title,
                artist,
                album,
                cue_track,
                image_key,
            } = g;
            w.varint(u64::from(*uid));
            w.varint(u64::from(*album_uid));
            w.fixed(*audio_key);
            w.varint(u64::from(*duration_ms));
            w.str(mbid);
            w.path(path);
            w.varint(u64::from(*missing_since_s));
            w.0.push(*reason as u8);
            w.str(title);
            w.str(artist);
            w.str(album);
            match cue_track {
                None => w.0.push(0),
                Some(n) => w.0.extend_from_slice(&[1, *n]),
            }
            w.fixed(*image_key);
        }

        w.varint(moves_log.len() as u64);
        for (old, new) in moves_log {
            w.str(old);
            w.str(new);
        }
        w.0
    }
}

/// The v1 body after the version: length and checksum verified.
fn checked_body_v1(rest: &[u8]) -> Result<&[u8], IdentityDecodeError> {
    let (len, rest) = rest
        .split_first_chunk::<8>()
        .ok_or(IdentityDecodeError::Corrupt)?;
    let (check, body) = rest
        .split_first_chunk::<8>()
        .ok_or(IdentityDecodeError::Corrupt)?;
    if u64::from_le_bytes(*len) != body.len() as u64
        || u64::from_le_bytes(*check) != XxHash3_64::oneshot_with_seed(0, body)
    {
        return Err(IdentityDecodeError::Corrupt);
    }
    Ok(body)
}

/// Minimum encoded sizes of one element (every field at its shortest), to
/// cap pre-allocations by what the remaining input can actually hold.
/// Track: path 2 + uid 1 + album 1 + key 8 + dur 1 + 4 strings + n_segs 1.
const MIN_TRACK: usize = 18;
/// Segment: uid 1 + start 1 + cue 1 + dur 1 + 2 strings.
const MIN_SEGMENT: usize = 6;
/// Ghost: ids 2 + key 8 + dur 1 + mbid 1 + path 2 + since 1 + reason 1 +
/// 3 strings + cue 1 + image key 8.
const MIN_GHOST: usize = 28;
/// Move: 2 strings.
const MIN_MOVE: usize = 2;

/// The v1 body reader. FROZEN: once a v2 exists this stays exactly as is
/// (v1 files are read by it and migrated), so never change it in place.
fn decode_body_v1(body: &[u8]) -> Result<Identity, IdentityDecodeError> {
    let mut r = Reader(body);
    let source_uid = r.varint()?;
    let next_uid = r.u32()?;
    let max_issued = r.u32()?;

    let n = r.count()?;
    let mut tracks = HashMap::with_capacity(r.cap(n, MIN_TRACK));
    for _ in 0..n {
        let path = r.path()?;
        let uid = r.u32()?;
        let album_uid = r.u32()?;
        let audio_key = r.fixed()?;
        let duration_ms = r.u32()?;
        let mbid = r.string()?;
        let title = r.string()?;
        let artist = r.string()?;
        let album = r.string()?;
        let n_segs = r.count()?;
        let mut segments = Vec::with_capacity(r.cap(n_segs, MIN_SEGMENT));
        for _ in 0..n_segs {
            segments.push(SegmentIdentity {
                uid: r.u32()?,
                start_sample: r.varint()?,
                cue_track: r.byte()?,
                duration_ms: r.u32()?,
                title: r.string()?,
                artist: r.string()?,
            });
        }
        let t = TrackIdentity {
            uid,
            album_uid,
            audio_key,
            duration_ms,
            mbid,
            title,
            artist,
            album,
            segments,
        };
        if tracks.insert(path, t).is_some() {
            return Err(IdentityDecodeError::Malformed("duplicate track path"));
        }
    }

    let n = r.count()?;
    let mut ghosts = Vec::with_capacity(r.cap(n, MIN_GHOST));
    for _ in 0..n {
        ghosts.push(Ghost {
            uid: r.u32()?,
            album_uid: r.u32()?,
            audio_key: r.fixed()?,
            duration_ms: r.u32()?,
            mbid: r.string()?,
            path: r.path()?,
            missing_since_s: r.u32()?,
            reason: GhostReason::from_u8(r.byte()?)
                .ok_or(IdentityDecodeError::Malformed("unknown ghost reason"))?,
            title: r.string()?,
            artist: r.string()?,
            album: r.string()?,
            cue_track: match r.byte()? {
                0 => None,
                1 => Some(r.byte()?),
                _ => return Err(IdentityDecodeError::Malformed("bad cue track flag")),
            },
            image_key: r.fixed()?,
        });
    }

    let n = r.count()?;
    let mut moves_log = VecDeque::with_capacity(r.cap(n, MIN_MOVE));
    for _ in 0..n {
        moves_log.push_back((r.string()?, r.string()?));
    }

    if !r.0.is_empty() {
        return Err(IdentityDecodeError::Malformed("trailing bytes"));
    }
    Ok(Identity {
        source_uid,
        next_uid,
        tracks,
        ghosts,
        moves_log,
        max_issued,
    })
}

/// Path encodings (the tag byte before a path).
const PATH_UTF8: u8 = 0;
const PATH_WIDE: u8 = 1;
const PATH_BYTES: u8 = 2;

struct Writer(Vec<u8>);

impl Writer {
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push((v as u8) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }
    fn fixed(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.varint(b.len() as u64);
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    fn path(&mut self, p: &std::path::Path) {
        if let Some(s) = p.to_str() {
            self.0.push(PATH_UTF8);
            self.str(s);
            return;
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let units: Vec<u16> = p.as_os_str().encode_wide().collect();
            self.0.push(PATH_WIDE);
            self.varint(units.len() as u64);
            for u in units {
                self.0.extend_from_slice(&u.to_le_bytes());
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            self.0.push(PATH_BYTES);
            self.bytes(p.as_os_str().as_bytes());
        }
        #[cfg(not(any(windows, unix)))]
        {
            // No raw OS-string access here; the lossy form is the best there is.
            self.0.push(PATH_UTF8);
            self.str(&p.to_string_lossy());
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], IdentityDecodeError> {
        if n > self.0.len() {
            return Err(IdentityDecodeError::Malformed("truncated body"));
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    fn byte(&mut self) -> Result<u8, IdentityDecodeError> {
        Ok(self.take(1)?[0])
    }
    fn varint(&mut self) -> Result<u64, IdentityDecodeError> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            let bits = u64::from(b & 0x7f);
            if shift == 63 && bits > 1 {
                return Err(IdentityDecodeError::Malformed("varint overflow"));
            }
            v |= bits << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(IdentityDecodeError::Malformed("varint overflow"))
    }
    fn u32(&mut self) -> Result<u32, IdentityDecodeError> {
        u32::try_from(self.varint()?).map_err(|_| IdentityDecodeError::Malformed("u32 overflow"))
    }
    fn fixed(&mut self) -> Result<u64, IdentityDecodeError> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }
    /// A length or element count. Every element takes at least one byte, so
    /// a count larger than what is left is malformed. Pre-allocations are
    /// capped further by [`Self::cap`].
    fn count(&mut self) -> Result<usize, IdentityDecodeError> {
        usize::try_from(self.varint()?)
            .ok()
            .filter(|&n| n <= self.0.len())
            .ok_or(IdentityDecodeError::Malformed("count past the end"))
    }
    /// A safe capacity for `n` elements of at least `min` encoded bytes each:
    /// never more than the remaining input can hold, so a crafted count
    /// cannot make the decoder allocate far beyond the input size.
    fn cap(&self, n: usize, min: usize) -> usize {
        n.min(self.0.len() / min)
    }
    fn string(&mut self) -> Result<String, IdentityDecodeError> {
        let n = self.count()?;
        let b = self.take(n)?;
        String::from_utf8(b.to_vec()).map_err(|_| IdentityDecodeError::Malformed("invalid UTF-8"))
    }
    fn path(&mut self) -> Result<PathBuf, IdentityDecodeError> {
        match self.byte()? {
            PATH_UTF8 => Ok(PathBuf::from(self.string()?)),
            PATH_WIDE => {
                let n = self.count()?;
                let b = self.take(
                    n.checked_mul(2)
                        .ok_or(IdentityDecodeError::Malformed("count past the end"))?,
                )?;
                let units: Vec<u16> = b
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                wide_path(&units)
            }
            PATH_BYTES => {
                let n = self.count()?;
                let b = self.take(n)?.to_vec();
                bytes_path(b)
            }
            _ => Err(IdentityDecodeError::Malformed("unknown path encoding")),
        }
    }
}

#[cfg(windows)]
#[allow(clippy::unnecessary_wraps)] // the other platforms' twin can fail
fn wide_path(units: &[u16]) -> Result<PathBuf, IdentityDecodeError> {
    use std::os::windows::ffi::OsStringExt;
    Ok(PathBuf::from(std::ffi::OsString::from_wide(units)))
}

#[cfg(not(windows))]
fn wide_path(_: &[u16]) -> Result<PathBuf, IdentityDecodeError> {
    Err(IdentityDecodeError::Malformed(
        "a Windows path in an identity read on another platform",
    ))
}

#[cfg(unix)]
#[allow(clippy::unnecessary_wraps)] // the other platforms' twin can fail
fn bytes_path(b: Vec<u8>) -> Result<PathBuf, IdentityDecodeError> {
    use std::os::unix::ffi::OsStringExt;
    Ok(PathBuf::from(std::ffi::OsString::from_vec(b)))
}

#[cfg(not(unix))]
#[allow(clippy::needless_pass_by_value)] // the unix twin consumes it
fn bytes_path(_: Vec<u8>) -> Result<PathBuf, IdentityDecodeError> {
    Err(IdentityDecodeError::Malformed(
        "a Unix path in an identity read on another platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An identity using every field: an image with segments, a virtual and
    /// a whole-file ghost, a move log, extreme values.
    fn full() -> Identity {
        let mut tracks = HashMap::new();
        tracks.insert(
            PathBuf::from("D:/m/A/a.flac"),
            TrackIdentity {
                uid: 1,
                album_uid: 2,
                audio_key: u64::MAX,
                duration_ms: u32::MAX,
                mbid: "5b11f4ce-a62d-471e-81fc-a69a8278c7da".into(),
                title: "Tïtle ✓".into(),
                artist: "Ärtist".into(),
                album: String::new(),
                segments: Vec::new(),
            },
        );
        tracks.insert(
            PathBuf::from("D:/m/B/image.flac"),
            TrackIdentity {
                uid: 0,
                album_uid: 3,
                audio_key: 0x8000_0000_0000_0001,
                duration_ms: 3_600_000,
                segments: vec![
                    SegmentIdentity {
                        uid: 4,
                        start_sample: 0,
                        cue_track: 1,
                        duration_ms: 1000,
                        title: "One".into(),
                        artist: "X".into(),
                    },
                    SegmentIdentity {
                        uid: u32::MAX - 1,
                        start_sample: u64::MAX,
                        cue_track: 255,
                        duration_ms: 0,
                        title: String::new(),
                        artist: String::new(),
                    },
                ],
                ..TrackIdentity::default()
            },
        );
        let ghost = |uid, cue_track, reason| Ghost {
            uid,
            album_uid: 2,
            audio_key: 7,
            duration_ms: 5,
            mbid: String::new(),
            path: PathBuf::from("D:/m/gone.flac"),
            missing_since_s: u32::MAX,
            reason,
            title: "t".into(),
            artist: "a".into(),
            album: "b".into(),
            cue_track,
            image_key: u64::MAX,
        };
        Identity {
            source_uid: u64::MAX,
            next_uid: 10,
            tracks,
            ghosts: vec![
                ghost(8, None, GhostReason::Missing),
                ghost(9, Some(0), GhostReason::Unreadable),
            ],
            moves_log: [("a/x.flac".to_owned(), "b/x.flac".to_owned())].into(),
            max_issued: u32::MAX - 1,
        }
    }

    #[test]
    fn every_field_round_trips() {
        let id = full();
        assert_eq!(Identity::decode(&id.encode()).unwrap(), id);
    }

    #[cfg(windows)]
    #[test]
    fn a_non_utf8_windows_path_round_trips() {
        use std::os::windows::ffi::OsStringExt;
        // An unpaired surrogate: a valid NTFS name that is not UTF-8.
        let odd = PathBuf::from(std::ffi::OsString::from_wide(&[
            u16::from(b'D'),
            u16::from(b':'),
            u16::from(b'/'),
            0xD800,
            u16::from(b'x'),
        ]));
        assert!(odd.to_str().is_none());
        let mut id = full();
        id.tracks.insert(odd.clone(), TrackIdentity::default());
        id.ghosts[0].path = odd;
        assert_eq!(Identity::decode(&id.encode()).unwrap(), id);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_unix_path_round_trips() {
        use std::os::unix::ffi::OsStringExt;
        let odd = PathBuf::from(std::ffi::OsString::from_vec(b"/m/\xff.flac".to_vec()));
        let mut id = full();
        id.tracks.insert(odd.clone(), TrackIdentity::default());
        id.ghosts[0].path = odd;
        assert_eq!(Identity::decode(&id.encode()).unwrap(), id);
    }

    /// The body parser behind the checksum (crafted or buggy input that
    /// passes it): mutations and noise never panic.
    #[test]
    fn the_body_parser_never_panics() {
        let body = full().encode_body_v1();
        assert_eq!(decode_body_v1(&body).unwrap(), full());
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for round in 0..20_000u32 {
            let mut b = body.clone();
            let n = b.len() as u64;
            match round % 3 {
                0 => {
                    for _ in 0..=next() % 4 {
                        let i = (next() % n) as usize;
                        b[i] = next() as u8;
                    }
                }
                1 => b.truncate((next() % n) as usize),
                _ => b = (0..next() % 256).map(|_| next() as u8).collect(),
            }
            let _ = decode_body_v1(&b);
        }
        // Each truncation of the body is an error (never a shorter identity).
        for len in 0..body.len() {
            assert!(decode_body_v1(&body[..len]).is_err(), "len {len}");
        }
    }

    #[test]
    fn crafted_bodies_are_malformed_not_panics_or_huge_allocations() {
        let mut w = Writer(Vec::new());
        w.varint(1);
        w.varint(2);
        w.varint(3);
        w.varint(u64::MAX); // a track count no input can hold
        assert_eq!(
            decode_body_v1(&w.0),
            Err(IdentityDecodeError::Malformed("count past the end"))
        );
        // An 11-byte varint / a value past u64.
        let over = [0xffu8; 11];
        assert!(decode_body_v1(&over).is_err());
        let mut w = Writer(Vec::new());
        w.varint(1);
        w.varint(u64::from(u32::MAX) + 1); // next_uid past u32
        assert_eq!(
            decode_body_v1(&w.0),
            Err(IdentityDecodeError::Malformed("u32 overflow"))
        );
        // A trailing byte after a complete body.
        let mut b = Identity::default().encode_body_v1();
        b.push(0);
        assert_eq!(
            decode_body_v1(&b),
            Err(IdentityDecodeError::Malformed("trailing bytes"))
        );
    }
    /// The identity in `testdata/identity-v1.bin`. FROZEN: never edit it
    /// (nor the file) — it pins that every v1 identity ever written still
    /// decodes. A schema change adds a v2 fixture next to it.
    fn golden_v1() -> Identity {
        let mut tracks = HashMap::new();
        tracks.insert(
            PathBuf::from("D:/m/A/a.flac"),
            TrackIdentity {
                uid: 1,
                album_uid: 2,
                audio_key: u64::MAX,
                duration_ms: u32::MAX,
                mbid: "5b11f4ce-a62d-471e-81fc-a69a8278c7da".into(),
                title: "Tïtle ✓".into(),
                artist: "Ärtist".into(),
                album: String::new(),
                segments: Vec::new(),
            },
        );
        tracks.insert(
            PathBuf::from("D:/m/B/image.flac"),
            TrackIdentity {
                uid: 0,
                album_uid: 3,
                audio_key: 0x8000_0000_0000_0001,
                duration_ms: 3_600_000,
                segments: vec![
                    SegmentIdentity {
                        uid: 4,
                        start_sample: 0,
                        cue_track: 1,
                        duration_ms: 1000,
                        title: "One".into(),
                        artist: "X".into(),
                    },
                    SegmentIdentity {
                        uid: u32::MAX - 1,
                        start_sample: u64::MAX,
                        cue_track: 255,
                        duration_ms: 0,
                        title: String::new(),
                        artist: String::new(),
                    },
                ],
                ..TrackIdentity::default()
            },
        );
        let ghost = |uid, cue_track, reason| Ghost {
            uid,
            album_uid: 2,
            audio_key: 7,
            duration_ms: 5,
            mbid: String::new(),
            path: PathBuf::from("D:/m/gone.flac"),
            missing_since_s: u32::MAX,
            reason,
            title: "t".into(),
            artist: "a".into(),
            album: "b".into(),
            cue_track,
            image_key: u64::MAX,
        };
        Identity {
            source_uid: u64::MAX,
            next_uid: 10,
            tracks,
            ghosts: vec![
                ghost(8, None, GhostReason::Missing),
                ghost(9, Some(0), GhostReason::Unreadable),
            ],
            moves_log: [("a/x.flac".to_owned(), "b/x.flac".to_owned())].into(),
            max_issued: u32::MAX - 1,
        }
    }

    fn golden_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/identity-v1.bin")
    }

    /// v1 bytes from an earlier build decode to the same identity forever,
    /// and the current encoder still writes exactly those bytes (any change to
    /// the v1 body layout must bump `IDENTITY_VERSION` instead).
    #[test]
    fn the_golden_v1_identity_decodes_forever() {
        let bytes = std::fs::read(golden_path()).expect("testdata/identity-v1.bin");
        assert_eq!(&bytes[8..12], &1u32.to_le_bytes(), "a v1 file");
        assert_eq!(Identity::decode(&bytes).unwrap(), golden_v1());
        assert_eq!(
            golden_v1().encode(),
            bytes,
            "the v1 layout changed: bump IDENTITY_VERSION and keep decode_body_v1"
        );
    }

    /// Writes the golden fixture. Only for creating it once:
    /// `SOUL_WRITE_IDENTITY_GOLDEN=1 cargo test -p soul-audio-import --lib write_golden -- --ignored`.
    #[test]
    #[ignore = "writes testdata/identity-v1.bin; run once by hand"]
    fn write_golden_v1() {
        if std::env::var_os("SOUL_WRITE_IDENTITY_GOLDEN").is_some() {
            std::fs::write(golden_path(), golden_v1().encode()).unwrap();
        }
    }
}
