// The crate is `no_std` outside tests; the baker is std-only.
use std::prelude::rust_2024::*;
use std::vec;

use std::collections::HashMap;
use std::io::{self, Write};

use soul_audio_catalog::NO_FOLDER;

use super::heap::Heap;
use super::order::{self, Orders};
use super::{BakeError, CatalogInput, sort_of};
use crate::layout::*;
use crate::names::{self, NameTemplate};

type Ref = (u32, u8);

fn bad(what: &'static str, index: usize, value: u32) -> BakeError {
    BakeError::BadRef { what, index, value }
}

fn validate(input: &CatalogInput) -> Result<(), BakeError> {
    let (na, nar, ng, nf, n) = (
        input.albums.len(),
        input.artists.len(),
        input.genres.len(),
        input.folders.len(),
        input.tracks.len(),
    );
    if ng > 65_535 {
        return Err(BakeError::TooManyEntities {
            what: "genres",
            count: ng,
        });
    }
    let chk = |ok: bool, what, i, v| if ok { Ok(()) } else { Err(bad(what, i, v)) };
    for (i, t) in input.tracks.iter().enumerate() {
        chk((t.artist as usize) < nar, "track.artist", i, t.artist)?;
        chk((t.album as usize) < na, "track.album", i, t.album)?;
        chk((t.genre as usize) < ng, "track.genre", i, t.genre)?;
        chk((t.folder as usize) < nf, "track.folder", i, t.folder)?;
        if t.disc_no > 255 {
            return Err(BakeError::FieldOverflow {
                what: "track.disc_no",
                index: i,
                value: t.disc_no.into(),
            });
        }
    }
    for (i, a) in input.albums.iter().enumerate() {
        chk(
            (a.album_artist as usize) < nar,
            "album.album_artist",
            i,
            a.album_artist,
        )?;
        chk((a.folder as usize) < nf, "album.folder", i, a.folder)?;
        if a.disc_count > 255 {
            return Err(BakeError::FieldOverflow {
                what: "album.disc_count",
                index: i,
                value: a.disc_count.into(),
            });
        }
    }
    // A subtitle on a disc beyond the album's disc count would have no DISCS
    // row to live in: refuse rather than drop it.
    for (i, t) in input.tracks.iter().enumerate() {
        let discs = input.albums[t.album as usize].disc_count.max(1);
        if !t.disc_subtitle.is_empty() && t.disc_no > discs {
            return Err(BakeError::FieldOverflow {
                what: "track.disc_no (subtitled disc beyond album.disc_count)",
                index: i,
                value: t.disc_no.into(),
            });
        }
    }
    for (i, f) in input.folders.iter().enumerate() {
        let ok = f.parent == NO_FOLDER || ((f.parent as usize) < nf && f.parent as usize != i);
        chk(ok, "folder.parent", i, f.parent)?;
    }
    for (p, pl) in input.playlists.iter().enumerate() {
        for &t in &pl.tracks {
            chk((t as usize) < n, "playlist.track", p, t)?;
        }
    }
    Ok(())
}

/// The leaf a folder stores: its path minus the parent's path and `/`.
fn leaf(input: &CatalogInput, f: usize) -> Result<&str, BakeError> {
    let fi = &input.folders[f];
    if fi.parent == NO_FOLDER {
        return Ok(&fi.path);
    }
    let parent = &input.folders[fi.parent as usize].path;
    if parent.is_empty() {
        return Ok(&fi.path);
    }
    fi.path
        .strip_prefix(parent.as_str())
        .and_then(|r| r.strip_prefix('/'))
        .ok_or_else(|| bad("folder.path (not under its parent)", f, fi.parent))
}

fn u32_of(v: u64) -> Result<u32, BakeError> {
    u32::try_from(v).map_err(|_| BakeError::FileTooLarge { len: v })
}

pub(crate) struct Plan<'a> {
    input: &'a CatalogInput,
    art: &'a [u32],
    w: usize,
    o: Orders,
    heap: Heap,
    titles: Vec<Ref>,
    name_tpl: Vec<(u8, u8)>,
    literals: Vec<(u32, Ref)>,
    rates: Vec<(u32, u32)>,
    album_titles: Vec<Ref>,
    artist_names: Vec<Ref>,
    artist_sorts: Vec<Ref>,
    genre_names: Vec<Ref>,
    leaves: Vec<Ref>,
    album_first: Vec<u32>,
    album_len: Vec<u32>,
    first_disc: Vec<u32>,
    discs: Vec<(u8, Ref)>,
    folder_first: Vec<u32>,
    folder_len: Vec<u32>,
    folder_loc: Vec<u32>,
    playlist_names: Vec<Ref>,
    dir: Vec<DirEntry>,
    heap_off: u32,
    file_len: u64,
}

impl<'a> Plan<'a> {
    pub(crate) fn new(input: &'a CatalogInput, art: &'a [u32]) -> Result<Self, BakeError> {
        validate(input)?;
        let n = input.tracks.len();
        let max = n
            .max(input.albums.len())
            .max(input.artists.len())
            .max(input.folders.len());
        let w = width_for(u32::try_from(max).unwrap_or(u32::MAX)).ok_or(
            BakeError::TooManyEntities {
                what: "tracks/albums/artists/folders",
                count: max,
            },
        )?;
        let o = order::compute(input);
        let mut heap = Heap::default();
        // Titles first, in record order: a screen of rows reads one heap span.
        let mut titles = Vec::with_capacity(n);
        for &i in &o.aat {
            titles.push(heap.add(&input.tracks[i as usize].title)?);
        }
        let album_titles = input
            .albums
            .iter()
            .map(|a| heap.add_shared(&a.title))
            .collect::<Result<Vec<_>, _>>()?;
        let artist_names = input
            .artists
            .iter()
            .map(|a| heap.add_shared(a))
            .collect::<Result<Vec<_>, _>>()?;
        let artist_sorts = (0..input.artists.len())
            .map(|i| heap.add_shared(sort_of(input, i)))
            .collect::<Result<Vec<_>, _>>()?;
        let genre_names = input
            .genres
            .iter()
            .map(|g| heap.add_shared(g))
            .collect::<Result<Vec<_>, _>>()?;
        let mut leaves = Vec::with_capacity(input.folders.len());
        for f in 0..input.folders.len() {
            leaves.push(heap.add_shared(leaf(input, f)?)?);
        }
        let (mut name_tpl, mut literals, mut rates) =
            (Vec::with_capacity(n), Vec::new(), Vec::new());
        for (tid, &i) in o.aat.iter().enumerate() {
            let t = &input.tracks[i as usize];
            let dc = input.albums[t.album as usize].disc_count.max(1);
            let (tpl, codec) =
                names::choose_template(&t.file_name, t.disc_no, dc, t.track_no, &t.title);
            if tpl == NameTemplate::Literal {
                literals.push((tid as u32, heap.add(&t.file_name)?));
            }
            name_tpl.push((tpl as u8, codec));
            if rate_code(t.sample_rate) == RATE_EXOTIC {
                rates.push((tid as u32, t.sample_rate));
            }
        }
        let na = input.albums.len();
        let (mut album_first, mut album_len) = (vec![0u32; na], vec![0u32; na]);
        for (tid, &i) in o.aat.iter().enumerate() {
            let a = input.tracks[i as usize].album as usize;
            if album_len[a] == 0 {
                album_first[a] = tid as u32;
            }
            album_len[a] += 1;
        }
        let mut subs: HashMap<(u32, u16), &str> = HashMap::new();
        for t in &input.tracks {
            if !t.disc_subtitle.is_empty() {
                subs.entry((t.album, t.disc_no)).or_insert(&t.disc_subtitle);
            }
        }
        let (mut first_disc, mut discs) = (Vec::with_capacity(na), Vec::new());
        for (a, m) in input.albums.iter().enumerate() {
            first_disc.push(discs.len() as u32);
            for d in 1..=m.disc_count.max(1) {
                let sub = subs.get(&(a as u32, d)).copied().unwrap_or("");
                discs.push((d as u8, heap.add_shared(sub)?));
            }
        }
        let nf = input.folders.len();
        let (mut folder_first, mut folder_len) = (vec![0u32; nf], vec![0u32; nf]);
        for (pos, &tid) in o.folder.iter().enumerate() {
            let f = input.tracks[o.aat[tid as usize] as usize].folder as usize;
            if folder_len[f] == 0 {
                folder_first[f] = pos as u32;
            }
            folder_len[f] += 1;
        }
        let folder_loc = order::folder_locator(input);
        let playlist_names = input
            .playlists
            .iter()
            .map(|p| heap.add(&p.name))
            .collect::<Result<Vec<_>, _>>()?;
        let heap_len = heap.len_checked()?;

        let n64 = n as u64;
        let pl_tracks: u64 = input.playlists.iter().map(|p| p.tracks.len() as u64).sum();
        let mut secs: Vec<(u16, u64)> = vec![
            (tag::TRACKS, n64 * track_row(w) as u64),
            (tag::ALBUMS, na as u64 * album_row(w) as u64),
            (tag::DISCS, discs.len() as u64 * DISC_ROW as u64),
            (tag::ARTISTS, input.artists.len() as u64 * ARTIST_ROW as u64),
            (tag::GENRES, input.genres.len() as u64 * GENRE_ROW as u64),
            (tag::FOLDERS, nf as u64 * folder_row(w) as u64),
            (tag::ORDERS, (ORDER_AXES as u64) * n64 * w as u64),
            (tag::FOLDER_LOCATOR, nf as u64 * w as u64),
        ];
        if !input.playlists.is_empty() {
            secs.push((
                tag::PLAYLISTS,
                input.playlists.len() as u64 * PLAYLIST_DIR_ROW as u64 + pl_tracks * w as u64,
            ));
        }
        if !literals.is_empty() {
            secs.push((
                tag::LITERAL_NAMES,
                literals.len() as u64 * literal_row(w) as u64,
            ));
        }
        if !rates.is_empty() {
            secs.push((tag::RATES, rates.len() as u64 * rate_row(w) as u64));
        }
        let mut off = (HEADER_SIZE + secs.len() * DIR_ENTRY_SIZE) as u64;
        let mut dir = Vec::with_capacity(secs.len());
        for (tag, len) in secs {
            dir.push(DirEntry {
                tag,
                flags: 0,
                off: u32_of(off)?,
                len: u32_of(len)?,
            });
            off += len;
        }
        let heap_off = u32_of(off)?;
        let file_len = off + u64::from(heap_len);
        u32_of(file_len)?;
        Ok(Plan {
            input,
            art,
            w,
            o,
            heap,
            titles,
            name_tpl,
            literals,
            rates,
            album_titles,
            artist_names,
            artist_sorts,
            genre_names,
            leaves,
            album_first,
            album_len,
            first_disc,
            discs,
            folder_first,
            folder_len,
            folder_loc,
            playlist_names,
            dir,
            heap_off,
            file_len,
        })
    }

    pub(crate) fn file_len(&self) -> u64 {
        self.file_len
    }

    fn header(&self) -> Header {
        Header {
            flags: 0,
            id_width: self.w as u8,
            off_width: 4,
            track_count: self.input.tracks.len() as u32,
            album_count: self.input.albums.len() as u32,
            artist_count: self.input.artists.len() as u32,
            genre_count: self.input.genres.len() as u32,
            folder_count: self.input.folders.len() as u32,
            playlist_count: self.input.playlists.len() as u32,
            source_uid: self.input.source_uid,
            heap_off: self.heap_off,
            heap_len: self.heap.bytes.len() as u32,
            dir_off: HEADER_SIZE as u32,
            dir_count: self.dir.len() as u32,
            disc_count: self.discs.len() as u32,
        }
    }

    pub(crate) fn write_to<W: Write>(&self, out: &mut W) -> io::Result<()> {
        out.write_all(&self.header().encode())?;
        for e in &self.dir {
            out.write_all(&e.encode())?;
        }
        for e in &self.dir {
            match e.tag {
                tag::TRACKS => self.tracks(out)?,
                tag::ALBUMS => self.albums(out)?,
                tag::DISCS => {
                    for &(d, (off, l)) in &self.discs {
                        let mut r = [0u8; DISC_ROW];
                        r[0] = d;
                        put_str5(&mut r[1..], off, l);
                        out.write_all(&r)?;
                    }
                }
                tag::ARTISTS => {
                    for (&(no, nl), &(so, sl)) in self.artist_names.iter().zip(&self.artist_sorts) {
                        let mut r = [0u8; ARTIST_ROW];
                        put_str5(&mut r[..5], no, nl);
                        put_str5(&mut r[5..], so, sl);
                        out.write_all(&r)?;
                    }
                }
                tag::GENRES => {
                    for &(off, l) in &self.genre_names {
                        let mut r = [0u8; GENRE_ROW];
                        put_str5(&mut r, off, l);
                        out.write_all(&r)?;
                    }
                }
                tag::FOLDERS => self.folders(out)?,
                tag::ORDERS => {
                    for axis in [&self.o.title, &self.o.album, &self.o.folder, &self.o.genre] {
                        self.ids(out, axis)?;
                    }
                }
                tag::FOLDER_LOCATOR => self.ids(out, &self.folder_loc)?,
                tag::PLAYLISTS => self.playlists(out)?,
                tag::LITERAL_NAMES => {
                    for &(tid, (off, l)) in &self.literals {
                        let mut r = [0u8; MAX_ROW];
                        put_id(&mut r, self.w, tid);
                        put_str5(&mut r[self.w..], off, l);
                        out.write_all(&r[..literal_row(self.w)])?;
                    }
                }
                tag::RATES => {
                    for &(tid, hz) in &self.rates {
                        let mut r = [0u8; MAX_ROW];
                        put_id(&mut r, self.w, tid);
                        r[self.w..self.w + 4].copy_from_slice(&hz.to_le_bytes());
                        out.write_all(&r[..rate_row(self.w)])?;
                    }
                }
                _ => unreachable!("only planned sections are in the directory"),
            }
        }
        out.write_all(&self.heap.bytes)
    }

    fn ids<W: Write>(&self, out: &mut W, ids: &[u32]) -> io::Result<()> {
        let mut b = [0u8; 4];
        for &id in ids {
            put_id(&mut b, self.w, id);
            out.write_all(&b[..self.w])?;
        }
        Ok(())
    }

    fn tracks<W: Write>(&self, out: &mut W) -> io::Result<()> {
        let (w, c) = (self.w, track_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        for (tid, &i) in self.o.aat.iter().enumerate() {
            let t = &self.input.tracks[i as usize];
            let row = &mut r[..track_row(w)];
            row.fill(0);
            let (off, l) = self.titles[tid];
            put_str5(&mut row[..5], off, l);
            let (tpl, codec) = self.name_tpl[tid];
            row[c.name_tpl] = tpl;
            put_id(&mut row[c.album..], w, t.album);
            put_id(&mut row[c.artist..], w, t.artist);
            put_id(&mut row[c.folder..], w, t.folder);
            row[c.genre..c.genre + 2].copy_from_slice(&(t.genre as u16).to_le_bytes());
            row[c.disc] = t.disc_no as u8;
            row[c.track_no..c.track_no + 2].copy_from_slice(&t.track_no.to_le_bytes());
            row[c.duration..c.duration + 4].copy_from_slice(&t.duration_ms.to_le_bytes());
            row[c.rate] = rate_code(t.sample_rate);
            row[c.depth_ch] = depth_ch_code(t.bits_per_sample, t.channels);
            row[c.codec] = codec;
            row[c.flags] = t.flags;
            out.write_all(row)?;
        }
        Ok(())
    }

    fn albums<W: Write>(&self, out: &mut W) -> io::Result<()> {
        let (w, c) = (self.w, album_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        for (a, m) in self.input.albums.iter().enumerate() {
            let row = &mut r[..album_row(w)];
            row.fill(0);
            let (off, l) = self.album_titles[a];
            put_str5(&mut row[..5], off, l);
            put_id(&mut row[c.album_artist..], w, m.album_artist);
            row[c.original..c.original + 4].copy_from_slice(&m.original_date.0.to_le_bytes());
            row[c.release..c.release + 4].copy_from_slice(&m.release_date.0.to_le_bytes());
            put_id(&mut row[c.folder..], w, m.folder);
            let art = self.art.get(a).copied().unwrap_or(0);
            row[c.art_id..c.art_id + 4].copy_from_slice(&art.to_le_bytes());
            put_id(&mut row[c.first_track..], w, self.album_first[a]);
            row[c.track_count..c.track_count + 4].copy_from_slice(&self.album_len[a].to_le_bytes());
            row[c.disc_count] = m.disc_count.max(1) as u8;
            row[c.first_disc..c.first_disc + 4].copy_from_slice(&self.first_disc[a].to_le_bytes());
            // first_side / side_count: Task 8.
            out.write_all(row)?;
        }
        Ok(())
    }

    fn folders<W: Write>(&self, out: &mut W) -> io::Result<()> {
        let (w, c) = (self.w, folder_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        for (f, fi) in self.input.folders.iter().enumerate() {
            let row = &mut r[..folder_row(w)];
            let parent = if fi.parent == NO_FOLDER {
                id_none(w)
            } else {
                fi.parent
            };
            put_id(row, w, parent);
            let (off, l) = self.leaves[f];
            put_str5(&mut row[c.leaf..], off, l);
            row[c.first..c.first + 4].copy_from_slice(&self.folder_first[f].to_le_bytes());
            row[c.count..c.count + 4].copy_from_slice(&self.folder_len[f].to_le_bytes());
            out.write_all(row)?;
        }
        Ok(())
    }

    fn playlists<W: Write>(&self, out: &mut W) -> io::Result<()> {
        let np = self.input.playlists.len();
        let mut run = (np * PLAYLIST_DIR_ROW) as u32;
        for (p, pl) in self.input.playlists.iter().enumerate() {
            let mut r = [0u8; PLAYLIST_DIR_ROW];
            let (off, l) = self.playlist_names[p];
            put_str5(&mut r[..5], off, l);
            r[5..9].copy_from_slice(&(pl.tracks.len() as u32).to_le_bytes());
            r[9..13].copy_from_slice(&run.to_le_bytes());
            out.write_all(&r)?;
            run += (pl.tracks.len() * self.w) as u32;
        }
        for pl in &self.input.playlists {
            let ids: Vec<u32> = pl
                .tracks
                .iter()
                .map(|&i| self.o.id_of[i as usize])
                .collect();
            self.ids(out, &ids)?;
        }
        Ok(())
    }
}
