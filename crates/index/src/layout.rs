//! Byte-level primitives of `.soulidx` v11, shared by the no-alloc reader and
//! the std baker: the 64-byte header, the section directory, 5-byte string
//! refs, w-byte ids, row sizes and the small value codes. no_std, no-alloc.

/// File magic.
pub const MAGIC: [u8; 4] = *b"SIDX";
/// The predecessor format version (rejected by the exact-match reader; an index
/// written as v9 is treated as stale and re-baked).
pub const FORMAT_V9: u16 = 9;
/// The format version that added the optional per-track `TRACK_PROVENANCE`
/// section over v9 (rejected now by the exact-match reader; re-baked as v11).
pub const FORMAT_V10: u16 = 10;
/// The format version this layout describes: v11 adds the optional per-track
/// `TRACK_CONFIDENCE` section over v10. The only layout change from v10 is that
/// new section, so a v10 index is append-compatible but still rejected on
/// version (its missing confidence forces a re-bake).
pub const FORMAT_V11: u16 = 11;
/// The format version this layout describes: v12 adds the optional per-track
/// `TRACK_COMPOSER` and `TRACK_COMMENT` string sections over v11. The only
/// layout change from v11 is those sections, so a v11 index is
/// append-compatible but still rejected on version (its missing composer /
/// comment forces a re-bake).
pub const FORMAT_V12: u16 = 12;
/// Fixed header size.
pub const HEADER_SIZE: usize = 64;
/// Size of one section-directory entry.
pub const DIR_ENTRY_SIZE: usize = 12;
/// `StrRef` length byte meaning "the real length is a `u16` at the offset".
pub const STR_ESCAPE: u8 = 255;
/// The largest fixed row (w = 3) — reader stack buffers are this big.
pub const MAX_ROW: usize = 64;
/// Stored order axes: Title, Album, Folder, Genre (ArtistAlbumTrack is the record order).
pub const ORDER_AXES: usize = 4;

/// Section tags. Required sections are always present; optional ones only when non-empty.
pub mod tag {
    pub const TRACKS: u16 = 0x0001;
    pub const ALBUMS: u16 = 0x0002;
    pub const DISCS: u16 = 0x0003;
    pub const ARTISTS: u16 = 0x0004;
    pub const GENRES: u16 = 0x0005;
    pub const FOLDERS: u16 = 0x0006;
    pub const ORDERS: u16 = 0x0007;
    pub const FOLDER_LOCATOR: u16 = 0x0008;
    pub const PLAYLISTS: u16 = 0x0010;
    pub const LITERAL_NAMES: u16 = 0x0011;
    pub const RATES: u16 = 0x0012;
    pub const SEGMENTS: u16 = 0x0013;
    pub const UIDS: u16 = 0x0020;
    pub const UID_INDEX: u16 = 0x0021;
    pub const AUDIO_KEYS: u16 = 0x0022;
    pub const ALBUM_UIDS: u16 = 0x0023;
    pub const TRACK_MBIDS: u16 = 0x0024;
    pub const ALBUM_MBIDS: u16 = 0x0025;
    pub const LOUDNESS: u16 = 0x0026;
    // Multi-value credit/genre lists: a sparse directory (one row per entity
    // that has a list) + a flat record run. Each `*_RECS` run is addressed by
    // its directory's `(first, count)` (first = record index). All optional.
    pub const TRACK_ARTISTS: u16 = 0x0027;
    pub const TRACK_ARTIST_RECS: u16 = 0x0028;
    pub const ALBUM_ARTISTS: u16 = 0x0029;
    pub const ALBUM_ARTIST_RECS: u16 = 0x002A;
    pub const TRACK_GENRES: u16 = 0x002B;
    pub const TRACK_GENRE_RECS: u16 = 0x002C;
    /// One `u8` of per-album flags (bit 0 = compilation / Various Artists).
    /// Dense (one byte per album); optional, present only when any bit is set.
    pub const ALBUM_FLAGS: u16 = 0x002D;
    /// Per-artist entity key StrRef (dense, one row per artist id, `ARTISTS` order).
    /// Optional: present only when the bake computed entity keys; an older index
    /// omits it and a reader falls back to grouping by the artist name.
    pub const ARTIST_ENTITY_KEYS: u16 = 0x002E;
    /// One `u16` of per-track inference provenance: a `FieldMask` bitmask of the
    /// Tier-1 fields inferred from the path (`soul_audio_catalog::TrackRec`'s
    /// `provenance`). Dense (one entry per track, in TrackId order); optional,
    /// present only when at least one track has a non-zero mask. Pairs with the
    /// per-track `FLAG_HAS_INFERRED` flag byte, which marks "any field inferred".
    pub const TRACK_PROVENANCE: u16 = 0x002F;
    pub const SIDE_FILES: u16 = 0x0030;
    pub const GHOSTS: u16 = 0x0031;
    pub const JOURNAL: u16 = 0x0032;
    /// One `u16` of per-track inference confidence: a `ConfidenceMask` packing
    /// each field's confidence 2 bits per field (None/Low/Med/High), keyed by
    /// the same field bits as `TRACK_PROVENANCE` (`soul_audio_catalog::TrackRec`'s
    /// `confidence`). Dense (one entry per track, in TrackId order); optional,
    /// present only when at least one track has a non-zero mask. Pairs with
    /// `TRACK_PROVENANCE`: a field's confidence is meaningful only where its
    /// provenance bit is set.
    pub const TRACK_CONFIDENCE: u16 = 0x0033;
    /// Per-track composer, a 5-byte `StrRef` into the string heap. Dense (one row
    /// per track, in TrackId order); optional, present only when at least one
    /// track carries a composer. An older index omits it and the reader resolves
    /// an empty composer.
    pub const TRACK_COMPOSER: u16 = 0x0034;
    /// Per-track free-text comment, a 5-byte `StrRef` into the string heap.
    /// Dense (one row per track, in TrackId order); optional, present only when
    /// at least one track carries a comment. An older index omits it and the
    /// reader resolves an empty comment.
    pub const TRACK_COMMENT: u16 = 0x0035;
    /// Reserved for a future incremental segment; never written or read in v9.
    pub const DELTA: u16 = 0x00F0;
}

/// title 5 · name_tpl 1 · album w · artist w · folder w · genre 2 · disc 1 ·
/// track_no 2 · duration 4 · rate 1 · depth/ch 1 · codec 1 · flags 1
pub const fn track_row(w: usize) -> usize {
    19 + 3 * w
}
/// title 5 · album_artist w · original 4 · release 4 · folder w · art_id 4 ·
/// first_track w · track_count 4 · disc_count 1 · first_disc 4 · first_side 4 · side_count 4
pub const fn album_row(w: usize) -> usize {
    34 + 3 * w
}
/// parent w · leaf 5 · first (Folder axis) 4 · count 4
pub const fn folder_row(w: usize) -> usize {
    w + 13
}
/// album w · name 5 · kind 1 · role 1 · disc 1 · size 5 · mtime 4 · key 8 · ext 4 · fmt 1
pub const fn side_row(w: usize) -> usize {
    30 + w
}
/// uid 4 · key 8 · folder w · name 5 · last_seen 4 · reason 1 · title 5 · artist 5 · album 5
pub const fn ghost_row(w: usize) -> usize {
    37 + w
}
/// track id w · name 5
pub const fn literal_row(w: usize) -> usize {
    w + 5
}
/// track id w · rate 4
pub const fn rate_row(w: usize) -> usize {
    w + 4
}
/// id w · 16-byte MBID
pub const fn mbid_row(w: usize) -> usize {
    w + 16
}
/// track id w · 5 × i16 (0.01 dB / LU)
pub const fn loudness_row(w: usize) -> usize {
    w + 10
}
/// track id w · start u40 · end u40 (0 = end of file) · cue w (index into
/// the album's side files, all-ones = none) · cue TRACK u8 · flags u8
pub const fn segment_row(w: usize) -> usize {
    2 * w + 12
}
/// disc_no 1 · subtitle 5
pub const DISC_ROW: usize = 6;
/// name 5 · sort name 5
pub const ARTIST_ROW: usize = 10;
/// name 5
pub const GENRE_ROW: usize = 5;
/// entity key 5 (a single `StrRef`, dense per artist id)
pub const ARTIST_ENTITY_KEY_ROW: usize = 5;
/// old 5 · new 5
pub const JOURNAL_ROW: usize = 10;
/// name 5 · count 4 · run offset (relative to the section) 4
pub const PLAYLIST_DIR_ROW: usize = 13;
/// Credit/genre-list directory row: entity id w · first u32 (record index into
/// the paired `*_RECS` section) · count u16.
pub const fn list_dir_row(w: usize) -> usize {
    w + 6
}
/// One artist credit record: artist w · credited-name StrRef 5 · join-phrase
/// StrRef 5 · role u8.
pub const fn credit_row(w: usize) -> usize {
    w + 11
}
/// One track-genre record: a bare `u16` genre id (matching the track row's
/// genre width and the 65535-genre cap).
pub const GENRE_REC_ROW: usize = 2;

const _: () = assert!(track_row(3) == 28 && track_row(3) <= 31);
const _: () = assert!(track_row(2) == 25);
const _: () = assert!(side_row(3) == 33);
const _: () = assert!(album_row(3) <= MAX_ROW && ghost_row(3) <= MAX_ROW && side_row(3) <= MAX_ROW);
const _: () = assert!(segment_row(3) <= MAX_ROW && mbid_row(3) <= MAX_ROW);

/// Little-endian `u16` at `b[o..o + 2]`.
#[inline]
pub fn le_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
/// Little-endian `u32` at `b[o..o + 4]`.
#[inline]
pub fn le_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
/// Little-endian `u64` at `b[o..o + 8]`.
#[inline]
pub fn le_u64(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

/// The fixed 64-byte header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub flags: u16,
    pub id_width: u8,
    pub off_width: u8,
    pub track_count: u32,
    pub album_count: u32,
    pub artist_count: u32,
    pub genre_count: u32,
    pub folder_count: u32,
    pub playlist_count: u32,
    pub source_uid: u64,
    pub heap_off: u32,
    pub heap_len: u32,
    pub dir_off: u32,
    pub dir_count: u32,
    pub disc_count: u32,
}

impl Header {
    /// `0 magic · 4 version u16 · 6 flags u16 · 8 id_width u8 · 9 off_width u8 ·
    /// 10 reserved u16 · 12 tracks · 16 albums · 20 artists · 24 genres ·
    /// 28 folders · 32 playlists · 36 source_uid u64 · 44 heap_off · 48 heap_len ·
    /// 52 dir_off · 56 dir_count · 60 disc_count` (all u32 unless noted).
    pub fn encode(&self) -> [u8; HEADER_SIZE] {
        let mut b = [0u8; HEADER_SIZE];
        b[0..4].copy_from_slice(&MAGIC);
        b[4..6].copy_from_slice(&FORMAT_V12.to_le_bytes());
        b[6..8].copy_from_slice(&self.flags.to_le_bytes());
        b[8] = self.id_width;
        b[9] = self.off_width;
        for (o, v) in [
            (12, self.track_count),
            (16, self.album_count),
            (20, self.artist_count),
            (24, self.genre_count),
            (28, self.folder_count),
            (32, self.playlist_count),
            (44, self.heap_off),
            (48, self.heap_len),
            (52, self.dir_off),
            (56, self.dir_count),
            (60, self.disc_count),
        ] {
            b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        b[36..44].copy_from_slice(&self.source_uid.to_le_bytes());
        b
    }

    /// `Err(Some(v))`: a `.soulidx` of another version; `Err(None)`: not a
    /// readable v12 header (wrong magic, or a width this reader does not support).
    pub fn decode(b: &[u8; HEADER_SIZE]) -> Result<Header, Option<u16>> {
        if b[0..4] != MAGIC {
            return Err(None);
        }
        let version = le_u16(b, 4);
        if version != FORMAT_V12 {
            return Err(Some(version));
        }
        let h = Header {
            flags: le_u16(b, 6),
            id_width: b[8],
            off_width: b[9],
            track_count: le_u32(b, 12),
            album_count: le_u32(b, 16),
            artist_count: le_u32(b, 20),
            genre_count: le_u32(b, 24),
            folder_count: le_u32(b, 28),
            playlist_count: le_u32(b, 32),
            source_uid: le_u64(b, 36),
            heap_off: le_u32(b, 44),
            heap_len: le_u32(b, 48),
            dir_off: le_u32(b, 52),
            dir_count: le_u32(b, 56),
            disc_count: le_u32(b, 60),
        };
        if !matches!(h.id_width, 2 | 3) || h.off_width != 4 {
            return Err(None);
        }
        Ok(h)
    }
}

/// One section-directory entry; `off` is absolute, `len` in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirEntry {
    pub tag: u16,
    pub flags: u16,
    pub off: u32,
    pub len: u32,
}

impl DirEntry {
    /// `0 tag u16 · 2 flags u16 · 4 off u32 · 8 len u32`.
    pub fn encode(&self) -> [u8; DIR_ENTRY_SIZE] {
        let mut b = [0u8; DIR_ENTRY_SIZE];
        b[0..2].copy_from_slice(&self.tag.to_le_bytes());
        b[2..4].copy_from_slice(&self.flags.to_le_bytes());
        b[4..8].copy_from_slice(&self.off.to_le_bytes());
        b[8..12].copy_from_slice(&self.len.to_le_bytes());
        b
    }

    /// Reads an entry from the first [`DIR_ENTRY_SIZE`] bytes of `b`.
    pub fn decode(b: &[u8]) -> DirEntry {
        DirEntry {
            tag: le_u16(b, 0),
            flags: le_u16(b, 2),
            off: le_u32(b, 4),
            len: le_u32(b, 8),
        }
    }
}

/// The id width for the largest entity count, `None` above 16,777,215.
pub fn width_for(max_count: u32) -> Option<usize> {
    if max_count <= 65_535 {
        Some(2)
    } else if max_count <= 16_777_215 {
        Some(3)
    } else {
        None
    }
}

/// The all-ones "none" sentinel of a `w`-byte id (`w` ∈ {2, 3}).
pub const fn id_none(w: usize) -> u32 {
    debug_assert!(w == 2 || w == 3, "id width must be 2 or 3");
    if w == 2 { 0xFFFF } else { 0xFF_FFFF }
}

/// Writes the low `w` bytes of `v` (little-endian) to `out[..w]`.
pub fn put_id(out: &mut [u8], w: usize, v: u32) {
    out[..w].copy_from_slice(&v.to_le_bytes()[..w]);
}

/// Reads a `w`-byte little-endian id from `b[..w]`.
pub fn get_id(b: &[u8], w: usize) -> u32 {
    let mut a = [0u8; 4];
    a[..w].copy_from_slice(&b[..w]);
    u32::from_le_bytes(a)
}

/// Writes the low 40 bits of `v` (little-endian) to `out[..5]`.
pub fn put_u40(out: &mut [u8], v: u64) {
    out[..5].copy_from_slice(&v.to_le_bytes()[..5]);
}

/// Reads a 40-bit little-endian value from `b[..5]`.
pub fn get_u40(b: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    a[..5].copy_from_slice(&b[..5]);
    u64::from_le_bytes(a)
}

/// Writes a 5-byte `StrRef` (`off u32 · len u8`; [`STR_ESCAPE`] = long string).
pub fn put_str5(out: &mut [u8], off: u32, len_byte: u8) {
    out[0..4].copy_from_slice(&off.to_le_bytes());
    out[4] = len_byte;
}

/// Reads a 5-byte `StrRef` as `(off, len_byte)`.
pub fn get_str5(b: &[u8]) -> (u32, u8) {
    (le_u32(b, 0), b[4])
}

/// Sample rates with a 1-byte code (index + 1).
pub const RATES: [u32; 22] = [
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 64_000, 88_200, 96_000,
    176_400, 192_000, 352_800, 384_000, 705_600, 768_000, 2_822_400, 5_644_800, 11_289_600,
    22_579_200,
];
/// Rate code for an unknown sample rate.
pub const RATE_UNKNOWN: u8 = 0;
/// The real rate is in the sparse `RATES` section.
pub const RATE_EXOTIC: u8 = 255;

/// The 1-byte code of a sample rate ([`RATE_EXOTIC`] when not in [`RATES`]).
pub fn rate_code(hz: u32) -> u8 {
    if hz == 0 {
        return RATE_UNKNOWN;
    }
    RATES
        .iter()
        .position(|&r| r == hz)
        .map_or(RATE_EXOTIC, |i| i as u8 + 1)
}

/// `Some(hz)` for table codes (`Some(0)` = unknown), `None` for [`RATE_EXOTIC`]
/// and invalid codes (look the track up in the `RATES` section).
pub fn rate_of(code: u8) -> Option<u32> {
    match code {
        RATE_UNKNOWN => Some(0),
        c => RATES.get(usize::from(c) - 1).copied(),
    }
}

/// Bit depths with a 4-bit code (index + 1); any other depth reads back 0.
pub const BIT_DEPTHS: [u8; 8] = [1, 8, 12, 16, 20, 24, 32, 64];

/// Packs `(bits_per_sample, channels)`: depth code in the high nibble,
/// channels (clamped to 15) in the low nibble.
pub fn depth_ch_code(bits: u8, channels: u8) -> u8 {
    let b = BIT_DEPTHS
        .iter()
        .position(|&x| x == bits)
        .map_or(0, |i| i as u8 + 1);
    (b << 4) | channels.min(15)
}

/// `(bits_per_sample, channels)`; `0` = unknown.
pub fn depth_ch_of(code: u8) -> (u8, u8) {
    let b = usize::from(code >> 4);
    let bits = if b == 0 {
        0
    } else {
        BIT_DEPTHS.get(b - 1).copied().unwrap_or(0)
    };
    (bits, code & 0x0F)
}

/// Byte offsets inside a track row (title at 0).
#[derive(Clone, Copy)]
pub struct TrackCols {
    pub name_tpl: usize,
    pub album: usize,
    pub artist: usize,
    pub folder: usize,
    pub genre: usize,
    pub disc: usize,
    pub track_no: usize,
    pub duration: usize,
    pub rate: usize,
    pub depth_ch: usize,
    pub codec: usize,
    pub flags: usize,
}

pub const fn track_cols(w: usize) -> TrackCols {
    TrackCols {
        name_tpl: 5,
        album: 6,
        artist: 6 + w,
        folder: 6 + 2 * w,
        genre: 6 + 3 * w,
        disc: 8 + 3 * w,
        track_no: 9 + 3 * w,
        duration: 11 + 3 * w,
        rate: 15 + 3 * w,
        depth_ch: 16 + 3 * w,
        codec: 17 + 3 * w,
        flags: 18 + 3 * w,
    }
}

/// Byte offsets inside an album row (title at 0).
#[derive(Clone, Copy)]
pub struct AlbumCols {
    pub album_artist: usize,
    pub original: usize,
    pub release: usize,
    pub folder: usize,
    pub art_id: usize,
    pub first_track: usize,
    pub track_count: usize,
    pub disc_count: usize,
    pub first_disc: usize,
    pub first_side: usize,
    pub side_count: usize,
}

pub const fn album_cols(w: usize) -> AlbumCols {
    AlbumCols {
        album_artist: 5,
        original: 5 + w,
        release: 9 + w,
        folder: 13 + w,
        art_id: 13 + 2 * w,
        first_track: 17 + 2 * w,
        track_count: 17 + 3 * w,
        disc_count: 21 + 3 * w,
        first_disc: 22 + 3 * w,
        first_side: 26 + 3 * w,
        side_count: 30 + 3 * w,
    }
}

/// Folder row: parent at 0, then these.
#[derive(Clone, Copy)]
pub struct FolderCols {
    pub leaf: usize,
    pub first: usize,
    pub count: usize,
}

pub const fn folder_cols(w: usize) -> FolderCols {
    FolderCols {
        leaf: w,
        first: w + 5,
        count: w + 9,
    }
}

/// Side row: album at 0, then these. `role` = `SideRole` (Image/Pdf),
/// `InfoKind` (Info), lyrics flag bits (Lyrics), else 0; `ext` u32 =
/// `width | height << 16` (Image), page count (Pdf), paired TrackId or
/// [`NO_TRACK`] (Lyrics), the first virtual TrackId (Info with
/// `InfoKind::CueImage`), else 0; `fmt` = `ImageFormat` code, 0 = unknown
/// (Image), the virtual track count (cue-image).
#[derive(Clone, Copy)]
pub struct SideCols {
    pub name: usize,
    pub kind: usize,
    pub role: usize,
    pub disc: usize,
    pub size: usize,
    pub mtime: usize,
    pub key: usize,
    pub ext: usize,
    pub fmt: usize,
}

pub const fn side_cols(w: usize) -> SideCols {
    SideCols {
        name: w,
        kind: w + 5,
        role: w + 6,
        disc: w + 7,
        size: w + 8,
        mtime: w + 13,
        key: w + 17,
        ext: w + 25,
        fmt: w + 29,
    }
}

/// Ghost row: uid u32 at 0, key u64 at 4, folder at 12, then these.
#[derive(Clone, Copy)]
pub struct GhostCols {
    pub name: usize,
    pub last_seen: usize,
    pub reason: usize,
    pub title: usize,
    pub artist: usize,
    pub album: usize,
}

pub const fn ghost_cols(w: usize) -> GhostCols {
    GhostCols {
        name: 12 + w,
        last_seen: 17 + w,
        reason: 21 + w,
        title: 22 + w,
        artist: 27 + w,
        album: 32 + w,
    }
}

/// Segment row: track id at 0, then these.
#[derive(Clone, Copy)]
pub struct SegmentCols {
    pub start: usize,
    pub end: usize,
    pub cue: usize,
    pub cue_track: usize,
    pub flags: usize,
}

pub const fn segment_cols(w: usize) -> SegmentCols {
    SegmentCols {
        start: w,
        end: w + 5,
        cue: w + 10,
        cue_track: 2 * w + 10,
        flags: 2 * w + 11,
    }
}

/// Exclusive bound of a segment's sample positions (they are stored as u40).
pub const SEGMENT_SAMPLE_LIMIT: u64 = 1 << 40;

/// Lyrics side rows store "no paired track" as this `ext` value.
pub const NO_TRACK: u32 = u32::MAX;

/// The `JOURNAL` section keeps at most this many (newest) moves.
pub const JOURNAL_CAP: usize = 1024;

const _: () = assert!(side_cols(3).fmt + 1 == side_row(3));
const _: () = assert!(side_cols(2).fmt + 1 == side_row(2));
const _: () = assert!(ghost_cols(3).album + 5 == ghost_row(3));
const _: () = assert!(ghost_cols(2).album + 5 == ghost_row(2));
const _: () = assert!(segment_row(3) == 18);
const _: () = assert!(segment_cols(3).flags + 1 == segment_row(3));
const _: () = assert!(segment_cols(2).flags + 1 == segment_row(2));

const _: () = assert!(track_cols(3).flags + 1 == track_row(3));
const _: () = assert!(track_cols(2).flags + 1 == track_row(2));
const _: () = assert!(album_cols(3).side_count + 4 == album_row(3));
const _: () = assert!(album_cols(2).side_count + 4 == album_row(2));
const _: () = assert!(folder_cols(3).count + 4 == folder_row(3));
const _: () = assert!(folder_cols(2).count + 4 == folder_row(2));

#[cfg(test)]
mod tests {
    use super::*;

    /// Every row helper at both id widths, against the v9 byte values.
    #[test]
    fn row_size_table() {
        type Row = (&'static str, fn(usize) -> usize, usize, usize);
        let table: [Row; 9] = [
            ("track", track_row, 25, 28),
            ("album", album_row, 40, 43),
            ("folder", folder_row, 15, 16),
            ("side", side_row, 32, 33),
            ("ghost", ghost_row, 39, 40),
            ("literal", literal_row, 7, 8),
            ("rate", rate_row, 6, 7),
            ("mbid", mbid_row, 18, 19),
            ("loudness", loudness_row, 12, 13),
        ];
        for (name, f, w2, w3) in table {
            assert_eq!((f(2), f(3)), (w2, w3), "{name} row");
            assert!(f(3) <= MAX_ROW, "{name} row fits MAX_ROW");
        }
        assert_eq!((segment_row(2), segment_row(3)), (16, 18), "segment row");
        assert_eq!(
            (
                DISC_ROW,
                ARTIST_ROW,
                GENRE_ROW,
                JOURNAL_ROW,
                PLAYLIST_DIR_ROW
            ),
            (6, 10, 5, 10, 13)
        );
        assert_eq!((HEADER_SIZE, DIR_ENTRY_SIZE), (64, 12));
    }

    #[test]
    #[should_panic(expected = "id width must be 2 or 3")]
    #[cfg(debug_assertions)]
    fn id_none_rejects_other_widths_in_debug() {
        let _ = id_none(4);
    }

    #[test]
    fn row_sizes_match_the_spec() {
        assert_eq!((track_row(2), track_row(3)), (25, 28));
        assert_eq!(album_row(3), 43);
        assert_eq!(folder_row(3), 16);
        assert_eq!(side_row(3), 33);
        assert_eq!(ghost_row(3), 40);
        assert!(track_row(3) <= 31 && album_row(3) <= MAX_ROW && ghost_row(3) <= MAX_ROW);
    }

    #[test]
    fn header_round_trips_and_rejects_other_versions_and_widths() {
        let h = Header {
            flags: 0,
            id_width: 3,
            off_width: 4,
            track_count: 7,
            album_count: 2,
            artist_count: 3,
            genre_count: 1,
            folder_count: 4,
            playlist_count: 1,
            source_uid: 0xDEAD_BEEF_0000_0001,
            heap_off: 1000,
            heap_len: 50,
            dir_off: 64,
            dir_count: 9,
            disc_count: 2,
        };
        let b = h.encode();
        assert_eq!(&b[..4], b"SIDX");
        assert_eq!(u16::from_le_bytes([b[4], b[5]]), 12);
        assert_eq!(Header::decode(&b), Ok(h));
        // Any other version (the just-superseded v11 included) is rejected.
        for prior in [8u8, 9, 10, 11] {
            let mut old = b;
            old[4] = prior;
            assert_eq!(Header::decode(&old), Err(Some(u16::from(prior))));
        }
        let mut bad = b;
        bad[8] = 4; // reserved 4-byte id width: not readable in v12
        assert_eq!(Header::decode(&bad), Err(None));
        let mut magic = b;
        magic[0] = b'X';
        assert_eq!(Header::decode(&magic), Err(None));
        for w in [0u8, 1, 4, 5, 255] {
            let mut c = b;
            c[8] = w;
            assert_eq!(Header::decode(&c), Err(None), "id_width {w}");
        }
        for ow in [0u8, 2, 3, 8] {
            let mut c = b;
            c[9] = ow;
            assert_eq!(Header::decode(&c), Err(None), "off_width {ow}");
        }
        assert_eq!(
            Header::decode(&[0u8; HEADER_SIZE]),
            Err(None),
            "zero header"
        );
    }

    #[test]
    fn dir_entries_round_trip() {
        let e = DirEntry {
            tag: tag::SIDE_FILES,
            flags: 0,
            off: 123_456,
            len: 99,
        };
        assert_eq!(DirEntry::decode(&e.encode()), e);
    }

    #[test]
    fn ids_and_widths() {
        assert_eq!(width_for(0), Some(2));
        assert_eq!(width_for(65_535), Some(2));
        assert_eq!(width_for(65_536), Some(3));
        assert_eq!(width_for(16_777_215), Some(3));
        assert_eq!(width_for(16_777_216), None);
        let mut b = [0u8; 4];
        for (w, v) in [(2, 0xBEEF), (3, 0x00AB_CDEF)] {
            put_id(&mut b, w, v);
            assert_eq!(get_id(&b, w), v);
        }
        assert_eq!((id_none(2), id_none(3)), (0xFFFF, 0xFF_FFFF));
        let mut c = [0u8; 5];
        put_u40(&mut c, (1 << 40) - 1);
        assert_eq!(get_u40(&c), (1 << 40) - 1);
    }

    #[test]
    fn str5_and_codes() {
        let mut b = [0u8; 5];
        put_str5(&mut b, 0x0102_0304, 200);
        assert_eq!(get_str5(&b), (0x0102_0304, 200));
        assert_eq!(rate_code(0), RATE_UNKNOWN);
        assert_eq!(rate_of(rate_code(44_100)), Some(44_100));
        assert_eq!(rate_of(rate_code(2_822_400)), Some(2_822_400));
        assert_eq!(rate_code(37_800), RATE_EXOTIC);
        assert_eq!(rate_of(RATE_EXOTIC), None);
        assert_eq!(rate_of(RATE_UNKNOWN), Some(0));
        assert_eq!(depth_ch_of(depth_ch_code(24, 2)), (24, 2));
        assert_eq!(depth_ch_of(depth_ch_code(1, 6)), (1, 6));
        assert_eq!(
            depth_ch_of(depth_ch_code(18, 2)),
            (0, 2),
            "exotic depth reads back unknown"
        );
        assert_eq!(
            depth_ch_of(depth_ch_code(16, 32)),
            (16, 15),
            "channels clamp at 15"
        );
    }
}
