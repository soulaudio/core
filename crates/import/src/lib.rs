//! Desktop library importer (std): scan a music tree, reconcile identity, bake a
//! `.soulidx` the DAP reads verbatim.
//!
//! Walks a music tree, reads tags with [`soul_audio_tags`], interns names into a
//! dense-id catalog with **folder-isolation** (album identity = album root
//! folder + title + MusicBrainz release id; a `CD1`/`Disc 2` folder folds into
//! its parent via [`soul_audio_tags::disc_folder`]), and bakes the index with
//! [`soul_audio_index::build`]. This is the "desktop bakes, device reads" split
//! from the architecture spec — the heavy scan happens here, never on the DAP.
//! The normative on-disk byte layout lives in the [`soul_audio_index`] module
//! doc; the design rationale is the v9 spec
//! (`docs/superpowers/specs/2026-11-26-soulidx-v9-design.md`).
//!
//! # Scanning
//! [`scan_incremental`] walks + `stat`s every folder on every scan (there is **no
//! folder-mtime gating**: it was measured slower and served stale side-file
//! facts), re-reads only files whose [`FileStamp`] changed, and returns a
//! [`ScanOutcome`] (the [`CatalogInput`] to bake, the updated [`ScanCache`], and
//! what moved / ghosted / relinked). A
//! warm rescan with no changes opens no file. [`scan`]/[`bake`]/[`export`] are
//! one-shot convenience wrappers over an ephemeral cache.
//!
//! # Identity (move-proof uids)
//! Every track gets a `u32` **uid**, minted monotonically per library root and
//! **never reused**; `(source_uid, uid)` is global. Reconciliation on each scan
//! carries a uid across a rename / move / retag / re-encode by matching vanished
//! paths to new ones in order — journal → audio key ±1 ms → MusicBrainz
//! recording id ±1 ms → same-folder-same-stem format change — see [`MatchRule`]
//! (its module documents the full tie-break ordering). A live path whose audio
//! key changed falls back to its own prior identity when the duration is
//! unchanged (the same-path fallback). The **audio key** is 8 bytes: the first 8
//! bytes of a non-zero FLAC STREAMINFO MD5, else XXH3-64 of the retag-stable
//! audio payload ([`soul_audio_tags::payload`], hashed with `twox-hash`) — see
//! [`content_key`]. An **album uid** is minted per album identity and inherited
//! by a moved/renamed album from the vanished album the **majority of its
//! tracks** came from. Unmatched vanished tracks become **ghosts**
//! ([`Ghost`]) — kept, excluded from every order/count, and **never
//! auto-purged**; [`purge_ghosts`] forgets them explicitly and [`relink`]
//! re-attaches one to a path by hand. A ghost whose key/MBID reappears is
//! relinked automatically by the same matching.
//!
//! # Move journal
//! Anyone who moves files (our organizer in 0b, or a third party) records
//! `old → new` in `<root>/.soulidx/moves.journal` via [`journal::record`]; the
//! next scan applies it first (exact, so it beats every heuristic) and returns a
//! [`journal::Mark`] the head truncates afterward. A **read-only library is
//! never written**: a missing journal reads as empty and scanning writes
//! nothing under the root. See the [`journal`] module for the locking, crash-
//! safety and truncation contract.
//!
//! # Side files & covers
//! Non-audio files (scans, booklets, logs, cue sheets, lyrics) are attributed to
//! their album root and classified by [`soul_audio_tags::side`] — the one rule
//! shared with the organizer — with header-only dimensions/page counts from
//! [`soul_audio_tags::media_info`]. Files under a folder common to several
//! albums are attributed to none. Cover art is chosen from the same walk (no
//! per-album rescan, no track open); [`ScanOutcome::covers`] yields ordered
//! candidates whose bytes are read lazily by [`load_covers`].
//!
//! # Cue images (Phase 0c seam)
//! A single-file album cut by a cue sheet is modelled as **virtual tracks** (a
//! `segments` row giving each one's sample range). v9 carries the format and
//! identity; the parser is Phase 0c. [`scan_incremental_with`] takes a
//! [`Segmenter`] (`{ id, cut }`) that turns an image + cue into a segment table;
//! [`Segmenter::NONE`] (used by [`scan_incremental`]) makes no file an image.
//! Segment uids survive rescans, moves of image + cue, and cue edits (carried by
//! start sample, then by cue TRACK).
//!
//! # Cache versioning
//! A [`ScanCache`] splits into two separately persisted halves
//! ([`ScanCache::into_parts`] / [`ScanCache::from_parts`]): the disposable
//! [`Metadata`] (`path → stamp + RawTrack`, [`SCAN_CACHE_VERSION`]) and the
//! never-disposable [`Identity`] (uids, ghosts, the move log,
//! [`IDENTITY_VERSION`], persisted via the core-owned [`Identity::encode`] /
//! [`Identity::decode`] codec). Each half carries its own version so bumping the
//! metadata schema re-reads files but **keeps every uid**.
//!
//! # Head integration (Phase 0b)
//! The ng/desktop head owns persistence and publishing. The contract that keeps
//! uids sound:
//! 1. **Persist [`Identity`] atomically *before* publishing a bake** or handing
//!    its uids to anyone. A bake carries freshly minted uids; if it is published
//!    and the identity write is then lost, the next scan starts from the older
//!    counter and re-mints those uids for other tracks (**uid reuse**). Write
//!    the two halves separately ([`ScanCache::into_parts`]), each checked against
//!    its own version on load ([`SCAN_CACHE_VERSION`] and [`IDENTITY_VERSION`]):
//!    a newer [`Identity`] is [`IdentityDecodeError::NewerVersion`], never a
//!    silent discard.
//! 2. **After the identity is safely on disk, call [`journal::truncate`]** with
//!    the scan's [`journal::Mark`] (`ScanOutcome::journal_mark`), retrying on
//!    failure. Truncating first would lose the moves if the identity write then
//!    failed; a crash between the two re-reads the same lines harmlessly.
//! 3. **Detect an identity reset** by a changed [`source_uid`](ScanCache::source_uid)
//!    in the bake ([`soul_audio_catalog::Catalog::source_uid`]): a lost identity
//!    mints a new `source_uid` and new uids from 1 — a new namespace, not a
//!    renumbering. Re-attach user data by path / audio key / MBID or drop it;
//!    never read the new uids as the old ones.
//! 4. **TrackIds are unstable across bakes** (dense ArtistAlbumTrack positions).
//!    Persist uids / [`soul_audio_catalog::TrackRef`] `(source_uid, uid)`, never
//!    TrackIds.
#![forbid(unsafe_code)]
#![deny(unconditional_recursion)]

use std::collections::HashMap;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use soul_audio_catalog::{
    ArtistRole, FLAG_EMBEDDED_LYRICS_SYNCED, FLAG_HAS_EMBEDDED_ART, FLAG_HAS_EMBEDDED_LYRICS,
    FLAG_HAS_INFERRED, GhostReason, InfoKind, NO_FOLDER, SideKind,
};
use soul_audio_index::build::{
    AlbumMeta, CatalogInput, CreditInput, FolderInput, GhostInput, SegmentInput, SideFileInput,
    TrackInput,
};
use soul_audio_tags::disc_folder::{self, DiscFolder};
use soul_audio_tags::{EmbeddedCueTrack, StreamFacts, Tags, read_owned};

use crate::infer::{
    ConfidenceMask, FieldMask, Inferred, infer_from_path, is_placeholder, refine_folder,
};

pub mod artist_credit;
mod cover;
mod cue_decode;
mod cue_segment;
pub mod entity;
pub mod genre_norm;
mod identity;
mod identity_codec;
mod infer;
pub mod journal;
mod keys;
mod segments;
mod sidefiles;
mod walk;

pub use cover::CoverChoice;
pub use cue_segment::cue_segmenter;
pub use identity::{FORMAT_CHANGE_TOLERANCE_MS, MatchRule};
pub use identity_codec::{IDENTITY_MAGIC, IdentityDecodeError};
pub use keys::{KIND_FLAC_MD5, content_key};
use segments::{
    CachedSegment, SegGone, carry_segments, link_cues, segment_duration_ms, segment_tables,
    virtual_track,
};
pub use segments::{SegmentIdentity, SegmentSpec, Segmenter};
pub use sidefiles::SideMeta;
use walk::{WalkCtx, Walked};

/// Extensions the decoders support (lower-cased comparison). Together with
/// [`KNOWN_AUDIO_WE_DO_NOT_DECODE`] this is exactly
/// `soul_audio_tags::side::AUDIO_EXTS`, pinned by a test.
///
/// Every entry here is also gated on its decoder actually being compiled in —
/// see [`is_supported`], which is what `"aac"` depends on.
const SUPPORTED: &[&str] = &[
    "wav", "flac", "mp3", "mp2", "mp1", "m4a", "aac", "ogg", "oga", "opus", "aiff", "aifc", "aif",
    "dsf", "dff", "mka", "webm", "wv", "caf",
];
/// Audio formats this library does not decode, but which a music collection
/// plausibly contains. Listed so a scan can SAY it skipped them instead of
/// silently dropping files — a user whose `.wma` rips vanish has no way to tell
/// a deliberate limitation from a broken scan.
///
/// Together with [`SUPPORTED`] this is exactly `soul_audio_tags::side::AUDIO_EXTS`
/// (pinned by a test). Best-effort and deliberately short: the point is to name the common cases,
/// not to enumerate every container in existence. Anything not here (artwork,
/// cue sheets, text) is simply not audio and is never mentioned.
const KNOWN_AUDIO_WE_DO_NOT_DECODE: &[&str] = &[
    "wma", "ape", "mpc", "tta", "shn", "ra", "m4b", "m4p", "au", "ac3", "dts", "amr",
];

/// Why a file the scan walked past was not imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SkipReason {
    /// The format is one this library knows, but its decoder was not compiled
    /// into this build — AAC is gated behind an opt-in feature (patent). A
    /// different build of the same app WOULD play these files.
    DecoderDisabled,
    /// A recognised audio format this library does not decode at all.
    UnsupportedFormat,
}

/// Files the scan passed over, grouped by extension: "12 .aac files, because the
/// decoder is disabled". Grouped rather than listed because a real library
/// yields thousands of paths and a user only needs the shape of the problem.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SkippedGroup {
    /// Lower-cased, without the dot.
    pub extension: String,
    pub reason: SkipReason,
    pub count: usize,
}

/// Accumulates skips during a walk. Counts only — see [`SkippedGroup`].
#[derive(Debug, Default)]
pub(crate) struct Skips {
    by_ext: BTreeMap<String, (SkipReason, usize)>,
}

impl Skips {
    /// Note that `path` was not imported, if it is audio worth mentioning.
    pub(crate) fn record(&mut self, path: &Path) {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return;
        };
        let ext = ext.to_ascii_lowercase();
        let reason = if SUPPORTED.contains(&ext.as_str()) {
            // In the supported set yet skipped: the decoder is not built in.
            SkipReason::DecoderDisabled
        } else if KNOWN_AUDIO_WE_DO_NOT_DECODE.contains(&ext.as_str()) {
            SkipReason::UnsupportedFormat
        } else {
            return; // not audio — nothing to tell the user
        };
        let entry = self.by_ext.entry(ext).or_insert((reason, 0));
        entry.1 += 1;
    }

    pub(crate) fn into_groups(self) -> Vec<SkippedGroup> {
        self.by_ext
            .into_iter()
            .map(|(extension, (reason, count))| SkippedGroup {
                extension,
                reason,
                count,
            })
            .collect()
    }
}

/// Whether a scan should import `path`.
///
/// The extension must be one the decoders handle AND its decoder must be built
/// into this binary. The second half matters because AAC is gated behind an
/// opt-in feature (patent): without the check, a product that does not take the
/// licence still imports the user's `.aac` files, shows them in the library, and
/// only fails when they press play. Not listing them is the honest behaviour.
///
/// `.m4a` cannot be filtered this way — the container carries ALAC as well as
/// AAC, and only a decode can tell them apart — so an AAC-in-MP4 file stays
/// listed and unplayable in an AAC-less build.
fn is_supported(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    if !SUPPORTED.contains(&ext.as_str()) {
        return false;
    }
    // `AAC_ENABLED` reflects the feature as resolved across the whole dependency
    // graph, so this agrees with whatever decoder was actually compiled.
    ext != "aac" || soul_audio_core::AAC_ENABLED
}

/// Open `path` once: tags + stream facts, then the audio key over the same
/// handle. A failed tag read (e.g. a tagless MP3 the sniffer cannot place)
/// still yields the audio key, with default tags and facts.
fn read_meta(path: &Path) -> Option<(Tags, StreamFacts, u64)> {
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut src = embedded_io_adapters::std::FromStd::new(file);
    let (tags, facts) = read_owned(&mut src).unwrap_or_default();
    let key = keys::audio_key(&mut src, len, &facts);
    Some((tags, facts, key))
}

/// Dense-id interner for the three entity kinds, preserving first-seen order so
/// ids are deterministic given the sorted walk.
#[derive(Default)]
struct Interner {
    artist_ids: HashMap<String, u32>,
    artists: Vec<String>,
    // Parallel to `artists`: each artist's sort-name ("Clapton, Eric"), defaulting
    // to the display name and upgraded in place the first time an occurrence
    // carries a sort tag.
    artist_sorts: Vec<String>,
    // Genre names have no sort variant (unlike artists). Dedupe is keyed on the
    // canonical matching key (see `genre_norm`) so spelling/case variants fold
    // into one entity; `genres[id]` holds the clean display name for genre `id`.
    genre_ids: HashMap<String, u32>,
    genres: Vec<String>,
    folder_ids: HashMap<PathBuf, u32>,
    folders: Vec<FolderInput>,
    // album key = (album-root folder id, title, effective MB release id) → folder-isolation
    // that folds disc folders and splits releases dumped into one folder.
    album_ids: HashMap<(u32, String, String), u32>,
    albums: Vec<AlbumMeta>,
    // Parallel to `albums`, recorded on first sight: the album's filesystem
    // folder and its representative track (input index) — the cover choice's
    // inputs.
    album_dirs: Vec<PathBuf>,
    album_tracks: Vec<usize>,
}

impl Interner {
    /// Intern an artist by display `name`, recording its `sort` name (e.g. from
    /// `ARTISTSORT`/`ALBUMARTISTSORT`). The sort-name defaults to the display name
    /// and is upgraded in place the first time an occurrence supplies a real one,
    /// so a sort tag on any sighting wins even if the first sighting lacked it.
    fn artist(&mut self, name: &str, sort: Option<&str>) -> u32 {
        if let Some(&id) = self.artist_ids.get(name) {
            if let Some(s) = sort.filter(|s| !s.is_empty()) {
                let i = id as usize;
                if self.artist_sorts[i] == self.artists[i] {
                    self.artist_sorts[i] = s.to_owned(); // still default → upgrade
                }
            }
            return id;
        }
        let id = self.artists.len() as u32;
        self.artists.push(name.to_owned());
        self.artist_sorts
            .push(sort.filter(|s| !s.is_empty()).unwrap_or(name).to_owned());
        self.artist_ids.insert(name.to_owned(), id);
        id
    }

    /// Intern a genre by raw tag `name`, returning its dense id. The name is
    /// canonicalized (see [`genre_norm`]) into a matching key plus a display
    /// name: dedupe is by the key, so variant spellings fold into one entity,
    /// and `genres` stores the display name on first sight. A multi-value tag
    /// ("Hip-Hop/Rap") is split and its PRIMARY (first-listed) genre is kept;
    /// the single genre id per track is unchanged by this.
    fn genre(&mut self, name: &str) -> u32 {
        // Canonicalize to a (matching key, display) pair: the key dedupes so
        // variant spellings ("Hip-Hop" / "Hip Hop" / "hiphop") fold into one
        // entity, while the display is the clean name shown to the user. A
        // multi-value string is split on `; / ,` and the first component wins,
        // so compound buckets ("Hip-Hop/Rap") dissolve into real genres.
        // `extract_raw` already substitutes "Unknown Genre" for blank input;
        // `primary_genre` is defensive and falls back to the same bucket.
        let (key, display) = match genre_norm::primary_genre(name) {
            Some(g) => (g.key, g.display),
            None => ("unknown genre".to_owned(), "Unknown Genre".to_owned()),
        };
        if let Some(&id) = self.genre_ids.get(&key) {
            return id;
        }
        let id = self.genres.len() as u32;
        self.genres.push(display);
        self.genre_ids.insert(key, id);
        id
    }

    /// Intern `dir` (and, recursively, its ancestors up to `root`) into the
    /// folder table, returning its dense id. `path` is stored relative to `root`
    /// with `/` separators (the on-card, platform-neutral form); `parent` is the
    /// enclosing folder's id, or [`NO_FOLDER`] for the root / a top-level folder.
    /// Parents are interned first, so a folder's parent id is always already
    /// assigned and the table is a valid tree. `root` itself is folder-table
    /// entry with an empty path.
    fn folder(&mut self, dir: &Path, root: &Path) -> u32 {
        if let Some(&id) = self.folder_ids.get(dir) {
            return id;
        }
        let parent = if dir == root {
            NO_FOLDER
        } else {
            match dir.parent() {
                Some(p) => self.folder(p, root),
                None => NO_FOLDER,
            }
        };
        let rel = dir.strip_prefix(root).unwrap_or(dir);
        let path = normalize_rel(rel);
        let id = self.folders.len() as u32;
        self.folders.push(FolderInput { path, parent });
        self.folder_ids.insert(dir.to_path_buf(), id);
        id
    }

    /// Intern an album under folder-isolation, keyed on its ALBUM ROOT folder,
    /// title and MusicBrainz release id; fills its metadata on first sight
    /// (first track wins), along with `dir` (the album root on disk) and
    /// `track` (the representative track's input index, for the cover choice).
    /// `disc_count` starts at 1 and grows via [`Interner::note_disc`].
    #[allow(clippy::too_many_arguments)] // album identity + both dates + cover-discovery inputs
    fn album(
        &mut self,
        title: &str,
        folder: u32,
        mb_album_id: &str,
        album_artist: u32,
        original_date: soul_audio_catalog::PackedDate,
        release_date: soul_audio_catalog::PackedDate,
        dir: &Path,
        track: usize,
    ) -> u32 {
        let key = (folder, title.to_owned(), mb_album_id.to_owned());
        if let Some(&id) = self.album_ids.get(&key) {
            return id;
        }
        let id = self.albums.len() as u32;
        self.albums.push(AlbumMeta {
            title: title.to_owned(),
            album_artist,
            original_date,
            release_date,
            folder,
            disc_count: 1,
            mb_album_id: mb_album_id.to_owned(),
            ..Default::default()
        });
        self.album_dirs.push(dir.to_owned());
        self.album_tracks.push(track);
        self.album_ids.insert(key, id);
        id
    }

    /// Fold one track's disc facts into its album:
    /// `disc_count = max(max disc_total tag, max disc_no seen, 1)`, clamped to
    /// 255 (the index's per-album disc limit).
    fn note_disc(&mut self, album: u32, disc_no: u16, disc_total: u16) {
        let a = &mut self.albums[album as usize];
        a.disc_count = a.disc_count.max(disc_no).max(disc_total).clamp(1, 255);
    }
}

/// Parse a tag date string (leading ISO `YYYY[-MM[-DD]]`) into a `PackedDate`.
/// Year is accepted only in a fixed plausible range `1000..=2200` (no clock, so
/// parsing is deterministic); an out-of-range year yields `UNKNOWN`. Month/day
/// are optional and individually dropped to "unknown" when absent or malformed.
fn parse_date(s: Option<&str>) -> soul_audio_catalog::PackedDate {
    use soul_audio_catalog::PackedDate;
    let Some(s) = s else {
        return PackedDate::UNKNOWN;
    };
    let year = match s.get(0..4).and_then(|y| y.parse::<u16>().ok()) {
        Some(y) if (1000..=2200).contains(&y) => y,
        _ => return PackedDate::UNKNOWN,
    };
    let month = s.get(5..7).and_then(|m| m.parse::<u8>().ok()).unwrap_or(0);
    let day = s.get(8..10).and_then(|d| d.parse::<u8>().ok()).unwrap_or(0);
    PackedDate::new(year, month, day) // new() drops out-of-range month/day
}

fn duration_ms(f: &StreamFacts) -> u32 {
    match (f.total_frames, f.sample_rate) {
        (Some(n), Some(r)) if r > 0 => (n.saturating_mul(1000) / u64::from(r)) as u32,
        _ => 0,
    }
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_owned()
}

/// The leaf file name incl. extension (e.g. `01 - Aria.flac`) — the DAP opens
/// `card_root / folder_path(folder) / file_name(id)` (the `Catalog::folder_path` /
/// `Catalog::file_name` accessors).
fn leaf_name(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_owned()
}

/// A path relative to the scan root, rendered with `/` separators regardless of
/// host OS — the platform-neutral on-card form (the root itself → `""`).
fn normalize_rel(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/")
}

/// A track's **album root** and the disc folder it sits in, if any. The album
/// root is the track's parent folder, unless that folder's name is a disc folder
/// (`CD1`, `Disc 2 - Liyue`; [`disc_folder::parse`]) that is neither the scan
/// `root` nor an ancestor of it — then it is the grandparent, so `Album/CD1` +
/// `Album/CD2` are one album. Never climbs out of `root`. The comparison is
/// host-aware ([`path_key`]). `soul-audio-organize` applies the same rule with
/// the same matcher and comparison (it may not depend on this crate).
fn album_root<'a>(track: &'a Path, root: &'a Path) -> (&'a Path, Option<DiscFolder<'a>>) {
    let parent = track.parent().unwrap_or(root);
    if !path_key(root).starts_with(path_key(parent))
        && let Some(df) = parent
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(disc_folder::parse)
        && let Some(grandparent) = parent.parent()
    {
        return (grandparent, Some(df));
    }
    (parent, None)
}

/// The comparison key of a path on this host: a Windows verbatim prefix
/// (`\\?\C:\…`, `\\?\UNC\…`) stripped and, on Windows/macOS (case-insensitive
/// filesystems by default), case-folded; the path itself elsewhere. The same
/// rule as `soul-audio-organize`'s `paths::key`, so both crates agree on
/// album roots whatever form the root is given in.
fn path_key(p: &Path) -> PathBuf {
    let mut key = p.to_path_buf();
    if cfg!(windows)
        && let Some(s) = p.to_str()
    {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            key = PathBuf::from(format!(r"\\{rest}"));
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            key = PathBuf::from(rest);
        }
    }
    if cfg!(any(windows, target_os = "macos"))
        && let Some(s) = key.to_str()
    {
        key = PathBuf::from(s.to_lowercase());
    }
    key
}

/// One file's tag-derived metadata, extracted BEFORE interning. This is the
/// *costly* per-file product (a file open + tag/header parse) that the
/// incremental scanner caches by [`FileStamp`] so an unchanged file is never
/// re-read. `path` is the key; the rest mirrors what `extract_raw` pulls from
/// `Tags`/`StreamFacts`. `Clone` so the cache can hand copies back; `Send` (all
/// fields are) so extraction can fan out across threads.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RawTrack {
    path: PathBuf,
    title: String,
    artist_name: String,
    album_artist_name: String,
    album_name: String,
    artist_sort: Option<String>,
    album_artist_sort: Option<String>,
    original_date: soul_audio_catalog::PackedDate,
    release_date: soul_audio_catalog::PackedDate,
    genre_name: String,
    track_no: u16,
    /// The tagged disc number, `None` when untagged (then the disc folder's
    /// number, else 1, is used at intern time — that needs the scan root).
    disc_no: Option<u16>,
    /// The tagged disc total (`DISCTOTAL`/`TOTALDISCS`/`n/total`), 0 when untagged.
    disc_total: u16,
    /// The tagged disc subtitle (trimmed), empty when untagged.
    disc_subtitle: String,
    /// The MusicBrainz release id (trimmed), empty when untagged — album key part.
    mb_album_id: String,
    duration_ms: u32,
    sample_rate: u32,
    channels: u8,
    file_name: String,
    /// MusicBrainz recording MBID from the tags (empty when untagged) — baked into
    /// the index (v4) as the enrichment join key.
    mbid: String,
    /// Retag-stable identity of the encoded audio (`keys::audio_key`): FLAC MD5
    /// (bit 63 set) or XXH3-64 of the audio payload; `0` = no key.
    audio_key: u64,
    /// Stored bit depth, `0` when unknown (lossy codecs, untagged headers).
    bits_per_sample: u8,
    /// At least one embedded picture.
    has_art: bool,
    /// Embedded lyrics (synced or not).
    has_lyrics: bool,
    /// The embedded lyrics are time-synced (LRC / SYLT).
    lyrics_synced: bool,
    /// Audio tracks from a binary FLAC CUESHEET metadata block (`Tags::embedded_cue`),
    /// threaded through from the scan's one tag read so the cue [`Segmenter`](segments::Segmenter)
    /// never has to re-open and re-parse the file to try the embedded-cue
    /// fallback. `None` when the container has no CUESHEET block at all (every
    /// non-FLAC file, and most FLACs). `#[serde(default)]`: additive field, a
    /// cache written before it existed deserializes to `None`.
    #[cfg_attr(feature = "serde", serde(default))]
    embedded_cue: Option<Vec<EmbeddedCueTrack>>,
    /// The raw text of an embedded `CUESHEET` Vorbis comment (`Tags::cuesheet`),
    /// threaded through the same way as `embedded_cue`. `#[serde(default)]` for
    /// the same cache-compatibility reason.
    #[cfg_attr(feature = "serde", serde(default))]
    cuesheet: Option<String>,
    /// Ordered track-level artist credit (from the artist tag / plural `ARTISTS`).
    /// Position 0 is the primary; entries after a feat marker are `Featured`.
    /// Empty only for a genuinely artist-less track. `#[serde(default)]`: additive.
    #[cfg_attr(feature = "serde", serde(default))]
    track_credits: Vec<artist_credit::RawCredit>,
    /// Ordered album-level (product) artist credit: the album-artist tag(s), or
    /// (when absent) the track's primary artist as a single `Main`.
    #[cfg_attr(feature = "serde", serde(default))]
    album_credits: Vec<artist_credit::RawCredit>,
    /// The track's canonical genres in order (the first equals `genre_name`,
    /// the primary). More than one when the genre tag split on `; / ,`.
    #[cfg_attr(feature = "serde", serde(default))]
    genre_list: Vec<String>,
    /// The track's composer tag (multi-value joined with `"; "`), empty when
    /// untagged. A display/edit string; the credit roles carry the structured
    /// form. `#[serde(default)]`: additive, an older cache loads as empty.
    #[cfg_attr(feature = "serde", serde(default))]
    composer: String,
    /// The track's free-text comment tag, empty when untagged. `#[serde(default)]`
    /// for the same cache-compatibility reason.
    #[cfg_attr(feature = "serde", serde(default))]
    comment: String,
    /// The track's compilation flag (`TCMP`/`COMPILATION`/`cpil`). The album is
    /// a compilation if ANY of its tracks carries this (or its album-artist is
    /// "Various Artists").
    #[cfg_attr(feature = "serde", serde(default))]
    compilation: bool,
    /// What the file's path alone says about its metadata ([`infer_from_path`]),
    /// independent of its tags. Carried so `build_catalog`'s folder-refinement
    /// pass can run the cross-file heuristics ([`refine_folder`]) on a warm
    /// rescan without re-reading the file. `#[serde(default)]`: additive, a
    /// cache written before inference existed loads as the empty default.
    #[cfg_attr(feature = "serde", serde(default))]
    inferred: Inferred,
    /// Which resolved Tier-1 fields (`title`, `artist_name`, `album_artist_name`,
    /// `album_name`, the year, `track_no`, `disc_no`) ended up taking an inferred
    /// value rather than a tag. Set in `extract_raw` (per-file) and refined in
    /// `build_catalog` (per-folder); a tag value always clears the bit.
    /// `#[serde(default)]` for the same cache-compatibility reason.
    #[cfg_attr(feature = "serde", serde(default))]
    provenance: FieldMask,
}

impl RawTrack {
    /// The file (absolute, as walked).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Hz, `0` = unknown.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    /// The whole file's duration, `0` = unknown.
    #[must_use]
    pub fn duration_ms(&self) -> u32 {
        self.duration_ms
    }
    /// The binary FLAC CUESHEET block's track offsets, read once during the
    /// scan's own tag parse. `None` when the container had no CUESHEET block.
    #[must_use]
    pub fn embedded_cue(&self) -> Option<&[EmbeddedCueTrack]> {
        self.embedded_cue.as_deref()
    }
    /// The embedded `CUESHEET` Vorbis comment's raw text, if present.
    #[must_use]
    pub fn cuesheet(&self) -> Option<&str> {
        self.cuesheet.as_deref()
    }
}

/// A tag value counts as present only when it is non-blank AND not itself a
/// placeholder ([`is_placeholder`]: `Unknown Artist`, `Track 03`, ...). A blank
/// or placeholder tag is treated as missing, so path inference may replace it.
/// Returns the original (untrimmed) string when it is real, so a genuine tag's
/// bytes are preserved verbatim.
fn real_tag(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| {
        let t = s.trim();
        !t.is_empty() && !is_placeholder(t)
    })
}

/// Read + derive one file's [`RawTrack`] — the single file-opening step. Pure
/// w.r.t. shared state (safe to call from many threads at once). An unreadable /
/// untagged file degrades to the defaults (never panics), exactly as `scan` did.
///
/// Tag gaps are filled from the path ([`infer_from_path`] on `path` relative to
/// the scan `root`, so inference never climbs above the library): per field, a
/// real tag always wins, else the inferred value (recording its provenance bit),
/// else the historical `Unknown …`/stem sentinel. `build_catalog` later refines
/// the inferred values across each folder.
fn extract_raw(path: &Path, root: &Path) -> RawTrack {
    let (tags, facts, audio_key) = read_meta(path).unwrap_or_default();
    // The path relative to the scan root (never climbing above it, mirroring
    // `normalize_rel`); its folders/stem drive inference.
    let rel = path.strip_prefix(root).unwrap_or(path);
    let inferred = infer_from_path(rel);
    // Which resolved fields took an inferred value (vs. a tag). A tag clears the
    // bit; `build_catalog`'s folder pass only ever touches a set-or-sentinel
    // field, never a real tag.
    let mut provenance = FieldMask::default();

    let title = if let Some(t) = real_tag(&tags.title) {
        t.to_owned()
    } else if let Some(t) = &inferred.title {
        provenance.set(FieldMask::TITLE);
        t.clone()
    } else {
        file_stem(path)
    };
    let artist_name = if let Some(a) = real_tag(&tags.artist) {
        a.to_owned()
    } else if let Some(a) = &inferred.artist {
        provenance.set(FieldMask::ARTIST);
        a.clone()
    } else {
        "Unknown Artist".to_owned()
    };
    let album_artist_name = if let Some(a) = real_tag(&tags.album_artist) {
        a.to_owned()
    } else if let Some(a) = real_tag(&tags.artist) {
        a.to_owned()
    } else if let Some(a) = &inferred.album_artist {
        provenance.set(FieldMask::ALBUM_ARTIST);
        a.clone()
    } else {
        "Unknown Artist".to_owned()
    };
    let album_name = if let Some(a) = real_tag(&tags.album) {
        a.to_owned()
    } else if let Some(a) = &inferred.album {
        provenance.set(FieldMask::ALBUM);
        a.clone()
    } else {
        "Unknown Album".to_owned()
    };
    // Release vs. original-release date (reissue vs. the first pressing). Both
    // `PackedDate`s carry optional month/day precision; the original date is the
    // chronological sort key within an artist (see the index baker's `year_at`).
    let mut release_date = parse_date(tags.date.as_deref());
    let original_date = parse_date(tags.original_date.as_deref());
    // Only when NO real date tag is present at all does the folder year (if any)
    // stand in as the release date - a real tag of either kind suppresses it.
    if !release_date.is_known()
        && !original_date.is_known()
        && let Some(year) = inferred.year
        && let Ok(y) = u16::try_from(year)
    {
        release_date = soul_audio_catalog::PackedDate::from_year(y);
        provenance.set(FieldMask::YEAR);
    }
    // Genre from the tag, trimmed; blank/absent → the "Unknown Genre" bucket.
    let genre_name = tags
        .genre
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown Genre")
        .to_owned();
    // Ordered artist credits: prefer the explicit multi-value list (plural
    // ARTISTS tag, else repeated ARTIST); otherwise split the single string on
    // feat markers / `;`. The first credit is the primary artist. A placeholder
    // single artist tag ("Unknown Artist", ...) yields no credit, so the
    // interned artist falls back to the (possibly inferred) `artist_name`.
    let artist_entities: Vec<String> = if !tags.artists_multi.is_empty() {
        tags.artists_multi.clone()
    } else if tags.artist_values.len() > 1 {
        tags.artist_values.clone()
    } else {
        Vec::new()
    };
    let mut track_credits = artist_credit::credits_from(real_tag(&tags.artist), &artist_entities);
    // Pair the artist MBIDs positionally with the performer credits (before the
    // role credits below, which have no `MUSICBRAINZ_ARTISTID`). Picard writes one
    // id per `ARTISTS` entry, so the counts match exactly in the clean case; any
    // mismatch (a feat-split display string, partial tagging) leaves the credits
    // MBID-less and the entity key falls back to the name tier.
    if track_credits.len() == tags.musicbrainz_artist_ids.len() {
        for (c, m) in track_credits.iter_mut().zip(&tags.musicbrainz_artist_ids) {
            c.mbid = m.trim().to_owned();
        }
    }
    // Append the non-artist-line credits (writing / production / remix roles). The Artists
    // grid still shows only performing credits (Main/Featured/Performer/Remixer), but the
    // full list drives the album credits view and the All-credits artist grouping.
    track_credits.extend(artist_credit::role_credits(
        &tags.composers,
        ArtistRole::Composer,
    ));
    track_credits.extend(artist_credit::role_credits(
        &tags.producers,
        ArtistRole::Producer,
    ));
    track_credits.extend(artist_credit::role_credits(
        &tags.remixers,
        ArtistRole::Remixer,
    ));
    // Album (product) credit: the album-artist tag(s); when absent, the track's
    // primary artist as a single Main (a single-artist album), not the full
    // feat. credit.
    let mut album_credits = if tags.album_artist.is_some() || !tags.album_artists_multi.is_empty() {
        let album_entities: Vec<String> = if !tags.album_artists_multi.is_empty() {
            tags.album_artists_multi.clone()
        } else if tags.album_artist_values.len() > 1 {
            tags.album_artist_values.clone()
        } else {
            Vec::new()
        };
        artist_credit::credits_from(tags.album_artist.as_deref(), &album_entities)
    } else {
        artist_credit::credits_from(track_credits.first().map(|c| c.name.as_str()), &[])
    };
    // Pair the album-artist MBIDs positionally (same length-guard rationale as the
    // track credits above). When the album-artist falls back to the primary track
    // artist, reuse that credit's MBID too so the album and its primary agree.
    if album_credits.len() == tags.musicbrainz_album_artist_ids.len() {
        for (c, m) in album_credits
            .iter_mut()
            .zip(&tags.musicbrainz_album_artist_ids)
        {
            c.mbid = m.trim().to_owned();
        }
    } else if tags.album_artist.is_none()
        && tags.album_artists_multi.is_empty()
        && album_credits.len() == 1
        && let Some(primary) = track_credits.first()
    {
        album_credits[0].mbid = primary.mbid.clone();
    }
    // Canonical genres in order (first = primary, equals `genre_name`).
    let genre_list: Vec<String> = genre_norm::canonicalize_multi(&genre_name)
        .into_iter()
        .map(|g| g.display)
        .collect();
    // Track: tag → inferred leading number → 0.
    let track_no = if let Some(t) = tags.track {
        t as u16
    } else if let Some(t) = inferred.track {
        provenance.set(FieldMask::TRACK);
        t as u16
    } else {
        0
    };
    // Disc: tag → inferred (disc folder / vinyl side) → None, which keeps the
    // existing intern-time folder/`1` resolution in `build_catalog`. `try_from`,
    // not `as`: a bogus 65536 must not wrap to 0 / a small disc; `> 0` drops a
    // `CD0`-style absent disc so it falls back as before.
    let disc_no = match tags
        .disc
        .and_then(|d| u16::try_from(d).ok())
        .filter(|&d| d > 0)
    {
        Some(d) => Some(d),
        None => {
            let inf = inferred
                .disc
                .and_then(|d| u16::try_from(d).ok())
                .filter(|&d| d > 0);
            if inf.is_some() {
                provenance.set(FieldMask::DISC);
            }
            inf
        }
    };
    RawTrack {
        path: path.to_path_buf(),
        title,
        artist_name,
        album_artist_name,
        album_name,
        artist_sort: tags.artist_sort.clone(),
        album_artist_sort: tags.album_artist_sort.clone(),
        original_date,
        release_date,
        genre_name,
        track_no,
        disc_no,
        disc_total: tags
            .disc_total
            .and_then(|d| u16::try_from(d).ok())
            .unwrap_or(0),
        disc_subtitle: tags
            .disc_subtitle
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_owned(),
        mb_album_id: tags
            .musicbrainz_album_id
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_owned(),
        duration_ms: duration_ms(&facts),
        sample_rate: facts.sample_rate.unwrap_or(0),
        channels: facts.channels.unwrap_or(0) as u8,
        file_name: leaf_name(path),
        bits_per_sample: facts.bits_per_sample.unwrap_or(0),
        has_art: !tags.pictures.is_empty(),
        has_lyrics: tags.has_lyrics,
        lyrics_synced: tags.lyrics_synced,
        mbid: tags.musicbrainz_recording_id.unwrap_or_default(),
        audio_key,
        embedded_cue: tags.embedded_cue,
        cuesheet: tags.cuesheet,
        track_credits,
        album_credits,
        genre_list,
        // The composer display string joins the multi-value COMPOSER list with
        // the editor's "; " separator; the comment is the raw tag, trimmed.
        composer: tags.composers.join("; "),
        comment: tags
            .comment
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_owned(),
        compilation: tags.compilation,
        inferred,
        provenance,
    }
}

/// Where a scan's albums live: each album root's album (`None` when the root
/// holds more than one album), and each disc folder's album root.
#[derive(Default)]
pub(crate) struct AlbumDirs {
    pub(crate) roots: HashMap<PathBuf, Option<u32>>,
    pub(crate) disc_dirs: HashMap<PathBuf, PathBuf>,
    /// Per album: its root folder and its representative track (input index).
    pub(crate) albums: Vec<(PathBuf, usize)>,
}

/// One track's Tier-1 fields after folder refinement: the per-file resolution
/// from [`extract_raw`], with the folder-refined inference ([`refine_folder`])
/// applied to any field that did NOT come from a tag. `provenance` is the final
/// mask of fields that ended up inferred (per-file bits plus any the folder
/// pass added, e.g. a Various-Artists `album_artist` or a uniform `track`), and
/// `confidence` packs each inferred field's final (post-refine) confidence,
/// keyed by the same field bits.
struct Resolved {
    title: String,
    artist_name: String,
    album_artist_name: String,
    album_name: String,
    track_no: u16,
    disc_no: Option<u16>,
    provenance: FieldMask,
    confidence: ConfidenceMask,
}

/// Re-run the per-folder inference heuristics across every file sharing a
/// parent directory, then fill each track's still-missing Tier-1 fields from
/// the refined inference. Pure: it reads the per-file [`Inferred`] each
/// [`RawTrack`] already carries (no file is re-read) and, critically, never
/// overwrites a field that came from a real tag - [`apply_refined`] only ever
/// touches a field whose per-file provenance bit is set (it was inferred) or
/// whose value is still the fill sentinel. Walk order is preserved in the
/// grouping so scan and scan_incremental refine identically.
fn refine_inferred(raw: &[RawTrack], root: &Path) -> Vec<Resolved> {
    let mut out: Vec<Resolved> = raw
        .iter()
        .map(|r| Resolved {
            title: r.title.clone(),
            artist_name: r.artist_name.clone(),
            album_artist_name: r.album_artist_name.clone(),
            album_name: r.album_name.clone(),
            track_no: r.track_no,
            disc_no: r.disc_no,
            provenance: r.provenance,
            // Filled per folder group below, once the final provenance is known.
            confidence: ConfidenceMask::default(),
        })
        .collect();

    // Group file indices by their real parent folder, in first-seen (walk)
    // order so the output is deterministic.
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut by_parent: HashMap<&Path, usize> = HashMap::new();
    for (i, r) in raw.iter().enumerate() {
        let parent = r.path.parent().unwrap_or(root);
        let g = *by_parent.entry(parent).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[g].push(i);
    }

    for idxs in &groups {
        // Parallel (stems, inferred) slices for this folder, exactly as
        // refine_folder expects; the inference is a scratch copy (the cache
        // keeps the per-file originals so a warm rescan refines from scratch).
        let stems: Vec<String> = idxs.iter().map(|&i| file_stem(&raw[i].path)).collect();
        let mut inf: Vec<Inferred> = idxs.iter().map(|&i| raw[i].inferred.clone()).collect();
        refine_folder(&stems, &mut inf);
        for (slot, &i) in idxs.iter().enumerate() {
            apply_refined(&mut out[i], raw[i].provenance, &inf[slot]);
            // The final (post-refine) confidence: for every field that ended up
            // inferred, copy its confidence from the same folder-refined
            // `Inferred` that supplied the value. A field that came from a tag
            // keeps `Confidence::None`, so an all-tagged library stays all-zero
            // and its index section is omitted, exactly like `provenance`.
            out[i].confidence = resolved_confidence(out[i].provenance, &inf[slot]);
        }
    }
    out
}

/// The per-field confidence of the fields named in `provenance`, pulled from the
/// (folder-refined) inference `inf`. Only inferred fields carry a confidence;
/// every tag-sourced field stays `Confidence::None`, so the packed mask is zero
/// whenever `provenance` is empty.
fn resolved_confidence(provenance: FieldMask, inf: &Inferred) -> ConfidenceMask {
    let mut confidence = ConfidenceMask::default();
    for bit in [
        FieldMask::TITLE,
        FieldMask::ARTIST,
        FieldMask::ALBUM,
        FieldMask::ALBUM_ARTIST,
        FieldMask::YEAR,
        FieldMask::TRACK,
        FieldMask::DISC,
    ] {
        if provenance.contains(bit) {
            confidence.set(bit, inf.confidence.get(bit));
        }
    }
    confidence
}

/// Fill `res`'s still-fillable Tier-1 fields from the folder-refined inference
/// `inf`. `per_file` is the track's per-file provenance from [`extract_raw`]. A
/// field is fillable only when it did not come from a real tag: either its
/// per-file bit is set (it was inferred) or its value is still the fill
/// sentinel (`Unknown Artist`/`Unknown Album`, track `0`, disc `None`). A real
/// tag value is therefore never overwritten (fill-missing-only). TITLE gates on
/// the per-file bit alone - the folder pass only ever rewrites a title the
/// per-file pass already owned - so a real title that merely equals its file
/// stem is never clobbered.
fn apply_refined(res: &mut Resolved, per_file: FieldMask, inf: &Inferred) {
    if per_file.contains(FieldMask::TITLE)
        && let Some(t) = &inf.title
    {
        res.title = t.clone();
        res.provenance.set(FieldMask::TITLE);
    }
    if (per_file.contains(FieldMask::ARTIST) || res.artist_name == "Unknown Artist")
        && let Some(a) = &inf.artist
    {
        res.artist_name = a.clone();
        res.provenance.set(FieldMask::ARTIST);
    }
    if (per_file.contains(FieldMask::ALBUM_ARTIST) || res.album_artist_name == "Unknown Artist")
        && let Some(a) = &inf.album_artist
    {
        res.album_artist_name = a.clone();
        res.provenance.set(FieldMask::ALBUM_ARTIST);
    }
    if (per_file.contains(FieldMask::ALBUM) || res.album_name == "Unknown Album")
        && let Some(a) = &inf.album
    {
        res.album_name = a.clone();
        res.provenance.set(FieldMask::ALBUM);
    }
    if (per_file.contains(FieldMask::TRACK) || res.track_no == 0)
        && let Some(t) = inf.track
        && let Ok(t) = u16::try_from(t)
    {
        res.track_no = t;
        res.provenance.set(FieldMask::TRACK);
    }
    if (per_file.contains(FieldMask::DISC) || res.disc_no.is_none())
        && let Some(d) = inf.disc
        && let Ok(d) = u16::try_from(d)
        && d > 0
    {
        res.disc_no = Some(d);
        res.provenance.set(FieldMask::DISC);
    }
}

/// Intern a walk-ordered slice of [`RawTrack`]s into a [`CatalogInput`] with
/// folder-isolation; also returns where the albums live (side-file
/// attribution's and the cover choice's input). Deterministic: ids follow the
/// input order, so the baked index is stable given a stable walk order (the
/// invariant `scan` and `scan_incremental` share).
fn build_catalog(raw: &[RawTrack], root: &Path) -> (CatalogInput, AlbumDirs) {
    let mut interner = Interner::default();
    let mut tracks = Vec::with_capacity(raw.len());
    let mut dirs = AlbumDirs::default();
    // Folder-level refinement of the path inference, applied fill-missing-only
    // (a real tag is never touched). `resolved[i]` holds track i's final Tier-1
    // fields; the intern loop below keys on these, not the raw per-file ones.
    let resolved = refine_inferred(raw, root);
    // Pre-pass (walk order): the first non-empty MB release id per (album root,
    // title). An untagged track adopts it, so a partially tagged release stays
    // one album while two distinct releases in one folder still split.
    let mut first_mb: HashMap<(&Path, &str), &str> = HashMap::new();
    for (i, r) in raw
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.mb_album_id.is_empty())
    {
        let (album_dir, _) = album_root(&r.path, root);
        first_mb
            .entry((album_dir, resolved[i].album_name.as_str()))
            .or_insert(r.mb_album_id.as_str());
    }
    // Credit/genre lists, carried into the optional .soulidx sections. Track
    // lists are aligned to `tracks`; album credits are recorded once per album
    // (by dense album id, in creation order).
    let mut track_credits_out: Vec<Vec<CreditInput>> = Vec::with_capacity(raw.len());
    let mut track_genres_out: Vec<Vec<u32>> = Vec::with_capacity(raw.len());
    let mut album_credits_out: Vec<Vec<CreditInput>> = Vec::new();
    // First valid MusicBrainz artist MBID seen per interned artist id, folded into
    // that artist's entity key after the walk. "First valid wins" (a later junk tag
    // never overwrites a good id), mirroring the sort-name upgrade in `Interner`.
    let mut first_artist_mbid: HashMap<u32, String> = HashMap::new();
    // Per-album compilation bit: ORed across all the album's tracks (any flagged
    // track, or album-artist "Various Artists", marks the album).
    let mut album_compilation_out: Vec<bool> = Vec::new();
    for (i, r) in raw.iter().enumerate() {
        // The track's Tier-1 fields after folder refinement (tags still win).
        let res = &resolved[i];
        // The track's real folder (its playback locator) …
        let folder = interner.folder(r.path.parent().unwrap_or(root), root);
        // … vs. its album root (a disc folder folds into its parent).
        let (album_dir, disc_dir) = album_root(&r.path, root);
        if disc_dir.is_some()
            && let Some(parent) = r.path.parent()
        {
            dirs.disc_dirs
                .entry(parent.to_path_buf())
                .or_insert_with(|| album_dir.to_path_buf());
        }
        let album_folder = interner.folder(album_dir, root);
        let mb_album_id = if r.mb_album_id.is_empty() {
            first_mb
                .get(&(album_dir, res.album_name.as_str()))
                .copied()
                .unwrap_or("")
        } else {
            r.mb_album_id.as_str()
        };
        // Track-level credit: intern each artist; the first is the primary that
        // TrackInput.artist and the frozen Browse axes key on. The sort-name
        // applies to the primary entity.
        let track_credit: Vec<CreditInput> = r
            .track_credits
            .iter()
            .enumerate()
            .map(|(ci, c)| CreditInput {
                artist: interner.artist(
                    &c.name,
                    if ci == 0 {
                        r.artist_sort.as_deref()
                    } else {
                        None
                    },
                ),
                credited_name: c.name.clone(),
                join_phrase: c.join_phrase.clone(),
                role: c.role,
            })
            .collect();
        let artist = track_credit
            .first()
            .map(|c| c.artist)
            .unwrap_or_else(|| interner.artist(&res.artist_name, r.artist_sort.as_deref()));
        // Album-level (product) credit: the first is the primary album-artist.
        let album_credit: Vec<CreditInput> = r
            .album_credits
            .iter()
            .enumerate()
            .map(|(ci, c)| CreditInput {
                artist: interner.artist(
                    &c.name,
                    if ci == 0 {
                        r.album_artist_sort.as_deref().or(r.artist_sort.as_deref())
                    } else {
                        None
                    },
                ),
                credited_name: c.name.clone(),
                join_phrase: c.join_phrase.clone(),
                role: c.role,
            })
            .collect();
        let album_artist = album_credit.first().map(|c| c.artist).unwrap_or_else(|| {
            interner.artist(
                &res.album_artist_name,
                r.album_artist_sort.as_deref().or(r.artist_sort.as_deref()),
            )
        });
        // Record the first valid artist MBID per interned artist, from both the
        // track and album credit lists (the raw `RawCredit.mbid` the parser paired
        // positionally with the names). Folded into the entity key after the walk.
        for (raw, cin) in r
            .track_credits
            .iter()
            .zip(&track_credit)
            .chain(r.album_credits.iter().zip(&album_credit))
        {
            let m = raw.mbid.trim();
            if entity::is_mbid(m) {
                first_artist_mbid
                    .entry(cin.artist)
                    .or_insert_with(|| m.to_owned());
            }
        }
        let album = interner.album(
            &res.album_name,
            album_folder,
            mb_album_id,
            album_artist,
            r.original_date,
            r.release_date,
            album_dir,
            i,
        );
        // Record the album's credit once, on first sighting. Album ids are dense
        // and assigned in creation order, so a new album's id equals the count.
        if album as usize == album_credits_out.len() {
            album_credits_out.push(if album_credit.len() > 1 {
                album_credit
            } else {
                Vec::new()
            });
            album_compilation_out.push(false);
        }
        // OR the compilation signal across every track of the album: an explicit
        // flag on any track, or an album-artist of "Various Artists" - whether
        // that came from the album-artist tag (kept in `album_credits`, since a
        // placeholder `album_artist_name` is filtered) or was inferred for a
        // tag-free compilation (then it lives in `album_artist_name`).
        let album_artist_is_va = res
            .album_artist_name
            .eq_ignore_ascii_case("Various Artists")
            || r.album_credits
                .first()
                .is_some_and(|c| c.name.eq_ignore_ascii_case("Various Artists"));
        album_compilation_out[album as usize] |= r.compilation || album_artist_is_va;
        // Disc: tag/inferred → disc-folder number (0, e.g. `CD0`, counts as
        // absent) → 1. Subtitle: tag → folder text → "".
        let disc_no = res
            .disc_no
            .or(disc_dir.map(|d| d.number).filter(|&n| n > 0))
            .unwrap_or(1)
            // The index stores one byte per disc number; a > 255 tag is noise.
            .min(255);
        let disc_subtitle = if r.disc_subtitle.is_empty() {
            disc_dir.and_then(|d| d.subtitle).unwrap_or("").to_owned()
        } else {
            r.disc_subtitle.clone()
        };
        interner.note_disc(album, disc_no, r.disc_total);
        // Genre list: intern each (the first is the primary that TrackInput.genre
        // and the frozen Genre axis key on).
        let genre_ids: Vec<u32> = r.genre_list.iter().map(|g| interner.genre(g)).collect();
        let genre = genre_ids
            .first()
            .copied()
            .unwrap_or_else(|| interner.genre(&r.genre_name));
        let flags = (if r.has_art { FLAG_HAS_EMBEDDED_ART } else { 0 })
            | (if r.has_lyrics {
                FLAG_HAS_EMBEDDED_LYRICS
            } else {
                0
            })
            | (if r.lyrics_synced {
                FLAG_EMBEDDED_LYRICS_SYNCED
            } else {
                0
            })
            // Any Tier-1 field filled from the path (not a tag) sets the marker;
            // the exact per-field mask rides along in `provenance`.
            | (if res.provenance.is_empty() {
                0
            } else {
                FLAG_HAS_INFERRED
            });
        tracks.push(TrackInput {
            title: res.title.clone(),
            artist,
            album,
            genre,
            folder,
            track_no: res.track_no,
            disc_no,
            duration_ms: r.duration_ms,
            sample_rate: r.sample_rate,
            bits_per_sample: r.bits_per_sample,
            channels: r.channels,
            file_name: r.file_name.clone(),
            mbid: r.mbid.clone(),
            composer: r.composer.clone(),
            comment: r.comment.clone(),
            disc_subtitle,
            flags,
            provenance: res.provenance.bits(),
            confidence: res.confidence.bits(),
            // Loudness is a deferred Tier-2 analysis pass (full decode), not the metadata scan.
            ..Default::default()
        });
        // Store the lists only when non-trivial (>1 entry); a single-artist /
        // single-genre track reconstructs from the primary via the reader's
        // fallback, so the optional sections cost it zero bytes.
        track_credits_out.push(if track_credit.len() > 1 {
            track_credit
        } else {
            Vec::new()
        });
        track_genres_out.push(if genre_ids.len() > 1 {
            genre_ids
        } else {
            Vec::new()
        });
    }
    for (a, dir) in interner.album_dirs.iter().enumerate() {
        dirs.roots
            .entry(dir.clone())
            .and_modify(|e| *e = None)
            .or_insert(Some(a as u32));
    }
    // Align album-aligned vecs to the album table (every album was pushed once
    // on first sighting; this is belt-and-suspenders against any gap).
    album_credits_out.resize_with(interner.albums.len(), Vec::new);
    album_compilation_out.resize(interner.albums.len(), false);
    // The stable entity key per interned artist: its name folded with the first
    // valid MBID seen for it. This is what a consumer groups the Artists view by,
    // so name variants of one artist (and, with an MBID, different spellings) become
    // one entity. Computed here (bake time) so a change to the key logic is a rebake.
    let artist_entity_keys: Vec<String> = interner
        .artists
        .iter()
        .enumerate()
        .map(|(i, name)| {
            entity::entity_key(name, first_artist_mbid.get(&(i as u32)).map(String::as_str))
        })
        .collect();
    let input = CatalogInput {
        tracks,
        artists: interner.artists,
        artist_sorts: interner.artist_sorts,
        artist_entity_keys,
        genres: interner.genres,
        albums: interner.albums,
        folders: interner.folders,
        track_credits: track_credits_out,
        album_credits: album_credits_out,
        track_genres: track_genres_out,
        album_compilation: album_compilation_out,
        ..Default::default()
    };
    dirs.albums = interner
        .album_dirs
        .into_iter()
        .zip(interner.album_tracks)
        .collect();
    (input, dirs)
}

/// Scan `root` into a [`CatalogInput`] (the baker's input), reading tags and
/// interning artists/albums/folders with folder-isolation, and the chosen
/// covers' bytes ([`load_covers`]). An unreadable `root`
/// errors; unreadable subtrees/tags degrade (never fail the whole scan). This is
/// a one-shot scan from an [ephemeral](ScanCache::ephemeral) cache: every file
/// is read, uids are minted in walk order from 1 (so the bake is
/// deterministic) and `source_uid` is 0. For repeat scans prefer
/// [`scan_incremental`].
pub fn scan(root: &Path) -> std::io::Result<CatalogInput> {
    let outcome = scan_incremental(root, &ScanCache::ephemeral(), 1, &mut |_| {})?;
    let mut input = outcome.input;
    input.covers = load_covers(&outcome.covers);
    Ok(input)
}

/// Read each album's cover ([`ScanOutcome::covers`]): the bytes of its first
/// candidate that can be read (an unreadable embedded picture or a vanished
/// file falls through to the next), `None` when none can (cover art is
/// best-effort).
#[must_use]
pub fn load_covers(candidates: &[Vec<CoverChoice>]) -> Vec<Option<Vec<u8>>> {
    candidates.iter().map(|c| cover::load_first(c)).collect()
}

/// Scan `root` and bake the `.soulidx` `index.sidx` bytes.
pub fn bake(root: &Path) -> std::io::Result<Vec<u8>> {
    Ok(soul_audio_index::build::write_index(&scan(root)?)?)
}

/// Bake an already-built (and possibly caller-mutated, e.g. loudness-stamped)
/// `CatalogInput` to `.soulidx` bytes. The `CatalogInput`-first counterpart of
/// [`bake`], for callers that scanned incrementally and hold the input already.
pub fn bake_input(input: &CatalogInput) -> std::io::Result<Vec<u8>> {
    Ok(soul_audio_index::build::write_index(input)?)
}

/// Bake an EMPTY `.soulidx` (zero tracks) to index bytes — the `CatalogInput::default()`
/// case of [`bake_input`]. For callers that need a valid empty index without scanning.
pub fn empty_index() -> std::io::Result<Vec<u8>> {
    bake_input(&soul_audio_index::build::CatalogInput::default())
}

#[cfg(test)]
mod genre_interner_tests {
    use super::*;

    #[test]
    fn genre_variants_dedupe_to_one_canonical_entity() {
        let mut interner = Interner::default();
        let ids: Vec<u32> = ["Hip-Hop", "Hip Hop", "hiphop", "HIP HOP"]
            .iter()
            .map(|g| interner.genre(g))
            .collect();
        assert!(ids.iter().all(|&id| id == ids[0]), "all fold to one id");
        assert_eq!(interner.genres.len(), 1);
        assert_eq!(interner.genres[ids[0] as usize], "Hip-Hop");
    }

    #[test]
    fn distinct_genres_get_distinct_ids_no_fuzzy_merge() {
        let mut interner = Interner::default();
        let rock = interner.genre("Rock");
        let pop = interner.genre("Pop");
        let electronic = interner.genre("Electronic");
        let electronica = interner.genre("Electronica");
        assert_ne!(rock, pop);
        assert_ne!(electronic, electronica);
        assert_eq!(interner.genres.len(), 4);
    }

    #[test]
    fn blank_and_literal_unknown_fold_into_one_bucket() {
        let mut interner = Interner::default();
        let u1 = interner.genre("Unknown Genre");
        let u2 = interner.genre("   ");
        assert_eq!(u1, u2);
        assert_eq!(interner.genres[u1 as usize], "Unknown Genre");
    }
}

#[cfg(test)]
mod bake_input_tests {
    use super::*;
    use soul_audio_catalog::Catalog;

    /// A fresh temp dir holding two real tagged fixtures (copied, not
    /// written from scratch — mirrors `uid_tests::lib`).
    fn fixture_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("import-bake-input-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
        for (i, f) in ["tagged.flac", "arted.flac"].iter().enumerate() {
            std::fs::copy(data.join(f), dir.join(format!("{i:02}.flac"))).unwrap();
        }
        dir
    }

    #[test]
    fn bake_input_matches_bake_byte_for_byte_and_reads_back() {
        let root = fixture_root("parity");

        let input = scan(&root).expect("scan");
        let via_input = bake_input(&input).expect("bake_input");
        let via_root = bake(&root).expect("bake");

        assert_eq!(
            via_input, via_root,
            "bake_input(&scan(root)?) must equal bake(root) byte-for-byte: \
             same CatalogInput through the same baker"
        );

        let rdr = soul_audio_index::IndexReader::new(soul_audio_core::SliceSource::new(&via_input));
        assert_eq!(rdr.track_count(), 2, "both fixtures baked into the index");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_index_bakes_a_valid_zero_track_index() {
        let bytes = empty_index().expect("empty_index");

        let rdr = soul_audio_index::IndexReader::new(soul_audio_core::SliceSource::new(&bytes));
        assert_eq!(rdr.track_count(), 0, "empty_index bakes zero tracks");
    }
}

// ── Incremental, parallel scan ───────────────────────────────────────────────

/// A file's change-detection identity: modification time + size. Cheap to `stat`
/// and cheap to compare — a mismatch against the cache means "re-read this file".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FileStamp {
    /// Modification time in nanoseconds since the Unix epoch (0 if unavailable).
    pub mtime_ns: u128,
    /// File size in bytes.
    pub size: u64,
}

/// Fingerprint of the walk's side (non-audio) files - each path + its stamp, in walk order.
/// A changed/added/removed cover, scan, or cue sheet moves this even though no audio file
/// changed, so a warm-rescan bytes-reuse can tell the bake's side inputs are unchanged.
fn hash_side_files(side: &[(PathBuf, FileStamp)]) -> u64 {
    #[inline]
    fn mix(h: u64, v: u64) -> u64 {
        (h ^ v).wrapping_mul(0x0000_0100_0000_01b3) // FNV-1a prime
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a offset basis
    for (path, stamp) in side {
        for b in path.to_string_lossy().bytes() {
            h = mix(h, u64::from(b));
        }
        h = mix(h, 0);
        h = mix(h, stamp.mtime_ns as u64);
        h = mix(h, (stamp.mtime_ns >> 64) as u64);
        h = mix(h, stamp.size);
    }
    h
}

fn stamp_of(meta: &std::fs::Metadata) -> FileStamp {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    FileStamp {
        mtime_ns,
        size: meta.len(),
    }
}

/// Version of the persisted [`Metadata`] (`path → stamp + RawTrack`): the
/// re-extractable half of a [`ScanCache`]. Bump when [`RawTrack`]/extraction
/// changes so a persisted metadata cache from an older build is discarded
/// (re-extracted) instead of silently reused with stale fields. The desktop
/// head stores it alongside the serialized metadata and compares on load.
///
/// **Bumping it never touches identity.** The uids live in [`Identity`]
/// (versioned by [`IDENTITY_VERSION`]), persisted separately: a head that
/// finds a stale metadata version keeps the identity and loads
/// `ScanCache::from_parts(identity, Metadata::default())`. The next scan then
/// re-reads every file and keeps every uid, album uid and ghost.
///
/// v4 (multi-disc albums): `RawTrack` gained `disc_total`, `disc_subtitle`,
/// `mb_album_id`; `disc_no` became `Option`.
/// v5 (.soulidx v9): `RawTrack` gained the audio key, bit depth and art/lyrics
/// flags.
/// v6 (.soulidx v9 identity): the cache split into [`Identity`] and
/// [`Metadata`]; metadata entries are `{stamp, raw}`.
/// v7 (cue segmentation): forces every file to re-extract so a single-file
/// cue image with an embedded CUESHEET is segmented into virtual tracks on
/// the first scan after upgrade (segmentation happens at extraction time,
/// not from cached metadata).
/// v10 (artist MBIDs): forces re-extraction so already-cached files pick up the
/// `MUSICBRAINZ_ARTISTID` / `MUSICBRAINZ_ALBUMARTISTID` tags that feed each
/// artist's entity key (a field a pre-v10 cache never captured).
/// v11 (path inference): `RawTrack` now carries its path-derived `Inferred`
/// plus a provenance mask, and `extract_raw` fills tag gaps from folder/file
/// names - a pre-v11 cache has neither, so re-extract to populate them.
/// v12 (numeric names): `is_placeholder` no longer drops a bare non-zero-padded
/// number, so an all-digit album/artist name ("23", "1989") now resolves to
/// itself instead of "Unknown"; a pre-v12 cache holds the old "Unknown"
/// extraction for those files, so re-extract to pick up the real name.
/// v13 (composer / comment): `RawTrack` gained `composer` and `comment` strings
/// (the .soulidx v12 `TRACK_COMPOSER` / `TRACK_COMMENT` sections); a pre-v13
/// cache captured neither, so re-extract to read them from the files' tags.
pub const SCAN_CACHE_VERSION: u32 = 13;

/// Version of the persisted [`Identity`] (the header of
/// [`Identity::encode`]'s bytes). Bump only for a change to the identity
/// schema itself — and then migrate it in [`Identity::decode`], never discard
/// it: user data (playlists, loudness, covers, play counts) hangs off these
/// uids.
///
/// The **audio-key derivation** (`keys::audio_key`: FLAC MD5 / XXH3-64 of the
/// payload regions) is part of this schema: recorded keys are compared with
/// freshly computed ones. A changed derivation is survivable for files that
/// did not move — a live path whose key no longer matches falls back to its
/// own identity when the duration is unchanged (±1 ms) — but moves made
/// across such a change match only by MBID / format change. So changing the
/// derivation needs either that fallback to suffice or a migration that
/// rewrites the recorded keys (and an `IDENTITY_VERSION` bump).
///
/// **Versioning rules** (the byte format of [`Identity::encode`]):
/// - Any change to the v1 body (a field added, removed, retyped or
///   reordered, in `Identity`, `TrackIdentity`, `SegmentIdentity` or
///   `Ghost`) bumps this version. The encoder destructures every struct, so
///   a new field does not compile until it is placed in a new version.
/// - `decode_body_v1` stays frozen forever (`testdata/identity-v1.bin` must
///   keep decoding to the same identity).
/// - An older version is read by its own `decode_body_vN` and then migrated
///   to the current schema in [`Identity::decode`]; never discarded.
/// - A newer version than this build knows is
///   [`IdentityDecodeError::NewerVersion`], never a silent discard.
///
/// v1: `source_uid`, `next_uid`, `max_issued`, `path -> TrackIdentity` (with
/// cue-image `segments`), ghosts (with `cue_track`, `image_key`), the move
/// log: the first core-owned binary format.
pub const IDENTITY_VERSION: u32 = 1;

/// Metadata-normalization revision (genre / artist canonicalization). Bump on
/// any change that alters normalized output for the same raw tags.
/// 1 = genre canonicalization (#207); 2 = multi-value genre split + casing (#208);
/// 5 = CJK-safe fold + foreign/soundtrack-sprawl aliases + junk-tag drop;
/// 6 = composer/producer/remixer credit ingest;
/// 7 = per-artist entity keys (the `ARTIST_ENTITY_KEYS` section).
const NORM_REV: u32 = 7;

/// Bumped whenever [`bake_input`]'s OUTPUT changes for identical input: a new
/// `.soulidx` format version, or a change to metadata normalization. The
/// scan-reuse fingerprint folds this in, so a baked blob produced by an older
/// build is never reused across such a change.
///
/// Today baked bytes live only in memory (a fresh process re-bakes once), so
/// this is a safety belt for any on-disk byte cache (e.g. a server that persists
/// baked sources): such a cache MUST key on this, and it also future-proofs the
/// in-memory reuse fingerprint. Low 32 bits = `NORM_REV`; high bits = the
/// `.soulidx` [`FORMAT_VERSION`](soul_audio_index::FORMAT_VERSION), so a format
/// bump invalidates reuse automatically.
pub const BAKE_OUTPUT_VERSION: u64 =
    ((soul_audio_index::FORMAT_VERSION as u64) << 32) | NORM_REV as u64;

/// The identity of one live track: its uid and album uid, plus what
/// reconciliation needs to recognise its audio after a move (key, duration,
/// MBID) — kept here so identity works without the metadata cache.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackIdentity {
    pub uid: u32,
    pub album_uid: u32,
    /// Retag-stable audio key (`0` = none).
    pub audio_key: u64,
    pub duration_ms: u32,
    /// MusicBrainz recording id (empty = untagged).
    pub mbid: String,
    /// Snapshot for the ghost this track becomes if it vanishes (kept here so
    /// a ghost made right after a metadata discard still has it).
    #[cfg_attr(feature = "serde", serde(default))]
    pub title: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub artist: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub album: String,
    /// Non-empty for an **image**: its virtual tracks (by start sample). An
    /// image is not itself a track: `uid` is `0`; `audio_key`, `duration_ms`
    /// and `mbid` are the image file's (it is matched as a file, then its
    /// segments carry their uids).
    #[cfg_attr(feature = "serde", serde(default))]
    pub segments: Vec<SegmentIdentity>,
}

impl TrackIdentity {
    /// Whether this path is an image (cut into virtual tracks).
    #[must_use]
    pub fn is_image(&self) -> bool {
        !self.segments.is_empty()
    }
}

/// The persisted identity state of one library root ([`IDENTITY_VERSION`]):
/// its `source_uid`, the uid counter, every live path's [`TrackIdentity`] and
/// the ghosts. Survives any [`SCAN_CACHE_VERSION`] bump (see there).
///
/// **Persisting it.** Use [`Identity::encode`] / [`Identity::decode`] (the
/// core-owned, versioned, migrating format; the serde derives stay for
/// heads that need them, but a non-self-describing serde format cannot
/// follow schema changes). Write it atomically (temp file + rename) after every
/// scan and *before* publishing that scan's bake or handing its uids to
/// anyone: if a bake carrying freshly minted uids is published and the
/// identity write is then lost, the next scan starts from the older counter
/// and mints those uids again for other tracks (uid reuse). A lost or
/// corrupt identity must be treated as gone, never patched from the metadata.
///
/// **Losing it.** Loading metadata without an identity
/// (`ScanCache::from_parts(Identity::default(), metadata)`) is a fresh
/// library: the next scan mints a **new `source_uid`** and new uids from 1.
/// That is a new namespace, not a renumbering of the old one: consumers key
/// user data by `(source_uid, uid)`, detect the reset by a changed
/// `source_uid` in the bake (`Catalog::source_uid`), and re-attach their data
/// by other means (path, audio key, MBID) or drop it; they must never read
/// the new uids as the old ones.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Identity {
    /// Random per library root, minted on the first non-ephemeral scan.
    #[cfg_attr(feature = "serde", serde(default))]
    source_uid: u64,
    /// The next uid to mint (tracks and albums share it; never reused). A
    /// scan never lowers it below `1 + ` the highest uid it holds, so a stale
    /// or partially corrupt counter cannot hand out a used uid again.
    #[cfg_attr(feature = "serde", serde(default))]
    next_uid: u32,
    #[cfg_attr(feature = "serde", serde(default))]
    tracks: HashMap<PathBuf, TrackIdentity>,
    #[cfg_attr(feature = "serde", serde(default))]
    ghosts: Vec<Ghost>,
    /// The last [`soul_audio_index::build::JOURNAL_CAP`] applied or inferred
    /// moves (normalized root-relative locator keys), newest last; baked as
    /// the index's move journal.
    #[cfg_attr(feature = "serde", serde(default))]
    moves_log: std::collections::VecDeque<(String, String)>,
    /// The highest uid ever issued (live, ghosted, purged, displaced or
    /// retired). `next_uid` is floored by it on every scan, so a uid that
    /// left the identity (purge, relink) can never be minted again even if
    /// the counter is stale or lost.
    #[cfg_attr(feature = "serde", serde(default))]
    max_issued: u32,
}

impl Identity {
    /// The library's random `source_uid` (0 for an ephemeral or fresh cache).
    #[must_use]
    pub fn source_uid(&self) -> u64 {
        self.source_uid
    }
    /// The identity of the live file at `path` (absolute, as walked): a
    /// whole-file track, or an image with its virtual tracks
    /// ([`TrackIdentity::segments`]).
    #[must_use]
    pub fn track(&self, path: &Path) -> Option<&TrackIdentity> {
        self.tracks.get(path)
    }
    /// The uid of the live whole-file track at `path` (`None` for an image:
    /// see [`Self::track`]).
    #[must_use]
    pub fn uid_of(&self, path: &Path) -> Option<u32> {
        self.track(path).map(|t| t.uid).filter(|&u| u != 0)
    }
    /// The tracks that vanished and were never matched since.
    #[must_use]
    pub fn ghosts(&self) -> &[Ghost] {
        &self.ghosts
    }
    /// The highest uid (track or album) anywhere in the identity.
    fn max_uid(&self) -> u32 {
        let live = self.tracks.values().map(|t| {
            let segs = t.segments.iter().map(|s| s.uid).max().unwrap_or(0);
            t.uid.max(t.album_uid).max(segs)
        });
        let ghosts = self.ghosts.iter().map(|g| g.uid.max(g.album_uid));
        live.chain(ghosts).max().unwrap_or(0)
    }
    /// A fresh uid. `u32::MAX` is never handed out: once the counter reaches
    /// it the scan fails rather than reuse a uid.
    fn mint(&mut self) -> std::io::Result<u32> {
        let u = self.next_uid.max(self.max_issued.saturating_add(1)).max(1);
        if u == u32::MAX {
            return Err(std::io::Error::other(
                "scan cache: uid space exhausted (delete the cache to re-mint)",
            ));
        }
        self.next_uid = u + 1;
        self.max_issued = self.max_issued.max(u);
        Ok(u)
    }
}

/// One cached file's re-extractable metadata: its stamp and [`RawTrack`].
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct MetaEntry {
    stamp: FileStamp,
    raw: RawTrack,
    /// The file's segment table (empty: a whole-file track).
    #[cfg_attr(feature = "serde", serde(default))]
    segments: Vec<CachedSegment>,
}

/// The persisted metadata half of a [`ScanCache`] ([`SCAN_CACHE_VERSION`]):
/// `path → (stamp, RawTrack)`, so an unchanged file is never re-read.
/// Disposable: dropping it costs one full re-read, never an identity.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Metadata {
    entries: HashMap<PathBuf, MetaEntry>,
    /// Side files: `path -> (stamp, header facts)`, so an unchanged side
    /// file's header is never read again.
    #[cfg_attr(feature = "serde", serde(default))]
    sides: HashMap<PathBuf, (FileStamp, SideMeta)>,
    /// The [`Segmenter::id`] the cached segment tables were made with.
    #[cfg_attr(feature = "serde", serde(default))]
    segmenter: String,
}

impl Metadata {
    /// Number of files with cached metadata.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    /// Whether no metadata is cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A track that vanished and was not matched; kept (never auto-purged) until
/// it reappears and is relinked, or the user purges it explicitly.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Ghost {
    pub uid: u32,
    pub album_uid: u32,
    pub audio_key: u64,
    pub duration_ms: u32,
    pub mbid: String,
    /// Its last absolute path.
    pub path: PathBuf,
    /// When (Unix seconds) the scan that first found it missing ran — i.e.
    /// the time it was last known to be gone for sure, not when it was last
    /// played or seen present. Baked as the ghost row's `last_seen_s`.
    pub missing_since_s: u32,
    pub reason: GhostReason,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// `Some(n)` for a virtual track: cue TRACK `n` of the image at `path`
    /// (its `audio_key` is the virtual key). Matched again only as a virtual
    /// track.
    #[cfg_attr(feature = "serde", serde(default))]
    pub cue_track: Option<u8>,
    /// For a virtual track: its image's audio key (with `cue_track`, the
    /// fallback match when the segment's start moved). `0` otherwise.
    #[cfg_attr(feature = "serde", serde(default))]
    pub image_key: u64,
}

/// A vanished track matched to a new path (`uid` kept). For an image that
/// moved, one per virtual track (each with the image's paths).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    pub uid: u32,
    pub old: PathBuf,
    pub new: PathBuf,
    pub rule: MatchRule,
}

/// The reusable scan state: the [`Identity`] (uids, never disposable) and the
/// [`Metadata`] (re-extractable). An in-memory value, deliberately **not**
/// serializable itself: the desktop head persists the two halves separately
/// ([`into_parts`](Self::into_parts) / [`from_parts`](Self::from_parts)), each
/// with its own version, so a metadata schema bump can never take the uids
/// with it. `Default` is empty, which makes the next [`scan_incremental`] a
/// cold full scan that mints a fresh `source_uid`.
#[derive(Default, Clone, Debug)]
pub struct ScanCache {
    identity: Identity,
    metadata: Metadata,
    /// One-shot scans (`scan`/`bake`/`export`): no `source_uid` is minted.
    ephemeral: bool,
}

impl ScanCache {
    /// An empty cache with a fixed `source_uid` (tests, a head that keeps its own).
    #[must_use]
    pub fn with_source_uid(source_uid: u64) -> Self {
        let mut c = Self::default();
        c.identity.source_uid = source_uid;
        c
    }
    /// An empty cache for a one-shot scan: the bake carries `source_uid = 0`.
    #[must_use]
    pub fn ephemeral() -> Self {
        Self {
            ephemeral: true,
            ..Self::default()
        }
    }
    /// Reassemble a cache from separately persisted halves. Pass
    /// `Metadata::default()` when the metadata was discarded (a
    /// [`SCAN_CACHE_VERSION`] bump): uids are kept, files are re-read.
    #[must_use]
    pub fn from_parts(identity: Identity, metadata: Metadata) -> Self {
        Self {
            identity,
            metadata,
            ephemeral: false,
        }
    }
    /// Split into the halves to persist (identity with [`IDENTITY_VERSION`],
    /// metadata with [`SCAN_CACHE_VERSION`]).
    #[must_use]
    pub fn into_parts(self) -> (Identity, Metadata) {
        (self.identity, self.metadata)
    }
    /// The identity half.
    #[must_use]
    pub fn identity(&self) -> &Identity {
        &self.identity
    }
    /// The metadata half.
    #[must_use]
    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }
    /// The library's random `source_uid` (0 for an ephemeral or fresh cache).
    #[must_use]
    pub fn source_uid(&self) -> u64 {
        self.identity.source_uid
    }
    /// The uid of the track at `path` (absolute, as walked).
    #[must_use]
    pub fn uid_of(&self, path: &Path) -> Option<u32> {
        self.identity.uid_of(path)
    }
    /// The tracks that vanished and were never matched since.
    #[must_use]
    pub fn ghosts(&self) -> &[Ghost] {
        &self.identity.ghosts
    }
    /// Number of live tracks.
    #[must_use]
    pub fn len(&self) -> usize {
        self.identity.tracks.len()
    }
    /// Whether the cache is empty (a cold scan).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.identity.tracks.is_empty()
    }
}

/// A random, non-zero `source_uid` for a library root.
fn mint_source_uid(root: &Path) -> u64 {
    use std::hash::{BuildHasher, Hash, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    root.hash(&mut h);
    std::process::id().hash(&mut h);
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
        .hash(&mut h);
    h.finish().max(1)
}

fn now_s() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX))
}

/// Which stage of a [`scan_incremental`] a [`ScanProgress`] came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScanPhase {
    /// Walking the tree + `stat`ing files (cheap).
    Discovering,
    /// Opening + reading tags of new/changed files (the parallel, I/O-bound part).
    Extracting,
}

/// Progress for a running [`scan_incremental`]: a monotonic `done/total` within
/// the current [`phase`](ScanProgress::phase). The UI hook hangs off this.
#[derive(Clone, Copy, Debug)]
pub struct ScanProgress {
    pub phase: ScanPhase,
    pub done: usize,
    pub total: usize,
}

/// What a scan touched on disk: directory listings, file opens and side-file
/// header reads (an unchanged file is never opened twice).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanStats {
    /// `read_dir` calls: every folder is listed on every scan.
    pub dirs_listed: usize,
    /// Every file the scan opened: tag reads and side-file header reads
    /// (both gated by the file's stamp, so a warm rescan opens none). The
    /// cover choice opens none (it comes from the walk); cover bytes are read
    /// only by [`load_covers`], outside the scan.
    pub files_opened: usize,
    /// Side files whose header was read (new or changed stamp).
    pub side_headers_read: usize,
}

/// The result of an incremental scan.
pub struct ScanOutcome {
    /// Ready to bake via [`soul_audio_index::build::write_index`]. Its
    /// `covers` is empty: the scan reads no cover bytes (see [`Self::covers`]).
    pub input: CatalogInput,
    /// The updated cache — persist/keep it to make the next scan incremental.
    pub cache: ScanCache,
    /// Files new since the prior cache.
    pub added: Vec<PathBuf>,
    /// Files whose [`FileStamp`] changed since the prior cache, plus known
    /// files the move journal names (re-read even with an unchanged stamp).
    pub changed: Vec<PathBuf>,
    /// Files present in the prior cache but gone from disk (deletions and
    /// moved-away paths alike), sorted.
    pub removed: Vec<PathBuf>,
    /// Vanished tracks matched to a new path (uid kept), sorted by new path.
    pub moves: Vec<Move>,
    /// Uids of the tracks this scan turned into ghosts.
    pub ghosts: Vec<u32>,
    /// Older ghosts matched to a path again (by any rule, the journal
    /// included): `(uid, new path)`, sorted. These are not in `moves`; they
    /// are in the baked move journal.
    pub relinked: Vec<(u32, PathBuf)>,
    /// Move-journal entries that could not be applied, never fatal: an old
    /// path the identity did not know at that point (or already moved), a new
    /// path that is absent or already claimed, and a chain that ends where it
    /// began (`(p, p)`: entries are read sequentially, see [`journal`]).
    /// Complete lines that are not valid entries are listed as written
    /// (`(text, "")` when they have no tab).
    pub journal_ignored: Vec<(PathBuf, PathBuf)>,
    /// The journal lines this scan read. After persisting `cache.identity()`,
    /// pass it to [`journal::truncate`] — never before (see [`journal`]).
    pub journal_mark: journal::Mark,
    /// Audio files the scan walked past without importing, grouped by extension
    /// with the reason. Empty for a library this build can fully decode.
    ///
    /// Reported rather than dropped because a silent skip is indistinguishable
    /// from a broken scan: a user whose AAC rips simply do not appear has no way
    /// to learn that the decoder is disabled in this build.
    pub skipped: Vec<SkippedGroup>,
    /// What the scan touched on disk.
    pub stats: ScanStats,
    /// Each album's cover candidates, best first, aligned to `input.albums`
    /// (empty = no cover). Bytes are not read: pass this to [`load_covers`],
    /// which takes the first candidate that can be read.
    pub covers: Vec<Vec<CoverChoice>>,
    /// Fingerprint of the non-audio (side) files the walk saw: path + stamp of every
    /// cover / booklet scan / cue sheet. Side files feed the bake (cover art ids, scan
    /// sides, cue segments) WITHOUT re-extracting an audio file, so the audio diff alone
    /// does not catch a side-file change - a warm-rescan bytes-reuse must also compare this.
    pub side_hash: u64,
}

/// How often (ms) an over-target worker re-checks whether a concurrency permit has
/// freed up. Short enough that lowering/raising the target takes effect promptly,
/// long enough that idling workers don't busy-spin.
const POOL_POLL_MS: u64 = 5;

/// Run `work(i)` for every `i` in `0..n` across up to `max_threads` scoped workers,
/// but with **at most `target` running at once** — and `target` is re-read *per
/// item*, so the active concurrency follows a limit that changes mid-run (a machine
/// that gets busy can throttle a scan already in flight, and free up again later).
/// Results are placed back in `0..n` order, deterministic regardless of which worker
/// ran which index. `progress(done, total)` is polled from the calling thread.
///
/// The limit is a soft dynamic semaphore: a worker takes a permit (a CAS on a shared
/// active count) only while `active < target`, otherwise it idles [`POOL_POLL_MS`]
/// and re-checks. `target` is clamped to `1..=max_threads`, so there is always at
/// least one runnable worker (no stall) and never more than the ceiling.
fn run_adaptive_pool<T, F>(
    n: usize,
    max_threads: usize,
    target: &AtomicUsize,
    cancel: &AtomicBool,
    work: F,
    progress: &mut dyn FnMut(usize, usize),
) -> Vec<T>
where
    T: Send,
    F: Fn(usize) -> T + Sync,
{
    if n == 0 {
        return Vec::new();
    }
    let nthreads = max_threads.max(1).min(n);
    let cursor = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let active = AtomicUsize::new(0);
    let mut slots: Vec<Option<T>> = (0..n).map(|_| None).collect();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..nthreads)
            .map(|_| {
                let (cursor, done, active, work) = (&cursor, &done, &active, &work);
                scope.spawn(move || {
                    let mut local: Vec<(usize, T)> = Vec::new();
                    loop {
                        // Acquire a permit: run only while under the live target.
                        loop {
                            let t = target.load(Ordering::Relaxed).clamp(1, nthreads);
                            let a = active.load(Ordering::Relaxed);
                            if a < t {
                                if active
                                    .compare_exchange_weak(
                                        a,
                                        a + 1,
                                        Ordering::Relaxed,
                                        Ordering::Relaxed,
                                    )
                                    .is_ok()
                                {
                                    break; // permit held
                                }
                                // lost the race for the slot — retry immediately
                            } else {
                                std::thread::sleep(std::time::Duration::from_millis(POOL_POLL_MS));
                            }
                        }
                        let i = cursor.fetch_add(1, Ordering::Relaxed);
                        // Cooperative cancellation: stop pulling new work the moment a cancel
                        // is signalled (a config change superseding this scan, or an explicit
                        // Stop). Each worker finishes at most its current item, so the pool
                        // winds down within one file - releasing the store lock promptly.
                        if i >= n || cancel.load(Ordering::Relaxed) {
                            active.fetch_sub(1, Ordering::Relaxed);
                            break; // no work left (or cancelled) — release the permit and finish
                        }
                        local.push((i, work(i)));
                        done.fetch_add(1, Ordering::Relaxed);
                        active.fetch_sub(1, Ordering::Relaxed); // release before re-acquiring
                    }
                    local
                })
            })
            .collect();
        // Report progress from this thread while the workers run. Also stop on cancel: a
        // cancelled scan never completes all `n` items, so `done` would never reach `n` and
        // this loop would spin forever - break so the workers can be joined and the pool
        // wound down.
        loop {
            let d = done.load(Ordering::Relaxed);
            progress(d.min(n), n);
            if d >= n || cancel.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        for h in handles {
            for (i, v) in h.join().expect("adaptive pool worker panicked") {
                slots[i] = Some(v);
            }
        }
    });
    // On cancel the workers stop early, leaving some slots empty; return only the completed
    // items (the caller discards a cancelled scan's partial output). Without a cancel every
    // slot is filled, so this is the full, in-order result.
    slots.into_iter().flatten().collect()
}

/// Extract `paths` in parallel, honouring a live concurrency `target` (see
/// [`run_adaptive_pool`]). Oversubscribe `max_threads` for the I/O-bound small reads
/// (the OS reorders queued reads by physical location, so this scales on HDD *and*
/// SSD); the `target` throttles how many actually run at once. Results in `paths`
/// order. `progress(done, total)` is polled from the calling thread.
fn parallel_extract(
    paths: &[PathBuf],
    root: &Path,
    max_threads: usize,
    target: &AtomicUsize,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(usize, usize),
) -> Vec<RawTrack> {
    run_adaptive_pool(
        paths.len(),
        max_threads,
        target,
        cancel,
        |i| extract_raw(&paths[i], root),
        progress,
    )
}

/// Incrementally scan `root`: walk + `stat`, diff against `prior` (so unchanged
/// files are never re-read), extract only new/changed files **in parallel**,
/// rebuild the [`CatalogInput`], and report deletions. Produces a byte-identical
/// index to [`scan`] for the same tree — it only changes *how much work* is done.
///
/// `threads` sets the extraction parallelism (oversubscribe, e.g. 8–32, for the
/// I/O-bound reads). `progress` fires through the [`Discovering`](ScanPhase::Discovering)
/// then [`Extracting`](ScanPhase::Extracting) phases. For a parallelism that adapts
/// *while the scan runs*, use [`scan_incremental_throttled`].
/// A cancel flag that is never set, for the one-shot [`scan_incremental`] /
/// [`scan_incremental_with`] entry points that have no cancellation story.
static NEVER_CANCEL: AtomicBool = AtomicBool::new(false);

pub fn scan_incremental(
    root: &Path,
    prior: &ScanCache,
    threads: usize,
    progress: &mut dyn FnMut(ScanProgress),
) -> std::io::Result<ScanOutcome> {
    scan_incremental_with(root, prior, threads, progress, Segmenter::NONE)
}

/// [`scan_incremental`] with a [`Segmenter`] that cuts image files into
/// virtual tracks (cue images). Each virtual track is an ordinary track row
/// (title, performer, cue TRACK as track number, the segment's duration)
/// naming the image file plus its sample range; its uid survives rescans,
/// moves of image + cue, and cue edits (carried by start sample, then by cue
/// TRACK). A cue sheet named by the table becomes a cue-image side row.
pub fn scan_incremental_with(
    root: &Path,
    prior: &ScanCache,
    threads: usize,
    progress: &mut dyn FnMut(ScanProgress),
    segmenter: Segmenter<'_>,
) -> std::io::Result<ScanOutcome> {
    let threads = threads.max(1);
    scan_incremental_inner(
        root,
        prior,
        threads,
        &AtomicUsize::new(threads),
        &NEVER_CANCEL,
        progress,
        None,
        segmenter,
    )
}

/// Like [`scan_incremental`], but the extraction parallelism follows a **live**
/// `target` (clamped to `1..=max_threads`) that the caller may change *during* the
/// scan — so a desktop head can throttle an in-flight scan when the machine gets
/// busy and open it back up when it frees. The output is identical to
/// [`scan_incremental`] for the same tree regardless of how `target` moves.
pub fn scan_incremental_throttled(
    root: &Path,
    prior: &ScanCache,
    max_threads: usize,
    target: &AtomicUsize,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ScanProgress),
) -> std::io::Result<ScanOutcome> {
    scan_incremental_inner(
        root,
        prior,
        max_threads,
        target,
        cancel,
        progress,
        None,
        Segmenter::NONE,
    )
}

/// As [`scan_incremental_throttled`], but with a caller-supplied [`Segmenter`]
/// (e.g. [`cue_segmenter`]) so a single-file cue image becomes virtual tracks.
/// `scan_incremental_throttled` keeps `Segmenter::NONE` (whole-file) for callers
/// that do not want segmentation.
pub fn scan_incremental_throttled_with(
    root: &Path,
    prior: &ScanCache,
    max_threads: usize,
    target: &AtomicUsize,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ScanProgress),
    segmenter: Segmenter<'_>,
) -> std::io::Result<ScanOutcome> {
    scan_incremental_inner(
        root,
        prior,
        max_threads,
        target,
        cancel,
        progress,
        None,
        segmenter,
    )
}

/// Like [`scan_incremental_throttled`], but STREAMING a fresh import: for a COLD folder
/// (no prior identity) it extracts in walk-order batches and, after each batch, bakes a
/// preview `.soulidx` of the tracks indexed SO FAR and hands the bytes to `on_partial`, so
/// a UI can fill in album-by-album WITHIN a single big folder as the scan runs. A cold
/// folder has nothing to reconcile, so a prefix bakes safely (fresh walk-order uids); the
/// returned [`ScanOutcome`] is the authoritative, complete result (identical to
/// [`scan_incremental_throttled`]). A WARM folder emits no previews (its id reconciliation
/// needs the whole file set): the caller keeps folder-level streaming for that case.
pub fn scan_incremental_throttled_streaming(
    root: &Path,
    prior: &ScanCache,
    max_threads: usize,
    target: &AtomicUsize,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ScanProgress),
    on_partial: &mut dyn FnMut(Vec<u8>),
) -> std::io::Result<ScanOutcome> {
    scan_incremental_inner(
        root,
        prior,
        max_threads,
        target,
        cancel,
        progress,
        Some(on_partial),
        Segmenter::NONE,
    )
}

/// As [`scan_incremental_throttled_streaming`], but with a caller-supplied
/// [`Segmenter`] (e.g. [`cue_segmenter`]) so a single-file cue image becomes
/// virtual tracks during a streaming scan.
#[allow(clippy::too_many_arguments)]
pub fn scan_incremental_throttled_streaming_with(
    root: &Path,
    prior: &ScanCache,
    max_threads: usize,
    target: &AtomicUsize,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ScanProgress),
    on_partial: &mut dyn FnMut(Vec<u8>),
    segmenter: Segmenter<'_>,
) -> std::io::Result<ScanOutcome> {
    scan_incremental_inner(
        root,
        prior,
        max_threads,
        target,
        cancel,
        progress,
        Some(on_partial),
        segmenter,
    )
}

/// Count the importable audio files under `root`, reading no tags: just the
/// directory walk (list folders, count by extension). Used to pre-compute a grand
/// total across several roots before a streaming scan, so a multi-root scan can show
/// one combined total instead of a per-root count that restarts at each folder. An
/// unreadable root counts `0` (its own scan surfaces the error).
#[must_use]
pub fn audio_file_count(root: &Path) -> usize {
    let mut cx = walk::WalkCtx::default();
    let _ = walk::walk(root, &mut cx, 0, &NEVER_CANCEL, &mut |_| {});
    cx.out.audio.len()
}

/// Whether the file now at a path still holds the recording its identity
/// recorded: same audio key when both have one (a retag keeps it), else the
/// same duration (±1 ms) when both are known, else "can't tell" → yes.
fn same_audio(t: &TrackIdentity, r: &RawTrack) -> bool {
    if t.audio_key != 0 && r.audio_key != 0 {
        t.audio_key == r.audio_key
    } else if t.duration_ms != 0 && r.duration_ms != 0 {
        t.duration_ms.abs_diff(r.duration_ms) <= 1
    } else {
        true
    }
}

/// Roughly how many preview bakes a cold streaming scan emits across one folder (the
/// folder is extracted in this many walk-order batches). A balance: enough that a large
/// import visibly fills in, few enough that the repeated preview bakes stay cheap. Each
/// preview re-bakes the growing prefix, so the total preview work is ~`STEPS/2 x` the
/// tracks; keeping this modest keeps that multiple small.
const PREVIEW_STEPS: usize = 5;

#[allow(clippy::too_many_arguments)]
fn scan_incremental_inner(
    root: &Path,
    prior: &ScanCache,
    max_threads: usize,
    target: &AtomicUsize,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ScanProgress),
    on_partial: Option<&mut dyn FnMut(Vec<u8>)>,
    segmenter: Segmenter<'_>,
) -> std::io::Result<ScanOutcome> {
    // 1. Discovery: walk (sorted, deterministic); stamps come from the
    //    listing. A file whose metadata cannot be read is treated as not
    //    present (it may become a ghost with reason `Unreadable`).
    let mut cx = WalkCtx::default();
    walk::walk(root, &mut cx, 0, cancel, progress)?;
    let WalkCtx {
        out: mut walked,
        skips,
        dirs_listed,
        ..
    } = cx;
    let mut stats = ScanStats {
        dirs_listed,
        ..ScanStats::default()
    };
    let current = std::mem::take(&mut walked.audio);
    let unreadable = std::mem::take(&mut walked.unreadable);

    // 2. Diff vs the prior cache → new / changed (re-extract) vs unchanged
    //    (reuse). A known path without metadata (the metadata was discarded,
    //    e.g. a `SCAN_CACHE_VERSION` bump) is re-read as "changed".
    let (pid, pmeta) = (&prior.identity, &prior.metadata.entries);
    let mut added = Vec::new();
    let mut changed = Vec::new();
    let mut to_extract: Vec<PathBuf> = Vec::new();
    // Paths the move journal names are re-read even when their stamp is
    // unchanged: a same-size swap by rename keeps both mtimes.
    let (journal, journal_bad, journal_mark) = journal::read(root);
    let named: HashSet<&Path> = journal
        .iter()
        .flat_map(|(o, n)| [o.as_path(), n.as_path()])
        .collect();
    for (p, stamp) in &current {
        let forced = named.contains(p.as_path());
        match pmeta.get(p) {
            Some(e) if e.stamp == *stamp && !forced => {} // unchanged → reuse the cached RawTrack
            Some(_) => changed.push(p.clone()),
            None if pid.tracks.contains_key(p) => changed.push(p.clone()),
            None => added.push(p.clone()),
        }
        if forced || pmeta.get(p).is_none_or(|e| e.stamp != *stamp) {
            to_extract.push(p.clone());
        }
    }
    let seen: HashSet<&PathBuf> = current.iter().map(|(p, _)| p).collect();
    let mut removed: Vec<PathBuf> = pid
        .tracks
        .keys()
        .filter(|k| !seen.contains(k))
        .cloned()
        .collect();
    // Sorted: reconciliation tie-breaks follow input order, and HashMap order
    // must not leak into uids.
    removed.sort();

    // 3. Extract the new/changed files in parallel, then line every file's
    //    RawTrack up in walk order. A COLD folder with an `on_partial` callback extracts
    //    in walk-order batches, baking a preview of the tracks indexed so far after each
    //    one, so a fresh import fills in album-by-album WITHIN the folder. A cold folder
    //    has no prior identity to reconcile, so a prefix bakes safely (fresh walk-order
    //    uids); the authoritative full build below is unchanged (same `extracted`).
    // Emit within-folder previews when the WHOLE folder is being (re-)read: a pristine
    // import OR a folder whose cache went stale so every file re-extracts. Then the
    // extracted set IS the folder in walk order (nothing served from cache mid-way), so a
    // preview bake of the tracks-so-far is a valid, growing prefix of the folder. A partial
    // re-read (a warm folder with a few changed files) is skipped: its extracted set is a
    // subset, not a prefix, so a preview would show the wrong tracks. The preview is
    // display-only (fresh walk-order uids); the authoritative build below reconciles ids
    // against the prior as usual, so this is safe even when a stale prior exists.
    let full_extract = !current.is_empty() && to_extract.len() == current.len();
    let extracted: Vec<RawTrack> = match on_partial.filter(|_| full_extract) {
        Some(cb) => {
            let total = to_extract.len();
            // Aim for roughly `PREVIEW_STEPS` previews across the folder.
            let batch = total.div_ceil(PREVIEW_STEPS).max(1);
            let mut all: Vec<RawTrack> = Vec::with_capacity(total);
            for chunk in to_extract.chunks(batch) {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let base = all.len();
                let part =
                    parallel_extract(chunk, root, max_threads, target, cancel, &mut |d, _| {
                        progress(ScanProgress {
                            phase: ScanPhase::Extracting,
                            done: base + d,
                            total,
                        });
                    });
                all.extend(part);
                // Preview the tracks so far (skip the last batch: the final build covers it).
                if all.len() < total {
                    let (input, _dirs) = build_catalog(&all, root);
                    if let Ok(bytes) = soul_audio_index::build::write_index(&input) {
                        cb(bytes);
                    }
                }
            }
            all
        }
        None => parallel_extract(
            &to_extract,
            root,
            max_threads,
            target,
            cancel,
            &mut |done, total| {
                progress(ScanProgress {
                    phase: ScanPhase::Extracting,
                    done,
                    total,
                });
            },
        ),
    };
    // Cancellation: a partial extraction is NOT a valid scan, bail before building the
    // catalog so the caller keeps the prior library untouched. The caller classifies this
    // by the cancel flag it set, not as a real scan error.
    if cancel.load(Ordering::Relaxed) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "scan cancelled",
        ));
    }
    stats.files_opened += to_extract.len();
    let mut fresh: HashMap<&Path, RawTrack> = to_extract
        .iter()
        .map(PathBuf::as_path)
        .zip(extracted)
        .collect();
    // `from_cache[i]`: file i was not read in this scan (its RawTrack is the
    // cached one).
    let mut from_cache = vec![false; current.len()];
    let mut raw: Vec<RawTrack> = Vec::with_capacity(current.len());
    for (i, (p, _)) in current.iter().enumerate() {
        let r = match fresh.remove(p.as_path()) {
            Some(r) => r,
            None => match pmeta.get(p) {
                Some(e) => {
                    from_cache[i] = true;
                    e.raw.clone()
                }
                None => {
                    stats.files_opened += 1;
                    extract_raw(p, root)
                }
            },
        };
        raw.push(r);
    }

    // 3b. Segment tables (cue images): cached unless something they depend
    //     on changed (see `Segmenter`).
    let segs = segment_tables(&current, &raw, &from_cache, &walked, root, prior, segmenter);
    let is_image = |i: usize| segs[i].is_some();

    // 4. Identity: the uid counter, then vanished × arrived reconciliation.
    let mut id = Identity {
        source_uid: pid.source_uid,
        next_uid: pid
            .next_uid
            .max(pid.max_uid().max(pid.max_issued).saturating_add(1)),
        moves_log: pid.moves_log.clone(),
        max_issued: pid.max_issued.max(pid.max_uid()),
        ..Identity::default()
    };
    if id.source_uid == 0 && !prior.ephemeral {
        id.source_uid = mint_source_uid(root);
    }
    // A path that now holds *other audio* (a renumber shift, a name swap, a
    // replaced file) is both: its old identity is gone, its file has arrived.
    // A retag keeps the audio key, so it never lands here. So is a file that
    // became an image (a cue appeared) or stopped being one: images and
    // whole-file tracks are matched only with their own kind.
    let mut arriving = vec![false; current.len()];
    let mut replaced: Vec<&PathBuf> = Vec::new();
    for (i, (p, _)) in current.iter().enumerate() {
        match pid.tracks.get(p) {
            None => arriving[i] = true,
            Some(t) if t.is_image() != is_image(i) || !same_audio(t, &raw[i]) => {
                arriving[i] = true;
                replaced.push(p);
            }
            Some(_) => {}
        }
    }
    let mut gone_entries: Vec<(&PathBuf, &TrackIdentity)> = removed
        .iter()
        .chain(replaced.iter().copied())
        .map(|p| (p, &pid.tracks[p]))
        .collect();
    gone_entries.sort_by(|a, b| a.0.cmp(b.0));
    // Ghosts of whole-file tracks take part here; ghosts of virtual tracks
    // only in the segment pass below.
    let (file_ghosts, virtual_ghosts): (Vec<usize>, Vec<usize>) =
        (0..pid.ghosts.len()).partition(|&k| pid.ghosts[k].cue_track.is_none());
    let mut gone: Vec<identity::Gone<'_>> = gone_entries
        .iter()
        .map(|(p, t)| identity::Gone {
            path: p,
            audio_key: t.audio_key,
            duration_ms: t.duration_ms,
            mbid: &t.mbid,
            ghost: false,
            missing_since_s: 0,
            image: t.is_image(),
            segment: None,
        })
        .collect();
    gone.extend(file_ghosts.iter().map(|&k| {
        let g = &pid.ghosts[k];
        identity::Gone {
            path: &g.path,
            audio_key: g.audio_key,
            duration_ms: g.duration_ms,
            mbid: &g.mbid,
            ghost: true,
            missing_since_s: g.missing_since_s,
            image: false,
            segment: None,
        }
    }));
    let arrived_at: Vec<usize> = (0..current.len()).filter(|&i| arriving[i]).collect();
    let arrived: Vec<identity::Arrived<'_>> = arrived_at
        .iter()
        .map(|&i| identity::Arrived {
            path: &current[i].0,
            audio_key: raw[i].audio_key,
            duration_ms: raw[i].duration_ms,
            mbid: &raw[i].mbid,
            image: is_image(i),
            segment: None,
        })
        .collect();
    let (matched, _, mut journal_ignored) = identity::reconcile_report(&gone, &arrived, &journal);
    journal_ignored.extend(journal_bad);

    let mut inherited: Vec<Option<(u32, u32)>> = vec![None; current.len()];
    // The gone entry an arrived path took over (its segments carry on), and
    // the rule when that was a move.
    let mut inherited_from: Vec<Option<(usize, Option<MatchRule>)>> = vec![None; current.len()];
    let (mut moves, mut relinked) = (Vec::new(), Vec::new());
    // File-level moves for the baked journal (one per image, not per track).
    let mut logged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut ghost_taken = vec![false; pid.ghosts.len()];
    let mut gone_taken = vec![false; gone_entries.len()];
    for m in &matched {
        let at = arrived_at[m.arrived];
        let new = current[at].0.clone();
        if m.gone < gone_entries.len() {
            let (old, t) = gone_entries[m.gone];
            gone_taken[m.gone] = true;
            inherited_from[at] = Some((m.gone, Some(m.rule)));
            logged.push((old.clone(), new.clone()));
            if !is_image(at) {
                inherited[at] = Some((t.uid, t.album_uid));
                moves.push(Move {
                    uid: t.uid,
                    old: old.clone(),
                    new,
                    rule: m.rule,
                });
            }
        } else {
            let k = file_ghosts[m.gone - gone_entries.len()];
            let gh = &pid.ghosts[k];
            ghost_taken[k] = true;
            inherited[at] = Some((gh.uid, gh.album_uid));
            logged.push((gh.path.clone(), new.clone()));
            relinked.push((gh.uid, new));
        }
    }
    // Fallback: a live path whose audio key changed in place (mp3gain, a
    // VBR-header fix, a remux, a re-encode with a zero MD5, a new key
    // derivation) keeps its own identity when the duration is unchanged.
    // Runs after every rule, so a renumber/swap (keys match elsewhere) wins.
    // Ghosts never take part: only the live path's own old identity, of the
    // same kind.
    let mut a_taken = vec![false; arrived_at.len()];
    for m in &matched {
        a_taken[m.arrived] = true;
    }
    let gone_at: HashMap<&Path, usize> = gone_entries
        .iter()
        .enumerate()
        .map(|(k, (p, _))| (p.as_path(), k))
        .collect();
    for (ai, &at) in arrived_at.iter().enumerate() {
        if a_taken[ai] {
            continue;
        }
        let Some(&k) = gone_at.get(current[at].0.as_path()) else {
            continue;
        };
        let t = gone_entries[k].1;
        let d = raw[at].duration_ms;
        if !gone_taken[k]
            && t.is_image() == is_image(at)
            && t.duration_ms != 0
            && d != 0
            && t.duration_ms.abs_diff(d) <= 1
        {
            gone_taken[k] = true;
            inherited[at] = Some((t.uid, t.album_uid));
            inherited_from[at] = Some((k, None));
        }
    }
    drop(arrived);

    // 4b. Segments. A live image carries its old image's segment uids (same
    //     path, or the image it was matched to) by start sample, then by cue
    //     TRACK; the rest meet the vanished segments and the ghosts of
    //     virtual tracks by audio key (a virtual key derives from the image
    //     key and the start sample).
    let mut seg_uids: Vec<Vec<(u32, u32)>> = vec![Vec::new(); current.len()];
    let mut seg_gone: Vec<SegGone<'_>> = Vec::new();
    let mut seg_arrived: Vec<(usize, usize)> = Vec::new();
    for (i, (p, _)) in current.iter().enumerate() {
        let Some(table) = &segs[i] else { continue };
        let old: Option<(&Path, &TrackIdentity)> = if arriving[i] {
            inherited_from[i].map(|(k, _)| (gone_entries[k].0.as_path(), gone_entries[k].1))
        } else {
            Some((p.as_path(), &pid.tracks[p]))
        };
        let old_segs = old.map_or(&[][..], |(_, t)| &t.segments[..]);
        let carried = carry_segments(table, old_segs);
        let mut used = vec![false; old_segs.len()];
        for (s, c) in carried.iter().enumerate() {
            match *c {
                Some(k) => {
                    used[k] = true;
                    let t = old.expect("carried from an old image").1;
                    seg_uids[i].push((old_segs[k].uid, t.album_uid));
                    if let Some((g, Some(rule))) = inherited_from[i] {
                        moves.push(Move {
                            uid: old_segs[k].uid,
                            old: gone_entries[g].0.clone(),
                            new: p.clone(),
                            rule,
                        });
                    }
                }
                None => {
                    seg_uids[i].push((0, 0));
                    seg_arrived.push((i, s));
                }
            }
        }
        if let Some((path, t)) = old {
            seg_gone.extend(
                old_segs
                    .iter()
                    .zip(&used)
                    .filter(|(_, u)| !**u)
                    .map(|(seg, _)| SegGone {
                        path,
                        image: t,
                        seg,
                    }),
            );
        }
    }
    // The segments of an image that vanished unmatched.
    for (k, (p, t)) in gone_entries.iter().enumerate() {
        if !gone_taken[k] && t.is_image() {
            seg_gone.extend(t.segments.iter().map(|seg| SegGone {
                path: p.as_path(),
                image: t,
                seg,
            }));
        }
    }
    let mut seg_gone_taken = vec![false; seg_gone.len()];
    {
        let gone2: Vec<identity::Gone<'_>> = seg_gone
            .iter()
            .map(|g| identity::Gone {
                path: g.path,
                audio_key: g.key(),
                duration_ms: g.seg.duration_ms,
                mbid: "",
                ghost: false,
                missing_since_s: 0,
                image: false,
                segment: Some((g.image.audio_key, g.seg.cue_track)),
            })
            .chain(virtual_ghosts.iter().map(|&k| {
                let g = &pid.ghosts[k];
                identity::Gone {
                    path: &g.path,
                    audio_key: g.audio_key,
                    duration_ms: g.duration_ms,
                    mbid: "",
                    ghost: true,
                    missing_since_s: g.missing_since_s,
                    image: false,
                    segment: g.cue_track.map(|n| (g.image_key, n)),
                }
            }))
            .collect();
        let arrived2: Vec<identity::Arrived<'_>> = seg_arrived
            .iter()
            .map(|&(i, s)| {
                let spec = &segs[i].as_ref().expect("an image")[s].spec;
                identity::Arrived {
                    path: &current[i].0,
                    audio_key: keys::segment_key(raw[i].audio_key, spec.start_sample),
                    duration_ms: segment_duration_ms(spec, &raw[i]),
                    mbid: "",
                    image: false,
                    segment: Some((raw[i].audio_key, spec.cue_track)),
                }
            })
            .collect();
        for m in identity::reconcile_segments(&gone2, &arrived2) {
            let (i, s) = seg_arrived[m.arrived];
            let new = current[i].0.clone();
            if m.gone < seg_gone.len() {
                let g = &seg_gone[m.gone];
                seg_gone_taken[m.gone] = true;
                seg_uids[i][s] = (g.seg.uid, g.image.album_uid);
                if g.path != new.as_path() {
                    logged.push((g.path.to_path_buf(), new.clone()));
                }
                moves.push(Move {
                    uid: g.seg.uid,
                    old: g.path.to_path_buf(),
                    new,
                    rule: m.rule,
                });
            } else {
                let k = virtual_ghosts[m.gone - seg_gone.len()];
                let gh = &pid.ghosts[k];
                ghost_taken[k] = true;
                seg_uids[i][s] = (gh.uid, gh.album_uid);
                logged.push((gh.path.clone(), new.clone()));
                relinked.push((gh.uid, new));
            }
        }
    }

    let now = now_s();
    let mut ghosts: Vec<Ghost> = pid
        .ghosts
        .iter()
        .zip(&ghost_taken)
        .filter(|(_, t)| !**t)
        .map(|(g, _)| g.clone())
        .collect();
    let old_ghosts = ghosts.len();
    for (k, (p, t)) in gone_entries.iter().enumerate() {
        if gone_taken[k] || t.is_image() {
            continue; // an image's virtual tracks become ghosts below
        }
        // The snapshot comes from the old metadata when it is still cached.
        // The snapshot is kept in the identity; an identity written before
        // it was (empty strings) falls back to the old metadata.
        let snap = pmeta.get(*p).map(|e| &e.raw);
        let text = |own: &String, f: fn(&RawTrack) -> &String| {
            if own.is_empty() {
                snap.map(f).cloned().unwrap_or_default()
            } else {
                own.clone()
            }
        };
        ghosts.push(Ghost {
            // An entry without a uid (a cache from before uids) still gets one,
            // so the ghost can be listed, relinked and purged.
            uid: if t.uid == 0 { id.mint()? } else { t.uid },
            album_uid: t.album_uid,
            audio_key: t.audio_key,
            duration_ms: t.duration_ms,
            mbid: t.mbid.clone(),
            path: (*p).clone(),
            missing_since_s: now,
            reason: if unreadable.contains(*p) {
                GhostReason::Unreadable
            } else {
                GhostReason::Missing
            },
            title: text(&t.title, |r| &r.title),
            artist: text(&t.artist, |r| &r.artist_name),
            album: text(&t.album, |r| &r.album_name),
            cue_track: None,
            image_key: 0,
        });
    }
    for (g, _) in seg_gone.iter().zip(&seg_gone_taken).filter(|(_, t)| !**t) {
        ghosts.push(Ghost {
            uid: if g.seg.uid == 0 {
                id.mint()?
            } else {
                g.seg.uid
            },
            album_uid: g.image.album_uid,
            audio_key: g.key(),
            duration_ms: g.seg.duration_ms,
            mbid: String::new(),
            path: g.path.to_path_buf(),
            missing_since_s: now,
            reason: if unreadable.contains(g.path) {
                GhostReason::Unreadable
            } else {
                GhostReason::Missing
            },
            title: g.seg.title.clone(),
            artist: g.seg.artist.clone(),
            album: g.image.album.clone(),
            cue_track: Some(g.seg.cue_track),
            image_key: g.image.audio_key,
        });
    }

    // 5. Assemble in walk order with uids (minted in walk order for new
    //    tracks); an image contributes one virtual track per segment, and is
    //    not itself a track. A uid already taken in this scan (only a
    //    corrupt cache can repeat one) is replaced by a fresh one rather
    //    than baked twice.
    let mut metadata = Metadata {
        segmenter: segmenter.id.to_owned(),
        ..Metadata::default()
    };
    let mut tracks_raw: Vec<RawTrack> = Vec::with_capacity(current.len());
    // Per baked track: uid, prior album uid, segment (virtual tracks).
    let mut uids = Vec::with_capacity(current.len());
    let mut prior_album = Vec::with_capacity(current.len());
    let mut segment_of: Vec<Option<&SegmentSpec>> = Vec::with_capacity(current.len());
    // Per file: its first baked track.
    let mut first_of = Vec::with_capacity(current.len());
    let mut live: HashSet<u32> = HashSet::with_capacity(current.len());
    // Consume `raw` (owned `RawTrack` per file) so each track's record can be MOVED into the
    // metadata cache below instead of cloned - one fewer deep `RawTrack` clone (title/artist/
    // album/...) per file on every rescan. `raw` is read only by index here and not after.
    for (i, ((p, stamp), r)) in current.iter().zip(raw).enumerate() {
        first_of.push(tracks_raw.len());
        let mut fresh_uid = |u: u32, id: &mut Identity| -> std::io::Result<u32> {
            if u == 0 || !live.insert(u) {
                let m = id.mint()?;
                live.insert(m);
                Ok(m)
            } else {
                Ok(u)
            }
        };
        let mut entry = TrackIdentity {
            uid: 0,
            album_uid: 0,
            audio_key: r.audio_key,
            duration_ms: r.duration_ms,
            mbid: r.mbid.clone(),
            title: r.title.clone(),
            artist: r.artist_name.clone(),
            album: r.album_name.clone(),
            segments: Vec::new(),
        };
        match &segs[i] {
            None => {
                let (u, au) = if arriving[i] {
                    inherited[i].unwrap_or((0, 0))
                } else {
                    let t = &pid.tracks[p];
                    (t.uid, t.album_uid)
                };
                entry.uid = fresh_uid(u, &mut id)?;
                uids.push(entry.uid);
                prior_album.push(au);
                segment_of.push(None);
                tracks_raw.push(r.clone());
            }
            Some(table) => {
                for (s, c) in table.iter().enumerate() {
                    let (u, au) = seg_uids[i][s];
                    let u = fresh_uid(u, &mut id)?;
                    let v = virtual_track(&r, &c.spec);
                    entry.segments.push(SegmentIdentity {
                        uid: u,
                        start_sample: c.spec.start_sample,
                        cue_track: c.spec.cue_track,
                        duration_ms: v.duration_ms,
                        title: v.title.clone(),
                        artist: v.artist_name.clone(),
                    });
                    uids.push(u);
                    prior_album.push(au);
                    segment_of.push(Some(&c.spec));
                    tracks_raw.push(v);
                }
            }
        }
        id.tracks.insert(p.clone(), entry);
        metadata.entries.insert(
            p.clone(),
            MetaEntry {
                stamp: *stamp,
                raw: r,
                segments: segs[i].clone().unwrap_or_default(),
            },
        );
    }
    // Ghosts: one per uid, never one that is live again.
    let mut ghost_uids = HashSet::new();
    let mut ghosted = Vec::new();
    for (i, g) in ghosts.into_iter().enumerate() {
        if !live.contains(&g.uid) && ghost_uids.insert(g.uid) {
            if i >= old_ghosts {
                ghosted.push(g.uid);
            }
            id.ghosts.push(g);
        }
    }

    let (mut input, album_dirs) = build_catalog(&tracks_raw, root);
    for (k, t) in input.tracks.iter_mut().enumerate() {
        t.uid = uids[k];
        t.audio_key = tracks_raw[k].audio_key;
        t.segment = segment_of[k].map(|s| SegmentInput {
            start_sample: s.start_sample,
            end_sample: s.end_sample,
            cue_track: s.cue_track,
            cue_side: None,
            flags: s.flags,
        });
    }
    let sides = side_rows(
        root,
        &walked,
        &album_dirs,
        &tracks_raw,
        &input.tracks,
        &prior.metadata.sides,
        &mut stats,
    );
    input.side_files = sides.rows;
    metadata.sides = sides.cache;
    let cues: Vec<Option<&Path>> = segment_of
        .iter()
        .map(|s| s.and_then(|s| s.cue.as_deref()))
        .collect();
    link_cues(&mut input, &sides.paths, &cues);
    let covers = choose_covers(root, &walked, &album_dirs, &tracks_raw);
    let album_uids = assign_album_uids(&input, &prior_album, &mut id)?;
    for (a, m) in input.albums.iter_mut().enumerate() {
        m.uid = album_uids[a];
    }
    for (i, (p, _)) in current.iter().enumerate() {
        if let Some(t) = id.tracks.get_mut(p) {
            t.album_uid = album_uids[input.tracks[first_of[i]].album as usize];
        }
    }
    input.source_uid = id.source_uid;
    input.ghosts = ghost_inputs(&id.ghosts, &input, root);
    moves.sort_by(|a, b| a.new.cmp(&b.new).then(a.uid.cmp(&b.uid)));
    relinked.sort();
    // The baked journal records every file move, ghost relinks included
    // (an image once, however many virtual tracks it carries).
    logged.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    logged.dedup();
    for (o, n) in &logged {
        id.moves_log
            .push_back((locator_key(root, o), locator_key(root, n)));
    }
    while id.moves_log.len() > soul_audio_index::build::JOURNAL_CAP {
        id.moves_log.pop_front();
    }
    input.journal = id.moves_log.iter().cloned().collect();

    let side_hash = hash_side_files(&walked.side);
    Ok(ScanOutcome {
        input,
        cache: ScanCache {
            identity: id,
            metadata,
            ephemeral: prior.ephemeral,
        },
        added,
        changed,
        removed,
        skipped: skips.into_groups(),
        moves,
        ghosts: ghosted,
        relinked,
        journal_ignored,
        journal_mark,
        stats,
        covers,
        side_hash,
    })
}

/// Each album's cover candidates, chosen from the walk alone (no file is
/// opened).
fn choose_covers(
    root: &Path,
    walked: &Walked,
    dirs: &AlbumDirs,
    raw: &[RawTrack],
) -> Vec<Vec<CoverChoice>> {
    let mut files = cover::DirFiles::default();
    for (p, stamp) in &walked.side {
        if let (Some(dir), Some(name)) = (p.parent(), p.file_name().and_then(|n| n.to_str())) {
            files.push(dir, name, stamp.size);
        }
    }
    dirs.albums
        .iter()
        .map(|(dir, rep)| {
            let r = &raw[*rep];
            cover::choose_cover(dir, &r.path, r.has_art, root, &files)
        })
        .collect()
}

/// The side rows of a scan and the side-file cache to keep.
struct SideRows {
    rows: Vec<SideFileInput>,
    /// Each row's file.
    paths: Vec<PathBuf>,
    cache: HashMap<PathBuf, (FileStamp, SideMeta)>,
}

/// Attribute, classify and describe every walked side file. Header facts
/// are reused from `prior` while the file's stamp is unchanged (a file that
/// could not be opened is not cached, so it is retried). Lyrics (`.lrc`/
/// `.elrc`, and a `.txt` with a track's stem) pair with the track of the same
/// folder and stem, else with the album's only track of that stem (a
/// `Lyrics/` subfolder); two such tracks (disc folders) leave it unpaired.
/// Virtual tracks (segments of an image) pair with nothing.
fn side_rows(
    root: &Path,
    walked: &Walked,
    dirs: &AlbumDirs,
    raw: &[RawTrack],
    tracks: &[TrackInput],
    prior: &HashMap<PathBuf, (FileStamp, SideMeta)>,
    stats: &mut ScanStats,
) -> SideRows {
    let stems: HashMap<(&Path, String), u32> = raw
        .iter()
        .enumerate()
        .filter(|(i, _)| tracks[*i].segment.is_none())
        .filter_map(|(i, r)| {
            Some((
                (r.path.parent()?, file_stem(&r.path).to_lowercase()),
                i as u32,
            ))
        })
        .collect();
    // (album, stem) -> its track, `None` when several tracks share the stem.
    let mut album_stems: HashMap<(u32, String), Option<u32>> = HashMap::new();
    for (i, r) in raw.iter().enumerate() {
        if tracks[i].segment.is_some() {
            continue;
        }
        album_stems
            .entry((tracks[i].album, file_stem(&r.path).to_lowercase()))
            .and_modify(|e| *e = None)
            .or_insert(Some(i as u32));
    }
    let mut out = SideRows {
        rows: Vec::new(),
        paths: Vec::new(),
        cache: HashMap::new(),
    };
    for (p, stamp) in &walked.side {
        let Some((album, album_root)) =
            sidefiles::attribute(p, root, &dirs.roots, &dirs.disc_dirs, &walked.audio_dirs)
        else {
            continue;
        };
        let rel = normalize_rel(p.strip_prefix(&album_root).unwrap_or(p));
        let class = soul_audio_tags::side::classify(&rel);
        let stem = file_stem(p).to_lowercase();
        let paired = p
            .parent()
            .and_then(|d| stems.get(&(d, stem.clone())))
            .copied()
            .or_else(|| album_stems.get(&(album, stem)).copied().flatten());
        let kind = match class.kind {
            SideKind::Info if class.info == Some(InfoKind::Txt) && paired.is_some() => {
                SideKind::Lyrics
            }
            k => k,
        };
        let meta = match prior.get(p) {
            Some((s, m)) if s == stamp => Some(*m),
            _ if sidefiles::has_header(kind) => {
                stats.side_headers_read += 1;
                stats.files_opened += 1;
                sidefiles::read_meta(p, kind, class.info)
            }
            _ => Some(SideMeta::default()),
        };
        let meta = match meta {
            Some(m) => {
                out.cache.insert(p.clone(), (*stamp, m));
                m
            }
            None => SideMeta {
                info: class.info,
                ..SideMeta::default()
            },
        };
        out.rows.push(SideFileInput {
            album,
            name: rel,
            kind,
            role: class.role,
            disc: class.disc,
            size: stamp.size,
            mtime_s: u32::try_from(stamp.mtime_ns / 1_000_000_000).unwrap_or(u32::MAX),
            content_key: 0,
            detail: sidefiles::detail(kind, &meta, paired.filter(|_| kind == SideKind::Lyrics)),
        });
        out.paths.push(p.clone());
    }
    out
}

/// A root-relative path as a normalized locator key (`/`-separated, ASCII
/// case-folded like the baked folder locator).
fn locator_key(root: &Path, p: &Path) -> String {
    let rel = normalize_rel(p.strip_prefix(root).unwrap_or(p));
    // Per-byte ASCII folding never touches UTF-8 continuation bytes, so the
    // result stays valid UTF-8.
    String::from_utf8(
        rel.bytes()
            .map(soul_audio_index::norm_locator_byte)
            .collect(),
    )
    .unwrap_or(rel)
}

/// Forget ghosts for good (an explicit user action); returns how many were
/// dropped. Purged uids are never reissued ([`Identity`] remembers the highest
/// uid it ever issued).
pub fn purge_ghosts(cache: &mut ScanCache, uids: &[u32]) -> usize {
    let id = &mut cache.identity;
    id.max_issued = id.max_issued.max(id.max_uid());
    let before = id.ghosts.len();
    id.ghosts.retain(|g| !uids.contains(&g.uid));
    before - id.ghosts.len()
}

/// Why a [`relink`] was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum RelinkError {
    /// No ghost has this uid.
    UnknownGhost(u32),
    /// The cache holds no live whole-file track at this path (none, or an
    /// image: its virtual tracks are not relinked by path).
    UnknownPath(PathBuf),
    /// A live track elsewhere already carries the ghost's uid (relinking would
    /// duplicate it): that track's path.
    UidInUse(PathBuf),
}

/// Give the live track at `path` the identity of ghost `ghost_uid` (the user
/// says they are the same recording). The ghost is consumed. The uid the path
/// held before is not destroyed: it becomes a ghost at that path with the
/// track's snapshot (so it can be relinked elsewhere or purged), and is
/// returned. Uids stay unique: a ghost whose uid another live track already
/// carries is refused.
///
/// # Errors
/// See [`RelinkError`]; the cache is unchanged on error.
pub fn relink(
    cache: &mut ScanCache,
    ghost_uid: u32,
    path: &Path,
) -> Result<Option<u32>, RelinkError> {
    let id = &mut cache.identity;
    let gi = id
        .ghosts
        .iter()
        .position(|g| g.uid == ghost_uid)
        .ok_or(RelinkError::UnknownGhost(ghost_uid))?;
    if id.tracks.get(path).is_none_or(TrackIdentity::is_image) {
        return Err(RelinkError::UnknownPath(path.to_path_buf()));
    }
    if let Some((p, _)) = id
        .tracks
        .iter()
        .find(|(p, t)| t.uid == ghost_uid && p.as_path() != path)
    {
        return Err(RelinkError::UidInUse(p.clone()));
    }
    id.max_issued = id.max_issued.max(id.max_uid());
    let g = id.ghosts.remove(gi);
    let t = id.tracks.get_mut(path).expect("checked above");
    let old = t.clone();
    t.uid = g.uid;
    t.album_uid = g.album_uid;
    let displaced = (old.uid != 0 && old.uid != g.uid).then_some(old.uid);
    // The displaced ghost carries no match keys and no duration: its audio now
    // belongs to the relinked uid, so it must never win a reconciliation
    // against it. It stays listed (path, snapshot) for a manual relink/purge.
    if let Some(uid) = displaced {
        id.ghosts.push(Ghost {
            uid,
            album_uid: old.album_uid,
            audio_key: 0,
            duration_ms: 0,
            mbid: String::new(),
            path: path.to_path_buf(),
            missing_since_s: now_s(),
            reason: GhostReason::Missing,
            title: old.title,
            artist: old.artist,
            album: old.album,
            cue_track: None,
            image_key: 0,
        });
    }
    Ok(displaced)
}

/// Album uids by majority: every prior album uid goes to the new album holding
/// most of its tracks (ties → lower album index, then lower uid); each new
/// album takes at most one; the rest are minted in album order.
fn assign_album_uids(
    input: &CatalogInput,
    prior_album: &[u32],
    id: &mut Identity,
) -> std::io::Result<Vec<u32>> {
    let mut votes: HashMap<(u32, u32), u32> = HashMap::new();
    for (i, t) in input.tracks.iter().enumerate() {
        if prior_album[i] != 0 {
            *votes.entry((t.album, prior_album[i])).or_default() += 1;
        }
    }
    let mut v: Vec<((u32, u32), u32)> = votes.into_iter().collect();
    v.sort_by(|((a1, p1), c1), ((a2, p2), c2)| c2.cmp(c1).then(a1.cmp(a2)).then(p1.cmp(p2)));
    let mut out = vec![0u32; input.albums.len()];
    let mut used = HashSet::new();
    for ((a, p), _) in v {
        if out[a as usize] == 0 && used.insert(p) {
            out[a as usize] = p;
        }
    }
    for u in &mut out {
        if *u == 0 {
            *u = id.mint()?;
        }
    }
    Ok(out)
}

/// Ghost rows for the bake: folder id + leaf when the folder is still in the
/// table, else `NO_FOLDER` + the full root-relative path.
fn ghost_inputs(ghosts: &[Ghost], input: &CatalogInput, root: &Path) -> Vec<GhostInput> {
    let folders: HashMap<&str, u32> = input
        .folders
        .iter()
        .enumerate()
        .map(|(i, f)| (f.path.as_str(), i as u32))
        .collect();
    ghosts
        .iter()
        .map(|g| {
            let rel = normalize_rel(g.path.strip_prefix(root).unwrap_or(&g.path));
            let (dir, leaf) = rel.rsplit_once('/').unwrap_or(("", rel.as_str()));
            let (folder, name) = match folders.get(dir) {
                Some(&f) => (f, leaf.to_owned()),
                None => (NO_FOLDER, rel.clone()),
            };
            GhostInput {
                uid: g.uid,
                audio_key: g.audio_key,
                folder,
                name,
                last_seen_s: g.missing_since_s,
                reason: g.reason,
                title: g.title.clone(),
                artist: g.artist.clone(),
                album: g.album.clone(),
            }
        })
        .collect()
}

#[cfg(test)]
mod uid_tests {
    use super::*;

    fn lib(tag: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("import-uid-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
        for (i, f) in files.iter().enumerate() {
            std::fs::copy(data.join(f), dir.join(format!("{i:02}.flac"))).unwrap();
        }
        dir
    }

    fn scan(root: &Path, prior: &ScanCache) -> std::io::Result<ScanOutcome> {
        scan_incremental(root, prior, 1, &mut |_| {})
    }

    fn all_uids(o: &ScanOutcome) -> Vec<u32> {
        let mut v: Vec<u32> = o.input.tracks.iter().map(|t| t.uid).collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn relink_refuses_a_uid_another_live_track_carries() {
        let root = lib("inuse", &["tagged.flac", "arted.flac"]);
        let s0 = scan(&root, &ScanCache::default()).unwrap();
        let (p0, p1) = (root.join("00.flac"), root.join("01.flac"));
        // A crafted identity: a ghost whose uid p1 still carries.
        let mut c = s0.cache.clone();
        let u1 = c.uid_of(&p1).unwrap();
        c.identity.ghosts.push(Ghost {
            uid: u1,
            album_uid: 0,
            audio_key: 0,
            duration_ms: 0,
            mbid: String::new(),
            path: root.join("gone.flac"),
            missing_since_s: 0,
            reason: GhostReason::Missing,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            cue_track: None,
            image_key: 0,
        });
        let before = c.identity.clone();
        assert_eq!(relink(&mut c, u1, &p0), Err(RelinkError::UidInUse(p1)));
        assert_eq!(c.identity, before, "a refused relink changes nothing");
    }

    #[test]
    fn a_lost_counter_never_reissues_a_purged_or_displaced_uid() {
        let root = lib("issued", &["tagged.flac", "arted.flac"]);
        let s0 = scan(&root, &ScanCache::default()).unwrap();
        let mut c = s0.cache.clone();
        let top = c.identity.max_uid();
        // A ghost holding a uid above everything else, purged, then the
        // counter is lost entirely.
        c.identity.ghosts.push(Ghost {
            uid: top + 5000,
            album_uid: 0,
            audio_key: 0,
            duration_ms: 0,
            mbid: String::new(),
            path: root.join("gone.flac"),
            missing_since_s: 0,
            reason: GhostReason::Missing,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            cue_track: None,
            image_key: 0,
        });
        assert_eq!(purge_ghosts(&mut c, &[top + 5000]), 1);
        c.identity.next_uid = 0;
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/complex.flac"),
            root.join("09.flac"),
        )
        .unwrap();
        let s1 = scan(&root, &c).unwrap();
        assert!(s1.cache.uid_of(&root.join("09.flac")).unwrap() > top + 5000);
    }

    #[test]
    fn a_stale_counter_never_hands_out_a_used_uid() {
        let root = lib("stale", &["tagged.flac", "arted.flac"]);
        let s0 = scan(&root, &ScanCache::default()).unwrap();
        let mut c = s0.cache.clone();
        // A purged ghost once held 500; the counter (not the ghost) remembers it.
        c.identity.next_uid = 501;
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/complex.flac"),
            root.join("09.flac"),
        )
        .unwrap();
        let s1 = scan(&root, &c).unwrap();
        assert_eq!(s1.cache.uid_of(&root.join("09.flac")), Some(501));
        // A corrupt counter (reset to 0) is lifted above every uid it still sees.
        let mut c = s1.cache.clone();
        c.identity.next_uid = 0;
        std::fs::remove_file(root.join("00.flac")).unwrap();
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/fullscale.flac"),
            root.join("10.flac"),
        )
        .unwrap();
        let s2 = scan(&root, &c).unwrap();
        let top = s1.cache.identity.max_uid();
        assert!(s2.cache.uid_of(&root.join("10.flac")).unwrap() > top);
        assert!(s2.cache.identity.next_uid > s2.cache.identity.max_uid());
    }

    #[test]
    fn duplicate_uids_in_a_corrupt_cache_are_split_not_baked_twice() {
        let root = lib("dup", &["tagged.flac", "arted.flac", "complex.flac"]);
        let s0 = scan(&root, &ScanCache::default()).unwrap();
        let mut c = s0.cache.clone();
        for e in c.identity.tracks.values_mut() {
            e.uid = 2;
        }
        // A ghost claiming a live uid, and two ghosts sharing one.
        let ghost = |uid| Ghost {
            uid,
            album_uid: 0,
            audio_key: 0,
            duration_ms: 0,
            mbid: String::new(),
            path: root.join("gone.flac"),
            missing_since_s: 0,
            reason: GhostReason::Missing,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            cue_track: None,
            image_key: 0,
        };
        c.identity.ghosts = vec![ghost(2), ghost(77), ghost(77)];
        let s1 = scan(&root, &c).unwrap();
        let u = all_uids(&s1);
        assert_eq!(u.len(), 3);
        assert!(u.windows(2).all(|w| w[0] != w[1]), "{u:?}");
        assert!(u.contains(&2), "the first track in walk order keeps it");
        assert_eq!(
            s1.cache.ghosts().iter().map(|g| g.uid).collect::<Vec<_>>(),
            [77]
        );
        soul_audio_index::build::write_index(&s1.input).expect("bakes: no duplicate uid");
    }

    #[test]
    fn entries_without_uids_get_minted_ones() {
        // A cache written before uids existed (serde default 0).
        let root = lib("legacy", &["tagged.flac", "arted.flac"]);
        let s0 = scan(&root, &ScanCache::default()).unwrap();
        let mut c = s0.cache.clone();
        for e in c.identity.tracks.values_mut() {
            (e.uid, e.album_uid) = (0, 0);
        }
        c.identity.next_uid = 0;
        std::fs::remove_file(root.join("01.flac")).unwrap();
        let s1 = scan(&root, &c).unwrap();
        assert_ne!(s1.cache.uid_of(&root.join("00.flac")), None);
        assert_eq!(s1.ghosts.len(), 1);
        assert_ne!(s1.ghosts[0], 0, "a ghost always has a uid");
        assert_ne!(s1.ghosts[0], s1.input.tracks[0].uid);
    }

    #[test]
    fn identity_survives_a_metadata_schema_bump() {
        // The head keeps the identity (IDENTITY_VERSION unchanged) but drops
        // the metadata (SCAN_CACHE_VERSION bumped): every file is re-read, and
        // every uid, album uid, ghost and the counter survive.
        let root = lib("bump", &["tagged.flac", "arted.flac", "complex.flac"]);
        let s0 = scan(&root, &ScanCache::default()).unwrap();
        std::fs::remove_file(root.join("02.flac")).unwrap();
        let s1 = scan(&root, &s0.cache).unwrap();
        let (identity, _stale_metadata) = s1.cache.clone().into_parts();
        let s2 = scan(&root, &ScanCache::from_parts(identity, Metadata::default())).unwrap();
        assert_eq!(all_uids(&s2), all_uids(&s1));
        assert_eq!(
            s2.input.albums.iter().map(|a| a.uid).collect::<Vec<_>>(),
            s1.input.albums.iter().map(|a| a.uid).collect::<Vec<_>>()
        );
        assert_eq!(s2.cache.ghosts(), s1.cache.ghosts());
        assert_eq!(s2.cache.source_uid(), s1.cache.source_uid());
        assert_eq!(
            (s2.changed.len(), s2.added.len()),
            (2, 0),
            "re-read, not new"
        );
        assert!(s2.moves.is_empty() && s2.ghosts.is_empty() && s2.relinked.is_empty());
        assert_eq!(s2.cache.identity(), s1.cache.identity());
    }

    #[test]
    fn a_changed_key_derivation_plus_a_metadata_bump_keeps_every_uid() {
        // Every recorded audio key differs from what this build computes (a
        // new key derivation) and the metadata is gone: each live path falls
        // back to its own identity by duration, nothing is re-minted.
        let root = lib("rekey", &["tagged.flac", "arted.flac", "complex.flac"]);
        let s0 = scan(&root, &ScanCache::default()).unwrap();
        let (mut identity, _) = s0.cache.clone().into_parts();
        for t in identity.tracks.values_mut() {
            t.audio_key ^= 0x5555;
        }
        let next = identity.next_uid;
        let s1 = scan(&root, &ScanCache::from_parts(identity, Metadata::default())).unwrap();
        for f in ["00.flac", "01.flac", "02.flac"] {
            assert_eq!(
                s1.cache.uid_of(&root.join(f)),
                s0.cache.uid_of(&root.join(f)),
                "{f}"
            );
        }
        assert!(s1.ghosts.is_empty() && s1.moves.is_empty());
        assert_eq!(s1.cache.identity.next_uid, next, "nothing minted");
        // The keys are rewritten to the new derivation.
        assert_eq!(s1.cache.identity(), s0.cache.identity());
    }

    #[test]
    fn a_ghost_made_right_after_a_metadata_discard_keeps_its_snapshot() {
        let root = lib("snapshot", &["tagged.flac", "complex.flac"]);
        let s0 = scan(&root, &ScanCache::default()).unwrap();
        let (identity, _) = s0.cache.clone().into_parts();
        std::fs::remove_file(root.join("01.flac")).unwrap();
        let s1 = scan(&root, &ScanCache::from_parts(identity, Metadata::default())).unwrap();
        let g = &s1.cache.ghosts()[0];
        let r = &s0.cache.metadata.entries[&root.join("01.flac")].raw;
        assert_eq!(
            (&g.title, &g.artist, &g.album),
            (&r.title, &r.artist_name, &r.album_name)
        );
        assert!(!g.title.is_empty());
    }

    #[test]
    fn an_exhausted_counter_fails_the_scan_instead_of_reusing() {
        let root = lib("exhausted", &["tagged.flac"]);
        let mut c = ScanCache::default();
        c.identity.next_uid = u32::MAX;
        let err = scan(&root, &c).err().expect("no uid left");
        assert!(err.to_string().contains("uid space exhausted"), "{err}");
    }
}

#[cfg(all(test, feature = "serde"))]
mod serde_tests {
    use super::{
        CoverChoice, FileStamp, Ghost, Identity, MatchRule, Metadata, RawTrack, ScanCache,
        SideMeta, TrackIdentity, extract_raw,
    };

    /// The persistable cache types derive serde under the `serde` feature (the
    /// desktop head serializes the cache to keep startup warm). A compile-time
    /// assertion — if the derives are wrong this fails to build; the behavioural
    /// round-trip is exercised by the `-ng` head that picks the wire format.
    #[test]
    fn cache_types_are_serializable() {
        fn assert_serde<T: serde::Serialize + serde::de::DeserializeOwned>() {}
        assert_serde::<FileStamp>();
        assert_serde::<RawTrack>();
        assert_serde::<Identity>();
        assert_serde::<TrackIdentity>();
        assert_serde::<Metadata>();
        assert_serde::<Ghost>();
        assert_serde::<MatchRule>();
        assert_serde::<SideMeta>();
        assert_serde::<CoverChoice>();
    }

    /// `embedded_cue`/`cuesheet` are additive `RawTrack` fields (threaded
    /// through from `Tags` to kill the embedded-cue segmenter's duplicate tag
    /// read). A `RawTrack` serialized before they existed has neither key at
    /// all in its JSON object; `#[serde(default)]` must still load it as
    /// `None` rather than fail the whole scan cache.
    #[test]
    fn a_raw_track_json_missing_the_cue_fields_still_deserializes() {
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
        let raw = extract_raw(&data.join("tagged.flac"), &data);
        let mut obj = serde_json::to_value(&raw).unwrap();
        let map = obj.as_object_mut().unwrap();
        assert!(
            map.remove("embedded_cue").is_some(),
            "fixture must actually serialize the field for this to prove anything"
        );
        assert!(map.remove("cuesheet").is_some());
        let back: RawTrack = serde_json::from_value(obj).unwrap();
        assert_eq!(
            back, raw,
            "a pre-existing cache entry with neither key must still deserialize, as None"
        );
    }

    /// Side-file header facts persist with the metadata (a warm scan from
    /// the round-tripped metadata reads no side header), and metadata written
    /// before side files existed still loads.
    #[test]
    fn side_meta_round_trips_with_the_metadata() {
        let dir = std::env::temp_dir().join(format!("import-serde-side-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("A")).unwrap();
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
        std::fs::copy(data.join("tagged.flac"), dir.join("A/a.flac")).unwrap();
        std::fs::write(dir.join("A/rip.log"), b"Exact Audio Copy V1.0").unwrap();
        std::fs::create_dir_all(dir.join("A/Scans")).unwrap();
        std::fs::write(dir.join("A/Scans/Front.jpg"), b"jpeg").unwrap();
        let s0 = super::scan_incremental(&dir, &ScanCache::default(), 1, &mut |_| {}).unwrap();
        assert_eq!(s0.stats.side_headers_read, 2);
        let (id, meta) = s0.cache.into_parts();
        let json = serde_json::to_string(&meta).unwrap();
        let back: Metadata = serde_json::from_str(&json).unwrap();
        assert_eq!(back, meta);
        let s1 = super::scan_incremental(&dir, &ScanCache::from_parts(id, back), 1, &mut |_| {})
            .unwrap();
        assert_eq!(s1.stats.side_headers_read, 0);
        assert_eq!(s1.input.side_files.len(), 2);
        assert_eq!(s1.covers, s0.covers);
        let old: Metadata = serde_json::from_str(r#"{"entries":{}}"#).unwrap();
        assert!(old.is_empty());
    }

    /// The identity is persisted on its own: it round-trips through a real
    /// wire format and, paired with empty metadata, re-mints nothing.
    #[test]
    fn identity_round_trips_alone() {
        let dir = std::env::temp_dir().join(format!("import-serde-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
        std::fs::copy(data.join("tagged.flac"), dir.join("a.flac")).unwrap();
        std::fs::copy(data.join("complex.flac"), dir.join("b.flac")).unwrap();
        let s0 = super::scan_incremental(&dir, &ScanCache::default(), 1, &mut |_| {}).unwrap();
        std::fs::remove_file(dir.join("b.flac")).unwrap();
        let s1 = super::scan_incremental(&dir, &s0.cache, 1, &mut |_| {}).unwrap();
        let json = serde_json::to_string(s1.cache.identity()).unwrap();
        let back: Identity = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, s1.cache.identity());
        let cache = ScanCache::from_parts(back, Metadata::default());
        let s2 = super::scan_incremental(&dir, &cache, 1, &mut |_| {}).unwrap();
        assert_eq!(
            s2.cache.uid_of(&dir.join("a.flac")),
            s1.cache.uid_of(&dir.join("a.flac"))
        );
        assert_eq!(s2.cache.ghosts(), s1.cache.ghosts());
    }

    /// An image's segment table (metadata) and segment uids (identity)
    /// persist; a warm scan from the round-tripped halves runs no segmenter
    /// and keeps every virtual uid. An identity written before cue images
    /// (no `segments`, no `cue_track`) loads unchanged: no version bump.
    #[test]
    fn image_identity_round_trips_and_older_identities_still_load() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = std::env::temp_dir().join(format!("import-serde-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
        std::fs::copy(data.join("tagged.flac"), dir.join("img.flac")).unwrap();
        std::fs::copy(data.join("complex.flac"), dir.join("b.flac")).unwrap();
        let calls = AtomicUsize::new(0);
        let seg = |p: &std::path::Path, _: &RawTrack| {
            if p.file_name()? != "img.flac" {
                return None;
            }
            calls.fetch_add(1, Ordering::SeqCst);
            let s = |start, end, n: u8| super::SegmentSpec {
                start_sample: start,
                end_sample: end,
                cue_track: n,
                title: format!("Part {n}"),
                performer: None,
                album: None,
                album_artist: None,
                flags: 0,
                cue: None,
            };
            Some(vec![s(0, 100, 1), s(100, 0, 2)])
        };
        let scan = |c: &ScanCache| {
            let s = super::Segmenter {
                id: "serde-test",
                cut: &seg,
            };
            super::scan_incremental_with(&dir, c, 1, &mut |_| {}, s)
        };
        let s0 = scan(&ScanCache::default()).unwrap();
        assert_eq!(
            (s0.input.tracks.len(), calls.load(Ordering::SeqCst)),
            (3, 1)
        );
        let (id, meta) = s0.cache.clone().into_parts();
        let id_back: Identity = serde_json::from_str(&serde_json::to_string(&id).unwrap()).unwrap();
        let meta_back: Metadata =
            serde_json::from_str(&serde_json::to_string(&meta).unwrap()).unwrap();
        assert_eq!((&id_back, &meta_back), (&id, &meta));
        assert_eq!(
            id_back.track(&dir.join("img.flac")).unwrap().segments.len(),
            2
        );
        let s1 = scan(&ScanCache::from_parts(id_back, meta_back)).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "no segmenter run");
        let uids =
            |o: &super::ScanOutcome| o.input.tracks.iter().map(|t| t.uid).collect::<Vec<_>>();
        assert_eq!(uids(&s1), uids(&s0));

        // An identity written before cue images: strip the new fields.
        std::fs::remove_file(dir.join("b.flac")).unwrap();
        let plain = super::scan_incremental(&dir, &ScanCache::default(), 1, &mut |_| {}).unwrap();
        std::fs::copy(data.join("complex.flac"), dir.join("c.flac")).unwrap();
        std::fs::remove_file(dir.join("img.flac")).unwrap();
        let plain = super::scan_incremental(&dir, &plain.cache, 1, &mut |_| {}).unwrap();
        assert_eq!(plain.cache.ghosts().len(), 1);
        let mut v = serde_json::to_value(plain.cache.identity()).unwrap();
        for t in v["tracks"].as_object_mut().unwrap().values_mut() {
            assert!(t.as_object_mut().unwrap().remove("segments").is_some());
        }
        for g in v["ghosts"].as_array_mut().unwrap() {
            let g = g.as_object_mut().unwrap();
            assert!(g.remove("cue_track").is_some() && g.remove("image_key").is_some());
        }
        let old: Identity = serde_json::from_value(v).unwrap();
        assert_eq!(&old, plain.cache.identity());
    }
}

/// Subdirectory the baked index lives in, at the card/library root.
pub const INDEX_DIR: &str = ".soulidx";
/// The index file inside [`INDEX_DIR`].
pub const INDEX_FILE: &str = "index.sidx";
/// The cover-art blob inside [`INDEX_DIR`].
pub const ART_FILE: &str = "art.blob";

/// Scan `root` and **write** the `.soulidx` to disk: bakes the index + cover
/// art and places them at `out_dir/.soulidx/{index.sidx,art.blob}`, creating
/// the `.soulidx/` directory. This is the "desktop bakes onto the card" step
/// (v1 model = index-the-card): for a DAP export, `out_dir == root == the SD
/// card`. The audio tree is untouched.
///
/// `extended.blob` is deferred (seam reserved).
pub fn export(root: &Path, out_dir: &Path) -> std::io::Result<()> {
    let input = scan(root)?;
    let (art_blob, album_art_id) = soul_audio_index::build::bake_art(
        &input,
        soul_audio_index::build::ART_W,
        soul_audio_index::build::ART_H,
    );
    let dir = out_dir.join(INDEX_DIR);
    std::fs::create_dir_all(&dir)?;
    // Streamed + atomic: a failed bake leaves the previous index in place.
    soul_audio_index::build::write_index_to(&input, &album_art_id, &dir.join(INDEX_FILE))?;
    std::fs::write(dir.join(ART_FILE), &art_blob)
}

#[cfg(test)]
mod album_root_tests {
    use super::album_root;
    use std::path::Path;

    fn root_of(track: &str, root: &str) -> (String, Option<u16>) {
        let (r, df) = album_root(Path::new(track), Path::new(root));
        (r.to_string_lossy().into_owned(), df.map(|d| d.number))
    }

    #[test]
    fn disc_folders_below_the_root_fold_into_their_parent() {
        let (r, df) = album_root(Path::new("lib/Box/CD2/01.flac"), Path::new("lib"));
        assert_eq!((r, df.map(|d| d.number)), (Path::new("lib/Box"), Some(2)));
        let (r, df) = album_root(Path::new("lib/CD1/01.flac"), Path::new("lib"));
        assert_eq!((r, df.map(|d| d.number)), (Path::new("lib"), Some(1)));
    }

    #[test]
    fn never_climbs_out_of_the_root_or_an_ancestor_of_it() {
        let (r, df) = album_root(Path::new("lib/CD1/01.flac"), Path::new("lib/CD1"));
        assert_eq!((r, df.is_none()), (Path::new("lib/CD1"), true));
        let (r, df) = album_root(Path::new("CD1/01.flac"), Path::new("CD1/sub"));
        assert_eq!((r, df.is_none()), (Path::new("CD1"), true));
    }

    #[cfg(windows)]
    #[test]
    fn a_verbatim_or_differently_cased_root_still_folds_disc_folders() {
        for root in [r"\\?\D:\lib", r"d:\LIB"] {
            assert_eq!(
                root_of(r"D:\lib\Box\CD2\01.flac", root),
                (r"D:\lib\Box".to_owned(), Some(2)),
                "{root}"
            );
            assert_eq!(
                root_of(r"D:\lib\01.flac", root),
                (r"D:\lib".to_owned(), None)
            );
        }
        assert_eq!(
            root_of(r"D:\lib\CD1\01.flac", r"\\?\D:\LIB\cd1"),
            (r"D:\lib\CD1".to_owned(), None),
            "never climbs out of a (verbatim, re-cased) root"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn root_of_is_used_off_windows_too() {
        assert_eq!(
            root_of("lib/Box/CD2/01.flac", "lib"),
            ("lib/Box".to_owned(), Some(2))
        );
    }
}

#[cfg(test)]
mod date_tests {
    use super::{extract_raw, parse_date};

    #[test]
    fn parse_date_takes_leading_iso_components_with_guards() {
        use soul_audio_catalog::PackedDate;
        assert_eq!(parse_date(Some("2012-05-29")), PackedDate::new(2012, 5, 29));
        assert_eq!(parse_date(Some("1973")), PackedDate::from_year(1973));
        assert_eq!(parse_date(Some("1973-08")), PackedDate::new(1973, 8, 0));
        assert_eq!(parse_date(Some("not a date")), PackedDate::UNKNOWN);
        assert_eq!(parse_date(None), PackedDate::UNKNOWN);
        assert_eq!(parse_date(Some("0000")), PackedDate::UNKNOWN); // year < 1000
        assert_eq!(parse_date(Some("9999")), PackedDate::UNKNOWN); // year > 2200
        assert_eq!(parse_date(Some("2001-13-40")), PackedDate::from_year(2001)); // bad m/d drop
    }

    /// Minimal FLAC bytes: STREAMINFO + a VORBIS_COMMENT (last block) carrying
    /// the given `KEY=VALUE` comments — enough for `extract_raw`'s tag read, no
    /// audio. Mirrors `tests/pipeline.rs`'s `flac_with_comments` helper (kept
    /// local here since `extract_raw` is private to this crate's root module).
    fn flac_with_comments(comments: &[&str]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"fLaC");
        // STREAMINFO (type 0), 34-byte body, not last.
        v.push(0x00);
        v.extend_from_slice(&[0, 0, 34]);
        let mut si = [0u8; 34];
        let (sr, ch, bps, total): (u32, u32, u32, u64) = (44_100, 2, 16, 88_200);
        si[10] = (sr >> 12) as u8;
        si[11] = (sr >> 4) as u8;
        si[12] =
            (((sr & 0xF) as u8) << 4) | ((((ch - 1) & 0x7) as u8) << 1) | (((bps - 1) >> 4) as u8);
        si[13] = ((((bps - 1) & 0xF) as u8) << 4) | (((total >> 32) & 0xF) as u8);
        si[14] = (total >> 24) as u8;
        si[15] = (total >> 16) as u8;
        si[16] = (total >> 8) as u8;
        si[17] = total as u8;
        v.extend_from_slice(&si);
        // VORBIS_COMMENT (type 4), LAST block (0x80 | 4 = 0x84).
        let mut vc = Vec::new();
        vc.extend_from_slice(&6u32.to_le_bytes());
        vc.extend_from_slice(b"vendor");
        vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for c in comments {
            vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
            vc.extend_from_slice(c.as_bytes());
        }
        v.push(0x84);
        v.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(&vc);
        v
    }

    #[test]
    fn extract_raw_captures_distinct_original_and_release_dates() {
        use soul_audio_catalog::PackedDate;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("soul_import_dates_{}_{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("01.flac");
        std::fs::write(
            &path,
            flac_with_comments(&["DATE=2015", "ORIGINALDATE=1973-08-07"]),
        )
        .unwrap();

        let raw = extract_raw(&path, &dir);
        assert_eq!(raw.release_date, PackedDate::from_year(2015));
        assert_eq!(raw.original_date, PackedDate::new(1973, 8, 7));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_key_survives_a_retag_and_prefers_the_flac_md5() {
        use crate::keys::KIND_FLAC_MD5;
        let dir = std::env::temp_dir().join(format!("soul_import_keys_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, comments: &[&str], frames: &[u8]| {
            let mut b = flac_with_comments(comments);
            b.extend_from_slice(frames);
            let p = dir.join(name);
            std::fs::write(&p, b).unwrap();
            p
        };
        let a = extract_raw(&write("a.flac", &["TITLE=One"], &[0xAB; 4096]), &dir);
        let b = extract_raw(
            &write(
                "b.flac",
                &["TITLE=One, retagged", "ARTIST=Someone"],
                &[0xAB; 4096],
            ),
            &dir,
        );
        let c = extract_raw(&write("c.flac", &["TITLE=One"], &[0xCD; 4096]), &dir);
        assert_ne!(a.audio_key, 0);
        assert_eq!(a.audio_key & KIND_FLAC_MD5, 0, "zero MD5 → payload hash");
        assert_eq!(a.audio_key, b.audio_key, "a retag keeps the key");
        assert_ne!(a.audio_key, c.audio_key, "different audio, different key");
        assert_eq!(a.bits_per_sample, 16);

        let mut md5 = flac_with_comments(&["TITLE=One"]);
        md5[26..42].copy_from_slice(&[9u8; 16]); // STREAMINFO MD5 at body offset 18
        md5.extend_from_slice(&[0xAB; 4096]);
        let p = dir.join("m.flac");
        std::fs::write(&p, md5).unwrap();
        let m = extract_raw(&p, &dir);
        assert_eq!(m.audio_key, KIND_FLAC_MD5 | 0x0909_0909_0909_0909);
        assert_ne!(crate::content_key(&p).unwrap(), 0);

        // No audio bytes at all: no key (an empty payload must not collide).
        let e = extract_raw(&write("e.flac", &["TITLE=One"], &[]), &dir);
        assert_eq!(e.audio_key, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tagless_mp3_still_gets_an_audio_key() {
        // No ID3v2: the tag reader sniffs `Unknown` and fails; the key must not.
        let dir = std::env::temp_dir().join(format!("soul_import_mp3key_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut frames = Vec::new();
        for i in 0..64u8 {
            frames.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00, i, i ^ 0x5A]);
        }
        let bare = dir.join("bare.mp3");
        std::fs::write(&bare, &frames).unwrap();
        let mut tagged = frames.clone();
        tagged.extend_from_slice(b"TAG");
        tagged.extend_from_slice(&[b'x'; 125]);
        let v1 = dir.join("v1.mp3");
        std::fs::write(&v1, &tagged).unwrap();
        let a = extract_raw(&bare, &dir);
        let b = extract_raw(&v1, &dir);
        assert_ne!(a.audio_key, 0);
        assert_eq!(a.audio_key, b.audio_key);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod pool_tests {
    use super::run_adaptive_pool;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    /// A work closure that records peak concurrency: bump an active counter, note
    /// the peak, dwell briefly, release. Returns the item index (so result order is
    /// checkable too).
    fn concurrency_probe<'a>(
        active: &'a AtomicUsize,
        peak: &'a AtomicUsize,
        dwell: Duration,
    ) -> impl Fn(usize) -> usize + Sync + 'a {
        move |i| {
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(dwell);
            active.fetch_sub(1, Ordering::SeqCst);
            i
        }
    }

    #[test]
    fn never_exceeds_the_live_target_and_keeps_order() {
        let target = AtomicUsize::new(2);
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let n = 200;
        let out = run_adaptive_pool(
            n,
            16, // ceiling well above the target
            &target,
            &AtomicBool::new(false),
            concurrency_probe(&active, &peak, Duration::from_millis(1)),
            &mut |_, _| {},
        );
        assert_eq!(
            out,
            (0..n).collect::<Vec<_>>(),
            "results come back in order"
        );
        assert!(
            peak.load(Ordering::SeqCst) <= 2,
            "never more than target=2 ran concurrently (peak {})",
            peak.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn widens_when_the_target_is_raised_mid_run() {
        let target = AtomicUsize::new(1);
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let n = 600;
        std::thread::scope(|s| {
            // Raise the limit partway through — the running pool must pick it up.
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(40));
                target.store(8, Ordering::SeqCst);
            });
            let out = run_adaptive_pool(
                n,
                16,
                &target,
                &AtomicBool::new(false),
                concurrency_probe(&active, &peak, Duration::from_millis(2)),
                &mut |_, _| {},
            );
            assert_eq!(out, (0..n).collect::<Vec<_>>());
        });
        let peak = peak.load(Ordering::SeqCst);
        assert!(
            peak > 1,
            "concurrency rose above the initial target of 1 after it was raised (peak {peak})"
        );
        assert!(
            peak <= 8,
            "but never above the raised target of 8 (peak {peak})"
        );
    }

    #[test]
    fn narrows_when_the_target_is_lowered_mid_run() {
        let target = AtomicUsize::new(8);
        let active = AtomicUsize::new(0);
        // Record the peak only AFTER the target has been lowered, to prove the pool
        // backs off (not just that it started wide).
        let settled = AtomicUsize::new(0); // 0 until lowered, then 1
        let peak_after = AtomicUsize::new(0);
        let n = 800;
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(40));
                target.store(2, Ordering::SeqCst);
                // Give in-flight items time to drain to the new target before we
                // start sampling the post-lowering peak.
                std::thread::sleep(Duration::from_millis(40));
                settled.store(1, Ordering::SeqCst);
            });
            let probe = |i: usize| {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                if settled.load(Ordering::SeqCst) == 1 {
                    peak_after.fetch_max(now, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(2));
                active.fetch_sub(1, Ordering::SeqCst);
                i
            };
            let out = run_adaptive_pool(
                n,
                16,
                &target,
                &AtomicBool::new(false),
                probe,
                &mut |_, _| {},
            );
            assert_eq!(out, (0..n).collect::<Vec<_>>());
        });
        let peak_after = peak_after.load(Ordering::SeqCst);
        assert!(
            peak_after <= 2,
            "after the target was lowered to 2, concurrency backed off (peak-after {peak_after})"
        );
    }

    #[test]
    fn empty_input_is_a_no_op() {
        let target = AtomicUsize::new(4);
        let out = run_adaptive_pool(
            0,
            8,
            &target,
            &AtomicBool::new(false),
            |i| i,
            &mut |_, _| {},
        );
        assert!(out.is_empty());
    }
}

#[cfg(test)]
mod supported_tests {
    use super::*;

    #[test]
    fn every_listed_extension_is_shared_audio() {
        for ext in SUPPORTED.iter().chain(KNOWN_AUDIO_WE_DO_NOT_DECODE) {
            assert!(
                soul_audio_tags::side::is_audio_ext(ext),
                "{ext} missing from AUDIO_EXTS"
            );
        }
        assert_eq!(
            SUPPORTED.len() + KNOWN_AUDIO_WE_DO_NOT_DECODE.len(),
            soul_audio_tags::side::AUDIO_EXTS.len()
        );
    }

    /// A skipped file must be reported with a reason a user can act on, grouped
    /// by extension so a library of thousands yields a sentence, not a list.
    #[test]
    fn skips_are_grouped_by_extension_with_a_reason() {
        let mut skips = Skips::default();
        skips.record(Path::new("a/one.aac"));
        skips.record(Path::new("b/two.AAC"));
        skips.record(Path::new("c/three.wma"));
        // Not audio at all: nothing a music player should mention.
        skips.record(Path::new("cover.jpg"));
        skips.record(Path::new("notes.txt"));

        let mut groups = skips.into_groups();
        groups.sort_by(|a, b| a.extension.cmp(&b.extension));
        assert_eq!(
            groups.len(),
            2,
            "only audio formats are reported: {groups:?}"
        );

        assert_eq!(groups[0].extension, "aac");
        assert_eq!(groups[0].count, 2, "case-insensitive grouping");
        assert_eq!(
            groups[0].reason,
            SkipReason::DecoderDisabled,
            "AAC is skipped because its decoder is gated off, not because the \
             format is unknown — the user can act on that distinction"
        );

        assert_eq!(groups[1].extension, "wma");
        assert_eq!(groups[1].count, 1);
        assert_eq!(groups[1].reason, SkipReason::UnsupportedFormat);
    }

    /// A REAL scan of a directory reports what it passed over, so the app can
    /// show "N files skipped" with a reason instead of silently importing
    /// nothing. The unit tests above pin the grouping; this pins that the
    /// grouping actually reaches the scan's result.
    #[test]
    fn a_real_scan_reports_the_files_it_skipped() {
        let dir = std::env::temp_dir().join(format!("import_skips_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scan dir");
        // Two formats this build cannot play, plus a non-audio file that must
        // never be mentioned.
        std::fs::write(dir.join("a.aac"), b"not really aac").expect("write");
        std::fs::write(dir.join("b.wma"), b"not really wma").expect("write");
        std::fs::write(dir.join("cover.jpg"), b"not audio").expect("write");

        let outcome = scan_incremental(&dir, &ScanCache::default(), 1, &mut |_| {})
            .expect("scan the directory");

        let exts: Vec<&str> = outcome
            .skipped
            .iter()
            .map(|g| g.extension.as_str())
            .collect();
        assert!(
            !exts.contains(&"jpg"),
            "artwork is not audio and must never be reported: {exts:?}"
        );
        assert!(
            exts.contains(&"wma"),
            "a recognised audio format we cannot decode must be reported: {exts:?}"
        );
        assert_eq!(
            exts.contains(&"aac"),
            !soul_audio_core::AAC_ENABLED,
            "an .aac file is reported exactly when AAC is gated off: {exts:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When AAC IS compiled in, `.aac` is imported and so never skipped. Guards
    /// against a report that keeps accusing a working build of skipping files.
    #[test]
    fn aac_is_only_reported_as_skipped_when_its_decoder_is_off() {
        let mut skips = Skips::default();
        skips.record(Path::new("one.aac"));
        let reported = !skips.into_groups().is_empty();
        assert_eq!(
            reported,
            !soul_audio_core::AAC_ENABLED,
            "an .aac file is reported as skipped exactly when AAC is gated off"
        );
    }

    /// A scan must only list files this BUILD can actually decode.
    ///
    /// AAC is gated behind an opt-in feature (patent), and the extension set is
    /// otherwise keyed purely on the file name — so without this an `.aac` file
    /// is imported into a library, shown to the user, and then fails the moment
    /// they press play. Asserted against `AAC_ENABLED` rather than a fixed
    /// expectation so the test states the invariant in both configurations.
    #[test]
    fn aac_is_listed_only_when_its_decoder_is_compiled_in() {
        assert_eq!(
            is_supported(Path::new("track.aac")),
            soul_audio_core::AAC_ENABLED,
            "an .aac file must be listed exactly when the AAC decoder is built in"
        );
        assert_eq!(
            is_supported(Path::new("TRACK.AAC")),
            soul_audio_core::AAC_ENABLED,
            "the extension check is case-insensitive, so the gate must be too"
        );
    }

    /// `.m4a` stays supported either way: the container carries ALAC as well as
    /// AAC, and ALAC is always available. (An AAC-in-MP4 file therefore remains
    /// listed-but-unplayable — the extension cannot tell them apart.)
    #[test]
    fn m4a_stays_supported_because_it_may_carry_alac() {
        assert!(is_supported(Path::new("track.m4a")));
    }

    /// The rest of the set is unconditional; a gate that swallowed more than AAC
    /// would silently shrink a user's library.
    #[test]
    fn every_other_extension_is_unconditionally_supported() {
        for ext in [
            "wav", "flac", "mp3", "mp2", "mp1", "ogg", "oga", "opus", "aiff", "aif", "dsf", "dff",
            "mka", "webm", "wv", "caf",
        ] {
            assert!(
                is_supported(&Path::new("track").with_extension(ext)),
                "{ext} must stay supported"
            );
        }
    }
}

#[cfg(test)]
mod cover_parity_tests {
    //! Differential: the cover chosen from the walk and loaded lazily equals
    //! the pre-v9 scan-time discovery (`cover::legacy`) for every album.
    use super::*;

    /// One album: its dir, the legacy cover bytes and the new ones.
    type Row = (PathBuf, Option<Vec<u8>>, Option<Vec<u8>>);

    /// Every album of `root`.
    fn parity(root: &Path) -> Vec<Row> {
        let out = scan_incremental(root, &ScanCache::ephemeral(), 4, &mut |_| {}).unwrap();
        let new = load_covers(&out.covers);
        // The albums' dirs and representative tracks, as the scan saw them.
        let mut cx = WalkCtx::default();
        walk::walk(root, &mut cx, 0, &NEVER_CANCEL, &mut |_| {}).unwrap();
        let raw: Vec<RawTrack> = cx
            .out
            .audio
            .iter()
            .map(|(p, _)| out.cache.metadata.entries[p].raw.clone())
            .collect();
        let (input, dirs) = build_catalog(&raw, root);
        assert_eq!(input.albums.len(), new.len());
        assert_eq!(
            scan(root).unwrap().covers,
            new,
            "scan() loads the same bytes"
        );
        dirs.albums
            .iter()
            .zip(new)
            .map(|((dir, rep), n)| {
                let old = cover::legacy::find_album_cover(dir, &raw[*rep].path, root);
                (dir.clone(), old, n)
            })
            .collect()
    }

    fn testdata(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata")
            .join(name)
    }

    fn put(root: &Path, rel: &str, bytes: &[u8]) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    fn track(root: &Path, rel: &str, fixture: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::copy(testdata(fixture), p).unwrap();
    }

    /// `n` bytes, distinct per `tag`, so equal bytes mean the same file.
    fn img(tag: &str, n: usize) -> Vec<u8> {
        let mut v = tag.as_bytes().to_vec();
        v.resize(n.max(tag.len()), b'.');
        v
    }

    fn fresh(tag: &str) -> PathBuf {
        let r = std::env::temp_dir().join(format!("sai_parity_{}_{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&r);
        std::fs::create_dir_all(&r).unwrap();
        r
    }

    fn assert_parity(root: &Path, expect_some: usize) {
        let rows = parity(root);
        for (dir, old, new) in &rows {
            assert_eq!(old, new, "cover of {dir:?}");
        }
        assert_eq!(
            rows.iter().filter(|r| r.1.is_some()).count(),
            expect_some,
            "albums with a cover"
        );
    }

    #[test]
    fn every_cover_rule_picks_the_legacy_bytes() {
        let r = fresh("rules");
        put(&r, "folder.jpg", &img("root-folder", 40)); // the parent of every top-level album
        // Embedded art wins over a sidecar; only the representative track counts.
        track(&r, "Emb/01.flac", "arted.flac");
        put(&r, "Emb/cover.jpg", &img("emb-sidecar", 10));
        track(&r, "Mixed/01.flac", "tagged.flac");
        track(&r, "Mixed/02.flac", "arted.flac");
        put(&r, "Mixed/cover.jpg", &img("mixed-sidecar", 10));
        // Every stem and extension, largest wins; junk and other names ignored.
        track(&r, "Names/01.flac", "tagged.flac");
        for (i, n) in [
            "cover.jpg",
            "Folder.JPEG",
            "front.png",
            "album.webp",
            "artwork.gif",
            "COVER.bmp",
        ]
        .iter()
        .enumerate()
        {
            put(&r, &format!("Names/{n}"), &img(n, 10 + i * 3));
        }
        put(&r, "Names/back.jpg", &img("back", 999));
        put(&r, "Names/._cover.jpg", &img("apple", 9999));
        put(&r, "Names/cover.tiff", &img("tiff", 9999));
        for (i, stem) in ["cover", "folder", "front", "album", "artwork"]
            .iter()
            .enumerate()
        {
            track(&r, &format!("Stem {i}/01.flac"), "tagged.flac");
            put(&r, &format!("Stem {i}/{stem}.jpg"), &img(stem, 5));
        }
        // Equal sizes: the first listed wins.
        track(&r, "Tie/01.flac", "tagged.flac");
        put(&r, "Tie/cover.jpg", &img("tie-a", 7));
        put(&r, "Tie/folder.jpg", &img("tie-b", 7));
        track(&r, "Tie Upper/01.flac", "tagged.flac");
        put(&r, "Tie Upper/Scans/Front_1.jpg", &img("tie-u1", 7));
        put(&r, "Tie Upper/Scans/FrontA.jpg", &img("tie-ua", 7));
        track(&r, "Tie Case/01.flac", "tagged.flac");
        put(&r, "Tie Case/Folder.jpg", &img("tie-c", 7));
        put(&r, "Tie Case/cover.jpg", &img("tie-d", 7));
        // Scans/Front*: largest front, case-insensitive folder, fronts only,
        // a curated cover beats any scan.
        track(&r, "Scans A/01.flac", "tagged.flac");
        put(&r, "Scans A/Scans/Front-01.jpg", &img("f1", 100));
        put(&r, "Scans A/Scans/Front-02.jpg", &img("f2", 800));
        put(&r, "Scans A/Scans/Back.jpg", &img("bk", 9999));
        track(&r, "Scans B/01.flac", "tagged.flac");
        put(&r, "Scans B/scans/front.jpeg", &img("lower", 13));
        track(&r, "Scans C/01.flac", "tagged.flac");
        put(&r, "Scans C/Scans/Booklet-01.jpg", &img("booklet", 50));
        track(&r, "Scans D/01.flac", "tagged.flac");
        put(&r, "Scans D/cover.jpg", &img("curated", 8));
        put(&r, "Scans D/Scans/Front.jpg", &img("scan", 9999));
        // Disc folders: the disc folder beats the parent, the album root beats both.
        track(&r, "Box/CD1/01.flac", "tagged.flac");
        track(&r, "Box/CD2/01.flac", "tagged.flac");
        put(&r, "Box/CD1/folder.jpg", &img("cd1", 4));
        put(&r, "Box/CD2/folder.jpg", &img("cd2", 400));
        track(&r, "Box2/CD1/01.flac", "tagged.flac");
        put(&r, "Box2/CD1/folder.jpg", &img("box2-cd1", 4));
        put(&r, "Box2/cover.png", &img("box2-root", 2));
        track(&r, "Box3/Disc 1/01.flac", "tagged.flac");
        put(&r, "Box3/Disc 1/Scans/Front.jpg", &img("box3-scan", 5));
        // Parent folder: the artist folder's cover; none above an empty parent.
        track(&r, "Artist/Album/01.flac", "tagged.flac");
        put(&r, "Artist/cover.jpg", &img("artist", 30));
        track(&r, "Deep/Nothing/01.flac", "tagged.flac");
        put(&r, "Deep/Nothing/Thumbs.db", b"junk");
        // 21 albums (`Mixed` holds two: its tracks carry different album
        // tags): all but `Deep/Nothing` resolve one (`Scans C` via the root).
        assert_parity(&r, 20);
    }

    /// `arted.flac` with its PICTURE block's `data_len` pointing past EOF:
    /// the tags still list the picture, its bytes cannot be read.
    fn unreadable_picture_flac() -> Vec<u8> {
        let mut b = std::fs::read(testdata("arted.flac")).unwrap();
        let be =
            |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        let mut at = 4;
        loop {
            let (kind, len) = (b[at] & 0x7F, be(&b, at) & 0x00FF_FFFF);
            if kind == 6 {
                let mut q = at + 4 + 4; // picture type
                q += 4 + be(&b, q); // MIME
                q += 4 + be(&b, q); // description
                q += 16; // width, height, depth, colors
                let far = u32::try_from(b.len() * 4).unwrap();
                b[q..q + 4].copy_from_slice(&far.to_be_bytes());
                return b;
            }
            assert_eq!(b[at] & 0x80, 0, "arted.flac has a PICTURE block");
            at += 4 + len;
        }
    }

    #[test]
    fn an_unreadable_embedded_picture_falls_back_to_the_sidecar() {
        let r = fresh("bad-picture");
        put(&r, "A/01.flac", &unreadable_picture_flac());
        put(&r, "A/cover.jpg", &img("sidecar", 20));
        assert!(
            extract_raw(&r.join("A/01.flac"), &r).has_art,
            "the tags list the picture"
        );
        assert_parity(&r, 1);
        let out = scan_incremental(&r, &ScanCache::ephemeral(), 1, &mut |_| {}).unwrap();
        assert!(matches!(out.covers[0][0], CoverChoice::Embedded(_)));
        assert_eq!(load_covers(&out.covers), [Some(img("sidecar", 20))]);
    }

    #[test]
    fn a_vanished_choice_falls_back_to_the_next_level() {
        let r = fresh("vanished");
        track(&r, "A/01.flac", "tagged.flac");
        put(&r, "A/cover.jpg", &img("cover", 20));
        put(&r, "A/Scans/Front.jpg", &img("scan", 30));
        put(&r, "folder.jpg", &img("parent", 40));
        let out = scan_incremental(&r, &ScanCache::ephemeral(), 1, &mut |_| {}).unwrap();
        assert_eq!(out.covers[0].len(), 3);
        std::fs::remove_file(r.join("A/cover.jpg")).unwrap();
        assert_eq!(load_covers(&out.covers), [Some(img("scan", 30))]);
        std::fs::remove_file(r.join("A/Scans/Front.jpg")).unwrap();
        assert_eq!(load_covers(&out.covers), [Some(img("parent", 40))]);
        std::fs::remove_file(r.join("folder.jpg")).unwrap();
        assert_eq!(load_covers(&out.covers), [None]);
    }

    #[test]
    fn the_parent_fallback_never_leaves_the_root() {
        let base = fresh("bound");
        put(&base, "folder.jpg", &img("outside", 11));
        let lib = base.join("Library");
        track(&lib, "01.flac", "tagged.flac");
        assert_parity(&lib, 0);
        let disc = base.join("Disc 1");
        track(&disc, "01.flac", "tagged.flac");
        assert_parity(&disc, 0);
    }

    /// The real library (read-only): every album picks the legacy bytes, and
    /// a warm rescan with no change opens no file. `SOUL_REAL_LIBRARY`
    /// overrides the root; `SOUL_PARITY_OUT` receives one line per album.
    #[test]
    #[ignore = "reads the real library at E:/audio-library; run with --ignored --nocapture"]
    fn real_library_cover_parity_and_warm_rescan() {
        let root = PathBuf::from(
            std::env::var("SOUL_REAL_LIBRARY").unwrap_or_else(|_| "E:/audio-library".into()),
        );
        let rows = parity(&root);
        let same = rows.iter().filter(|r| r.1 == r.2).count();
        let mut report = String::new();
        for (dir, old, new) in &rows {
            let len = |c: &Option<Vec<u8>>| c.as_ref().map_or(0, Vec::len);
            report.push_str(&format!(
                "{}\t{dir:?}\told={}\tnew={}\n",
                if old == new { "SAME" } else { "DIFF" },
                len(old),
                len(new)
            ));
        }
        let t = std::time::Instant::now();
        let cold = scan_incremental(&root, &ScanCache::default(), 8, &mut |_| {}).unwrap();
        let cold_ms = t.elapsed().as_millis();
        let t = std::time::Instant::now();
        let warm = scan_incremental(&root, &cold.cache, 8, &mut |_| {}).unwrap();
        let warm_ms = t.elapsed().as_millis();
        report.push_str(&format!(
            "albums={} same={same}\ncold: {:?} in {cold_ms} ms\nwarm: {:?} in {warm_ms} ms\n",
            rows.len(),
            cold.stats,
            warm.stats
        ));
        print!("{report}");
        if let Ok(out) = std::env::var("SOUL_PARITY_OUT") {
            std::fs::write(out, &report).unwrap();
        }
        assert_eq!(warm.covers, cold.covers);
        assert_eq!(warm.stats.files_opened, 0);
        assert_eq!(same, rows.len(), "every album picks the legacy cover");
    }

    /// Read-only report over the real library: how much inference fires, how many
    /// tracks still resolve to Unknown after inference, and which artist spellings
    /// fold into one entity (the hyukoh/Hyukoh/HYUKOH case). `SOUL_REPORT_OUT`
    /// receives the text. Not an assertion harness; a see-for-yourself dump.
    #[test]
    #[ignore = "reads the real library at E:/audio-library; run with --ignored --nocapture"]
    fn real_library_inference_and_folding_report() {
        use std::collections::BTreeMap;
        let root = PathBuf::from(
            std::env::var("SOUL_REAL_LIBRARY").unwrap_or_else(|_| "E:/audio-library".into()),
        );
        let input = scan(&root).expect("scan the real library");
        let total = input.tracks.len();
        let inferred = input
            .tracks
            .iter()
            .filter(|t| t.flags & FLAG_HAS_INFERRED != 0)
            .count();
        let name_of = |i: u32| input.artists.get(i as usize).map_or("", String::as_str);
        let album_of = |i: u32| {
            input
                .albums
                .get(i as usize)
                .map_or("", |a| a.title.as_str())
        };
        let is_unknown_artist = |a: &str| a == "Unknown Artist" || a.is_empty();
        let is_unknown_album = |a: &str| a == "Unknown Album" || a.is_empty();
        let unknown_artist_n = input
            .tracks
            .iter()
            .filter(|t| is_unknown_artist(name_of(t.artist)))
            .count();
        let unknown_album_n = input
            .tracks
            .iter()
            .filter(|t| is_unknown_album(album_of(t.album)))
            .count();
        let mut samples_artist: Vec<String> = Vec::new();
        let mut samples_album: Vec<String> = Vec::new();
        for t in &input.tracks {
            let art = name_of(t.artist);
            let alb = album_of(t.album);
            if is_unknown_artist(art) && samples_artist.len() < 40 {
                samples_artist.push(format!("{} [album={alb}]", t.file_name));
            }
            if is_unknown_album(alb) && samples_album.len() < 40 {
                samples_album.push(format!("{} [artist={art}]", t.file_name));
            }
        }
        let mut by_key: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (name, key) in input.artists.iter().zip(&input.artist_entity_keys) {
            by_key.entry(key.as_str()).or_default().push(name.as_str());
        }
        let mut report = String::new();
        report.push_str(&format!(
            "LIBRARY: tracks={total} inferred={inferred} ({:.2}%)\n",
            100.0 * inferred as f64 / total.max(1) as f64
        ));
        report.push_str(&format!(
            "UNKNOWN after inference: artist={unknown_artist_n} album={unknown_album_n}\n"
        ));
        report.push_str(&format!(
            "ARTISTS: {} distinct names -> {} entities (folding merged {} variants)\n",
            input.artists.len(),
            by_key.len(),
            input.artists.len().saturating_sub(by_key.len()),
        ));
        report.push_str("\n== artist spellings that FOLD into one entity ==\n");
        for (key, names) in &by_key {
            let mut u = names.clone();
            u.sort_unstable();
            u.dedup();
            if u.len() > 1 {
                report.push_str(&format!("  {key}  <-  {u:?}\n"));
            }
        }
        report.push_str("\n== sample tracks still UNKNOWN ARTIST ==\n");
        for f in &samples_artist {
            report.push_str(&format!("  {f}\n"));
        }
        report.push_str("\n== sample tracks still UNKNOWN ALBUM ==\n");
        for f in &samples_album {
            report.push_str(&format!("  {f}\n"));
        }
        report.push_str("\n== resolved tracks (first 60) ==\n");
        for t in input.tracks.iter().take(60) {
            let aa = input
                .albums
                .get(t.album as usize)
                .map_or("", |a| name_of(a.album_artist));
            report.push_str(&format!(
                "  artist={} | albumartist={} | album={} | title={} | trk={} disc={}\n",
                name_of(t.artist),
                aa,
                album_of(t.album),
                t.title,
                t.track_no,
                t.disc_no,
            ));
        }
        print!("{report}");
        if let Ok(out) = std::env::var("SOUL_REPORT_OUT") {
            std::fs::write(out, &report).unwrap();
        }
    }
}
