//! Merge timing at 1M tracks (k = 1 and k = 4): materializes every browse axis
//! through `order(axis, 0)`. Ignored by default (it bakes 1M tracks); run with
//! `cargo test --release -p soul-audio-multicatalog --test merge_timing -- --ignored --nocapture`.

use std::time::Instant;

use soul_audio_catalog::{BrowseAxis, Catalog, CatalogInvalidate, NO_FOLDER, PackedDate};
use soul_audio_core::SliceSource;
use soul_audio_index::IndexReader;
use soul_audio_index::build::{AlbumMeta, CatalogInput, FolderInput, TrackInput, write_index};
use soul_audio_multicatalog::MultiCatalog;

const AXES: [BrowseAxis; 5] = [
    BrowseAxis::Title,
    BrowseAxis::ArtistAlbumTrack,
    BrowseAxis::Album,
    BrowseAxis::Folder,
    BrowseAxis::Genre,
];

/// `n` tracks, ~12 per album, ~4 albums per artist, a folder per artist and
/// per album, 40 genres; names drawn from a seeded generator so members
/// interleave on every axis.
fn synth(n: u32, seed: u64) -> CatalogInput {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let albums = (n / 12).max(1);
    let artists = (albums / 4).max(1);
    let artist_names: Vec<String> = (0..artists)
        .map(|_| format!("Artist {:08x}", next() as u32))
        .collect();
    let mut folders = Vec::with_capacity((artists + albums) as usize);
    for a in &artist_names {
        folders.push(FolderInput {
            path: a.clone(),
            parent: NO_FOLDER,
        });
    }
    let mut album_metas = Vec::with_capacity(albums as usize);
    for al in 0..albums {
        let artist = al % artists;
        let title = format!("Album {:08x}", next() as u32);
        folders.push(FolderInput {
            path: format!("{}/{title}", artist_names[artist as usize]),
            parent: artist,
        });
        album_metas.push(AlbumMeta {
            title,
            album_artist: artist,
            original_date: PackedDate::from_year(1950 + (next() % 70) as u16),
            folder: artists + al,
            disc_count: 1,
            ..Default::default()
        });
    }
    let tracks = (0..n)
        .map(|i| {
            let album = (i / 12).min(albums - 1);
            let no = (i % 12 + 1) as u16;
            let title = format!("Track {:08x} a representative title", next() as u32);
            TrackInput {
                file_name: format!("{no:02} - {title}.flac"),
                title,
                artist: album % artists,
                album,
                genre: (next() % 40) as u32,
                folder: artists + album,
                track_no: no,
                disc_no: 1,
                duration_ms: 180_000,
                sample_rate: 44_100,
                channels: 2,
                ..Default::default()
            }
        })
        .collect();
    CatalogInput {
        tracks,
        artists: artist_names,
        genres: (0..40).map(|g| format!("Genre {g:02}")).collect(),
        albums: album_metas,
        folders,
        ..Default::default()
    }
}

fn member(n: u32, seed: u64) -> Box<dyn CatalogInvalidate + Send> {
    let bytes: &'static [u8] = Vec::leak(write_index(&synth(n, seed)).unwrap());
    Box::new(IndexReader::new(SliceSource::new(bytes)))
}

fn time_all_axes(multi: &MultiCatalog) -> u128 {
    let t = Instant::now();
    for axis in AXES {
        let a = Instant::now();
        multi.order(axis, 0).unwrap();
        println!("  {axis:?}: {} ms", a.elapsed().as_millis());
    }
    t.elapsed().as_millis()
}

#[test]
#[ignore = "bakes 1M tracks; run in release with --ignored"]
fn merge_timing_1m() {
    let k1 = MultiCatalog::new(vec![member(1_000_000, 1000)]);
    println!("TIMING multi_1m_k1_ms {}", time_all_axes(&k1));
    drop(k1);
    let k4 = MultiCatalog::new((0..4).map(|s| member(250_000, 1000 + s)).collect());
    println!("TIMING multi_1m_k4_ms {}", time_all_axes(&k4));
}
