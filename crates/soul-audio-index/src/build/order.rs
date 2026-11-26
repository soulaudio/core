// The crate is `no_std` outside tests; the baker is std-only.
use std::prelude::rust_2024::*;
use std::vec;

use super::{CatalogInput, sort_of};
use crate::{collation, norm_locator_byte};

/// Record order and the four stored axes. `aat[tid]` = input index of TrackId
/// `tid`; `id_of[input]` = its TrackId; the axes hold TrackIds.
pub(crate) struct Orders {
    pub(crate) aat: Vec<u32>,
    pub(crate) id_of: Vec<u32>,
    pub(crate) title: Vec<u32>,
    pub(crate) album: Vec<u32>,
    pub(crate) folder: Vec<u32>,
    pub(crate) genre: Vec<u32>,
}

/// `rank[i]` = position of entity `i` sorted by (key, i).
pub(crate) fn ranks(keys: &[Vec<u8>]) -> Vec<u32> {
    let mut idx: Vec<u32> = (0..keys.len() as u32).collect();
    idx.sort_by(|&a, &b| keys[a as usize].cmp(&keys[b as usize]).then(a.cmp(&b)));
    let mut rank = vec![0u32; keys.len()];
    for (r, &i) in idx.iter().enumerate() {
        rank[i as usize] = r as u32;
    }
    rank
}

pub(crate) fn compute(input: &CatalogInput) -> Orders {
    let tracks = &input.tracks;
    let n = tracks.len();
    let artist_rank = ranks(
        &(0..input.artists.len())
            .map(|i| collation::key(sort_of(input, i)))
            .collect::<Vec<_>>(),
    );
    let album_rank = ranks(
        &input
            .albums
            .iter()
            .map(|a| collation::key(&a.title))
            .collect::<Vec<_>>(),
    );
    let folder_rank = ranks(
        &input
            .folders
            .iter()
            .map(|f| collation::key(&f.path))
            .collect::<Vec<_>>(),
    );
    let genre_rank = ranks(
        &input
            .genres
            .iter()
            .map(|g| collation::key(g))
            .collect::<Vec<_>>(),
    );
    // Albums in ArtistAlbumTrack order: album-artist sort key, original date
    // (unknown last), album title — every link already tie-broken by id.
    let mut albums: Vec<u32> = (0..input.albums.len() as u32).collect();
    albums.sort_by_key(|&a| {
        let m = &input.albums[a as usize];
        (
            artist_rank[m.album_artist as usize],
            m.original_date.sort_key(),
            album_rank[a as usize],
        )
    });
    let mut album_aat = vec![0u32; albums.len()];
    for (r, &a) in albums.iter().enumerate() {
        album_aat[a as usize] = r as u32;
    }
    let mut aat: Vec<u32> = (0..n as u32).collect();
    aat.sort_by_key(|&i| {
        let t = &tracks[i as usize];
        (album_aat[t.album as usize], t.disc_no, t.track_no, i)
    });
    let mut id_of = vec![0u32; n];
    for (tid, &i) in aat.iter().enumerate() {
        id_of[i as usize] = tid as u32;
    }
    let to_ids = |v: Vec<u32>| -> Vec<u32> { v.into_iter().map(|i| id_of[i as usize]).collect() };
    let title_keys: Vec<Vec<u8>> = tracks.iter().map(|t| collation::key(&t.title)).collect();
    let mut title: Vec<u32> = (0..n as u32).collect();
    title.sort_by(|&a, &b| {
        title_keys[a as usize]
            .cmp(&title_keys[b as usize])
            .then(a.cmp(&b))
    });
    let mut album: Vec<u32> = (0..n as u32).collect();
    album.sort_by_key(|&i| {
        let t = &tracks[i as usize];
        (album_rank[t.album as usize], t.disc_no, t.track_no, i)
    });
    let mut folder: Vec<u32> = (0..n as u32).collect();
    folder.sort_by_key(|&i| {
        let t = &tracks[i as usize];
        (folder_rank[t.folder as usize], t.disc_no, t.track_no, i)
    });
    let (title, album, folder) = (to_ids(title), to_ids(album), to_ids(folder));
    let mut genre: Vec<u32> = (0..n as u32).collect(); // TrackIds
    genre.sort_by_key(|&tid| {
        (
            genre_rank[tracks[aat[tid as usize] as usize].genre as usize],
            tid,
        )
    });
    Orders {
        title,
        album,
        folder,
        genre,
        aat,
        id_of,
    }
}

/// Folder ids sorted by normalized path bytes (`norm_locator_byte`), then id.
pub(crate) fn folder_locator(input: &CatalogInput) -> Vec<u32> {
    let mut ids: Vec<u32> = (0..input.folders.len() as u32).collect();
    let norm = |f: u32| {
        input.folders[f as usize]
            .path
            .bytes()
            .map(norm_locator_byte)
    };
    ids.sort_by(|&a, &b| norm(a).cmp(norm(b)).then(a.cmp(&b)));
    ids
}
