//! Shared music-catalog model + **ports**.
//!
//! This crate is the no_std, no-alloc heart of the data layer: the domain ids,
//! the Tier-1 record shapes, and the traits (`Catalog`, `ArtStore`) that the
//! desktop (in-RAM) and the DAP (`.soulidx` reader) both implement. It owns no
//! I/O and no persistence — those are adapters (hexagonal ports & adapters).
//!
//! The `Catalog` port is deliberately **pull/query** and buffer-based: it never
//! returns an owned collection, so it survives the DAP's no-alloc gate and maps
//! onto paged SD reads. See the design spec:
//! `docs/superpowers/specs/2026-11-08-shared-catalog-index-architecture.md`.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(unconditional_recursion)]

mod side;
pub use side::{ImageFormat, InfoKind, LYRICS_SYNCED, LYRICS_WORD_SYNC, SideKind, SideRole};

// (The `alloc`/`std` features are reserved for a future desktop in-RAM model +
// grouping logic; the ports + record shapes here are no-alloc.)

/// Stable record id = position in the index record table. Compact integers, not
/// UUID strings (see the spec's "lessons avoided").
pub type TrackId = u32;
pub type AlbumId = u32;
pub type ArtistId = u32;
pub type GenreId = u32;
pub type FolderId = u32;
pub type PlaylistId = u32;

/// Sentinel [`FolderRec::parent`] meaning "no parent" — a top-level folder whose
/// parent is the card root itself. (Chosen as `FolderId::MAX` so it can never
/// collide with a real dense folder id.)
pub const NO_FOLDER: FolderId = FolderId::MAX;

/// A reference into the index's UTF-8 string heap: `(offset, len)`. The reader
/// copies the bytes into a caller-provided buffer on demand — no allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct StrRef {
    pub off: u32,
    pub len: u16,
}

/// `TrackRec.flags` bit: this track carries baked [`LoudnessRec`] metrics (it has been
/// analyzed). When clear, [`TrackRec::loudness`] reads back `None`.
pub const FLAG_HAS_LOUDNESS: u16 = 0x0001;

/// Per-track R128 loudness, baked into the index as Tier-2 analysis data (the on-disk form of
/// the loudness/DR library column; the DAP reads the same bytes). Present on a [`TrackRec`] iff
/// the track has been analyzed ([`FLAG_HAS_LOUDNESS`]); `f32`, so not `Eq`.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct LoudnessRec {
    /// Gated BS.1770-4 integrated loudness (LUFS); a large negative sentinel if below the gate.
    pub integrated_lufs: f32,
    /// Loudness Range (LU).
    pub lra: f32,
    /// Max true-peak (dBTP).
    pub true_peak_dbtp: f32,
    /// Peak-to-Loudness Ratio (LU) = true_peak_dbtp - integrated_lufs.
    pub plr: f32,
    /// TT/Pleasurize "DR" (crest-factor dynamic range; the dr.loudness-war convention).
    pub dr: f32,
}

/// Stable per-source identity of a track or album, minted by the importer and
/// never reused. `(Catalog::source_uid, uid)` is global. `0` = none.
pub type Uid = u32;
/// "No uid".
pub const NO_UID: Uid = 0;

/// 8-byte content identity of a track's audio. Bit 63: 1 = first 8 bytes of the
/// FLAC STREAMINFO MD5, 0 = XXH3-64 of the audio payload. `0` = unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AudioKey(pub u64);

/// A MusicBrainz id (UUID) in binary form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Mbid(pub [u8; 16]);

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

impl Mbid {
    /// Parse the canonical 36-char hyphenated form, case-insensitively
    /// (surrounding whitespace ignored). `None` for anything else.
    pub fn parse(s: &str) -> Option<Mbid> {
        let b = s.trim().as_bytes();
        if b.len() != 36 {
            return None;
        }
        let mut out = [0u8; 16];
        let (mut i, mut j) = (0usize, 0usize);
        while i < 36 {
            if matches!(i, 8 | 13 | 18 | 23) {
                if b[i] != b'-' {
                    return None;
                }
                i += 1;
                continue;
            }
            out[j] = (hex_val(b[i])? << 4) | hex_val(b[i + 1])?;
            j += 1;
            i += 2;
        }
        Some(Mbid(out))
    }

    /// Write the lower-case hyphenated text form.
    pub fn write_text(&self, out: &mut [u8; 36]) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut o = 0;
        for (k, byte) in self.0.iter().enumerate() {
            if matches!(k, 4 | 6 | 8 | 10) {
                out[o] = b'-';
                o += 1;
            }
            out[o] = HEX[usize::from(byte >> 4)];
            out[o + 1] = HEX[usize::from(byte & 0xF)];
            o += 2;
        }
    }
}

/// One disc of an album (`disc_no` 1-based).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct DiscRec {
    pub album: AlbumId,
    pub disc_no: u16,
    /// Disc subtitle ("Mondstadt"); `len == 0` = none.
    pub subtitle: StrRef,
}

/// Kind-specific facts of a side file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SideDetail {
    None,
    Image {
        format: Option<ImageFormat>,
        width: u16,
        height: u16,
    },
    /// `pages == 0` = unknown.
    Pdf {
        pages: u32,
    },
    Info(InfoKind),
    /// The paired track (same folder + stem) if any; [`LYRICS_SYNCED`] /
    /// [`LYRICS_WORD_SYNC`] bits.
    Lyrics {
        track: Option<TrackId>,
        flags: u8,
    },
}

/// A non-audio file attributed to an album.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SideFileRec {
    pub album: AlbumId,
    /// Path relative to the album root, `/`-separated.
    pub name: StrRef,
    pub kind: SideKind,
    pub role: SideRole,
    /// 0 = whole album.
    pub disc: u8,
    pub size: u64,
    /// Modification time, seconds since the Unix epoch.
    pub mtime_s: u32,
    /// XXH3-64 of the bytes, `0` = not computed yet.
    pub content_key: u64,
    pub detail: SideDetail,
}

/// Why a track became a ghost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[repr(u8)]
pub enum GhostReason {
    Missing = 1,
    Unreadable = 2,
}

impl GhostReason {
    /// The reason for an on-disk code; `None` for an unknown one.
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(GhostReason::Missing),
            2 => Some(GhostReason::Unreadable),
            _ => None,
        }
    }
}

/// A track that vanished and was not matched to a new path. Kept (never
/// auto-purged) so user data keyed on its uid survives until it reappears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GhostRec {
    pub uid: Uid,
    pub audio_key: AudioKey,
    /// Its last folder, or [`NO_FOLDER`] when that folder is gone too (then
    /// `name` is the full root-relative path).
    pub folder: FolderId,
    pub name: StrRef,
    pub last_seen_s: u32,
    pub reason: GhostReason,
    pub title: StrRef,
    pub artist: StrRef,
    pub album: StrRef,
}

/// One applied move (normalized root-relative locators), newest last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct JournalRec {
    pub old: StrRef,
    pub new: StrRef,
}

/// Tier-1 track record (the browse set). `Copy`; string fields are heap refs
/// resolved via [`Catalog::resolve_str`]. Not `Eq` since [`Self::loudness`] holds `f32`.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct TrackRec {
    pub id: TrackId,
    pub title: StrRef,
    pub artist: ArtistId,
    pub album: AlbumId,
    pub album_artist: ArtistId,
    /// Genre entity referenced by this track; resolves to a display name via
    /// [`Catalog::genre_name`] and keys the [`BrowseAxis::Genre`] order.
    pub genre: GenreId,
    pub folder: FolderId,
    pub track_no: u16,
    pub disc_no: u16,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub channels: u8,
    pub art_id: u32,
    pub flags: u16,
    /// Byte offset of this track's Tier-2/Tier-3 TLV in `extended.blob`, or 0.
    pub extended_off: u32,
    /// Leaf file name (e.g. `01 - Aria.flac`), a heap ref. The physical file is
    /// `card_root / folder(self.folder).path / file_name` — this is what makes a
    /// track locatable and playable.
    pub file_name: StrRef,
    /// MusicBrainz **recording** MBID, a heap ref (empty `StrRef` when the file
    /// carried none). The stable identity key an enrichment pass joins on. (New in
    /// format v4.)
    pub mbid: StrRef,
    /// Baked R128 loudness, `Some` iff the track was analyzed ([`FLAG_HAS_LOUDNESS`] in
    /// [`Self::flags`]); `None` otherwise. (New in format v6.)
    pub loudness: Option<LoudnessRec>,
    /// Per-disc subtitle ("Mondstadt"), a heap ref — the tag, else the
    /// `Disc N - Subtitle` folder's text; empty when neither. Tracks of one disc
    /// share one heap string. Test emptiness with `len == 0`, never `off == 0`
    /// (a `MultiCatalog` re-packs the offset with the source, so an empty ref
    /// from source >= 1 has a non-zero `off`). (New in format v8.)
    pub disc_subtitle: StrRef,
}

/// Tier-1 folder record. `path` is the folder's location **relative to the card
/// root** (e.g. `Music/Bach/Goldberg`, `/`-separated), which doubles as the
/// playback locator and the browse-by-folder grouping. `parent` is the enclosing
/// folder's id, or [`NO_FOLDER`] for a top-level folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderRec {
    pub id: FolderId,
    pub path: StrRef,
    pub parent: FolderId,
}

impl Default for FolderRec {
    fn default() -> Self {
        Self {
            id: 0,
            path: StrRef::default(),
            parent: NO_FOLDER,
        }
    }
}

/// A packed calendar date for album metadata: `(year << 9) | (month << 5) | day`.
/// `day` occupies bits 0..4, `month` bits 5..8, `year` bits 9..31. A bare year
/// keeps `month`/`day` = 0 ("precision unknown"); `0` overall is a fully-unknown
/// date. Pure integer bit-ops only — `no_std`, no-alloc, no float (this type is
/// read by the DAP's on-device index reader).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PackedDate(pub u32);

impl PackedDate {
    /// A fully-unknown date.
    pub const UNKNOWN: PackedDate = PackedDate(0);

    /// Pack components. `month` outside `1..=12` or `day` outside `1..=31`
    /// collapses that component to `0` (unknown); the year is stored as given.
    pub const fn new(year: u16, month: u8, day: u8) -> PackedDate {
        let y = year as u32;
        let m = if month >= 1 && month <= 12 {
            month as u32
        } else {
            0
        };
        let d = if day >= 1 && day <= 31 { day as u32 } else { 0 };
        PackedDate((y << 9) | (m << 5) | d)
    }

    /// A year-only date (month/day unknown).
    pub const fn from_year(year: u16) -> PackedDate {
        PackedDate::new(year, 0, 0)
    }

    pub const fn year(self) -> u16 {
        (self.0 >> 9) as u16
    }
    pub const fn month(self) -> u8 {
        ((self.0 >> 5) & 0xF) as u8
    }
    pub const fn day(self) -> u8 {
        (self.0 & 0x1F) as u8
    }

    /// Whether any component is known (i.e. not the fully-unknown `0`).
    pub const fn is_known(self) -> bool {
        self.0 != 0
    }

    /// Ascending chronological sort key with unknown (`0`) forced LAST.
    pub const fn sort_key(self) -> u32 {
        if self.0 == 0 { u32::MAX } else { self.0 }
    }
}

/// Tier-1 album record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct AlbumRec {
    pub id: AlbumId,
    pub title: StrRef,
    pub album_artist: ArtistId,
    /// Original-release date (e.g. the first pressing) — the chronological sort
    /// key within an artist (the audiophile default). `PackedDate::UNKNOWN` when
    /// untagged. Baked at offset 14 of the album record (format v5).
    pub original_date: PackedDate,
    /// Release date of this particular edition (e.g. a reissue), if tagged, else
    /// `PackedDate::UNKNOWN`. Baked at offset 18 of the album record (format v5).
    pub release_date: PackedDate,
    pub folder: FolderId,
    pub art_id: u32,
    /// Number of discs: `max(max disc-total tag, max disc number seen, 1)`.
    /// `0` only in a `Default` value; a baked album is always ≥ 1. (New in
    /// format v8.)
    pub disc_count: u16,
    /// MusicBrainz **release** MBID, a heap ref (empty when untagged) — part of
    /// the album identity key. Test emptiness with `len == 0`, never `off == 0`
    /// (re-packed per source through a `MultiCatalog`). (New in format v8.)
    pub mb_album_id: StrRef,
}

/// Browse axes the desktop pre-sorts into order tables. The DAP (and desktop
/// browse) walk the frozen order — no on-device sort, no alloc.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowseAxis {
    /// Flat, by track title.
    Title,
    /// Artist → album → disc/track.
    ArtistAlbumTrack,
    /// By album (then disc/track within).
    Album,
    /// By folder path.
    Folder,
    /// By genre (then the artist/album/disc/track chain within).
    Genre,
}

/// The read port both platforms implement. Seek-based, buffer-based, fallible.
///
/// `resolve_str` / `art` write UTF-8 / image bytes into the caller's buffer and
/// return the number of bytes written (or [`CatalogError::Truncated`] if the
/// buffer is too small) — never an owned `String`/`Vec`.
pub trait Catalog {
    fn track_count(&self) -> u32;
    fn album_count(&self) -> u32;
    fn artist_count(&self) -> u32;
    fn genre_count(&self) -> u32;

    fn track(&self, id: TrackId) -> Result<TrackRec, CatalogError>;
    fn album(&self, id: AlbumId) -> Result<AlbumRec, CatalogError>;

    /// Resolve an artist's display name into `buf`; returns bytes written.
    /// Artists are name entities referenced by [`TrackRec::artist`] /
    /// [`AlbumRec::album_artist`].
    fn artist_name(&self, id: ArtistId, buf: &mut [u8]) -> Result<usize, CatalogError>;

    /// Resolve an artist's **sort-name** into `buf` ("Clapton, Eric", so "Eric
    /// Clapton" files under C); returns bytes written. This is the name the
    /// `ArtistAlbumTrack` browse order keys on. Defaults to
    /// [`artist_name`](Self::artist_name): a source without stored sort-names (an
    /// untagged library, or an older index) orders by the display name, exactly
    /// as before. Same buffer contract as `artist_name` ([`CatalogError::Truncated`]
    /// when too small).
    fn artist_sort_name(&self, id: ArtistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        self.artist_name(id, buf)
    }

    /// Resolve a genre's display name into `buf`; returns bytes written. Genres
    /// are name entities referenced by [`TrackRec::genre`] and keyed on by the
    /// [`BrowseAxis::Genre`] browse order. Same buffer contract as
    /// [`artist_name`](Self::artist_name) ([`CatalogError::Truncated`] when too
    /// small).
    fn genre_name(&self, id: GenreId, buf: &mut [u8]) -> Result<usize, CatalogError>;

    /// Resolve a heap string into `buf`; returns bytes written.
    fn resolve_str(&self, s: StrRef, buf: &mut [u8]) -> Result<usize, CatalogError>;

    /// Length of a pre-sorted browse axis.
    fn order_len(&self, axis: BrowseAxis) -> u32;
    /// The `i`-th track id along a pre-sorted browse axis.
    fn order(&self, axis: BrowseAxis, i: u32) -> Result<TrackId, CatalogError>;

    /// Tracks of an album, in disc/track order: the `i`-th track id.
    fn album_track(&self, album: AlbumId, i: u32) -> Result<TrackId, CatalogError>;
    fn album_track_count(&self, album: AlbumId) -> u32;

    // --- folders: browse-by-folder grouping + the playback locator ---
    fn folder_count(&self) -> u32;
    /// The folder record for `id` (its relative path ref + parent).
    fn folder(&self, id: FolderId) -> Result<FolderRec, CatalogError>;
    /// Resolve a folder's root-relative path into `buf`; returns bytes written.
    /// Convenience over `resolve_str(folder(id)?.path, buf)`.
    fn folder_path(&self, id: FolderId, buf: &mut [u8]) -> Result<usize, CatalogError>;

    /// Resolve a durable locator KEY to its current track id, or `None`. `key` is a
    /// NORMALIZED card-relative path (the caller lower-cases + folds `\`→`/` and
    /// strips the card root, matching what the baker stored). Backed by the v7
    /// locator-order section for an O(log n) binary search off SD; the default
    /// returns `None` (a source without the index offers no locator resolution and
    /// the caller resolves another way).
    fn resolve_locator(&self, _key: &str) -> Option<TrackId> {
        None
    }

    /// Resolve track `id`'s file name (leaf, with extension) into `buf`; returns
    /// bytes written. The physical file is `root / folder_path(track.folder) /
    /// file_name`. Same buffer contract as [`resolve_str`](Self::resolve_str).
    fn file_name(&self, id: TrackId, buf: &mut [u8]) -> Result<usize, CatalogError>;

    /// Random per-library-root id; `(source_uid, track_uid)` is a global
    /// identity. `0` = ephemeral (no stable source identity).
    fn source_uid(&self) -> u64 {
        0
    }
    /// The track's stable uid (survives moves/retags; TrackIds do not survive a
    /// re-bake). `None` when the source mints no uids.
    fn track_uid(&self, _id: TrackId) -> Option<Uid> {
        None
    }
    /// The track's audio content key; `None` when unknown.
    fn audio_key(&self, _id: TrackId) -> Option<AudioKey> {
        None
    }
    /// The current TrackId of a uid.
    fn id_for_uid(&self, _uid: Uid) -> Option<TrackId> {
        None
    }
    /// MusicBrainz recording id.
    fn mbid(&self, _id: TrackId) -> Option<Mbid> {
        None
    }
    /// The album's stable uid.
    fn album_uid(&self, _album: AlbumId) -> Option<Uid> {
        None
    }
    /// MusicBrainz release id.
    fn album_mbid(&self, _album: AlbumId) -> Option<Mbid> {
        None
    }
    /// Baked R128 loudness, `None` when not analyzed.
    fn loudness(&self, _id: TrackId) -> Option<LoudnessRec> {
        None
    }
    /// Disc `n` (1-based) of `album`; [`CatalogError::OutOfRange`] when absent.
    fn disc(&self, _album: AlbumId, _n: u16) -> Result<DiscRec, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    /// Number of side files attributed to `album`.
    fn side_file_count(&self, _album: AlbumId) -> u32 {
        0
    }
    /// The `i`-th side file of `album` (`i < side_file_count(album)`).
    fn side_file(&self, _album: AlbumId, _i: u32) -> Result<SideFileRec, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    /// The lyrics side file paired with track `id`, if any.
    fn lyrics_for(&self, _id: TrackId) -> Option<SideFileRec> {
        None
    }
    /// Number of ghosts. Ghosts are excluded from every count and order.
    fn ghost_count(&self) -> u32 {
        0
    }
    /// The `i`-th ghost (`i < ghost_count()`).
    fn ghost(&self, _i: u32) -> Result<GhostRec, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    /// Number of applied-move journal entries.
    fn journal_len(&self) -> u32 {
        0
    }
    /// The `i`-th journal entry, oldest first (`i < journal_len()`).
    fn journal_entry(&self, _i: u32) -> Result<JournalRec, CatalogError> {
        Err(CatalogError::OutOfRange)
    }

    // --- playlists live in the index (decision §8) ---
    fn playlist_count(&self) -> u32;
    fn playlist_name(&self, p: PlaylistId, buf: &mut [u8]) -> Result<usize, CatalogError>;
    fn playlist_len(&self, p: PlaylistId) -> u32;
    fn playlist_track(&self, p: PlaylistId, i: u32) -> Result<TrackId, CatalogError>;
}

/// Cover-art bytes for an `art_id`, written into a caller buffer. On the DAP the
/// bytes are a baked 1-bit grayscale thumbnail (decision §8); on the desktop an
/// adapter may hand back the original file's bytes.
pub trait ArtStore {
    fn art(&self, art_id: u32, buf: &mut [u8]) -> Result<usize, CatalogError>;
}

/// Errors any `Catalog`/`ArtStore` read can surface. Intentionally small and
/// `Copy` so it costs nothing on the embedded side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogError {
    /// Id / index out of range.
    OutOfRange,
    /// The caller buffer was too small for the value.
    Truncated,
    /// The backing store returned malformed/corrupt data.
    Corrupt,
    /// Underlying I/O failure (SD read, etc.).
    Io,
}

#[cfg(test)]
mod packed_date_tests {
    use super::PackedDate;

    #[test]
    fn packs_and_unpacks_components() {
        let d = PackedDate::new(1973, 8, 7);
        assert_eq!(d.year(), 1973);
        assert_eq!(d.month(), 8);
        assert_eq!(d.day(), 7);
        assert!(d.is_known());
    }

    #[test]
    fn year_only_has_zero_month_and_day() {
        let d = PackedDate::from_year(2015);
        assert_eq!(d.year(), 2015);
        assert_eq!(d.month(), 0);
        assert_eq!(d.day(), 0);
        assert!(d.is_known());
    }

    #[test]
    fn out_of_range_month_or_day_is_dropped_to_unknown_component() {
        let d = PackedDate::new(2001, 13, 40);
        assert_eq!(d.year(), 2001);
        assert_eq!(d.month(), 0);
        assert_eq!(d.day(), 0);
    }

    #[test]
    fn zero_is_fully_unknown_and_sorts_last() {
        assert_eq!(PackedDate::UNKNOWN, PackedDate::default());
        assert!(!PackedDate::UNKNOWN.is_known());
        assert_eq!(PackedDate::UNKNOWN.sort_key(), u32::MAX);
    }

    #[test]
    fn sort_key_is_chronological() {
        // Earlier date → smaller sort key; same year, later month → larger.
        assert!(PackedDate::from_year(1973).sort_key() < PackedDate::from_year(2015).sort_key());
        assert!(PackedDate::new(1973, 1, 1).sort_key() < PackedDate::new(1973, 12, 1).sort_key());
        // Any known date sorts before unknown.
        assert!(PackedDate::from_year(2200).sort_key() < PackedDate::UNKNOWN.sort_key());
    }
}

#[cfg(all(test, feature = "serde"))]
mod packed_date_serde_tests {
    use super::PackedDate;

    /// `PackedDate` is a bare `u32` newtype — it must serialize transparently as
    /// the plain integer (not a wrapped object) and round-trip exactly, since
    /// `soul-audio-import`'s `RawTrack`/`ScanCache` embed it in the persisted
    /// warm-scan cache.
    #[test]
    fn serializes_as_a_bare_u32_and_round_trips() {
        let d = PackedDate::new(1973, 8, 7);
        let json = serde_json::to_string(&d).expect("serialize");
        assert_eq!(json, d.0.to_string());

        let back: PackedDate = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, d);
    }
}

#[cfg(test)]
mod v9_model_tests {
    use super::*;

    #[test]
    fn mbid_parses_case_insensitively_and_prints_lowercase() {
        let m = Mbid::parse(" 0B1E5B0A-1111-4222-8333-444455556666 ").unwrap();
        let mut out = [0u8; 36];
        m.write_text(&mut out);
        assert_eq!(&out, b"0b1e5b0a-1111-4222-8333-444455556666");
        assert_eq!(m.0[0], 0x0b);
        assert_eq!(Mbid::parse("not-a-uuid"), None);
        assert_eq!(
            Mbid::parse("0b1e5b0a111142228333444455556666abcd"),
            None,
            "hyphens are required"
        );
        assert_eq!(Mbid::parse("zz1e5b0a-1111-4222-8333-444455556666"), None);
    }

    #[test]
    fn ghost_reason_codes_are_stable() {
        assert_eq!(GhostReason::from_u8(1), Some(GhostReason::Missing));
        assert_eq!(GhostReason::from_u8(2), Some(GhostReason::Unreadable));
        assert_eq!(GhostReason::from_u8(0), None);
    }
}
