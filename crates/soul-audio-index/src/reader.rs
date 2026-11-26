//! The v9 no-alloc reader.

use core::cell::RefCell;
use core::cmp::Ordering;

use embedded_io::SeekFrom;
use soul_audio_catalog::{
    AlbumId, AlbumRec, ArtistId, BrowseAxis, Catalog, CatalogError, DiscRec, FolderId, FolderRec,
    GenreId, NO_FOLDER, PackedDate, PlaylistId, StrRef, TrackId, TrackRec,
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
            _ => return None,
        };
        s.present().then_some(s)
    }
}

/// Reads a baked `.soulidx` over any seekable byte source. No heap allocation.
pub struct IndexReader<S> {
    src: RefCell<S>,
    h: Header,
    sec: Sections,
    w: usize,
    version: Option<u16>,
}

impl<S: SeekSource> IndexReader<S> {
    /// Open a reader. A short/garbled source, another version, or a v9 file
    /// missing a required section reads as an empty catalog (never a panic).
    pub fn new(src: S) -> Self {
        let mut r = Self {
            src: RefCell::new(src),
            h: Header::default(),
            sec: Sections::default(),
            w: 2,
            version: None,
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
        let mut sec = Sections::default();
        for i in 0..h.dir_count {
            let mut e = [0u8; DIR_ENTRY_SIZE];
            if r.read_at(h.dir_off + i * DIR_ENTRY_SIZE as u32, &mut e)
                .is_err()
            {
                return r;
            }
            sec.set(DirEntry::decode(&e));
        }
        let needs = |count: u32, s: Sec| count == 0 || s.present();
        let complete = needs(h.track_count, sec.tracks)
            && needs(h.album_count, sec.albums)
            && needs(h.artist_count, sec.artists)
            && needs(h.genre_count, sec.genres)
            && needs(h.folder_count, sec.folders)
            && needs(h.track_count, sec.orders)
            && needs(h.folder_count, sec.folder_loc)
            && needs(h.disc_count, sec.discs);
        if !complete {
            return r;
        }
        r.h = h;
        r.sec = sec;
        r.w = usize::from(h.id_width);
        r.version = Some(FORMAT_V9);
        r
    }

    pub fn format_version(&self) -> Option<u16> {
        self.version
    }

    pub fn is_current(&self) -> bool {
        self.version == Some(FORMAT_V9)
    }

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

    fn read_at(&self, off: u32, buf: &mut [u8]) -> Result<(), CatalogError> {
        let mut src = self.src.borrow_mut();
        src.seek(SeekFrom::Start(u64::from(off)))
            .map_err(|_| CatalogError::Io)?;
        src.read_exact(buf).map_err(|_| CatalogError::Io)
    }

    /// Row `idx` of `size` bytes from section `s` into `buf[..size]`.
    fn row(&self, s: Sec, idx: u32, size: usize, buf: &mut [u8]) -> Result<(), CatalogError> {
        let start = u64::from(idx) * size as u64;
        if start + size as u64 > u64::from(s.len) {
            return Err(CatalogError::OutOfRange);
        }
        self.read_at(s.off + start as u32, &mut buf[..size])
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
        let mut n = [0u8; 2];
        let at = self
            .h
            .heap_off
            .checked_add(off)
            .ok_or(CatalogError::Corrupt)?;
        self.read_at(at, &mut n)?;
        Ok(StrRef {
            off: off + 2,
            len: u16::from_le_bytes(n),
        })
    }

    /// Binary search a sparse section of `row`-byte rows keyed by a leading
    /// w-byte id; fills `buf[..row]` on a hit.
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
        let (mut lo, mut hi) = (0u32, s.len / row as u32);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            self.row(s, mid, row, buf)?;
            match get_id(buf, self.w).cmp(&id) {
                Ordering::Equal => return Ok(true),
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
            }
        }
        Ok(false)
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

    fn resolve_str(&self, s: StrRef, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let len = usize::from(s.len);
        if len > buf.len() {
            return Err(CatalogError::Truncated);
        }
        if u64::from(s.off) + len as u64 > u64::from(self.h.heap_len) {
            return Err(CatalogError::Corrupt);
        }
        if len > 0 {
            self.read_at(self.h.heap_off + s.off, &mut buf[..len])?;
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
            BrowseAxis::Title => 0,
            BrowseAxis::Album => 1,
            BrowseAxis::Folder => 2,
            BrowseAxis::Genre => 3,
        };
        self.id_at(self.sec.orders, slot * self.h.track_count + i)
    }

    fn album_track(&self, album: AlbumId, i: u32) -> Result<TrackId, CatalogError> {
        let a = self.album(album)?;
        if i >= a.track_count {
            return Err(CatalogError::OutOfRange);
        }
        Ok(a.first_track + i)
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
        const MAX_DEPTH: usize = 64;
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
        let (mut end, mut written) = (total, 0usize);
        cur = id;
        loop {
            let f = self.folder(cur)?;
            if f.name.len > 0 {
                let start = end - usize::from(f.name.len);
                self.resolve_str(f.name, &mut buf[start..end])?;
                written += 1;
                end = start;
                if written < parts {
                    end -= 1;
                    buf[end] = b'/';
                }
            }
            if f.parent == NO_FOLDER {
                break;
            }
            cur = f.parent;
        }
        Ok(total)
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
        self.row(
            self.sec.discs,
            le_u32(&ar, c.first_disc) + u32::from(n) - 1,
            DISC_ROW,
            &mut r,
        )?;
        Ok(DiscRec {
            album,
            disc_no: u16::from(r[0]),
            subtitle: self.str_ref(&r[1..])?,
        })
    }

    fn resolve_locator(&self, key: &str) -> Option<TrackId> {
        let q = key.as_bytes();
        let (qdir, qname) = match q.iter().rposition(|&b| b == b'/') {
            Some(i) => (&q[..i], &q[i + 1..]),
            None => (&q[..0], q),
        };
        let mut path = [0u8; 1024];
        let (mut lo, mut hi, mut found) = (0u32, self.h.folder_count, None);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let fid = self.id_at(self.sec.folder_loc, mid).ok()?;
            let n = self.folder_path(fid, &mut path).ok()?;
            match cmp_norm(qdir, &path[..n]) {
                Ordering::Equal => {
                    found = Some(fid);
                    break;
                }
                Ordering::Less => hi = mid,
                Ordering::Greater => lo = mid + 1,
            }
        }
        let fid = found?;
        let count = self.folder(fid).ok()?.track_count;
        let first = self.folder_first(fid).ok()?;
        let mut name = [0u8; 512];
        for i in first..first + count {
            let tid = self.order(BrowseAxis::Folder, i).ok()?;
            let n = self.file_name(tid, &mut name).ok()?;
            if cmp_norm(qname, &name[..n]) == Ordering::Equal {
                return Some(tid);
            }
        }
        None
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
        let mut b = [0u8; 4];
        self.read_at(
            self.sec.playlists.off + run + i * self.w as u32,
            &mut b[..self.w],
        )?;
        Ok(get_id(&b, self.w))
    }
}
