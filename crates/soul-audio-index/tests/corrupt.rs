//! A corrupt, truncated or foreign `.soulidx` never panics the reader: it reads
//! as an empty catalog (structural damage) or as per-call errors (damaged row
//! contents). The DAP reads whatever is on the card.
#![cfg(feature = "build")]

use soul_audio_catalog::{BrowseAxis, Catalog, NO_FOLDER, PackedDate, StrRef};
use soul_audio_core::SliceSource;
use soul_audio_index::IndexReader;
use soul_audio_index::build::{
    AlbumMeta, CatalogInput, FolderInput, PlaylistInput, TrackInput, write_index,
};
use soul_audio_index::layout::{DIR_ENTRY_SIZE, tag};

/// Every optional section the baker writes today is present: a literal name,
/// an exotic rate, a playlist, a disc subtitle, an escaped long string.
fn fixture() -> Vec<u8> {
    let t = |title: &str, album: u32, disc: u16, n: u16, file: &str| TrackInput {
        title: title.into(),
        album,
        folder: 2,
        disc_no: disc,
        track_no: n,
        sample_rate: 44_100,
        bits_per_sample: 16,
        channels: 2,
        file_name: file.into(),
        ..Default::default()
    };
    let mut tracks = vec![
        t("Aria", 0, 1, 1, "1-01 - Aria.flac"),
        t("Odd", 0, 2, 1, "odd name.flac"),
        t("Zeta", 1, 1, 1, "01 - Zeta.flac"),
    ];
    tracks[1].sample_rate = 37_800;
    tracks[1].disc_subtitle = "Second".into();
    tracks[2].title = "L".repeat(300);
    tracks[2].file_name = format!("01 - {}.flac", "L".repeat(300));
    let input = CatalogInput {
        tracks,
        artists: vec!["Bach".into()],
        genres: vec!["Classical".into()],
        albums: vec![
            AlbumMeta {
                title: "Goldberg".into(),
                folder: 2,
                disc_count: 2,
                original_date: PackedDate::from_year(1981),
                ..Default::default()
            },
            AlbumMeta {
                title: "Later".into(),
                folder: 2,
                disc_count: 1,
                ..Default::default()
            },
        ],
        folders: vec![
            FolderInput::default(),
            FolderInput {
                path: "Bach".into(),
                parent: 0,
            },
            FolderInput {
                path: "Bach/Goldberg".into(),
                parent: 1,
            },
        ],
        playlists: vec![PlaylistInput {
            name: "Mix".into(),
            tracks: vec![2, 0],
        }],
        ..Default::default()
    };
    write_index(&input).unwrap()
}

/// Call every reader accessor over a range of ids; only panics matter.
fn sweep(rdr: &IndexReader<SliceSource<'_>>) {
    let mut buf = [0u8; 600];
    let n = rdr.track_count().min(64) + 2;
    for i in 0..n {
        let _ = rdr.track(i);
        let _ = rdr.album(i);
        let _ = rdr.folder(i);
        let _ = rdr.file_name(i, &mut buf);
        let _ = rdr.file_name(i, &mut [0u8; 4]);
        let _ = rdr.folder_path(i, &mut buf);
        let _ = rdr.artist_name(i, &mut buf);
        let _ = rdr.artist_sort_name(i, &mut buf);
        let _ = rdr.genre_name(i, &mut buf);
        let _ = rdr.album_track_count(i);
        for k in 0..4 {
            let _ = rdr.album_track(i, k);
            let _ = rdr.disc(i, k as u16);
            let _ = rdr.playlist_track(i, k);
        }
        let _ = rdr.playlist_len(i);
        let _ = rdr.playlist_name(i, &mut buf);
        for axis in [
            BrowseAxis::Title,
            BrowseAxis::ArtistAlbumTrack,
            BrowseAxis::Album,
            BrowseAxis::Folder,
            BrowseAxis::Genre,
        ] {
            let _ = rdr.order(axis, i);
        }
        if let Ok(t) = rdr.track(i) {
            let _ = rdr.resolve_str(t.title, &mut buf);
        }
    }
    let _ = rdr.resolve_str(
        StrRef {
            off: u32::MAX,
            len: u16::MAX,
        },
        &mut [0u8; 70_000],
    );
    for key in [
        "bach/goldberg/1-01 - aria.flac",
        "bach/goldberg/odd name.flac",
        "",
        "/",
        "x/y/z",
    ] {
        let _ = rdr.resolve_locator(key);
    }
}

fn open(b: &[u8]) -> IndexReader<SliceSource<'_>> {
    let rdr = IndexReader::new(SliceSource::new(b));
    sweep(&rdr);
    rdr
}

fn assert_empty(b: &[u8], what: &str) {
    let rdr = open(b);
    assert!(!rdr.is_current(), "{what}: must not read as current");
    assert_eq!(
        (
            rdr.track_count(),
            rdr.album_count(),
            rdr.folder_count(),
            rdr.playlist_count()
        ),
        (0, 0, 0, 0),
        "{what}: must read as an empty catalog"
    );
}

fn dir_entry_offset(b: &[u8], t: u16) -> usize {
    let count = u32::from_le_bytes(b[56..60].try_into().unwrap()) as usize;
    let dir = u32::from_le_bytes(b[52..56].try_into().unwrap()) as usize;
    (0..count)
        .map(|i| dir + i * DIR_ENTRY_SIZE)
        .find(|&o| u16::from_le_bytes([b[o], b[o + 1]]) == t)
        .unwrap()
}

#[test]
fn the_fixture_itself_reads_back() {
    let b = fixture();
    let rdr = open(&b);
    assert!(rdr.is_current());
    assert_eq!(rdr.track_count(), 3);
    for t in [tag::LITERAL_NAMES, tag::RATES, tag::PLAYLISTS] {
        assert!(rdr.section_len(t).is_some(), "tag {t:#x}");
    }
}

#[test]
fn a_truncated_file_reads_as_empty_at_every_offset() {
    let b = fixture();
    for cut in 0..b.len() {
        assert_empty(&b[..cut], &format!("cut at {cut}"));
    }
}

#[test]
fn garbage_and_zero_headers_read_as_no_index() {
    let zero = vec![0u8; 256];
    assert_empty(&zero, "zero header");
    assert_eq!(
        IndexReader::new(SliceSource::new(&zero)).format_version(),
        None
    );
    let mut x = 0x2545_F491u32;
    let garbage: Vec<u8> = (0..4096)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
    assert_empty(&garbage, "garbage");
    let mut magic_then_garbage = garbage.clone();
    magic_then_garbage[..6].copy_from_slice(b"SIDX\x09\x00");
    assert_empty(&magic_then_garbage, "magic + garbage");
}

#[test]
fn unsupported_id_and_offset_widths_read_as_no_index() {
    let b = fixture();
    for w in [0u8, 1, 4, 5, 255] {
        let mut c = b.clone();
        c[8] = w;
        assert_empty(&c, &format!("id_width {w}"));
    }
    for ow in [0u8, 2, 3, 8] {
        let mut c = b.clone();
        c[9] = ow;
        assert_empty(&c, &format!("off_width {ow}"));
    }
    // The baked file is w = 2; claiming w = 3 breaks every section size.
    let mut c = b.clone();
    c[8] = 3;
    assert_empty(&c, "id_width 2 -> 3");
}

#[test]
fn a_directory_or_header_pointing_past_eof_reads_as_empty() {
    let b = fixture();
    let len = b.len() as u32;
    let set = |c: &mut Vec<u8>, at: usize, v: u32| c[at..at + 4].copy_from_slice(&v.to_le_bytes());
    for t in [
        tag::TRACKS,
        tag::FOLDERS,
        tag::PLAYLISTS,
        tag::LITERAL_NAMES,
    ] {
        let e = dir_entry_offset(&b, t);
        for off in [len, len - 1, u32::MAX - 3, u32::MAX] {
            let mut c = b.clone();
            set(&mut c, e + 4, off);
            assert_empty(&c, &format!("tag {t:#x} off {off}"));
        }
        let mut c = b.clone();
        set(&mut c, e + 8, u32::MAX);
        assert_empty(&c, &format!("tag {t:#x} len MAX"));
    }
    // Header fields: heap and directory past EOF, a huge directory count.
    for (at, v) in [
        (44, len),
        (48, len),
        (44, u32::MAX),
        (48, u32::MAX),
        (52, len),
        (52, u32::MAX - 5),
        (56, u32::MAX),
    ] {
        let mut c = b.clone();
        set(&mut c, at, v);
        assert_empty(&c, &format!("header @{at} = {v}"));
    }
}

#[test]
fn section_sizes_must_match_the_header_counts() {
    let b = fixture();
    // A TRACKS section one row short / one byte off, and counts that overstate it.
    for (t, delta) in [
        (tag::TRACKS, -1i64),
        (tag::ALBUMS, 1),
        (tag::DISCS, -6),
        (tag::ORDERS, -2),
        (tag::FOLDER_LOCATOR, 2),
        (tag::LITERAL_NAMES, -1),
        (tag::RATES, 1),
    ] {
        let e = dir_entry_offset(&b, t);
        let mut c = b.clone();
        let l = u32::from_le_bytes(c[e + 8..e + 12].try_into().unwrap());
        let l = (i64::from(l) + delta) as u32;
        c[e + 8..e + 12].copy_from_slice(&l.to_le_bytes());
        assert_empty(&c, &format!("tag {t:#x} len {delta:+}"));
    }
    for (at, what) in [
        (12, "tracks"),
        (16, "albums"),
        (20, "artists"),
        (24, "genres"),
        (28, "folders"),
        (32, "playlists"),
        (60, "discs"),
    ] {
        for v in [4u32, 0x4000_0000, u32::MAX] {
            let mut c = b.clone();
            c[at..at + 4].copy_from_slice(&v.to_le_bytes());
            assert_empty(&c, &format!("{what} count = {v}"));
        }
    }
    // A required section missing from the directory.
    let mut c = b.clone();
    let e = dir_entry_offset(&b, tag::FOLDER_LOCATOR);
    c[e..e + 2].copy_from_slice(&0x7777u16.to_le_bytes());
    assert_empty(&c, "missing FOLDER_LOCATOR");
}

#[test]
fn damaged_row_contents_never_panic() {
    // Every byte (header, directory, rows, heap) set to a few hostile values.
    let b = fixture();
    for i in 0..b.len() {
        for v in [0x00u8, 0xFF, 0x7F, 0x80, b[i] ^ 0x01] {
            let mut c = b.clone();
            c[i] = v;
            let _ = open(&c);
        }
    }
}

#[test]
fn an_empty_library_is_current_and_sweeps_cleanly() {
    let b = write_index(&CatalogInput::default()).unwrap();
    let rdr = open(&b);
    assert!(rdr.is_current());
    assert_eq!(rdr.track_count(), 0);
    let one_root = write_index(&CatalogInput {
        folders: vec![FolderInput {
            path: String::new(),
            parent: NO_FOLDER,
        }],
        ..Default::default()
    })
    .unwrap();
    let r = open(&one_root);
    assert_eq!((r.folder_count(), r.resolve_locator("x.flac")), (1, None));
}
