//! The `.soulidx` on-SD catalog index: a no_std/no-alloc **reader** (DAP +
//! desktop browse) and, behind `build`, a std **baker** (desktop).
//!
//! # Versioning
//! Exact-version: any `format_version` other than [`FORMAT_VERSION`] (12) reads
//! as an empty catalog; [`IndexReader::is_current`] tells a stale index from an
//! empty library. Within v12, new **optional sections** may be added (unknown
//! section tags are skipped); any other layout change bumps the version. v12
//! added the optional per-track `TRACK_COMPOSER` and `TRACK_COMMENT` string
//! sections over v11 (which had added `TRACK_CONFIDENCE` over v10, and v10
//! `TRACK_PROVENANCE` over v9).
//!
//! # Identity
//! A `TrackId` is the record's position in ArtistAlbumTrack order — dense,
//! O(1), and **not stable across bakes**. Persistent references use the uid
//! (`Catalog::track_uid`, `(source_uid, uid)` across sources).
//!
//! # Byte layout (all little-endian)
//! ```text
//! HEADER 64 B: 0 "SIDX" · 4 version u16 (11) · 6 flags u16 · 8 id width w u8 (2|3) ·
//!   9 offset width u8 (4) · 10 reserved u16 · 12 tracks · 16 albums · 20 artists ·
//!   24 genres · 28 folders · 32 playlists (u32 each) · 36 source_uid u64 ·
//!   44 heap_off · 48 heap_len · 52 dir_off · 56 dir_count · 60 disc rows (u32 each)
//! DIRECTORY at dir_off: dir_count × {tag u16, flags u16, off u32 (abs), len u32}
//! StrRef 5 B: off u32 (heap-relative) · len u8; len 255 → u16 length at heap[off], bytes at off+2
//! id: w bytes LE; all-ones = none (NO_FOLDER)
//! TRACKS     (row = TrackId, ArtistAlbumTrack order; 19+3w B): title StrRef · name template u8 ·
//!            album w · artist w · folder w · genre u16 · disc u8 · track_no u16 · duration_ms u32 ·
//!            rate code u8 (255 → RATES) · depth code<<4 | channels u8 · extension code u8 ·
//!            flags u8 (soul_audio_catalog FLAG_*: 0x01 embedded art, 0x02 embedded lyrics,
//!            0x04 lyrics synced, 0x08 loudness present, 0x10 SEGMENTED virtual track,
//!            0x20 HAS_INFERRED: any Tier-1 field inferred from the path; the per-field
//!            mask is the TRACK_PROVENANCE section)
//! ALBUMS     (34+3w B): title · album_artist w · original date u32 · release date u32 · root folder w ·
//!            art_id u32 · first_track w · track_count u32 · disc_count u8 · first_disc u32 ·
//!            first_side u32 · side_count u32
//! DISCS      (6 B, disc_count rows per album in album order): disc_no u8 · subtitle StrRef
//! ARTISTS    (10 B): name · sort name        GENRES (5 B): name
//! FOLDERS    (w+13 B): parent w · leaf StrRef · first u32 (Folder-axis position) · count u32
//! ORDERS     [Title, Album, Folder, Genre] × track_count × w TrackIds (ArtistAlbumTrack = identity)
//! FOLDER_LOCATOR folder_count × w, folders sorted by normalized path (norm_locator_byte)
//! PLAYLISTS  (opt) count × {name StrRef, len u32, run_off u32 (section-relative)}, then w-byte runs
//! LITERAL_NAMES (opt) {TrackId w, name StrRef} by TrackId — rows whose name template is 0
//! RATES      (opt) {TrackId w, rate u32} by TrackId — rows whose rate code is 255
//! SEGMENTS   (opt, 2w+12 B) {TrackId w, start u40, end u40 (0 = end of file), cue w (index into
//!            the album's side files, all-ones = none: an embedded CUESHEET), cue TRACK u8,
//!            flags u8 (SEGMENT_*)} by TrackId — virtual tracks of image files; present iff any.
//!            Per image (folder + name) the segments are ordered and disjoint; their literal
//!            names share one heap string; an image is never also a whole-file track (the
//!            locator resolves it only with a segment: Catalog::resolve_locator_at)
//! Optional sections below are written only when non-empty; sparse ones are sorted by id, unique.
//! UIDS       (opt) track_count × uid u32 (TrackId order); present iff any track has a uid (all
//!            non-zero, unique)
//! UID_INDEX  (opt, with UIDS) track_count × w TrackIds sorted by uid
//! AUDIO_KEYS (opt) track_count × key u64 (content identity; 0 = none): bit 63 = 1 → first 8 B of a
//!            non-zero FLAC STREAMINFO MD5, bit 63 = 0 → XXH3-64 of the retag-stable audio payload;
//!            present iff any key ≠ 0
//! ALBUM_UIDS (opt) album_count × uid u32 (0 = none); present iff any ≠ 0
//! TRACK_MBIDS (opt) {TrackId w, MBID 16 B} by TrackId — parseable recording ids only
//! ALBUM_MBIDS (opt) {AlbumId w, MBID 16 B} by AlbumId — parseable release ids only
//! LOUDNESS   (opt) {TrackId w, 5 × i16 (0.01 dB/LU, clamped): integrated, LRA, true peak, PLR,
//!            DR} by TrackId; the track row's flags carry FLAG_HAS_LOUDNESS
//! SIDE_FILES (opt, 30+w B, grouped by album; album first_side/side_count): album w · name StrRef ·
//!            kind u8 · role u8 · disc u8 · size u40 · mtime u32 · content key u64 · ext u32 ·
//!            fmt u8. role = SideRole (Image/Pdf), InfoKind (Info), lyrics flags (Lyrics), else 0;
//!            ext = width | height<<16 (Image), pages (Pdf), paired TrackId or u32::MAX (Lyrics),
//!            first virtual TrackId (Info, InfoKind::CueImage); fmt = ImageFormat code (0 =
//!            unknown), virtual track count (CueImage)
//! GHOSTS     (opt, 37+w B): uid u32 · audio key u64 · folder w (all-ones = none) · name StrRef ·
//!            last_seen u32 · reason u8 · title · artist · album StrRef
//! JOURNAL    (opt, 10 B): old StrRef · new StrRef — the newest JOURNAL_CAP (1024) moves, oldest first
//! TRACK_PROVENANCE (opt, v10) track_count × u16 (TrackId order): per-field inference mask
//!            (soul-audio-import FieldMask: title 1<<0 .. disc 1<<6); present iff any track's
//!            mask ≠ 0, paired with the track row's 0x20 FLAG_HAS_INFERRED
//! TRACK_CONFIDENCE (opt, v11) track_count × u16 (TrackId order): per-field inference confidence
//!            (soul-audio-import ConfidenceMask: 2 bits/field, None/Low/Med/High, same field bits
//!            as TRACK_PROVENANCE); present iff any track's mask ≠ 0, meaningful only where the
//!            matching provenance bit is set
//! TRACK_COMPOSER (opt, v12) track_count × 5-byte StrRef (TrackId order): per-track composer
//!            string; present iff any track carries a composer
//! TRACK_COMMENT (opt, v12) track_count × 5-byte StrRef (TrackId order): per-track free-text
//!            comment; present iff any track carries a comment
//! STRING HEAP last; track titles first, in record order
//! ```
//! A track's file is `root / folder_path(folder) / file_name(id)`; the name is
//! rendered from its template ([`names`]) unless stored literally.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(unconditional_recursion)]

#[cfg(feature = "alloc")]
extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

/// Collation sort keys for browse ordering — byte-comparable keys the desktop
/// baker sorts by and the desktop `MultiCatalog` merge compares; the device only
/// ever reads the frozen order (no collation on `no_std`).
#[cfg(feature = "alloc")]
pub mod collation;

/// Byte-level primitives of the v9 layout (header, section directory, string
/// refs, w-byte ids, row sizes, column offsets, value codes). no_std, no-alloc.
pub mod layout;

/// File-name rules shared with the organizer (sanitizer, name templates,
/// extension codes). no_std, no-alloc; owned helpers behind `alloc`.
pub mod names;

mod reader;

pub use layout::MAGIC;
pub use reader::{IndexReader, MAX_FOLDER_DEPTH, MAX_LOCATOR_NAME};

/// The format version this crate reads and writes.
pub const FORMAT_VERSION: u16 = layout::FORMAT_V12;

/// Normalize one path byte for locator-key matching: `\` folds to `/` and ASCII
/// `A..=Z` lower-cases (non-ASCII bytes pass through). Matches
/// `TrackLocator::key()` (`replace('\\', "/").to_lowercase()`) for ASCII paths,
/// which real file paths are; applied per byte so the no-alloc DAP reader can
/// reconstruct + compare a probe's key without allocating or Unicode-casing. The
/// baker and the reader MUST use this same function or the binary search breaks.
#[inline]
pub const fn norm_locator_byte(b: u8) -> u8 {
    if b == b'\\' {
        b'/'
    } else {
        b.to_ascii_lowercase()
    }
}

#[cfg(feature = "build")]
pub mod build;
