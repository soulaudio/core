//! The baker (desktop, `build` feature): validates a [`CatalogInput`], orders
//! it, and writes `.soulidx` v9 bytes. Limits fail loudly ([`BakeError`]).

// The crate is `no_std` outside tests; the baker is std-only.
use std::prelude::rust_2024::*;
use std::vec;

use soul_audio_catalog::{
    GhostReason, LoudnessRec, NO_FOLDER, PackedDate, SideDetail, SideKind, SideRole,
};

pub use crate::layout::JOURNAL_CAP;

#[doc(hidden)]
pub mod benchkit;
mod emit;
mod heap;
mod order;
#[doc(hidden)]
pub mod synth;

/// One track. `artist`/`album`/`genre`/`folder` are dense ids into the
/// [`CatalogInput`] tables; `file_name` is the leaf (`01 - Aria.flac`).
#[derive(Clone, Debug, Default)]
pub struct TrackInput {
    pub title: String,
    pub artist: u32,
    pub album: u32,
    pub genre: u32,
    pub folder: u32,
    pub track_no: u16,
    /// 1-based; > 255 is a bake error.
    pub disc_no: u16,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub bits_per_sample: u8,
    pub channels: u8,
    pub file_name: String,
    /// `soul_audio_catalog::FLAG_HAS_EMBEDDED_ART | FLAG_HAS_EMBEDDED_LYRICS | FLAG_EMBEDDED_LYRICS_SYNCED | FLAG_HAS_INFERRED`.
    pub flags: u8,
    /// Which Tier-1 fields were inferred from the path rather than read from a
    /// tag, as a `soul-audio-import` `FieldMask` bitmask (title=1, artist=2,
    /// album=4, album-artist=8, year=16, track=32, disc=64); `0` = every field
    /// came from a tag. Set alongside `FLAG_HAS_INFERRED`; emitted into the
    /// optional `TRACK_PROVENANCE` section.
    pub provenance: u16,
    /// How confident each inferred field is, packed 2 bits per field (the same
    /// field bits as `provenance`: None=0, Low=1, Med=2, High=3), as a
    /// `soul-audio-import` `ConfidenceMask`. `0` for a field that came from a
    /// tag (or the whole mask when nothing was inferred). Emitted into the
    /// optional `TRACK_CONFIDENCE` section, which pairs with `provenance`.
    pub confidence: u16,
    /// Composer credit (multi-value joined with `"; "`), empty when untagged.
    /// Emitted into the optional `TRACK_COMPOSER` string section.
    pub composer: String,
    /// Free-text comment, empty when untagged. Emitted into the optional
    /// `TRACK_COMMENT` string section.
    pub comment: String,
    /// MusicBrainz recording id (text), empty when untagged.
    pub mbid: String,
    /// Disc subtitle; the first non-empty one per (album, disc) is baked.
    pub disc_subtitle: String,
    pub loudness: Option<LoudnessRec>,
    /// Stable per-source identity; `0` = none. If any track has a uid, every
    /// track must have a distinct non-zero one.
    pub uid: u32,
    /// Content identity of the audio (`soul_audio_catalog::AudioKey`); `0` = none.
    pub audio_key: u64,
    /// `Some` for a virtual track (a part of the image file `file_name`).
    pub segment: Option<SegmentInput>,
}

/// The sample range of a virtual track (`soul_audio_catalog::Segment`). The
/// segments of one image (same folder + file name) must be ordered and
/// disjoint: sorted by `start_sample`, their `cue_track`s strictly rise and
/// each ends (`end_sample != 0`) at or before the next one starts. An image
/// is never also a whole-file track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SegmentInput {
    /// Below 2^40.
    pub start_sample: u64,
    /// `0` = to the end of the file, else after `start_sample` and below 2^40.
    pub end_sample: u64,
    pub cue_track: u8,
    /// The cue sheet: an index into [`CatalogInput::side_files`], a
    /// `SideDetail::CueImage` row of the track's album; `None` for an
    /// embedded CUESHEET.
    pub cue_side: Option<u32>,
    /// `soul_audio_catalog::SEGMENT_*` bits.
    pub flags: u8,
}

/// One album (folder-isolated by the importer).
#[derive(Clone, Debug, Default)]
pub struct AlbumMeta {
    pub title: String,
    pub album_artist: u32,
    pub original_date: PackedDate,
    pub release_date: PackedDate,
    /// The album ROOT folder.
    pub folder: u32,
    /// `0` is stored as 1; > 255 is a bake error.
    pub disc_count: u16,
    /// MusicBrainz release id (text), empty when untagged.
    pub mb_album_id: String,
    /// Stable per-source album identity; `0` = none.
    pub uid: u32,
}

/// One folder: `path` is root-relative and `/`-separated; `parent` is the
/// enclosing folder or `NO_FOLDER`. `path` must extend its parent's path
/// (`parent/leaf`); a top-level folder stores its whole path as its leaf.
#[derive(Clone, Debug)]
pub struct FolderInput {
    pub path: String,
    pub parent: u32,
}

impl Default for FolderInput {
    fn default() -> Self {
        Self {
            path: String::new(),
            parent: NO_FOLDER,
        }
    }
}

/// A non-audio file attributed to an album. `name` is relative to the album
/// root; in `detail`, `Lyrics.track` and `CueImage.first_track` are indices
/// into [`CatalogInput::tracks`] (the baker maps them to TrackIds). `detail`
/// must be `None` or match `kind` (`CueImage` is an `Info` kind); a
/// `CueImage` row names exactly the virtual tracks whose `cue_side` is this
/// row, which must be `count` consecutive TrackIds starting at
/// `first_track`'s.
#[derive(Clone, Debug)]
pub struct SideFileInput {
    pub album: u32,
    pub name: String,
    pub kind: SideKind,
    pub role: SideRole,
    /// 0 = whole album.
    pub disc: u8,
    /// Bytes; must be below 2^40.
    pub size: u64,
    pub mtime_s: u32,
    pub content_key: u64,
    pub detail: SideDetail,
}

impl Default for SideFileInput {
    fn default() -> Self {
        Self {
            album: 0,
            name: String::new(),
            kind: SideKind::Other,
            role: SideRole::Other,
            disc: 0,
            size: 0,
            mtime_s: 0,
            content_key: 0,
            detail: SideDetail::None,
        }
    }
}

/// A track that vanished and was not matched (`soul_audio_catalog::GhostRec`).
/// `folder` is its last folder or `NO_FOLDER` (then `name` is the whole
/// root-relative path).
#[derive(Clone, Debug)]
pub struct GhostInput {
    pub uid: u32,
    pub audio_key: u64,
    pub folder: u32,
    pub name: String,
    pub last_seen_s: u32,
    pub reason: GhostReason,
    pub title: String,
    pub artist: String,
    pub album: String,
}

impl Default for GhostInput {
    fn default() -> Self {
        Self {
            uid: 0,
            audio_key: 0,
            folder: NO_FOLDER,
            name: String::new(),
            last_seen_s: 0,
            reason: GhostReason::Missing,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
        }
    }
}

/// One playlist; `tracks` are indices into [`CatalogInput::tracks`].
#[derive(Clone, Debug, Default)]
pub struct PlaylistInput {
    pub name: String,
    pub tracks: Vec<u32>,
}

/// One artist credit on a track or album: the linked artist entity (an index
/// into [`CatalogInput::artists`]), the name as credited here, the join phrase
/// that follows it when reassembling the display string (`" feat. "`, `" & "`,
/// `", "`, `""`), and the role (`soul_audio_catalog::ArtistRole as u8`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreditInput {
    pub artist: u32,
    pub credited_name: String,
    pub join_phrase: String,
    pub role: u8,
}

/// The desktop-built catalog handed to the baker.
#[derive(Clone, Debug, Default)]
pub struct CatalogInput {
    pub tracks: Vec<TrackInput>,
    pub artists: Vec<String>,
    /// Aligned to `artists`; empty entries fall back to the display name.
    pub artist_sorts: Vec<String>,
    /// Aligned to `artists`: each artist's namespaced entity key
    /// (`mbid:`/`name:`/`raw:`), the stable identity that merges name variants.
    /// Empty when the bake predates entity keys; a consumer then groups by name.
    pub artist_entity_keys: Vec<String>,
    pub genres: Vec<String>,
    pub albums: Vec<AlbumMeta>,
    pub folders: Vec<FolderInput>,
    pub playlists: Vec<PlaylistInput>,
    /// Per-album cover bytes for [`bake_art`], aligned to `albums`.
    pub covers: Vec<Option<Vec<u8>>>,
    /// Random per-library-root id (0 = ephemeral bake).
    pub source_uid: u64,
    /// Side files, any order (the baker groups them by album, stably).
    pub side_files: Vec<SideFileInput>,
    pub ghosts: Vec<GhostInput>,
    /// Applied moves `(old, new)` as normalized root-relative locators, oldest
    /// first; only the last [`JOURNAL_CAP`] are baked.
    pub journal: Vec<(String, String)>,
    /// Per-track artist credit lists, aligned to `tracks`. An empty inner vec
    /// (or an absent entry) means "no list"; readers fall back to the single
    /// [`TrackInput::artist`] as one `Main` credit. Baked into the optional
    /// `TRACK_ARTISTS`/`TRACK_ARTIST_RECS` sections.
    pub track_credits: Vec<Vec<CreditInput>>,
    /// Per-album product/release-level credit lists, aligned to `albums`. Empty
    /// falls back to [`AlbumMeta::album_artist`]. Baked into `ALBUM_ARTISTS`.
    pub album_credits: Vec<Vec<CreditInput>>,
    /// Per-track genre id lists (indices into `genres`), aligned to `tracks`.
    /// Empty falls back to the single `TrackInput.genre`. Baked into
    /// `TRACK_GENRES`.
    pub track_genres: Vec<Vec<u32>>,
    /// Per-album compilation flag (Various-Artists release), aligned to `albums`.
    /// Baked into the optional `ALBUM_FLAGS` section only when any album is set
    /// (so a non-compilation library costs zero bytes).
    pub album_compilation: Vec<bool>,
}

/// Why a bake was refused. Nothing is ever silently truncated or masked.
#[derive(Debug)]
pub enum BakeError {
    TooManyEntities {
        what: &'static str,
        count: usize,
    },
    StringTooLong {
        len: usize,
    },
    HeapOverflow {
        len: u64,
    },
    FileTooLarge {
        len: u64,
    },
    BadRef {
        what: &'static str,
        index: usize,
        value: u32,
    },
    FieldOverflow {
        what: &'static str,
        index: usize,
        value: u64,
    },
    DuplicateUid {
        uid: u32,
    },
    /// A segment table that is not ordered and disjoint (see [`SegmentInput`]).
    BadSegment {
        what: &'static str,
        index: usize,
    },
    Io(std::io::Error),
}

impl core::fmt::Display for BakeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            BakeError::TooManyEntities { what, count } => write!(f, "too many {what}: {count}"),
            BakeError::StringTooLong { len } => write!(f, "string of {len} bytes exceeds 65535"),
            BakeError::HeapOverflow { len } => {
                write!(f, "string heap of {len} bytes exceeds 4 GiB")
            }
            BakeError::FileTooLarge { len } => write!(f, "index of {len} bytes exceeds 4 GiB"),
            BakeError::BadRef { what, index, value } => {
                write!(f, "{what} #{index} refers to missing id {value}")
            }
            BakeError::FieldOverflow { what, index, value } => {
                write!(f, "{what} #{index} = {value} does not fit")
            }
            BakeError::DuplicateUid { uid } => write!(f, "uid {uid} is used by two tracks"),
            BakeError::BadSegment { what, index } => write!(f, "track #{index}: {what}"),
            BakeError::Io(e) => write!(f, "writing the index: {e}"),
        }
    }
}

impl std::error::Error for BakeError {}

impl From<BakeError> for std::io::Error {
    fn from(e: BakeError) -> Self {
        match e {
            BakeError::Io(io) => io,
            other => std::io::Error::new(std::io::ErrorKind::InvalidData, other.to_string()),
        }
    }
}

/// Artist `i`'s sort name: the tag when non-empty, else the display name.
pub(crate) fn sort_of(input: &CatalogInput, i: usize) -> &str {
    input
        .artist_sorts
        .get(i)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&input.artists[i])
}

/// Default cover art size baked into `art.blob` (see [`bake_art`]).
pub const ART_W: u16 = 200;
pub const ART_H: u16 = 200;

/// Encodes each album's cover (via [`soul_audio_artbake::build::encode_cover`])
/// into an `art.blob`, deduping identical bitmaps with
/// [`soul_audio_artbake::build::ArtBlobWriter`]. Returns the blob bytes and
/// the per-album `art_id` (aligned to `input.albums`; `0` = no art). An
/// album with no cover (`None`/missing index) or an unsupported/corrupt
/// cover (`encode_cover` error) gets `art_id = 0` — best-effort, never
/// panics.
#[must_use]
pub fn bake_art(input: &CatalogInput, width: u16, height: u16) -> (Vec<u8>, Vec<u32>) {
    let mut writer = soul_audio_artbake::build::ArtBlobWriter::new(width, height);
    let mut album_art_id = vec![0u32; input.albums.len()];
    for (i, id) in album_art_id.iter_mut().enumerate() {
        if let Some(Some(bytes)) = input.covers.get(i) {
            if let Ok(bitmap) = soul_audio_artbake::build::encode_cover(bytes, width, height) {
                *id = writer.add(bitmap);
            }
        }
    }
    (writer.finish(), album_art_id)
}

/// Bake with `art_id = 0` everywhere.
pub fn write_index(input: &CatalogInput) -> Result<Vec<u8>, BakeError> {
    write_index_with_art(input, &[])
}

/// Bake, threading `album_art_id` (aligned to `input.albums`, from [`bake_art`]) into album rows.
pub fn write_index_with_art(
    input: &CatalogInput,
    album_art_id: &[u32],
) -> Result<Vec<u8>, BakeError> {
    let plan = emit::Plan::new(input, album_art_id)?;
    let mut out = Vec::with_capacity(plan.file_len() as usize);
    plan.write_to(&mut out).map_err(BakeError::Io)?;
    Ok(out)
}

/// Result of a [`write_index_to`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BakeStats {
    /// Bytes written (the index file's length).
    pub bytes: u64,
    pub tracks: u32,
}

/// Bake straight to `path`, atomically: write `<path>.tmp` through a 1 MiB
/// buffered writer, `fsync`, then rename over `path` — the bytes are exactly
/// [`write_index_with_art`]'s, without holding the whole file in memory. On any
/// error the temp file is removed and `path` keeps its previous content.
pub fn write_index_to(
    input: &CatalogInput,
    album_art_id: &[u32],
    path: &std::path::Path,
) -> Result<BakeStats, BakeError> {
    use std::io::Write as _;
    let plan = emit::Plan::new(input, album_art_id)?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    let result = (|| -> std::io::Result<()> {
        let file = std::fs::File::create(&tmp)?;
        let mut w = std::io::BufWriter::with_capacity(1 << 20, file);
        plan.write_to(&mut w)?;
        w.flush()?;
        w.get_ref().sync_all()?;
        drop(w);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(BakeError::Io(e));
    }
    Ok(BakeStats {
        bytes: plan.file_len(),
        tracks: input.tracks.len() as u32,
    })
}
