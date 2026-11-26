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
    idx.sort_unstable_by(|&a, &b| keys[a as usize].cmp(&keys[b as usize]).then(a.cmp(&b)));
    let mut rank = vec![0u32; keys.len()];
    for (r, &i) in idx.iter().enumerate() {
        rank[i as usize] = r as u32;
    }
    rank
}

/// First 16 bytes of a collation key, zero-padded, big-endian: ordering by it
/// is consistent with ordering by the full key (a shorter key that is a prefix
/// of a longer one compares less either way); equal prefixes are refined.
fn prefix16(key: &[u8]) -> u128 {
    let mut b = [0u8; 16];
    let n = key.len().min(16);
    b[..n].copy_from_slice(&key[..n]);
    u128::from_be_bytes(b)
}

/// Worker threads for the per-track key pass.
pub(crate) fn workers() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 8))
}

/// `(rank, disc, track_no)` as one order-preserving u64.
fn pack(rank: u32, disc: u16, track_no: u16) -> u64 {
    (u64::from(rank) << 32) | (u64::from(disc) << 16) | u64::from(track_no)
}

/// `0..n` sorted by `(key(i), i)`.
fn by_packed_key(n: usize, key: impl Fn(usize) -> u64) -> Vec<u32> {
    let mut v: Vec<u128> = (0..n)
        .map(|i| (u128::from(key(i)) << 32) | i as u128)
        .collect();
    v.sort_unstable();
    v.into_iter().map(|x| x as u32).collect()
}

/// Input indices in Title order: (collation key, input index). Only a 16-byte
/// key prefix is kept per track (computed in parallel, with reused buffers);
/// full keys are rebuilt just for runs whose prefixes tie.
pub(crate) fn title_order(tracks: &[super::TrackInput]) -> Vec<u32> {
    let mut v: Vec<(u128, u32)> = vec![(0, 0); tracks.len()];
    let chunk = tracks.len().div_ceil(workers()).max(1);
    std::thread::scope(|s| {
        for (c, part) in v.chunks_mut(chunk).enumerate() {
            s.spawn(move || {
                let (mut key, mut lower) = (Vec::new(), String::new());
                for (j, slot) in part.iter_mut().enumerate() {
                    let i = c * chunk + j;
                    collation::key_into(&tracks[i].title, &mut key, &mut lower);
                    *slot = (prefix16(&key), i as u32);
                }
            });
        }
    });
    v.sort_unstable();
    let mut i = 0;
    while i < v.len() {
        let mut j = i + 1;
        while j < v.len() && v[j].0 == v[i].0 {
            j += 1;
        }
        if j - i > 1 {
            let mut run: Vec<(Vec<u8>, u32)> = v[i..j]
                .iter()
                .map(|&(_, k)| (collation::key(&tracks[k as usize].title), k))
                .collect();
            run.sort_unstable();
            for (n, (_, k)) in run.into_iter().enumerate() {
                v[i + n].1 = k;
            }
        }
        i = j;
    }
    v.into_iter().map(|(_, k)| k).collect()
}

pub(crate) fn compute(input: &CatalogInput) -> Orders {
    std::thread::scope(|s| {
        // The title sort (per-track string keys) is the long pole: run it
        // beside the integer-keyed work below.
        let title = s.spawn(|| title_order(&input.tracks));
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
        // Albums in ArtistAlbumTrack order: album-artist sort key, original
        // date (unknown last), album title — every link already tie-broken by
        // id (album ranks are distinct, so the unstable sort is total).
        let mut albums: Vec<u32> = (0..input.albums.len() as u32).collect();
        albums.sort_unstable_by_key(|&a| {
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
        // Track axes: `(rank, disc, track_no)` packed into a u64 above the
        // index, so each sort is a cache-friendly integer sort whose ties are
        // broken by the index exactly as `(…, i)` keys were.
        let aat = by_packed_key(n, |i| {
            let t = &tracks[i];
            pack(album_aat[t.album as usize], t.disc_no, t.track_no)
        });
        let mut id_of = vec![0u32; n];
        for (tid, &i) in aat.iter().enumerate() {
            id_of[i as usize] = tid as u32;
        }
        let to_ids = |mut v: Vec<u32>| -> Vec<u32> {
            for i in &mut v {
                *i = id_of[*i as usize];
            }
            v
        };
        let (album, folder, genre) = std::thread::scope(|s| {
            let album = s.spawn(|| {
                by_packed_key(n, |i| {
                    let t = &tracks[i];
                    pack(album_rank[t.album as usize], t.disc_no, t.track_no)
                })
            });
            let folder = s.spawn(|| {
                by_packed_key(n, |i| {
                    let t = &tracks[i];
                    pack(folder_rank[t.folder as usize], t.disc_no, t.track_no)
                })
            });
            // Genre holds TrackIds directly: (genre rank, tid).
            let genre = by_packed_key(n, |tid| {
                u64::from(genre_rank[tracks[aat[tid] as usize].genre as usize])
            });
            let join = |h: std::thread::ScopedJoinHandle<'_, Vec<u32>>| {
                h.join().expect("axis sort panicked")
            };
            (join(album), join(folder), genre)
        });
        let (album, folder) = (to_ids(album), to_ids(folder));
        let title = to_ids(title.join().expect("title sort panicked"));
        Orders {
            title,
            album,
            folder,
            genre,
            aat,
            id_of,
        }
    })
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
