//! Bake performance work must not change a single output byte: the title
//! order equals a full-key reference sort, the streamed atomic write equals
//! the in-memory bake, and the bytes of varied inputs are pinned to digests
//! taken from the pre-optimization baker.
#![cfg(feature = "build")]

use soul_audio_catalog::{BrowseAxis, Catalog, LoudnessRec, NO_FOLDER, PackedDate};
use soul_audio_core::SliceSource;
use soul_audio_index::IndexReader;
use soul_audio_index::build::{
    AlbumMeta, CatalogInput, FolderInput, TrackInput, write_index, write_index_to,
};
use soul_audio_index::collation;

/// 6,000 tracks whose titles share long prefixes ("Prelude in C major no. N").
fn shared_prefixes() -> CatalogInput {
    let mut i = CatalogInput {
        artists: vec!["Bach".into()],
        genres: vec!["Classical".into()],
        folders: vec![FolderInput {
            path: String::new(),
            parent: NO_FOLDER,
        }],
        ..Default::default()
    };
    for a in 0..500u32 {
        i.albums.push(AlbumMeta {
            title: format!("Book {a}"),
            disc_count: 1,
            ..Default::default()
        });
    }
    for k in 0..6_000u32 {
        let title = format!(
            "Prelude in {} major no. {}",
            ["C", "D", "E"][(k % 3) as usize],
            6_000 - k
        );
        i.tracks.push(TrackInput {
            title: title.clone(),
            album: k % 500,
            track_no: (k / 500 + 1) as u16,
            disc_no: 1,
            file_name: format!("{:02} - {title}.flac", k / 500 + 1),
            ..Default::default()
        });
    }
    i
}

/// Deterministic xorshift, so the varied fixture is the same on every run.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[(self.next() % xs.len() as u64) as usize]
    }
}

/// Titles that stress the collation: CJK, case variants, articles, natural
/// numbers, prefixes longer than 16 key bytes that differ late, exact
/// duplicates (index tie-break), empty titles and file names on every template
/// (and literal fallbacks).
fn varied(seed: u64, n: u32) -> CatalogInput {
    let mut r = Rng(seed);
    let stems = [
        "夜に駆ける",
        "夜に駆ける 2",
        "夜",
        "東京事変",
        "아리랑",
        "Aria",
        "aria",
        "ARIA",
        "Ária",
        "The Wall",
        "Wall",
        "A Day in the Life",
        "Track 2",
        "Track 10",
        "Track 02",
        "a very long common prefix title, movement",
        "A very long common prefix title, Movement",
        "a very long common prefix title, movement ii",
        "Prelude in C major no. 1",
        "Prelude in C major no. 1",
        "",
        "Re: Zero?",
        "Vol.",
        "🎵 song",
        "Ωmega",
        "zz",
    ];
    let artists = ["The Beatles", "beatles", "宇多田ヒカル", "Björk", "AC/DC"];
    let mut i = CatalogInput {
        artists: artists.iter().map(|s| (*s).into()).collect(),
        artist_sorts: vec!["Beatles, The".into(), String::new(), "Utada Hikaru".into()],
        genres: vec!["Rock".into(), "J-Pop".into(), "rock".into(), String::new()],
        source_uid: seed,
        ..Default::default()
    };
    i.folders.push(FolderInput::default());
    for f in 0..12u32 {
        i.folders.push(FolderInput {
            path: format!("{} {f}", r.pick(&["Music/夜", "Music/Aria", "music/aria"])),
            parent: 0,
        });
    }
    for a in 0..40u32 {
        i.albums.push(AlbumMeta {
            title: r.pick(&stems).to_owned(),
            album_artist: a % artists.len() as u32,
            original_date: PackedDate::from_year(1960 + (r.next() % 60) as u16),
            folder: 1 + a % 12,
            disc_count: 1 + (r.next() % 3) as u16,
            ..Default::default()
        });
    }
    for k in 0..n {
        let album = (r.next() % 40) as u32;
        let dc = i.albums[album as usize].disc_count;
        let disc = 1 + (r.next() % u64::from(dc)) as u16;
        let track_no = 1 + (r.next() % 30) as u16;
        let mut title = r.pick(&stems).to_owned();
        if r.next() % 3 == 0 {
            title.push_str(&format!(" {}", r.next() % 200));
        }
        let ext = r.pick(&["flac", "mp3", "FLAC", "ape", "opus"]);
        let file_name = match r.next() % 6 {
            0 => format!("{track_no:02} - {title}.{ext}"),
            1 => format!("{disc}-{track_no:02} - {title}.{ext}"),
            2 => format!("{track_no:02}. {title}.{ext}"),
            3 => format!("{track_no:02} {title}.{ext}"),
            4 => format!("{title} ({k}).{ext}"),
            _ => "noext".to_owned(),
        };
        i.tracks.push(TrackInput {
            title,
            artist: (r.next() % artists.len() as u64) as u32,
            album,
            genre: (r.next() % 4) as u32,
            folder: i.albums[album as usize].folder,
            track_no,
            disc_no: disc,
            duration_ms: (r.next() % 600_000) as u32,
            sample_rate: [44_100, 48_000, 96_000, 22_222][(r.next() % 4) as usize],
            bits_per_sample: 16,
            channels: 2,
            file_name,
            uid: k + 1,
            audio_key: if k % 5 == 0 { 0 } else { r.next() },
            loudness: (k % 7 == 0).then_some(LoudnessRec {
                integrated_lufs: -14.2,
                lra: 6.0,
                true_peak_dbtp: -1.0,
                plr: 12.8,
                dr: 9.0,
            }),
            ..Default::default()
        });
    }
    i
}

/// The benchmark's shape: 12-track albums, near-unique titles.
fn bench_shaped(n: u32) -> CatalogInput {
    let albums = n.div_ceil(12);
    let artists = (albums / 4).max(1);
    CatalogInput {
        artists: (0..artists).map(|a| format!("Artist {a:05}")).collect(),
        genres: vec!["Genre".into()],
        folders: (0..albums)
            .map(|f| FolderInput {
                path: format!("Music/Artist {:05}/Album {f:05}", f % artists),
                parent: NO_FOLDER,
            })
            .collect(),
        albums: (0..albums)
            .map(|a| AlbumMeta {
                title: format!("Album {a:05}"),
                album_artist: a % artists,
                original_date: PackedDate::from_year(1960 + (a % 60) as u16),
                folder: a,
                disc_count: 1,
                ..Default::default()
            })
            .collect(),
        tracks: (0..n)
            .map(|i| TrackInput {
                title: format!("Track {i:06} - a representative title"),
                artist: (i / 12) % artists,
                album: i / 12,
                folder: i / 12,
                track_no: (i % 12 + 1) as u16,
                disc_no: 1,
                duration_ms: 180_000 + i,
                sample_rate: 44_100,
                channels: 2,
                file_name: format!("{:02} - Track {i:06}.flac", i % 12 + 1),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

/// FNV-1a 64 over the bytes, mixed with the length.
fn digest(b: &[u8]) -> (usize, u64) {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &x in b {
        h = (h ^ u64::from(x)).wrapping_mul(0x0100_0000_01b3);
    }
    (b.len(), h)
}

#[test]
fn title_order_equals_a_full_key_reference_sort() {
    for input in [shared_prefixes(), varied(7, 3_000), varied(99, 500)] {
        let bytes = write_index(&input).unwrap();
        let rdr = IndexReader::new(SliceSource::new(&bytes));
        let mut idx: Vec<usize> = (0..input.tracks.len()).collect();
        idx.sort_by(|&a, &b| {
            collation::key(&input.tracks[a].title)
                .cmp(&collation::key(&input.tracks[b].title))
                .then(a.cmp(&b))
        });
        let mut buf = [0u8; 128];
        for (pos, &want) in idx.iter().enumerate() {
            let t = rdr
                .track(rdr.order(BrowseAxis::Title, pos as u32).unwrap())
                .unwrap();
            let n = rdr.resolve_str(t.title, &mut buf).unwrap();
            assert_eq!(
                &buf[..n],
                input.tracks[want].title.as_bytes(),
                "position {pos}"
            );
        }
    }
}

#[test]
fn baked_bytes_match_the_pre_optimization_baker() {
    // Digests of `write_index` output taken at 704d86a (before the prefix-key
    // title sort, parallel axes and scratch-buffer name matching). Re-pinned at
    // the v11 format bump: every fixture's provenance AND confidence are 0, so
    // both the TRACK_PROVENANCE and TRACK_CONFIDENCE sections are absent and the
    // ONLY change from the v10 bytes is the header's version byte (10 -> 11) at
    // offset 4; the lengths are unchanged (verified by resetting byte 4 and
    // matching the prior digests before this bump).
    let cases: [(&str, CatalogInput, (usize, u64)); 5] = [
        (
            "shared prefixes",
            shared_prefixes(),
            (385_988, 14_456_242_219_826_357_598),
        ),
        (
            "varied 7",
            varied(7, 3_000),
            (241_900, 15_793_320_149_118_292_062),
        ),
        (
            "varied 99",
            varied(99, 500),
            (42_720, 15_495_265_005_678_307_927),
        ),
        (
            "varied 3 (1 track)",
            varied(3, 1),
            (3_121, 4_375_534_214_186_721_177),
        ),
        (
            "bench shaped",
            bench_shaped(20_000),
            (2_162_702, 6_566_945_406_801_975_986),
        ),
    ];
    for (name, input, want) in cases {
        assert_eq!(digest(&write_index(&input).unwrap()), want, "{name}");
    }
}

#[test]
fn streamed_write_is_byte_identical_and_atomic() {
    let input = shared_prefixes();
    let dir = std::env::temp_dir().join(format!("sidx_stream_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.sidx");
    std::fs::write(&path, b"previous index").unwrap();

    let stats = write_index_to(&input, &[], &path).unwrap();
    let expected = write_index(&input).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    assert_eq!((stats.bytes, stats.tracks), (expected.len() as u64, 6_000));
    assert!(!dir.join("index.sidx.tmp").exists());

    let varied = varied(7, 3_000);
    write_index_to(&varied, &[], &path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), write_index(&varied).unwrap());

    let mut bad = input.clone();
    bad.tracks[0].album = 9_999;
    assert!(write_index_to(&bad, &[], &path).is_err());
    assert_eq!(
        std::fs::read(&path).unwrap(),
        write_index(&varied).unwrap(),
        "a failed bake leaves the old index"
    );
    assert!(!dir.join("index.sidx.tmp").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
