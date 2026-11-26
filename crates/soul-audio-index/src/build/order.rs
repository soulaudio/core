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

/// Bytes of full collation keys a tie run may hold at once (see
/// [`refine_run`]): bounds the bake's transient however many titles tie.
pub(crate) const RUN_KEY_BUDGET: usize = 4 << 20;

/// Input indices in Title order: (collation key, input index). Only a 16-byte
/// key prefix is kept per track (computed in parallel, with reused buffers);
/// runs whose prefixes tie are refined by [`refine_run`].
pub(crate) fn title_order(tracks: &[super::TrackInput]) -> Vec<u32> {
    title_order_with(tracks, RUN_KEY_BUDGET)
}

/// [`title_order`] with an explicit tie-run key budget (tests force tiny ones).
pub(crate) fn title_order_with(tracks: &[super::TrackInput], budget: usize) -> Vec<u32> {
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
            refine_run(tracks, &mut v[i..j], budget);
        }
        i = j;
    }
    v.into_iter().map(|(_, k)| k).collect()
}

/// Order a run of equal-prefix entries by (full key, index) holding about
/// `budget` bytes of keys at once: the run is cut into consecutive chunks
/// whose estimated keys fit `budget / workers`, the chunks are sorted with
/// their keys on worker threads (one wave of `workers` chunks at a time), then
/// k-way merged keeping one key per chunk in reused buffers.
fn refine_run(tracks: &[super::TrackInput], run: &mut [(u128, u32)], budget: usize) {
    use core::cmp::Reverse;
    use std::collections::BinaryHeap;

    let title = |k: u32| tracks[k as usize].title.as_str();
    let w = workers();
    let per_chunk = budget / w;
    // A key is about twice its title (article-stripped primary + full name).
    let est = |k: u32| 2 * title(k).len() + 2 + core::mem::size_of::<(Vec<u8>, u32)>();
    let mut bounds: Vec<usize> = Vec::new(); // chunk ends
    let mut acc = 0usize;
    for (p, e) in run.iter().enumerate() {
        acc = acc.saturating_add(est(e.1));
        if acc >= per_chunk || p + 1 == run.len() {
            bounds.push(p + 1);
            acc = 0;
        }
    }
    let sort_chunk = |part: &mut [(u128, u32)]| {
        let mut keys: Vec<(Vec<u8>, u32)> = part
            .iter()
            .map(|&(_, k)| (collation::key(title(k)), k))
            .collect();
        keys.sort_unstable();
        for (slot, (_, k)) in part.iter_mut().zip(keys) {
            slot.1 = k;
        }
    };
    if bounds.len() == 1 {
        sort_chunk(run);
        return;
    }
    let mut parts: Vec<&mut [(u128, u32)]> = Vec::with_capacity(bounds.len());
    let (mut rest, mut from) = (&mut *run, 0);
    for &to in &bounds {
        let (head, tail) = rest.split_at_mut(to - from);
        parts.push(head);
        (rest, from) = (tail, to);
    }
    while !parts.is_empty() {
        let wave: Vec<&mut [(u128, u32)]> = parts.drain(..w.min(parts.len())).collect();
        std::thread::scope(|s| {
            for part in wave {
                s.spawn(|| sort_chunk(part));
            }
        });
    }
    // (key, index, chunk): indices are distinct, so this is (key, index) order.
    let starts: Vec<usize> = core::iter::once(0).chain(bounds.iter().copied()).collect();
    let mut lower = String::new();
    let mut heads: BinaryHeap<Reverse<(Vec<u8>, u32, usize)>> = (0..bounds.len())
        .map(|c| {
            let k = run[starts[c]].1;
            Reverse((collation::key(title(k)), k, c))
        })
        .collect();
    let mut next: Vec<usize> = starts[..bounds.len()].iter().map(|&f| f + 1).collect();
    let mut merged: Vec<u32> = Vec::with_capacity(run.len());
    while let Some(Reverse((mut key, k, c))) = heads.pop() {
        merged.push(k);
        if next[c] < bounds[c] {
            let k = run[next[c]].1;
            collation::key_into(title(k), &mut key, &mut lower);
            heads.push(Reverse((key, k, c)));
            next[c] += 1;
        }
    }
    for (slot, k) in run.iter_mut().zip(merged) {
        slot.1 = k;
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::TrackInput;

    fn tracks(titles: &[String]) -> Vec<TrackInput> {
        titles
            .iter()
            .map(|t| TrackInput {
                title: t.clone(),
                ..Default::default()
            })
            .collect()
    }

    /// The pre-optimization order: full keys, then input index.
    fn reference(titles: &[String]) -> Vec<u32> {
        let keys: Vec<Vec<u8>> = titles.iter().map(|t| collation::key(t)).collect();
        let mut idx: Vec<u32> = (0..titles.len() as u32).collect();
        idx.sort_by(|&a, &b| keys[a as usize].cmp(&keys[b as usize]).then(a.cmp(&b)));
        idx
    }

    /// Adversarial titles: tiny alphabet (so prefixes, prefix-of-another keys
    /// and exact duplicates abound — incl. embedded NULs, which make one key a
    /// strict prefix of another), long shared prefixes that differ at and
    /// around every 16-byte boundary, digit runs and case variants.
    fn adversarial(seed: u64, n: usize) -> Vec<String> {
        let mut x = seed;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let alphabet = ['a', 'A', '\0', ' ', '1', '0', 'é', '夜'];
        let long = "symphony no. 5 in c minor, op. 67: ";
        (0..n)
            .map(|_| {
                let mut s = String::new();
                if next() % 2 == 0 {
                    let cut = (next() % (long.len() as u64 + 1)) as usize;
                    s.push_str(&long[..cut]);
                }
                for _ in 0..next() % 40 {
                    s.push(alphabet[(next() % alphabet.len() as u64) as usize]);
                }
                if next() % 4 == 0 {
                    s = s.to_uppercase();
                }
                s
            })
            .collect()
    }

    #[test]
    fn title_order_matches_full_keys_on_adversarial_ties() {
        for (seed, n) in [(1, 1), (2, 2), (3, 50), (4, 2_000), (5, 6_000)] {
            let titles = adversarial(seed, n);
            let want = reference(&titles);
            // Budgets from "one key per chunk" (every run fully merged) to
            // "whole run in one chunk".
            for budget in [0, 1, 64, 4_096, usize::MAX] {
                assert_eq!(
                    title_order_with(&tracks(&titles), budget),
                    want,
                    "seed {seed} n {n} budget {budget}"
                );
            }
        }
    }

    #[test]
    fn one_giant_tie_run_is_ordered_like_full_keys() {
        // Every title shares > 16 key bytes; many are exact duplicates.
        let titles: Vec<String> = (0..30_000u32)
            .map(|k| format!("Symphony No. 5 in C minor, Op. 67: {}", (k * 7_919) % 1_000))
            .collect();
        let want = reference(&titles);
        for budget in [4_096, 100_000, RUN_KEY_BUDGET] {
            assert_eq!(
                title_order_with(&tracks(&titles), budget),
                want,
                "budget {budget}"
            );
        }
    }
}
