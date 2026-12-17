//! The v11 no-alloc reader.

use core::cell::RefCell;
use core::cmp::Ordering;

use embedded_io::SeekFrom;
use soul_audio_catalog::{
    AlbumId, AlbumRec, ArtistCreditRec, ArtistId, ArtistRole, AudioKey, BrowseAxis, Catalog,
    CatalogError, DiscRec, FLAG_HAS_LOUDNESS, FLAG_SEGMENTED, FolderId, FolderRec, GenreId,
    GhostReason, GhostRec, ImageFormat, InfoKind, JournalRec, LoudnessRec, Mbid, NO_FOLDER,
    PackedDate, PlaylistId, Segment, SideDetail, SideFileRec, SideKind, SideRole, StrRef, TrackId,
    TrackRec, Uid,
};
use soul_audio_core::SeekSource;

use crate::layout::*;
use crate::names::{self, NameTemplate};
use crate::norm_locator_byte;

#[derive(Clone, Copy, Default)]
struct Sec {
    off: u32,
    len: u32,
}

impl Sec {
    fn present(self) -> bool {
        self.len > 0
    }
}

/// Section offsets, parsed once from the directory.
#[derive(Clone, Copy, Default)]
struct Sections {
    tracks: Sec,
    albums: Sec,
    discs: Sec,
    artists: Sec,
    genres: Sec,
    folders: Sec,
    orders: Sec,
    folder_loc: Sec,
    playlists: Sec,
    literal_names: Sec,
    rates: Sec,
    segments: Sec,
    uids: Sec,
    uid_index: Sec,
    audio_keys: Sec,
    album_uids: Sec,
    track_mbids: Sec,
    album_mbids: Sec,
    loudness: Sec,
    side_files: Sec,
    ghosts: Sec,
    journal: Sec,
    track_artists: Sec,
    track_artist_recs: Sec,
    album_artists: Sec,
    album_artist_recs: Sec,
    track_genres: Sec,
    track_genre_recs: Sec,
    album_flags: Sec,
    artist_entity_keys: Sec,
    track_provenance: Sec,
    track_confidence: Sec,
    track_composer: Sec,
    track_comment: Sec,
}

impl Sections {
    fn set(&mut self, e: DirEntry) {
        let s = Sec {
            off: e.off,
            len: e.len,
        };
        match e.tag {
            tag::TRACKS => self.tracks = s,
            tag::ALBUMS => self.albums = s,
            tag::DISCS => self.discs = s,
            tag::ARTISTS => self.artists = s,
            tag::GENRES => self.genres = s,
            tag::FOLDERS => self.folders = s,
            tag::ORDERS => self.orders = s,
            tag::FOLDER_LOCATOR => self.folder_loc = s,
            tag::PLAYLISTS => self.playlists = s,
            tag::LITERAL_NAMES => self.literal_names = s,
            tag::RATES => self.rates = s,
            tag::SEGMENTS => self.segments = s,
            tag::UIDS => self.uids = s,
            tag::UID_INDEX => self.uid_index = s,
            tag::AUDIO_KEYS => self.audio_keys = s,
            tag::ALBUM_UIDS => self.album_uids = s,
            tag::TRACK_MBIDS => self.track_mbids = s,
            tag::ALBUM_MBIDS => self.album_mbids = s,
            tag::LOUDNESS => self.loudness = s,
            tag::SIDE_FILES => self.side_files = s,
            tag::GHOSTS => self.ghosts = s,
            tag::JOURNAL => self.journal = s,
            tag::TRACK_ARTISTS => self.track_artists = s,
            tag::TRACK_ARTIST_RECS => self.track_artist_recs = s,
            tag::ALBUM_ARTISTS => self.album_artists = s,
            tag::ALBUM_ARTIST_RECS => self.album_artist_recs = s,
            tag::TRACK_GENRES => self.track_genres = s,
            tag::TRACK_GENRE_RECS => self.track_genre_recs = s,
            tag::ALBUM_FLAGS => self.album_flags = s,
            tag::ARTIST_ENTITY_KEYS => self.artist_entity_keys = s,
            tag::TRACK_PROVENANCE => self.track_provenance = s,
            tag::TRACK_CONFIDENCE => self.track_confidence = s,
            tag::TRACK_COMPOSER => self.track_composer = s,
            tag::TRACK_COMMENT => self.track_comment = s,
            _ => {} // unknown or not-yet-read optional section: skipped
        }
    }

    fn get(&self, t: u16) -> Option<Sec> {
        let s = match t {
            tag::TRACKS => self.tracks,
            tag::ALBUMS => self.albums,
            tag::DISCS => self.discs,
            tag::ARTISTS => self.artists,
            tag::GENRES => self.genres,
            tag::FOLDERS => self.folders,
            tag::ORDERS => self.orders,
            tag::FOLDER_LOCATOR => self.folder_loc,
            tag::PLAYLISTS => self.playlists,
            tag::LITERAL_NAMES => self.literal_names,
            tag::RATES => self.rates,
            tag::SEGMENTS => self.segments,
            tag::UIDS => self.uids,
            tag::UID_INDEX => self.uid_index,
            tag::AUDIO_KEYS => self.audio_keys,
            tag::ALBUM_UIDS => self.album_uids,
            tag::TRACK_MBIDS => self.track_mbids,
            tag::ALBUM_MBIDS => self.album_mbids,
            tag::LOUDNESS => self.loudness,
            tag::SIDE_FILES => self.side_files,
            tag::GHOSTS => self.ghosts,
            tag::JOURNAL => self.journal,
            tag::TRACK_ARTISTS => self.track_artists,
            tag::TRACK_ARTIST_RECS => self.track_artist_recs,
            tag::ALBUM_ARTISTS => self.album_artists,
            tag::ALBUM_ARTIST_RECS => self.album_artist_recs,
            tag::TRACK_GENRES => self.track_genres,
            tag::TRACK_GENRE_RECS => self.track_genre_recs,
            tag::ALBUM_FLAGS => self.album_flags,
            tag::ARTIST_ENTITY_KEYS => self.artist_entity_keys,
            tag::TRACK_PROVENANCE => self.track_provenance,
            tag::TRACK_CONFIDENCE => self.track_confidence,
            tag::TRACK_COMPOSER => self.track_composer,
            tag::TRACK_COMMENT => self.track_comment,
            _ => return None,
        };
        s.present().then_some(s)
    }
}

/// What [`IndexReader::find_segment`] found for a track.
enum SegLookup {
    /// An ordinary track: it plays its whole file.
    Whole,
    /// A virtual track and its valid segment.
    Segment(Segment),
    /// A virtual track whose segment cannot be read (or a stray row).
    Damaged,
}

/// Reads a baked `.soulidx` over any seekable byte source. No heap allocation.
pub struct IndexReader<S> {
    src: RefCell<S>,
    h: Header,
    sec: Sections,
    w: usize,
    version: Option<u16>,
}

/// Deepest folder chain the reader follows (a deeper or cyclic chain is corrupt).
pub const MAX_FOLDER_DEPTH: usize = 64;
/// File-name buffer of [`Catalog::resolve_locator`]: the longest legal leaf is
/// 255 UTF-16 units, at most 765 UTF-8 bytes.
pub const MAX_LOCATOR_NAME: usize = 1024;

/// `off .. off + len` lies inside a file of `file_len` bytes.
fn within(off: u64, len: u64, file_len: u64) -> bool {
    off.checked_add(len).is_some_and(|end| end <= file_len)
}

/// Structural validation of a decoded v9 header against the file length and
/// its section directory: every range inside the file, every section sized
/// exactly as the header counts say. `None` = not a readable index. After this
/// passes, every row read is bounds-checked against its section only.
fn validate<S: SeekSource>(src: &RefCell<S>, h: &Header, file_len: u64) -> Option<Sections> {
    let w = u64::from(h.id_width);
    let dir_len = u64::from(h.dir_count) * DIR_ENTRY_SIZE as u64;
    if !within(u64::from(h.dir_off), dir_len, file_len)
        || !within(u64::from(h.heap_off), u64::from(h.heap_len), file_len)
    {
        return None;
    }
    let mut sec = Sections::default();
    for i in 0..u64::from(h.dir_count) {
        let mut b = [0u8; DIR_ENTRY_SIZE];
        let at = u64::from(h.dir_off) + i * DIR_ENTRY_SIZE as u64;
        read_exact_at(src, at, &mut b).ok()?;
        let e = DirEntry::decode(&b);
        if !within(u64::from(e.off), u64::from(e.len), file_len) {
            return None;
        }
        sec.set(e);
    }
    let exact = |s: Sec, count: u32, row: u64| u64::from(s.len) == u64::from(count) * row;
    let rows_of = |s: Sec, row: u64| u64::from(s.len) % row == 0;
    let ok = exact(sec.tracks, h.track_count, track_row(w as usize) as u64)
        && exact(sec.albums, h.album_count, album_row(w as usize) as u64)
        && exact(sec.discs, h.disc_count, DISC_ROW as u64)
        && exact(sec.artists, h.artist_count, ARTIST_ROW as u64)
        && exact(sec.genres, h.genre_count, GENRE_ROW as u64)
        && exact(sec.folders, h.folder_count, folder_row(w as usize) as u64)
        && exact(sec.orders, h.track_count, ORDER_AXES as u64 * w)
        && exact(sec.folder_loc, h.folder_count, w)
        && rows_of(sec.literal_names, literal_row(w as usize) as u64)
        && rows_of(sec.rates, rate_row(w as usize) as u64)
        && (if h.playlist_count == 0 {
            !sec.playlists.present()
        } else {
            u64::from(sec.playlists.len) >= u64::from(h.playlist_count) * PLAYLIST_DIR_ROW as u64
        });
    if !ok {
        return None;
    }
    optional_sections(&mut sec, h);
    Some(sec)
}

/// The optional v9 sections are checked like the required ones (exact
/// `count × row` sizes; sparse sections hold whole rows, at most one per
/// entity), but a malformed one is dropped — the feature reads as absent and
/// the rest of the catalog stays usable. Only O(1) checks run here (the DAP
/// opens multi-million-track indexes); the ordering the binary searches rely
/// on is verified per lookup instead: a hit must carry exactly the key asked
/// for, with strictly smaller / larger keys in the neighbouring rows (for
/// `UID_INDEX`, the neighbours' `UIDS` values). So reordered or duplicated
/// keys read as misses, never as another entity's row, and every search is
/// bounded by its row count. Payload bytes rewritten in place (an MBID, a
/// loudness value, a uid's own `UIDS` row) can still read back wrong — the
/// format carries no checksum.
fn optional_sections(sec: &mut Sections, h: &Header) {
    let w = usize::from(h.id_width);
    let exact = |s: Sec, count: u32, row: usize| u64::from(s.len) == u64::from(count) * row as u64;
    let rows_at_most = |s: Sec, max: u64, row: usize| {
        u64::from(s.len) % row as u64 == 0 && u64::from(s.len) / row as u64 <= max
    };
    let keep = |s: Sec, ok: bool| if ok { s } else { Sec::default() };
    // UIDS and UID_INDEX come as a pair.
    let uids_ok = exact(sec.uids, h.track_count, 4)
        && exact(sec.uid_index, h.track_count, w)
        && sec.uids.present();
    sec.uids = keep(sec.uids, uids_ok);
    sec.uid_index = keep(sec.uid_index, uids_ok);
    sec.audio_keys = keep(sec.audio_keys, exact(sec.audio_keys, h.track_count, 8));
    sec.album_uids = keep(sec.album_uids, exact(sec.album_uids, h.album_count, 4));
    let (n, na) = (u64::from(h.track_count), u64::from(h.album_count));
    sec.track_mbids = keep(
        sec.track_mbids,
        rows_at_most(sec.track_mbids, n, mbid_row(w)),
    );
    sec.album_mbids = keep(
        sec.album_mbids,
        rows_at_most(sec.album_mbids, na, mbid_row(w)),
    );
    sec.loudness = keep(sec.loudness, rows_at_most(sec.loudness, n, loudness_row(w)));
    sec.segments = keep(sec.segments, rows_at_most(sec.segments, n, segment_row(w)));
    sec.side_files = keep(
        sec.side_files,
        rows_at_most(sec.side_files, u64::MAX, side_row(w)),
    );
    sec.ghosts = keep(sec.ghosts, rows_at_most(sec.ghosts, u64::MAX, ghost_row(w)));
    sec.journal = keep(
        sec.journal,
        rows_at_most(sec.journal, JOURNAL_CAP as u64, JOURNAL_ROW),
    );
    // Credit/genre lists: a sparse directory (at most one row per entity) + a
    // flat record run (a clean multiple of its row; the per-lookup `row` read
    // bounds-checks the `first + i` index against the run).
    let dir = list_dir_row(w);
    sec.track_artists = keep(sec.track_artists, rows_at_most(sec.track_artists, n, dir));
    sec.track_artist_recs = keep(
        sec.track_artist_recs,
        rows_at_most(sec.track_artist_recs, u64::MAX, credit_row(w)),
    );
    sec.album_artists = keep(sec.album_artists, rows_at_most(sec.album_artists, na, dir));
    sec.album_artist_recs = keep(
        sec.album_artist_recs,
        rows_at_most(sec.album_artist_recs, u64::MAX, credit_row(w)),
    );
    sec.track_genres = keep(sec.track_genres, rows_at_most(sec.track_genres, n, dir));
    sec.track_genre_recs = keep(
        sec.track_genre_recs,
        rows_at_most(sec.track_genre_recs, u64::MAX, GENRE_REC_ROW),
    );
    // Dense per-album flags: exactly one byte per album.
    sec.album_flags = keep(sec.album_flags, exact(sec.album_flags, h.album_count, 1));
    // Dense per-track provenance: exactly one u16 per track.
    sec.track_provenance = keep(
        sec.track_provenance,
        exact(sec.track_provenance, h.track_count, 2),
    );
    // Dense per-track confidence: exactly one u16 per track.
    sec.track_confidence = keep(
        sec.track_confidence,
        exact(sec.track_confidence, h.track_count, 2),
    );
    // Dense per-track composer / comment: exactly one 5-byte StrRef per track.
    sec.track_composer = keep(
        sec.track_composer,
        exact(sec.track_composer, h.track_count, 5),
    );
    sec.track_comment = keep(
        sec.track_comment,
        exact(sec.track_comment, h.track_count, 5),
    );
}

fn read_exact_at<S: SeekSource>(
    src: &RefCell<S>,
    off: u64,
    buf: &mut [u8],
) -> Result<(), CatalogError> {
    let mut src = src.borrow_mut();
    src.seek(SeekFrom::Start(off))
        .map_err(|_| CatalogError::Io)?;
    src.read_exact(buf).map_err(|_| CatalogError::Io)
}

impl<S: SeekSource> IndexReader<S> {
    /// Open a reader. A short/garbled/truncated source, another version, or a
    /// v9 file whose directory or section sizes disagree with its header (or
    /// with the file length) reads as an empty catalog — never a panic.
    pub fn new(src: S) -> Self {
        let mut r = Self {
            src: RefCell::new(src),
            h: Header::default(),
            sec: Sections::default(),
            w: 2,
            version: None,
        };
        let Ok(file_len) = r.src.get_mut().seek(SeekFrom::End(0)) else {
            return r;
        };
        let mut hb = [0u8; HEADER_SIZE];
        if r.read_at(0, &mut hb).is_err() {
            return r;
        }
        let h = match Header::decode(&hb) {
            Ok(h) => h,
            Err(v) => {
                r.version = v;
                return r;
            }
        };
        let Some(sec) = validate(&r.src, &h, file_len) else {
            return r;
        };
        r.h = h;
        r.sec = sec;
        r.w = usize::from(h.id_width);
        r.version = Some(FORMAT_V12);
        r
    }

    /// [`crate::FORMAT_VERSION`] for a readable current index; another value
    /// for a `.soulidx` of a different version (read as empty — re-bake it);
    /// `None` when the source holds no readable `.soulidx` (wrong magic, too
    /// short, unsupported widths, or structurally corrupt).
    pub fn format_version(&self) -> Option<u16> {
        self.version
    }

    /// Whether this is a readable index of the current version: `false` means
    /// the (empty) catalog is a stale, missing or corrupt index, not an empty
    /// library.
    pub fn is_current(&self) -> bool {
        self.version == Some(FORMAT_V12)
    }

    /// Consume the reader, returning the source.
    pub fn into_inner(self) -> S {
        self.src.into_inner()
    }

    /// The id width `w` (2 or 3).
    pub fn id_width(&self) -> u8 {
        self.w as u8
    }

    /// Byte length of a present section (diagnostics, benches, tests).
    pub fn section_len(&self, t: u16) -> Option<u32> {
        self.sec.get(t).map(|s| s.len)
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), CatalogError> {
        read_exact_at(&self.src, off, buf)
    }

    /// Row `idx` of `size` bytes from section `s` into `buf[..size]`.
    fn row(&self, s: Sec, idx: u32, size: usize, buf: &mut [u8]) -> Result<(), CatalogError> {
        let start = u64::from(idx) * size as u64;
        if start + size as u64 > u64::from(s.len) {
            return Err(CatalogError::OutOfRange);
        }
        self.read_at(u64::from(s.off) + start, &mut buf[..size])
    }

    fn id_at(&self, s: Sec, idx: u32) -> Result<u32, CatalogError> {
        let mut b = [0u8; 4];
        self.row(s, idx, self.w, &mut b)?;
        Ok(get_id(&b, self.w))
    }

    fn opt_id(&self, v: u32) -> u32 {
        if v == id_none(self.w) { NO_FOLDER } else { v }
    }

    /// Decode a 5-byte StrRef (resolving the long-string escape).
    fn str_ref(&self, b: &[u8]) -> Result<StrRef, CatalogError> {
        let (off, l) = get_str5(b);
        if l != STR_ESCAPE {
            return Ok(StrRef {
                off,
                len: u16::from(l),
            });
        }
        // The u16 length prefix must itself lie inside the heap.
        if u64::from(off) + 2 > u64::from(self.h.heap_len) {
            return Err(CatalogError::Corrupt);
        }
        let mut n = [0u8; 2];
        self.read_at(u64::from(self.h.heap_off) + u64::from(off), &mut n)?;
        Ok(StrRef {
            off: off + 2,
            len: u16::from_le_bytes(n),
        })
    }

    /// Binary search a sparse section of `row`-byte rows keyed by a leading
    /// w-byte id; fills `buf[..row]` on a hit. A hit counts only when its
    /// neighbours are strictly below / above it: a duplicated or locally
    /// misordered key is a miss, never another entity's row.
    fn sparse_find(
        &self,
        s: Sec,
        row: usize,
        id: u32,
        buf: &mut [u8],
    ) -> Result<bool, CatalogError> {
        if !s.present() {
            return Ok(false);
        }
        let rows = s.len / row as u32;
        let key = |k: u32| -> Result<u32, CatalogError> {
            let mut b = [0u8; MAX_ROW];
            self.row(s, k, row, &mut b)?;
            Ok(get_id(&b, self.w))
        };
        let (mut lo, mut hi) = (0u32, rows);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            self.row(s, mid, row, buf)?;
            match get_id(buf, self.w).cmp(&id) {
                Ordering::Equal => {
                    let below = mid == 0 || key(mid - 1)? < id;
                    let above = mid + 1 >= rows || key(mid + 1)? > id;
                    return Ok(below && above);
                }
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
            }
        }
        Ok(false)
    }

    fn opt_u32(&self, s: Sec, idx: u32) -> Option<u32> {
        let mut b = [0u8; 4];
        self.row(s, idx, 4, &mut b).ok()?;
        Some(u32::from_le_bytes(b)).filter(|&v| v != 0)
    }

    fn sparse_mbid(&self, s: Sec, id: u32) -> Option<Mbid> {
        let mut r = [0u8; MAX_ROW];
        if !self.sparse_find(s, mbid_row(self.w), id, &mut r).ok()? {
            return None;
        }
        let mut m = [0u8; 16];
        m.copy_from_slice(&r[self.w..self.w + 16]);
        Some(Mbid(m))
    }

    /// `(first record index, count)` of entity `id`'s list in directory `dir`,
    /// or `None` when `id` has no directory row.
    fn list_range(&self, dir: Sec, id: u32) -> Result<Option<(u32, u32)>, CatalogError> {
        let mut r = [0u8; MAX_ROW];
        if self.sparse_find(dir, list_dir_row(self.w), id, &mut r)? {
            Ok(Some((
                le_u32(&r, self.w),
                u32::from(le_u16(&r, self.w + 4)),
            )))
        } else {
            Ok(None)
        }
    }

    /// The entry count of entity `id`'s list, or `1` (the single-primary
    /// fallback) when the directory is absent or has no row for `id`.
    fn list_count(&self, dir: Sec, id: u32) -> u32 {
        match self.list_range(dir, id) {
            Ok(Some((_, count))) => count,
            _ => 1,
        }
    }

    /// Decodes artist-credit record `idx` of a `*_RECS` run.
    fn credit_rec(&self, recs: Sec, idx: u32) -> Result<ArtistCreditRec, CatalogError> {
        let mut r = [0u8; MAX_ROW];
        self.row(recs, idx, credit_row(self.w), &mut r)?;
        Ok(ArtistCreditRec {
            artist: get_id(&r, self.w),
            credited_name: self.str_ref(&r[self.w..])?,
            join_phrase: self.str_ref(&r[self.w + 5..])?,
            role: ArtistRole::from_u8(r[self.w + 10]).ok_or(CatalogError::Corrupt)?,
        })
    }

    /// A synthesized single `Main` credit for a primary `artist` id (the
    /// fallback when no credit list is stored): credited as the entity's own
    /// name, with no join phrase.
    fn primary_credit(&self, artist: ArtistId) -> Result<ArtistCreditRec, CatalogError> {
        let mut r = [0u8; ARTIST_ROW];
        self.row(self.sec.artists, artist, ARTIST_ROW, &mut r)?;
        Ok(ArtistCreditRec {
            artist,
            credited_name: self.str_ref(&r[..5])?,
            join_phrase: StrRef { off: 0, len: 0 },
            role: ArtistRole::Main,
        })
    }

    /// `(first_side, side_count)` of an album.
    fn side_range(&self, album: AlbumId) -> Result<(u32, u32), CatalogError> {
        let c = album_cols(self.w);
        let mut r = [0u8; MAX_ROW];
        self.row(self.sec.albums, album, album_row(self.w), &mut r)?;
        Ok((le_u32(&r, c.first_side), le_u32(&r, c.side_count)))
    }

    /// Decodes `SIDE_FILES` row `idx` (see [`SideCols`] for the byte meanings).
    fn side_at(&self, idx: u32) -> Result<SideFileRec, CatalogError> {
        let (w, c) = (self.w, side_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        self.row(self.sec.side_files, idx, side_row(w), &mut r)?;
        let kind = SideKind::from_u8(r[c.kind]).ok_or(CatalogError::Corrupt)?;
        let (role_b, ext, fmt) = (r[c.role], le_u32(&r, c.ext), r[c.fmt]);
        let shown = || SideRole::from_u8(role_b).ok_or(CatalogError::Corrupt);
        let (role, detail) = match kind {
            SideKind::Image => (
                shown()?,
                SideDetail::Image {
                    format: match fmt {
                        0 => None,
                        f => Some(ImageFormat::from_u8(f).ok_or(CatalogError::Corrupt)?),
                    },
                    width: ext as u16,
                    height: (ext >> 16) as u16,
                },
            ),
            SideKind::Pdf => (shown()?, SideDetail::Pdf { pages: ext }),
            SideKind::Info => (
                SideRole::Other,
                match InfoKind::from_u8(role_b) {
                    _ if role_b == 0 => SideDetail::None,
                    // A cue-image row: its virtual tracks are `fmt` TrackIds from `ext`.
                    Some(InfoKind::CueImage) => {
                        if fmt == 0
                            || u64::from(ext) + u64::from(fmt) > u64::from(self.h.track_count)
                        {
                            return Err(CatalogError::Corrupt);
                        }
                        SideDetail::CueImage {
                            first_track: ext,
                            count: fmt,
                        }
                    }
                    Some(k) => SideDetail::Info(k),
                    None => return Err(CatalogError::Corrupt),
                },
            ),
            SideKind::Lyrics => {
                let track = match ext {
                    NO_TRACK => None,
                    t if t < self.h.track_count => Some(t),
                    _ => return Err(CatalogError::Corrupt),
                };
                (
                    SideRole::Other,
                    SideDetail::Lyrics {
                        track,
                        flags: role_b,
                    },
                )
            }
            SideKind::Other => (SideRole::Other, SideDetail::None),
        };
        Ok(SideFileRec {
            album: get_id(&r, w),
            name: self.str_ref(&r[c.name..])?,
            kind,
            role,
            disc: r[c.disc],
            size: get_u40(&r[c.size..]),
            mtime_s: le_u32(&r, c.mtime),
            content_key: le_u64(&r, c.key),
            detail,
        })
    }

    /// The per-track inference provenance mask of track `id`, read from the
    /// optional dense `TRACK_PROVENANCE` section. An absent section (an index
    /// with no inferred fields, or one baked before v10) or an out-of-range id
    /// reads back `0` ("every field came from a tag"), the pre-section default.
    fn track_provenance(&self, id: TrackId) -> u16 {
        let mut b = [0u8; 2];
        if self.row(self.sec.track_provenance, id, 2, &mut b).is_ok() {
            u16::from_le_bytes(b)
        } else {
            0
        }
    }

    /// The per-track inference confidence mask of track `id`, read from the
    /// optional dense `TRACK_CONFIDENCE` section. An absent section (an index
    /// with no inferred fields, or one baked before v11) or an out-of-range id
    /// reads back `0` ("confidence unknown"), the pre-section default.
    fn track_confidence(&self, id: TrackId) -> u16 {
        let mut b = [0u8; 2];
        if self.row(self.sec.track_confidence, id, 2, &mut b).is_ok() {
            u16::from_le_bytes(b)
        } else {
            0
        }
    }

    /// The per-track composer string ref of track `id`, read from the optional
    /// dense `TRACK_COMPOSER` section. An absent section (no track carries a
    /// composer, or an index baked before v12) or an out-of-range id reads back
    /// an empty `StrRef`, the pre-section default.
    fn track_composer(&self, id: TrackId) -> StrRef {
        let mut b = [0u8; 5];
        if self.row(self.sec.track_composer, id, 5, &mut b).is_ok() {
            self.str_ref(&b).unwrap_or_default()
        } else {
            StrRef::default()
        }
    }

    /// The per-track comment string ref of track `id`, read from the optional
    /// dense `TRACK_COMMENT` section. Absent / out-of-range reads back an empty
    /// `StrRef` (see [`track_composer`](Self::track_composer)).
    fn track_comment(&self, id: TrackId) -> StrRef {
        let mut b = [0u8; 5];
        if self.row(self.sec.track_comment, id, 5, &mut b).is_ok() {
            self.str_ref(&b).unwrap_or_default()
        } else {
            StrRef::default()
        }
    }

    /// `(album, flags)` of track `id` (one track-row read, no rate lookup).
    fn track_album_flags(&self, id: TrackId) -> Result<(AlbumId, u8), CatalogError> {
        let (w, c) = (self.w, track_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        self.row(self.sec.tracks, id, track_row(w), &mut r)?;
        Ok((get_id(&r[c.album..], w), r[c.flags]))
    }

    /// The `SEGMENTS` lookup behind [`Catalog::segment`]. A track is virtual
    /// when its row carries [`FLAG_SEGMENTED`]; its segment row must then be
    /// found and valid: end after start, a cue that is a cue-image side file
    /// of the track's album. Anything else — no row for a flagged track, a
    /// row for an unflagged one, an invalid row, a read error — is
    /// [`SegLookup::Damaged`]: never another range, never the whole file.
    fn find_segment(&self, id: TrackId) -> SegLookup {
        let (w, c) = (self.w, segment_cols(self.w));
        let Ok((album, flags)) = self.track_album_flags(id) else {
            return SegLookup::Damaged;
        };
        let flagged = flags & FLAG_SEGMENTED != 0;
        let mut r = [0u8; MAX_ROW];
        match self.sparse_find(self.sec.segments, segment_row(w), id, &mut r) {
            Ok(false) if !flagged => return SegLookup::Whole,
            Ok(true) if flagged => {}
            _ => return SegLookup::Damaged,
        }
        let (start, end) = (get_u40(&r[c.start..]), get_u40(&r[c.end..]));
        if end != 0 && end <= start {
            return SegLookup::Damaged;
        }
        let cue = match get_id(&r[c.cue..], w) {
            k if k == id_none(w) => None,
            k => {
                let is_cue_image = self
                    .side_file(album, k)
                    .is_ok_and(|sf| matches!(sf.detail, SideDetail::CueImage { .. }));
                if !is_cue_image {
                    return SegLookup::Damaged;
                }
                Some(k)
            }
        };
        SegLookup::Segment(Segment {
            start_sample: start,
            end_sample: end,
            cue_track: r[c.cue_track],
            cue,
            flags: r[c.flags],
        })
    }

    /// [`Catalog::resolve_locator_at`]: the track whose folder + file name
    /// match `key` and whose segment is `segment` (`None` = a whole-file
    /// track, `Some(n)` = the virtual track with cue TRACK `n`).
    fn locate(&self, key: &str, segment: Option<u8>) -> Option<TrackId> {
        let q = key.as_bytes();
        let (qdir, qname) = match q.iter().rposition(|&b| b == b'/') {
            Some(i) => (&q[..i], &q[i + 1..]),
            None => (&q[..0], q),
        };
        // Lower bound: the first FOLDER_LOCATOR slot whose normalized path is
        // not below `qdir`. Folders whose paths differ only by case (`Abc` and
        // `abc` on a case-sensitive filesystem) normalize equal and sit next
        // to each other, so every one of them is scanned from there. Paths are
        // compared streaming, so their length is unbounded.
        let (mut lo, mut hi) = (0u32, self.h.folder_count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let fid = self.id_at(self.sec.folder_loc, mid).ok()?;
            if self.cmp_folder_norm(qdir, fid).ok()? == Ordering::Greater {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let mut name = [0u8; MAX_LOCATOR_NAME];
        for slot in lo..self.h.folder_count {
            let fid = self.id_at(self.sec.folder_loc, slot).ok()?;
            if self.cmp_folder_norm(qdir, fid).ok()? != Ordering::Equal {
                break;
            }
            let Ok(f) = self.folder(fid) else { continue };
            let Ok(first) = self.folder_first(fid) else {
                continue;
            };
            for i in first..first.saturating_add(f.track_count) {
                let Ok(tid) = self.order(BrowseAxis::Folder, i) else {
                    break;
                };
                // An unreadable or oversized name is skipped, not fatal.
                let Ok(n) = self.file_name(tid, &mut name) else {
                    continue;
                };
                if cmp_norm(qname, &name[..n]) != Ordering::Equal {
                    continue;
                }
                let found = match self.find_segment(tid) {
                    SegLookup::Whole => None,
                    SegLookup::Segment(s) => Some(s.cue_track),
                    SegLookup::Damaged => continue, // neither whole nor a segment
                };
                if found == segment {
                    return Some(tid);
                }
            }
        }
        None
    }

    fn folder_first(&self, id: FolderId) -> Result<u32, CatalogError> {
        let mut r = [0u8; MAX_ROW];
        self.row(self.sec.folders, id, folder_row(self.w), &mut r)?;
        Ok(le_u32(&r, folder_cols(self.w).first))
    }

    fn playlist_entry(&self, p: PlaylistId) -> Result<(StrRef, u32, u32), CatalogError> {
        let mut r = [0u8; PLAYLIST_DIR_ROW];
        self.row(self.sec.playlists, p, PLAYLIST_DIR_ROW, &mut r)?;
        Ok((self.str_ref(&r[..5])?, le_u32(&r, 5), le_u32(&r, 9)))
    }
}

impl<S: SeekSource> IndexReader<S> {
    /// `q` vs the normalized root-relative path of folder `fid`, compared as a
    /// stream of leaves (root first) through a small stack chunk — no path
    /// buffer, so a path of any length compares correctly. Same ordering as
    /// [`cmp_norm`] over the rebuilt path.
    fn cmp_folder_norm(&self, q: &[u8], fid: FolderId) -> Result<Ordering, CatalogError> {
        // Leaf-to-root chain of named folders, bounded like `folder_path`.
        let mut chain = [StrRef::default(); MAX_FOLDER_DEPTH + 1];
        let (mut n, mut cur) = (0usize, fid);
        for step in 0.. {
            if step > MAX_FOLDER_DEPTH {
                return Err(CatalogError::Corrupt);
            }
            let f = self.folder(cur)?;
            if f.name.len > 0 {
                chain[n] = f.name;
                n += 1;
            }
            if f.parent == NO_FOLDER {
                break;
            }
            cur = f.parent;
        }
        let mut qi = 0usize;
        let mut step = |k: u8| -> Option<Ordering> {
            let k = norm_locator_byte(k);
            match q.get(qi) {
                Some(&c) if c == k => {
                    qi += 1;
                    None
                }
                Some(&c) => Some(c.cmp(&k)),
                None => Some(Ordering::Less),
            }
        };
        let mut chunk = [0u8; 64];
        for (part, leaf) in chain[..n].iter().rev().enumerate() {
            if part > 0 {
                if let Some(o) = step(b'/') {
                    return Ok(o);
                }
            }
            let mut done = 0u16;
            while done < leaf.len {
                let take = (leaf.len - done).min(chunk.len() as u16);
                let sub = StrRef {
                    off: leaf
                        .off
                        .checked_add(u32::from(done))
                        .ok_or(CatalogError::Corrupt)?,
                    len: take,
                };
                let got = self.resolve_str(sub, &mut chunk)?;
                for &b in &chunk[..got] {
                    if let Some(o) = step(b) {
                        return Ok(o);
                    }
                }
                done += take;
            }
        }
        Ok(if qi < q.len() {
            Ordering::Greater
        } else {
            Ordering::Equal
        })
    }
}

/// `q` vs the normalized bytes of `raw`.
fn cmp_norm(q: &[u8], raw: &[u8]) -> Ordering {
    for (i, &b) in raw.iter().enumerate() {
        let k = norm_locator_byte(b);
        match q.get(i) {
            Some(&c) if c == k => {}
            Some(&c) => return c.cmp(&k),
            None => return Ordering::Less,
        }
    }
    if q.len() > raw.len() {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

impl<S: SeekSource> Catalog for IndexReader<S> {
    fn track_count(&self) -> u32 {
        self.h.track_count
    }
    fn album_count(&self) -> u32 {
        self.h.album_count
    }
    fn artist_count(&self) -> u32 {
        self.h.artist_count
    }
    fn genre_count(&self) -> u32 {
        self.h.genre_count
    }
    fn folder_count(&self) -> u32 {
        self.h.folder_count
    }
    fn playlist_count(&self) -> u32 {
        self.h.playlist_count
    }
    fn source_uid(&self) -> u64 {
        self.h.source_uid
    }

    fn track(&self, id: TrackId) -> Result<TrackRec, CatalogError> {
        let (w, c) = (self.w, track_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        self.row(self.sec.tracks, id, track_row(w), &mut r)?;
        let sample_rate = match rate_of(r[c.rate]) {
            Some(hz) => hz,
            None => {
                let mut x = [0u8; MAX_ROW];
                if !self.sparse_find(self.sec.rates, rate_row(w), id, &mut x)? {
                    return Err(CatalogError::Corrupt);
                }
                le_u32(&x, w)
            }
        };
        let (bits_per_sample, channels) = depth_ch_of(r[c.depth_ch]);
        Ok(TrackRec {
            id,
            title: self.str_ref(&r[..5])?,
            artist: get_id(&r[c.artist..], w),
            album: get_id(&r[c.album..], w),
            genre: u32::from(le_u16(&r, c.genre)),
            folder: get_id(&r[c.folder..], w),
            track_no: le_u16(&r, c.track_no),
            disc_no: u16::from(r[c.disc]),
            duration_ms: le_u32(&r, c.duration),
            sample_rate,
            bits_per_sample,
            channels,
            codec: r[c.codec],
            flags: r[c.flags],
            provenance: self.track_provenance(id),
            confidence: self.track_confidence(id),
            composer: self.track_composer(id),
            comment: self.track_comment(id),
        })
    }

    fn album(&self, id: AlbumId) -> Result<AlbumRec, CatalogError> {
        let (w, c) = (self.w, album_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        self.row(self.sec.albums, id, album_row(w), &mut r)?;
        Ok(AlbumRec {
            id,
            title: self.str_ref(&r[..5])?,
            album_artist: get_id(&r[c.album_artist..], w),
            original_date: PackedDate(le_u32(&r, c.original)),
            release_date: PackedDate(le_u32(&r, c.release)),
            folder: get_id(&r[c.folder..], w),
            art_id: le_u32(&r, c.art_id),
            disc_count: u16::from(r[c.disc_count]),
            first_track: get_id(&r[c.first_track..], w),
            track_count: le_u32(&r, c.track_count),
            side_count: le_u32(&r, c.side_count),
        })
    }

    fn track_artist_count(&self, id: TrackId) -> u32 {
        self.list_count(self.sec.track_artists, id)
    }
    fn track_artist(&self, id: TrackId, i: u32) -> Result<ArtistCreditRec, CatalogError> {
        match self.list_range(self.sec.track_artists, id)? {
            Some((first, count)) if i < count => {
                // `first` is an untrusted payload from the list directory; a corrupt index could
                // set it so `first + i` overflows (panic in a debug build). Bound it like the
                // other `*_recs` reads (`album_track`/`side_file`/`disc`) do.
                self.credit_rec(
                    self.sec.track_artist_recs,
                    first.checked_add(i).ok_or(CatalogError::Corrupt)?,
                )
            }
            Some(_) => Err(CatalogError::OutOfRange),
            None if i == 0 => self.primary_credit(self.track(id)?.artist),
            None => Err(CatalogError::OutOfRange),
        }
    }
    fn album_artist_count(&self, id: AlbumId) -> u32 {
        self.list_count(self.sec.album_artists, id)
    }
    fn album_artist(&self, id: AlbumId, i: u32) -> Result<ArtistCreditRec, CatalogError> {
        match self.list_range(self.sec.album_artists, id)? {
            Some((first, count)) if i < count => self.credit_rec(
                self.sec.album_artist_recs,
                first.checked_add(i).ok_or(CatalogError::Corrupt)?,
            ),
            Some(_) => Err(CatalogError::OutOfRange),
            None if i == 0 => self.primary_credit(self.album(id)?.album_artist),
            None => Err(CatalogError::OutOfRange),
        }
    }
    fn track_genre_count(&self, id: TrackId) -> u32 {
        self.list_count(self.sec.track_genres, id)
    }
    fn track_genre(&self, id: TrackId, i: u32) -> Result<GenreId, CatalogError> {
        match self.list_range(self.sec.track_genres, id)? {
            Some((first, count)) if i < count => {
                let mut r = [0u8; GENRE_REC_ROW];
                let rec = first.checked_add(i).ok_or(CatalogError::Corrupt)?;
                self.row(self.sec.track_genre_recs, rec, GENRE_REC_ROW, &mut r)?;
                Ok(u32::from(u16::from_le_bytes([r[0], r[1]])))
            }
            Some(_) => Err(CatalogError::OutOfRange),
            None if i == 0 => Ok(self.track(id)?.genre),
            None => Err(CatalogError::OutOfRange),
        }
    }

    fn artist_name(&self, id: ArtistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let mut r = [0u8; ARTIST_ROW];
        self.row(self.sec.artists, id, ARTIST_ROW, &mut r)?;
        let s = self.str_ref(&r[..5])?;
        self.resolve_str(s, buf)
    }

    fn artist_sort_name(&self, id: ArtistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let mut r = [0u8; ARTIST_ROW];
        self.row(self.sec.artists, id, ARTIST_ROW, &mut r)?;
        let s = self.str_ref(&r[5..])?;
        self.resolve_str(s, buf)
    }

    fn genre_name(&self, id: GenreId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let mut r = [0u8; GENRE_ROW];
        self.row(self.sec.genres, id, GENRE_ROW, &mut r)?;
        let s = self.str_ref(&r)?;
        self.resolve_str(s, buf)
    }

    fn artist_entity_key(&self, id: ArtistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        // Optional section: an index baked before entity keys omits it entirely, so
        // report "no key" (len 0) and let the caller group by the artist name instead.
        if !self.sec.artist_entity_keys.present() {
            return Ok(0);
        }
        let mut r = [0u8; ARTIST_ENTITY_KEY_ROW];
        self.row(
            self.sec.artist_entity_keys,
            id,
            ARTIST_ENTITY_KEY_ROW,
            &mut r,
        )?;
        let s = self.str_ref(&r)?;
        self.resolve_str(s, buf)
    }

    fn resolve_str(&self, s: StrRef, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let len = usize::from(s.len);
        if len > buf.len() {
            return Err(CatalogError::Truncated);
        }
        if u64::from(s.off) + len as u64 > u64::from(self.h.heap_len) {
            return Err(CatalogError::Corrupt);
        }
        if len > 0 {
            self.read_at(
                u64::from(self.h.heap_off) + u64::from(s.off),
                &mut buf[..len],
            )?;
        }
        Ok(len)
    }

    fn order_len(&self, _axis: BrowseAxis) -> u32 {
        self.h.track_count
    }

    fn order(&self, axis: BrowseAxis, i: u32) -> Result<TrackId, CatalogError> {
        if i >= self.h.track_count {
            return Err(CatalogError::OutOfRange);
        }
        let slot = match axis {
            BrowseAxis::ArtistAlbumTrack => return Ok(i),
            BrowseAxis::Title => 0u32,
            BrowseAxis::Album => 1,
            BrowseAxis::Folder => 2,
            BrowseAxis::Genre => 3,
        };
        // ORDERS was validated as exactly 4 × track_count ids, so this fits.
        let idx = u64::from(slot) * u64::from(self.h.track_count) + u64::from(i);
        self.id_at(
            self.sec.orders,
            u32::try_from(idx).map_err(|_| CatalogError::Corrupt)?,
        )
    }

    fn album_track(&self, album: AlbumId, i: u32) -> Result<TrackId, CatalogError> {
        let a = self.album(album)?;
        if i >= a.track_count {
            return Err(CatalogError::OutOfRange);
        }
        a.first_track.checked_add(i).ok_or(CatalogError::Corrupt)
    }

    fn album_track_count(&self, album: AlbumId) -> u32 {
        self.album(album).map_or(0, |a| a.track_count)
    }

    fn folder(&self, id: FolderId) -> Result<FolderRec, CatalogError> {
        let (w, c) = (self.w, folder_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        self.row(self.sec.folders, id, folder_row(w), &mut r)?;
        Ok(FolderRec {
            id,
            name: self.str_ref(&r[c.leaf..])?,
            parent: self.opt_id(get_id(&r, w)),
            track_count: le_u32(&r, c.count),
        })
    }

    fn folder_path(&self, id: FolderId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        const MAX_DEPTH: usize = MAX_FOLDER_DEPTH;
        let (mut total, mut parts, mut cur) = (0usize, 0usize, id);
        for step in 0.. {
            if step > MAX_DEPTH {
                return Err(CatalogError::Corrupt);
            }
            let f = self.folder(cur)?;
            if f.name.len > 0 {
                total += usize::from(f.name.len) + usize::from(parts > 0);
                parts += 1;
            }
            if f.parent == NO_FOLDER {
                break;
            }
            cur = f.parent;
        }
        if total > buf.len() {
            return Err(CatalogError::Truncated);
        }
        // Second walk writes the leaves back to front. It re-reads the same
        // chain, so it ends within the same depth; the checks only guard a
        // source that changed under us.
        let (mut end, mut written) = (total, 0usize);
        cur = id;
        for _ in 0..=MAX_DEPTH {
            let f = self.folder(cur)?;
            if f.name.len > 0 {
                let start = end
                    .checked_sub(usize::from(f.name.len))
                    .ok_or(CatalogError::Corrupt)?;
                self.resolve_str(f.name, &mut buf[start..end])?;
                written += 1;
                end = start;
                if written < parts {
                    end = end.checked_sub(1).ok_or(CatalogError::Corrupt)?;
                    buf[end] = b'/';
                }
            }
            if f.parent == NO_FOLDER {
                return Ok(total);
            }
            cur = f.parent;
        }
        Err(CatalogError::Corrupt)
    }

    fn file_name(&self, id: TrackId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let (w, c) = (self.w, track_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        self.row(self.sec.tracks, id, track_row(w), &mut r)?;
        let tpl = NameTemplate::from_u8(r[c.name_tpl]).ok_or(CatalogError::Corrupt)?;
        if tpl == NameTemplate::Literal {
            let mut l = [0u8; MAX_ROW];
            if !self.sparse_find(self.sec.literal_names, literal_row(w), id, &mut l)? {
                return Err(CatalogError::Corrupt);
            }
            let s = self.str_ref(&l[w..])?;
            return self.resolve_str(s, buf);
        }
        let ext = names::ext_of(r[c.codec]).ok_or(CatalogError::Corrupt)?;
        let disc = u16::from(r[c.disc]);
        let disc_count = if tpl.has_disc() {
            self.album(get_id(&r[c.album..], w))?.disc_count
        } else {
            1
        };
        let p = names::write_prefix(tpl, disc, disc_count, le_u16(&r, c.track_no), buf)
            .ok_or(CatalogError::Truncated)?;
        let title = self.str_ref(&r[..5])?;
        let tl = usize::from(title.len);
        if p + tl > buf.len() {
            return Err(CatalogError::Truncated);
        }
        self.resolve_str(title, &mut buf[p..p + tl])?;
        names::finish(buf, p + tl, ext).ok_or(CatalogError::Truncated)
    }

    fn disc(&self, album: AlbumId, n: u16) -> Result<DiscRec, CatalogError> {
        let a = self.album(album)?;
        if n == 0 || n > a.disc_count {
            return Err(CatalogError::OutOfRange);
        }
        let c = album_cols(self.w);
        let mut ar = [0u8; MAX_ROW];
        self.row(self.sec.albums, album, album_row(self.w), &mut ar)?;
        let mut r = [0u8; DISC_ROW];
        let row = le_u32(&ar, c.first_disc)
            .checked_add(u32::from(n) - 1)
            .ok_or(CatalogError::Corrupt)?;
        self.row(self.sec.discs, row, DISC_ROW, &mut r)?;
        Ok(DiscRec {
            album,
            disc_no: u16::from(r[0]),
            subtitle: self.str_ref(&r[1..])?,
        })
    }

    /// Folder paths are compared streaming (any length, up to
    /// [`MAX_FOLDER_DEPTH`] levels); a file name is rendered into a
    /// [`MAX_LOCATOR_NAME`]-byte stack buffer, so a track whose name is longer
    /// (impossible for a legal leaf) or unreadable is skipped — it cannot be
    /// resolved, and it never hides its siblings. Virtual tracks (a segment
    /// row) are skipped: an image is never a whole-file track.
    fn resolve_locator(&self, key: &str) -> Option<TrackId> {
        self.locate(key, None)
    }

    /// The same folder scan as [`resolve_locator`](Catalog::resolve_locator);
    /// a name match counts when its segment's cue TRACK is `segment` (`None`:
    /// it has no segment row). The virtual tracks of an image sit together in
    /// the Folder axis, by (disc, cue TRACK).
    fn resolve_locator_at(&self, key: &str, segment: Option<u8>) -> Option<TrackId> {
        self.locate(key, segment)
    }

    fn segment(&self, id: TrackId) -> Option<Segment> {
        match self.find_segment(id) {
            SegLookup::Segment(s) => Some(s),
            SegLookup::Whole | SegLookup::Damaged => None,
        }
    }

    fn track_uid(&self, id: TrackId) -> Option<Uid> {
        self.opt_u32(self.sec.uids, id)
    }

    /// Binary search of `UID_INDEX` through `UIDS`. A hit counts only when
    /// the index neighbours' uids are strictly below / above it, so a
    /// duplicated or rewritten uid (in either section) yields `None`, never
    /// another track.
    fn id_for_uid(&self, uid: Uid) -> Option<TrackId> {
        if !self.sec.uid_index.present() || uid == 0 {
            return None;
        }
        let n = self.h.track_count;
        let uid_at = |k: u32| self.track_uid(self.id_at(self.sec.uid_index, k).ok()?);
        let (mut lo, mut hi) = (0u32, n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let tid = self.id_at(self.sec.uid_index, mid).ok()?;
            match self.track_uid(tid)?.cmp(&uid) {
                Ordering::Equal => {
                    let below = mid == 0 || uid_at(mid - 1)? < uid;
                    let above = mid + 1 >= n || uid_at(mid + 1)? > uid;
                    return (below && above).then_some(tid);
                }
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
            }
        }
        None
    }

    fn audio_key(&self, id: TrackId) -> Option<AudioKey> {
        let mut b = [0u8; 8];
        self.row(self.sec.audio_keys, id, 8, &mut b).ok()?;
        Some(u64::from_le_bytes(b))
            .filter(|&k| k != 0)
            .map(AudioKey)
    }

    fn album_uid(&self, album: AlbumId) -> Option<Uid> {
        self.opt_u32(self.sec.album_uids, album)
    }

    fn album_is_compilation(&self, id: AlbumId) -> bool {
        let mut b = [0u8; 1];
        // Absent section or out-of-range id -> Err -> false (no flag).
        self.row(self.sec.album_flags, id, 1, &mut b).is_ok() && (b[0] & 1) != 0
    }

    /// Linear scan of `ALBUM_UIDS` (one `u32` per album, in album order): the
    /// first album whose stored uid equals `uid`. There is no sorted album
    /// uid-index — the track `id_for_uid` binary-searches `UID_INDEX`, but
    /// albums have no such section — so this is O(album_count). Album counts
    /// are small (hundreds to low thousands), so a scan is fine. A `0`/`NO_UID`
    /// query, or a source without an `ALBUM_UIDS` section, is `None`; stored
    /// `0`s never match a non-zero query ([`album_uid`](Self::album_uid) filters
    /// them), so they read as no-match.
    fn album_id_for_uid(&self, uid: Uid) -> Option<AlbumId> {
        if !self.sec.album_uids.present() || uid == 0 {
            return None;
        }
        (0..self.h.album_count).find(|&album| self.album_uid(album) == Some(uid))
    }

    fn mbid(&self, id: TrackId) -> Option<Mbid> {
        self.sparse_mbid(self.sec.track_mbids, id)
    }

    fn album_mbid(&self, album: AlbumId) -> Option<Mbid> {
        self.sparse_mbid(self.sec.album_mbids, album)
    }

    fn loudness(&self, id: TrackId) -> Option<LoudnessRec> {
        // One row read for the flag bit, not a full `track()` decode (which resolves the
        // title StrRef and can trigger a RATES binary search) just to test one flag.
        if self.track_album_flags(id).ok()?.1 & FLAG_HAS_LOUDNESS == 0 {
            return None;
        }
        let mut r = [0u8; MAX_ROW];
        if !self
            .sparse_find(self.sec.loudness, loudness_row(self.w), id, &mut r)
            .ok()?
        {
            return None;
        }
        let v = |k: usize| f32::from(le_u16(&r, self.w + 2 * k) as i16) / 100.0;
        Some(LoudnessRec {
            integrated_lufs: v(0),
            lra: v(1),
            true_peak_dbtp: v(2),
            plr: v(3),
            dr: v(4),
        })
    }

    fn side_file_count(&self, album: AlbumId) -> u32 {
        self.side_range(album).map_or(0, |(_, n)| n)
    }

    fn side_file(&self, album: AlbumId, i: u32) -> Result<SideFileRec, CatalogError> {
        let (first, count) = self.side_range(album)?;
        if i >= count {
            return Err(CatalogError::OutOfRange);
        }
        let rec = self.side_at(first.checked_add(i).ok_or(CatalogError::Corrupt)?)?;
        if rec.album != album {
            return Err(CatalogError::Corrupt);
        }
        Ok(rec)
    }

    /// Scans the track's album's side files (bounded by the section's rows).
    fn lyrics_for(&self, id: TrackId) -> Option<SideFileRec> {
        let album = self.track(id).ok()?.album;
        let (first, count) = self.side_range(album).ok()?;
        let rows = self.sec.side_files.len / side_row(self.w) as u32;
        let end = first.saturating_add(count).min(rows);
        (first..end).find_map(|idx| {
            let rec = self.side_at(idx).ok()?;
            let ours = rec.album == album
                && matches!(rec.detail, SideDetail::Lyrics { track: Some(t), .. } if t == id);
            ours.then_some(rec)
        })
    }

    fn ghost_count(&self) -> u32 {
        self.sec.ghosts.len / ghost_row(self.w) as u32
    }

    fn ghost(&self, i: u32) -> Result<GhostRec, CatalogError> {
        let (w, c) = (self.w, ghost_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        self.row(self.sec.ghosts, i, ghost_row(w), &mut r)?;
        let folder = self.opt_id(get_id(&r[12..], w));
        if folder != NO_FOLDER && folder >= self.h.folder_count {
            return Err(CatalogError::Corrupt);
        }
        Ok(GhostRec {
            uid: le_u32(&r, 0),
            audio_key: AudioKey(le_u64(&r, 4)),
            folder,
            name: self.str_ref(&r[c.name..])?,
            last_seen_s: le_u32(&r, c.last_seen),
            reason: GhostReason::from_u8(r[c.reason]).ok_or(CatalogError::Corrupt)?,
            title: self.str_ref(&r[c.title..])?,
            artist: self.str_ref(&r[c.artist..])?,
            album: self.str_ref(&r[c.album..])?,
        })
    }

    fn journal_len(&self) -> u32 {
        self.sec.journal.len / JOURNAL_ROW as u32
    }

    fn journal_entry(&self, i: u32) -> Result<JournalRec, CatalogError> {
        let mut r = [0u8; JOURNAL_ROW];
        self.row(self.sec.journal, i, JOURNAL_ROW, &mut r)?;
        Ok(JournalRec {
            old: self.str_ref(&r[..5])?,
            new: self.str_ref(&r[5..])?,
        })
    }

    fn playlist_name(&self, p: PlaylistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let (name, _, _) = self.playlist_entry(p)?;
        self.resolve_str(name, buf)
    }

    fn playlist_len(&self, p: PlaylistId) -> u32 {
        self.playlist_entry(p).map_or(0, |(_, n, _)| n)
    }

    fn playlist_track(&self, p: PlaylistId, i: u32) -> Result<TrackId, CatalogError> {
        let (_, count, run) = self.playlist_entry(p)?;
        if i >= count {
            return Err(CatalogError::OutOfRange);
        }
        // `run` is section-relative; the id must lie inside the section.
        let at = u64::from(run) + u64::from(i) * self.w as u64;
        if at + self.w as u64 > u64::from(self.sec.playlists.len) {
            return Err(CatalogError::Corrupt);
        }
        let mut b = [0u8; 4];
        self.read_at(u64::from(self.sec.playlists.off) + at, &mut b[..self.w])?;
        Ok(get_id(&b, self.w))
    }
}

impl<S: soul_audio_catalog::Invalidate> soul_audio_catalog::Invalidate for IndexReader<S> {
    fn invalidate_all(&mut self) {
        self.src.get_mut().invalidate_all();
    }
    fn invalidate_range(&mut self, lo: u64, hi: u64) {
        self.src.get_mut().invalidate_range(lo, hi);
    }
}
