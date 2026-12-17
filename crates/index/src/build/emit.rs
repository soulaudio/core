// The crate is `no_std` outside tests; the baker is std-only.
use std::prelude::rust_2024::*;
use std::vec;

use std::collections::HashMap;
use std::io::{self, Write};

use soul_audio_catalog::{
    FLAG_HAS_LOUDNESS, FLAG_SEGMENTED, InfoKind, Mbid, NO_FOLDER, SideDetail, SideKind,
};

use super::heap::Heap;
use super::order::{self, Orders};
use super::{BakeError, CatalogInput, JOURNAL_CAP, SegmentInput, SideFileInput, sort_of};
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
    for (i, sf) in input.side_files.iter().enumerate() {
        chk((sf.album as usize) < na, "side.album", i, sf.album)?;
        let matches = match sf.detail {
            SideDetail::None => true,
            SideDetail::Image { .. } => sf.kind == SideKind::Image,
            SideDetail::Pdf { .. } => sf.kind == SideKind::Pdf,
            SideDetail::Info(InfoKind::CueImage) => {
                return Err(bad(
                    "side.cue_image (Info(CueImage) without its tracks: use SideDetail::CueImage)",
                    i,
                    sf.kind as u32,
                ));
            }
            SideDetail::Info(_) => sf.kind == SideKind::Info,
            SideDetail::CueImage { first_track, count } => {
                chk(
                    (first_track as usize) < n && count > 0,
                    "side.cue_image (first_track / count)",
                    i,
                    first_track,
                )?;
                sf.kind == SideKind::Info
            }
            SideDetail::Lyrics { track, .. } => {
                if let Some(t) = track {
                    chk((t as usize) < n, "side.lyrics_track", i, t)?;
                }
                sf.kind == SideKind::Lyrics
            }
        };
        chk(
            matches,
            "side.detail (does not match kind)",
            i,
            sf.kind as u32,
        )?;
        if sf.size >= 1 << 40 {
            return Err(BakeError::FieldOverflow {
                what: "side.size",
                index: i,
                value: sf.size,
            });
        }
    }
    for (i, g) in input.ghosts.iter().enumerate() {
        let ok = g.folder == NO_FOLDER || (g.folder as usize) < nf;
        chk(ok, "ghost.folder", i, g.folder)?;
    }
    // One uid namespace for live tracks and ghosts (a ghost is a track that
    // may come back); album uids are their own namespace.
    let mut seen = std::collections::HashSet::with_capacity(n + input.ghosts.len());
    if input.tracks.iter().any(|t| t.uid != 0) {
        for (i, t) in input.tracks.iter().enumerate() {
            if t.uid == 0 {
                return Err(bad("track.uid (0 while other tracks have uids)", i, 0));
            }
            if !seen.insert(t.uid) {
                return Err(BakeError::DuplicateUid { uid: t.uid });
            }
        }
    }
    for (i, g) in input.ghosts.iter().enumerate() {
        if g.uid == 0 {
            return Err(bad("ghost.uid (0)", i, 0));
        }
        if !seen.insert(g.uid) {
            return Err(BakeError::DuplicateUid { uid: g.uid });
        }
    }
    let mut album_uids = std::collections::HashSet::new();
    for (i, a) in input.albums.iter().enumerate() {
        if a.uid != 0 && !album_uids.insert(a.uid) {
            return Err(bad("album.uid (duplicate)", i, a.uid));
        }
    }
    // Credit / genre lists reference artist and genre entities by index; an
    // out-of-range reference would bake a corrupt row, so refuse it here.
    for (i, list) in input.track_credits.iter().enumerate() {
        for c in list {
            chk(
                (c.artist as usize) < nar,
                "track_credit.artist",
                i,
                c.artist,
            )?;
        }
    }
    for (i, list) in input.album_credits.iter().enumerate() {
        for c in list {
            chk(
                (c.artist as usize) < nar,
                "album_credit.artist",
                i,
                c.artist,
            )?;
        }
    }
    for (i, list) in input.track_genres.iter().enumerate() {
        for &g in list {
            chk((g as usize) < ng, "track_genre", i, g)?;
        }
    }
    validate_segments(input)
}

/// Each segment's own range and cue, then each image's table: sorted by
/// start sample, the cue TRACK numbers strictly rise and no segment reaches
/// into the next (only the last may run to the end of the file); and no
/// whole-file track shares an image's folder + name.
fn validate_segments(input: &CatalogInput) -> Result<(), BakeError> {
    let seg = |what, index| BakeError::BadSegment { what, index };
    let over = |what, index, value| BakeError::FieldOverflow { what, index, value };
    // (folder, file name) -> its virtual tracks; ordered, so the reported
    // error does not depend on hashing.
    let mut images: std::collections::BTreeMap<(u32, &str), Vec<usize>> = Default::default();
    for (i, t) in input.tracks.iter().enumerate() {
        let Some(s) = t.segment else { continue };
        if s.start_sample >= SEGMENT_SAMPLE_LIMIT {
            return Err(over("segment.start_sample", i, s.start_sample));
        }
        if s.end_sample >= SEGMENT_SAMPLE_LIMIT {
            return Err(over("segment.end_sample", i, s.end_sample));
        }
        if s.end_sample != 0 && s.end_sample <= s.start_sample {
            return Err(seg("segment.end_sample (not after start_sample)", i));
        }
        if let Some(k) = s.cue_side {
            let ok = input.side_files.get(k as usize).is_some_and(|sf| {
                sf.album == t.album && matches!(sf.detail, SideDetail::CueImage { .. })
            });
            if !ok {
                return Err(bad(
                    "segment.cue_side (not a cue-image side file of the track's album)",
                    i,
                    k,
                ));
            }
        }
        images
            .entry((t.folder, t.file_name.as_str()))
            .or_default()
            .push(i);
    }
    if images.is_empty() {
        return Ok(());
    }
    for (i, t) in input.tracks.iter().enumerate() {
        if t.segment.is_none() && images.contains_key(&(t.folder, t.file_name.as_str())) {
            return Err(seg("segment (image also a whole-file track)", i));
        }
    }
    let at = |i: usize| input.tracks[i].segment.expect("segmented");
    for members in images.values_mut() {
        members.sort_by_key(|&i| (at(i).start_sample, i));
        for p in members.windows(2) {
            let (a, b) = (at(p[0]), at(p[1]));
            if a.end_sample == 0 {
                return Err(seg(
                    "segment.end_sample (0 = to the end of the file, but a later segment follows)",
                    p[0],
                ));
            }
            if a.end_sample > b.start_sample {
                return Err(seg("segment (overlaps the previous one)", p[1]));
            }
            if a.cue_track >= b.cue_track {
                return Err(seg(
                    "segment (out of order: cue TRACK numbers must rise with the start sample)",
                    p[1],
                ));
            }
        }
    }
    Ok(())
}

/// Every `CueImage` side row names exactly the virtual tracks that point at
/// it: `count` consecutive TrackIds from `first_track`'s.
fn validate_cue_images(input: &CatalogInput, id_of: &[u32]) -> Result<(), BakeError> {
    // side row -> (lowest TrackId, highest TrackId, tracks)
    let mut runs: HashMap<u32, (u32, u32, u32)> = HashMap::new();
    for (i, t) in input.tracks.iter().enumerate() {
        if let Some(k) = t.segment.and_then(|s| s.cue_side) {
            let tid = id_of[i];
            let r = runs.entry(k).or_insert((tid, tid, 0));
            *r = (r.0.min(tid), r.1.max(tid), r.2 + 1);
        }
    }
    for (k, sf) in input.side_files.iter().enumerate() {
        if let SideDetail::CueImage { first_track, count } = sf.detail {
            let ok = runs.get(&(k as u32)).is_some_and(|&(lo, hi, c)| {
                c == u32::from(count) && lo == id_of[first_track as usize] && hi - lo + 1 == c
            });
            if !ok {
                return Err(bad(
                    "side.cue_image (does not name exactly its virtual tracks, consecutive in TrackId order)",
                    k,
                    first_track,
                ));
            }
        }
    }
    Ok(())
}

/// Sparse by-id sections are binary searched: their ids must be strictly
/// increasing (no duplicates). The plan builds them in id order; this keeps
/// that a checked invariant rather than an assumption.
fn sparse_sorted<T>(rows: &[(u32, T)], what: &'static str) -> Result<(), BakeError> {
    match rows.windows(2).position(|p| p[0].0 >= p[1].0) {
        None => Ok(()),
        Some(i) => Err(bad(what, i + 1, rows[i + 1].0)),
    }
}

/// 0.01 dB / LU fixed point, clamped to `i16`.
fn centi(v: f32) -> i16 {
    (v * 100.0)
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// `(role byte, ext u32, fmt byte)` of a side row, by kind (see `SideCols`).
fn side_codes(sf: &SideFileInput, id_of: &[u32]) -> (u8, u32, u8) {
    match (sf.kind, sf.detail) {
        (
            SideKind::Image,
            SideDetail::Image {
                format,
                width,
                height,
            },
        ) => (
            sf.role as u8,
            u32::from(width) | (u32::from(height) << 16),
            format.map_or(0, |f| f as u8),
        ),
        (SideKind::Image | SideKind::Pdf, SideDetail::Pdf { pages }) => (sf.role as u8, pages, 0),
        (SideKind::Image | SideKind::Pdf, _) => (sf.role as u8, 0, 0),
        (SideKind::Info, SideDetail::Info(k)) => (k as u8, 0, 0),
        (SideKind::Info, SideDetail::CueImage { first_track, count }) => {
            (InfoKind::CueImage as u8, id_of[first_track as usize], count)
        }
        (SideKind::Lyrics, SideDetail::Lyrics { track, flags }) => {
            (flags, track.map_or(NO_TRACK, |i| id_of[i as usize]), 0)
        }
        (SideKind::Lyrics, _) => (0, NO_TRACK, 0),
        _ => (0, 0, 0),
    }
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

/// An upper bound of the heap's length: every string the plan adds (with its
/// escape prefix), shared ones counted once per use.
fn heap_bound(input: &CatalogInput, aat: &[u32], codes: &[(NameTemplate, u8)]) -> usize {
    let sz = |s: &str| s.len() + 2;
    let tracks: usize = input
        .tracks
        .iter()
        .map(|t| sz(&t.title) + sz(&t.disc_subtitle))
        .sum();
    let literals: usize = aat
        .iter()
        .zip(codes)
        .filter(|(_, c)| c.0 == NameTemplate::Literal)
        .map(|(&i, _)| sz(&input.tracks[i as usize].file_name))
        .sum();
    let albums: usize = input.albums.iter().map(|a| sz(&a.title)).sum();
    let artists: usize = (0..input.artists.len())
        .map(|i| sz(&input.artists[i]) + sz(sort_of(input, i)))
        .sum();
    let genres: usize = input.genres.iter().map(|g| sz(g)).sum();
    let entity_keys: usize = input.artist_entity_keys.iter().map(|k| sz(k)).sum();
    let folders: usize = input.folders.iter().map(|f| sz(&f.path)).sum();
    let playlists: usize = input.playlists.iter().map(|p| sz(&p.name)).sum();
    let sides: usize = input.side_files.iter().map(|f| sz(&f.name)).sum();
    let ghosts: usize = input
        .ghosts
        .iter()
        .map(|g| sz(&g.name) + sz(&g.title) + sz(&g.artist) + sz(&g.album))
        .sum();
    let journal: usize = input.journal.iter().map(|(a, b)| sz(a) + sz(b)).sum();
    // Credit lists: the credited-name and join-phrase of every artist credit
    // (shared strings counted without dedupe, so this stays an upper bound).
    let credits: usize = input
        .track_credits
        .iter()
        .chain(input.album_credits.iter())
        .flat_map(|v| v.iter())
        .map(|c| sz(&c.credited_name) + sz(&c.join_phrase))
        .sum();
    tracks
        + literals
        + albums
        + artists
        + genres
        + entity_keys
        + folders
        + playlists
        + sides
        + ghosts
        + journal
        + credits
}

/// Each track's `(template, extension code)` in TrackId order. Matching is
/// pure, so it runs on worker threads (one scratch buffer each); the caller
/// adds the literal names to the heap in order.
fn name_codes(input: &CatalogInput, aat: &[u32]) -> Vec<(NameTemplate, u8)> {
    let mut codes = vec![(NameTemplate::Literal, 0u8); aat.len()];
    let chunk = aat.len().div_ceil(order::workers()).max(1);
    std::thread::scope(|s| {
        for (part, ids) in codes.chunks_mut(chunk).zip(aat.chunks(chunk)) {
            s.spawn(move || {
                let mut scratch = Vec::new();
                for (slot, &i) in part.iter_mut().zip(ids) {
                    let t = &input.tracks[i as usize];
                    let dc = input.albums[t.album as usize].disc_count.max(1);
                    *slot = names::choose_template_with(
                        &t.file_name,
                        t.disc_no,
                        dc,
                        t.track_no,
                        &t.title,
                        &mut scratch,
                    );
                }
            });
        }
    });
    codes
}

pub(crate) struct Plan<'a> {
    input: &'a CatalogInput,
    art: &'a [u32],
    w: usize,
    o: Orders,
    /// The string heap's bytes (its dedupe memo is dropped once planned).
    heap: Vec<u8>,
    titles: Vec<Ref>,
    /// `(template, extension code)` per TrackId.
    name_tpl: Vec<(NameTemplate, u8)>,
    literals: Vec<(u32, Ref)>,
    rates: Vec<(u32, u32)>,
    album_titles: Vec<Ref>,
    artist_names: Vec<Ref>,
    artist_sorts: Vec<Ref>,
    /// Per-artist entity-key `StrRef`, aligned to `artist_names`; empty when the
    /// input carried no keys (then the `ARTIST_ENTITY_KEYS` section is omitted).
    artist_entity_keys: Vec<Ref>,
    genre_names: Vec<Ref>,
    /// Per-track composer / comment `StrRef`, in TrackId order; present in the
    /// directory (and so written) only when at least one track carries the field.
    composers: Vec<Ref>,
    comments: Vec<Ref>,
    leaves: Vec<Ref>,
    album_first: Vec<u32>,
    album_len: Vec<u32>,
    first_disc: Vec<u32>,
    discs: Vec<(u8, Ref)>,
    folder_first: Vec<u32>,
    folder_len: Vec<u32>,
    folder_loc: Vec<u32>,
    playlist_names: Vec<Ref>,
    /// TrackIds sorted by uid; empty when the bake has no track uids.
    uid_index: Vec<u32>,
    track_mbids: Vec<(u32, [u8; 16])>,
    album_mbids: Vec<(u32, [u8; 16])>,
    loud: Vec<(u32, [i16; 5])>,
    /// `(TrackId, (segment, cue index within the album's side files or
    /// id_none))` by TrackId.
    segments: Vec<(u32, (SegmentInput, u32))>,
    /// Indices into `input.side_files`, stable-sorted by album.
    sides: Vec<usize>,
    side_names: Vec<Ref>,
    album_side_first: Vec<u32>,
    album_side_len: Vec<u32>,
    ghost_refs: Vec<[Ref; 4]>,
    journal: Vec<(Ref, Ref)>,
    // Credit/genre lists: sparse directories `(entity id, (first, count))` paired
    // with flat record runs. `first` is a record index into the matching run.
    track_credit_dir: Vec<(u32, (u32, u16))>,
    track_credit_recs: Vec<(u32, Ref, Ref, u8)>,
    album_credit_dir: Vec<(u32, (u32, u16))>,
    album_credit_recs: Vec<(u32, Ref, Ref, u8)>,
    track_genre_dir: Vec<(u32, (u32, u16))>,
    track_genre_recs: Vec<u16>,
    /// One `u8` of flags per album (bit 0 = compilation); empty when no album is
    /// flagged (the section is then omitted).
    album_flags: Vec<u8>,
    /// One `u16` of inference provenance per track, in baked TrackId order; empty
    /// when no track has a non-zero mask (the section is then omitted).
    track_provenance: Vec<u16>,
    /// One `u16` of inference confidence per track, in baked TrackId order; empty
    /// when no track has a non-zero mask (the section is then omitted).
    track_confidence: Vec<u16>,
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
        validate_cue_images(input, &o.id_of)?;
        let codes = name_codes(input, &o.aat);
        // One heap allocation, sized to an upper bound (shared strings counted
        // without dedupe): no doubling slack and no realloc copy at 1M tracks.
        let mut heap = Heap::with_capacity(heap_bound(input, &o.aat, &codes));
        // Titles first, in record order: a screen of rows reads one heap span.
        let mut titles = Vec::with_capacity(n);
        for &i in &o.aat {
            titles.push(heap.add(&input.tracks[i as usize].title)?);
        }
        // Per-track composer / comment, in the same record order, interned into
        // the heap (an empty value is always `(0, 0)` and costs no heap bytes).
        // Emitted as optional dense StrRef sections, dropped when no track carries
        // the field. Composer dedups (low cardinality); comment is ~unique.
        let mut composers = Vec::with_capacity(n);
        let mut comments = Vec::with_capacity(n);
        for &i in &o.aat {
            composers.push(heap.add_shared(&input.tracks[i as usize].composer)?);
            comments.push(heap.add(&input.tracks[i as usize].comment)?);
        }
        // A non-empty StrRef has a non-zero length byte (255 = the long-string
        // escape, also non-empty); an all-empty library drops the whole section.
        let has_composer = composers.iter().any(|&(_, l)| l != 0);
        let has_comment = comments.iter().any(|&(_, l)| l != 0);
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
        // Entity keys: one per artist when the input computed them (a bake that
        // predates the feature leaves the vec empty and the section is dropped).
        let artist_entity_keys = input
            .artist_entity_keys
            .iter()
            .map(|k| heap.add_shared(k))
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
        let n_literal = codes
            .iter()
            .filter(|c| c.0 == NameTemplate::Literal)
            .count();
        let (mut literals, mut rates) = (Vec::with_capacity(n_literal), Vec::new());
        for (tid, (&i, &(tpl, _))) in o.aat.iter().zip(&codes).enumerate() {
            let t = &input.tracks[i as usize];
            if tpl == NameTemplate::Literal {
                // The virtual tracks of an image share one heap string.
                let name = if t.segment.is_some() {
                    heap.add_shared(&t.file_name)?
                } else {
                    heap.add(&t.file_name)?
                };
                literals.push((tid as u32, name));
            }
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
        // Optional sections (each written only when non-empty).
        let mut uid_index = Vec::new();
        if input.tracks.iter().any(|t| t.uid != 0) {
            // Sorted `(uid, tid)` pairs (uids are distinct): a cache-friendly
            // sort instead of a random-access key per comparison.
            let mut pairs: Vec<(u32, u32)> = input
                .tracks
                .iter()
                .zip(&o.id_of)
                .map(|(t, &tid)| (t.uid, tid))
                .collect();
            pairs.sort_unstable();
            uid_index = pairs.into_iter().map(|(_, tid)| tid).collect();
        }
        let has_audio_keys = input.tracks.iter().any(|t| t.audio_key != 0);
        let has_album_uids = input.albums.iter().any(|a| a.uid != 0);
        // Walk the tracks in input order (sequential string reads), then sort
        // the sparse rows by TrackId (distinct keys).
        let (mut track_mbids, mut loud) = (Vec::new(), Vec::new());
        for (t, &tid) in input.tracks.iter().zip(&o.id_of) {
            if let Some(m) = Mbid::parse(&t.mbid) {
                track_mbids.push((tid, m.0));
            }
            if let Some(l) = t.loudness {
                let v = [l.integrated_lufs, l.lra, l.true_peak_dbtp, l.plr, l.dr].map(centi);
                loud.push((tid, v));
            }
        }
        track_mbids.sort_unstable_by_key(|e| e.0);
        loud.sort_unstable_by_key(|e| e.0);
        let album_mbids: Vec<(u32, [u8; 16])> = input
            .albums
            .iter()
            .enumerate()
            .filter_map(|(a, m)| Mbid::parse(&m.mb_album_id).map(|x| (a as u32, x.0)))
            .collect();
        sparse_sorted(&literals, "literal name (unsorted)")?;
        sparse_sorted(&rates, "rate (unsorted)")?;
        sparse_sorted(&track_mbids, "track mbid (unsorted)")?;
        sparse_sorted(&album_mbids, "album mbid (unsorted)")?;
        sparse_sorted(&loud, "loudness (unsorted)")?;
        let mut sides: Vec<usize> = (0..input.side_files.len()).collect();
        sides.sort_by_key(|&k| input.side_files[k].album);
        let (mut album_side_first, mut album_side_len) = (vec![0u32; na], vec![0u32; na]);
        let mut side_names = Vec::with_capacity(sides.len());
        for (pos, &k) in sides.iter().enumerate() {
            let sf = &input.side_files[k];
            let a = sf.album as usize;
            if album_side_len[a] == 0 {
                album_side_first[a] = pos as u32;
            }
            album_side_len[a] += 1;
            side_names.push(heap.add_shared(&sf.name)?);
        }
        let mut segments = Vec::new();
        if input.tracks.iter().any(|t| t.segment.is_some()) {
            let mut side_pos = vec![0u32; sides.len()];
            for (pos, &k) in sides.iter().enumerate() {
                side_pos[k] = pos as u32;
            }
            for (tid, &i) in o.aat.iter().enumerate() {
                let t = &input.tracks[i as usize];
                let Some(s) = t.segment else { continue };
                // Album-relative: validated to be a side row of this album.
                let cue = match s.cue_side {
                    None => id_none(w),
                    Some(k) => side_pos[k as usize] - album_side_first[t.album as usize],
                };
                if s.cue_side.is_some() && cue >= id_none(w) {
                    return Err(BakeError::FieldOverflow {
                        what: "segment.cue_side (album side file index)",
                        index: i as usize,
                        value: cue.into(),
                    });
                }
                segments.push((tid as u32, (s, cue)));
            }
        }
        sparse_sorted(&segments, "segment (unsorted)")?;
        let ghost_refs = input
            .ghosts
            .iter()
            .map(|g| {
                Ok([
                    heap.add(&g.name)?,
                    heap.add_shared(&g.title)?,
                    heap.add_shared(&g.artist)?,
                    heap.add_shared(&g.album)?,
                ])
            })
            .collect::<Result<Vec<_>, BakeError>>()?;
        let journal = input.journal[input.journal.len().saturating_sub(JOURNAL_CAP)..]
            .iter()
            .map(|(old, new)| Ok((heap.add(old)?, heap.add(new)?)))
            .collect::<Result<Vec<_>, BakeError>>()?;

        // Credit/genre lists. A directory row is emitted only for an entity with
        // a non-empty list; `first` is the record index where its run starts.
        // Tracks are keyed by baked TrackId (via `aat`), albums by AlbumId (the
        // input index). The dir is built id-ascending, so it is already sorted.
        let mut track_credit_dir = Vec::new();
        let mut track_credit_recs: Vec<(u32, Ref, Ref, u8)> = Vec::new();
        for (tid, &i) in o.aat.iter().enumerate() {
            let list = input
                .track_credits
                .get(i as usize)
                .map_or(&[][..], Vec::as_slice);
            if list.is_empty() {
                continue;
            }
            let first = track_credit_recs.len() as u32;
            for c in list {
                track_credit_recs.push((
                    c.artist,
                    heap.add_shared(&c.credited_name)?,
                    heap.add_shared(&c.join_phrase)?,
                    c.role,
                ));
            }
            track_credit_dir.push((tid as u32, (first, list.len() as u16)));
        }
        let mut album_credit_dir = Vec::new();
        let mut album_credit_recs: Vec<(u32, Ref, Ref, u8)> = Vec::new();
        for (aid, list) in input.album_credits.iter().enumerate() {
            if list.is_empty() {
                continue;
            }
            let first = album_credit_recs.len() as u32;
            for c in list {
                album_credit_recs.push((
                    c.artist,
                    heap.add_shared(&c.credited_name)?,
                    heap.add_shared(&c.join_phrase)?,
                    c.role,
                ));
            }
            album_credit_dir.push((aid as u32, (first, list.len() as u16)));
        }
        let mut track_genre_dir = Vec::new();
        let mut track_genre_recs: Vec<u16> = Vec::new();
        for (tid, &i) in o.aat.iter().enumerate() {
            let list = input
                .track_genres
                .get(i as usize)
                .map_or(&[][..], Vec::as_slice);
            if list.is_empty() {
                continue;
            }
            let first = track_genre_recs.len() as u32;
            for &g in list {
                track_genre_recs.push(g as u16);
            }
            track_genre_dir.push((tid as u32, (first, list.len() as u16)));
        }
        sparse_sorted(&track_credit_dir, "track credit directory (unsorted)")?;
        sparse_sorted(&album_credit_dir, "album credit directory (unsorted)")?;
        sparse_sorted(&track_genre_dir, "track genre directory (unsorted)")?;

        // Per-album flags (bit 0 = compilation). One byte per album, dense, but
        // only when at least one album is flagged (else the section is omitted).
        let album_flags: Vec<u8> = if input.album_compilation.iter().any(|&c| c) {
            (0..na)
                .map(|a| u8::from(input.album_compilation.get(a).copied().unwrap_or(false)))
                .collect()
        } else {
            Vec::new()
        };

        // Per-track inference provenance (a FieldMask). One `u16` per track, in
        // baked TrackId order, dense, but only when at least one track carries a
        // non-zero mask (else the section is omitted, like ALBUM_FLAGS).
        let track_provenance: Vec<u16> = if input.tracks.iter().any(|t| t.provenance != 0) {
            o.aat
                .iter()
                .map(|&i| input.tracks[i as usize].provenance)
                .collect()
        } else {
            Vec::new()
        };

        // Per-track inference confidence (a ConfidenceMask), the sibling of
        // TRACK_PROVENANCE: same dense TrackId order, same present-only-when-any
        // -non-zero rule, so a fully-tagged library costs zero bytes.
        let track_confidence: Vec<u16> = if input.tracks.iter().any(|t| t.confidence != 0) {
            o.aat
                .iter()
                .map(|&i| input.tracks[i as usize].confidence)
                .collect()
        } else {
            Vec::new()
        };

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
        if !uid_index.is_empty() {
            secs.push((tag::UIDS, n64 * 4));
            secs.push((tag::UID_INDEX, n64 * w as u64));
        }
        if has_audio_keys {
            secs.push((tag::AUDIO_KEYS, n64 * 8));
        }
        if has_album_uids {
            secs.push((tag::ALBUM_UIDS, na as u64 * 4));
        }
        for (t, rows, row) in [
            (tag::TRACK_MBIDS, track_mbids.len(), mbid_row(w)),
            (tag::ALBUM_MBIDS, album_mbids.len(), mbid_row(w)),
            (tag::LOUDNESS, loud.len(), loudness_row(w)),
            (tag::SEGMENTS, segments.len(), segment_row(w)),
            (tag::SIDE_FILES, sides.len(), side_row(w)),
            (tag::GHOSTS, input.ghosts.len(), ghost_row(w)),
            (tag::JOURNAL, journal.len(), JOURNAL_ROW),
        ] {
            if rows > 0 {
                secs.push((t, rows as u64 * row as u64));
            }
        }
        // Credit/genre list sections (dir + flat run), present only when the dir
        // is non-empty, so a pure single-artist, single-genre library emits none.
        let list_dir = list_dir_row(w) as u64;
        for (dir_tag, recs_tag, dir_rows, rec_bytes) in [
            (
                tag::TRACK_ARTISTS,
                tag::TRACK_ARTIST_RECS,
                track_credit_dir.len(),
                track_credit_recs.len() as u64 * credit_row(w) as u64,
            ),
            (
                tag::ALBUM_ARTISTS,
                tag::ALBUM_ARTIST_RECS,
                album_credit_dir.len(),
                album_credit_recs.len() as u64 * credit_row(w) as u64,
            ),
            (
                tag::TRACK_GENRES,
                tag::TRACK_GENRE_RECS,
                track_genre_dir.len(),
                track_genre_recs.len() as u64 * GENRE_REC_ROW as u64,
            ),
        ] {
            if dir_rows > 0 {
                secs.push((dir_tag, dir_rows as u64 * list_dir));
                secs.push((recs_tag, rec_bytes));
            }
        }
        // Per-album flags: one byte per album, present only when any is set.
        if !album_flags.is_empty() {
            secs.push((tag::ALBUM_FLAGS, album_flags.len() as u64));
        }
        // Per-track provenance: two bytes per track, present only when any mask
        // is non-zero (so a fully-tagged library costs zero bytes).
        if !track_provenance.is_empty() {
            secs.push((tag::TRACK_PROVENANCE, track_provenance.len() as u64 * 2));
        }
        // Per-track confidence: two bytes per track, present only when any mask
        // is non-zero (the sibling of TRACK_PROVENANCE).
        if !track_confidence.is_empty() {
            secs.push((tag::TRACK_CONFIDENCE, track_confidence.len() as u64 * 2));
        }
        // Per-artist entity keys: dense StrRef per artist, present only when the
        // bake computed them (an entity-key-less bake omits the whole section).
        if !artist_entity_keys.is_empty() {
            secs.push((
                tag::ARTIST_ENTITY_KEYS,
                artist_entity_keys.len() as u64 * ARTIST_ENTITY_KEY_ROW as u64,
            ));
        }
        // Per-track composer / comment: a dense 5-byte StrRef per track, each
        // present only when at least one track carries that field.
        if has_composer {
            secs.push((tag::TRACK_COMPOSER, composers.len() as u64 * 5));
        }
        if has_comment {
            secs.push((tag::TRACK_COMMENT, comments.len() as u64 * 5));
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
            heap: heap.bytes,
            titles,
            name_tpl: codes,
            literals,
            rates,
            album_titles,
            artist_names,
            artist_sorts,
            artist_entity_keys,
            genre_names,
            composers,
            comments,
            leaves,
            album_first,
            album_len,
            first_disc,
            discs,
            folder_first,
            folder_len,
            folder_loc,
            playlist_names,
            uid_index,
            track_mbids,
            album_mbids,
            loud,
            segments,
            sides,
            side_names,
            album_side_first,
            album_side_len,
            ghost_refs,
            journal,
            track_credit_dir,
            track_credit_recs,
            album_credit_dir,
            album_credit_recs,
            track_genre_dir,
            track_genre_recs,
            album_flags,
            track_provenance,
            track_confidence,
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
            heap_len: self.heap.len() as u32,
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
                tag::ARTIST_ENTITY_KEYS => {
                    for &(off, l) in &self.artist_entity_keys {
                        let mut r = [0u8; ARTIST_ENTITY_KEY_ROW];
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
                tag::UIDS => {
                    for &i in &self.o.aat {
                        out.write_all(&self.input.tracks[i as usize].uid.to_le_bytes())?;
                    }
                }
                tag::UID_INDEX => self.ids(out, &self.uid_index)?,
                tag::AUDIO_KEYS => {
                    for &i in &self.o.aat {
                        out.write_all(&self.input.tracks[i as usize].audio_key.to_le_bytes())?;
                    }
                }
                tag::ALBUM_UIDS => {
                    for a in &self.input.albums {
                        out.write_all(&a.uid.to_le_bytes())?;
                    }
                }
                tag::TRACK_MBIDS => self.mbids(out, &self.track_mbids)?,
                tag::ALBUM_MBIDS => self.mbids(out, &self.album_mbids)?,
                tag::LOUDNESS => {
                    for &(tid, v) in &self.loud {
                        let mut r = [0u8; MAX_ROW];
                        put_id(&mut r, self.w, tid);
                        for (k, x) in v.iter().enumerate() {
                            let o = self.w + 2 * k;
                            r[o..o + 2].copy_from_slice(&x.to_le_bytes());
                        }
                        out.write_all(&r[..loudness_row(self.w)])?;
                    }
                }
                tag::SEGMENTS => self.segment_rows(out)?,
                tag::SIDE_FILES => self.side_rows(out)?,
                tag::GHOSTS => self.ghost_rows(out)?,
                tag::JOURNAL => {
                    for &((oo, ol), (no, nl)) in &self.journal {
                        let mut r = [0u8; JOURNAL_ROW];
                        put_str5(&mut r[..5], oo, ol);
                        put_str5(&mut r[5..], no, nl);
                        out.write_all(&r)?;
                    }
                }
                tag::TRACK_ARTISTS => self.list_dir_rows(out, &self.track_credit_dir)?,
                tag::TRACK_ARTIST_RECS => self.credit_recs(out, &self.track_credit_recs)?,
                tag::ALBUM_ARTISTS => self.list_dir_rows(out, &self.album_credit_dir)?,
                tag::ALBUM_ARTIST_RECS => self.credit_recs(out, &self.album_credit_recs)?,
                tag::TRACK_GENRES => self.list_dir_rows(out, &self.track_genre_dir)?,
                tag::TRACK_GENRE_RECS => {
                    for &g in &self.track_genre_recs {
                        out.write_all(&g.to_le_bytes())?;
                    }
                }
                tag::ALBUM_FLAGS => out.write_all(&self.album_flags)?,
                tag::TRACK_PROVENANCE => {
                    for &p in &self.track_provenance {
                        out.write_all(&p.to_le_bytes())?;
                    }
                }
                tag::TRACK_CONFIDENCE => {
                    for &c in &self.track_confidence {
                        out.write_all(&c.to_le_bytes())?;
                    }
                }
                tag::TRACK_COMPOSER => {
                    for &(off, l) in &self.composers {
                        let mut r = [0u8; 5];
                        put_str5(&mut r, off, l);
                        out.write_all(&r)?;
                    }
                }
                tag::TRACK_COMMENT => {
                    for &(off, l) in &self.comments {
                        let mut r = [0u8; 5];
                        put_str5(&mut r, off, l);
                        out.write_all(&r)?;
                    }
                }
                _ => unreachable!("only planned sections are in the directory"),
            }
        }
        out.write_all(&self.heap)
    }

    /// Writes a credit/genre list directory: `entity id w · first u32 · count u16`.
    fn list_dir_rows<W: Write>(&self, out: &mut W, dir: &[(u32, (u32, u16))]) -> io::Result<()> {
        let row = list_dir_row(self.w);
        for &(id, (first, count)) in dir {
            let mut r = [0u8; MAX_ROW];
            put_id(&mut r, self.w, id);
            r[self.w..self.w + 4].copy_from_slice(&first.to_le_bytes());
            r[self.w + 4..self.w + 6].copy_from_slice(&count.to_le_bytes());
            out.write_all(&r[..row])?;
        }
        Ok(())
    }

    /// Writes an artist-credit record run: `artist w · credited 5 · join 5 · role 1`.
    fn credit_recs<W: Write>(&self, out: &mut W, recs: &[(u32, Ref, Ref, u8)]) -> io::Result<()> {
        let row = credit_row(self.w);
        for &(artist, (co, cl), (jo, jl), role) in recs {
            let mut r = [0u8; MAX_ROW];
            put_id(&mut r, self.w, artist);
            put_str5(&mut r[self.w..], co, cl);
            put_str5(&mut r[self.w + 5..], jo, jl);
            r[self.w + 10] = role;
            out.write_all(&r[..row])?;
        }
        Ok(())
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
            row[c.name_tpl] = tpl as u8;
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
            // Derived flags: loudness baked, virtual track (segment row).
            let derived = FLAG_HAS_LOUDNESS | FLAG_SEGMENTED;
            row[c.flags] = (t.flags & !derived)
                | if t.loudness.is_some() {
                    FLAG_HAS_LOUDNESS
                } else {
                    0
                }
                | if t.segment.is_some() {
                    FLAG_SEGMENTED
                } else {
                    0
                };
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
            row[c.first_side..c.first_side + 4]
                .copy_from_slice(&self.album_side_first[a].to_le_bytes());
            row[c.side_count..c.side_count + 4]
                .copy_from_slice(&self.album_side_len[a].to_le_bytes());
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

    fn mbids<W: Write>(&self, out: &mut W, rows: &[(u32, [u8; 16])]) -> io::Result<()> {
        let mut r = [0u8; MAX_ROW];
        for &(id, m) in rows {
            put_id(&mut r, self.w, id);
            r[self.w..self.w + 16].copy_from_slice(&m);
            out.write_all(&r[..mbid_row(self.w)])?;
        }
        Ok(())
    }

    fn segment_rows<W: Write>(&self, out: &mut W) -> io::Result<()> {
        let (w, c) = (self.w, segment_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        for &(tid, (s, cue)) in &self.segments {
            let row = &mut r[..segment_row(w)];
            put_id(row, w, tid);
            put_u40(&mut row[c.start..], s.start_sample);
            put_u40(&mut row[c.end..], s.end_sample);
            put_id(&mut row[c.cue..], w, cue);
            row[c.cue_track] = s.cue_track;
            row[c.flags] = s.flags;
            out.write_all(row)?;
        }
        Ok(())
    }

    fn side_rows<W: Write>(&self, out: &mut W) -> io::Result<()> {
        let (w, c) = (self.w, side_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        for (k, &si) in self.sides.iter().enumerate() {
            let sf = &self.input.side_files[si];
            let row = &mut r[..side_row(w)];
            row.fill(0);
            put_id(row, w, sf.album);
            let (off, l) = self.side_names[k];
            put_str5(&mut row[c.name..], off, l);
            row[c.kind] = sf.kind as u8;
            row[c.disc] = sf.disc;
            put_u40(&mut row[c.size..], sf.size);
            row[c.mtime..c.mtime + 4].copy_from_slice(&sf.mtime_s.to_le_bytes());
            row[c.key..c.key + 8].copy_from_slice(&sf.content_key.to_le_bytes());
            let (role, ext, fmt) = side_codes(sf, &self.o.id_of);
            row[c.role] = role;
            row[c.ext..c.ext + 4].copy_from_slice(&ext.to_le_bytes());
            row[c.fmt] = fmt;
            out.write_all(row)?;
        }
        Ok(())
    }

    fn ghost_rows<W: Write>(&self, out: &mut W) -> io::Result<()> {
        let (w, c) = (self.w, ghost_cols(self.w));
        let mut r = [0u8; MAX_ROW];
        for (g, refs) in self.input.ghosts.iter().zip(&self.ghost_refs) {
            let row = &mut r[..ghost_row(w)];
            row.fill(0);
            row[0..4].copy_from_slice(&g.uid.to_le_bytes());
            row[4..12].copy_from_slice(&g.audio_key.to_le_bytes());
            let folder = if g.folder == NO_FOLDER {
                id_none(w)
            } else {
                g.folder
            };
            put_id(&mut row[12..], w, folder);
            for (col, &(off, l)) in [c.name, c.title, c.artist, c.album].into_iter().zip(refs) {
                put_str5(&mut row[col..], off, l);
            }
            row[c.last_seen..c.last_seen + 4].copy_from_slice(&g.last_seen_s.to_le_bytes());
            row[c.reason] = g.reason as u8;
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
