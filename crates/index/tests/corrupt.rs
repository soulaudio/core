//! A corrupt, truncated or foreign `.soulidx` never panics the reader: it reads
//! as an empty catalog (structural damage) or as per-call errors (damaged row
//! contents). The DAP reads whatever is on the card.
#![cfg(feature = "build")]

use soul_audio_catalog::{
    BrowseAxis, Catalog, CatalogError, ImageFormat, LYRICS_SYNCED, LoudnessRec, NO_FOLDER,
    PackedDate, SideDetail, SideKind, SideRole, StrRef,
};
use soul_audio_core::SliceSource;
use soul_audio_index::IndexReader;
use soul_audio_index::build::{
    AlbumMeta, CatalogInput, FolderInput, GhostInput, PlaylistInput, SideFileInput, TrackInput,
    write_index,
};
use soul_audio_index::layout::{DIR_ENTRY_SIZE, side_cols, side_row, tag};

/// The v9 optional sections the fixture carries (besides the 7b ones).
const OPTIONAL: [u16; 10] = [
    tag::UIDS,
    tag::UID_INDEX,
    tag::AUDIO_KEYS,
    tag::ALBUM_UIDS,
    tag::TRACK_MBIDS,
    tag::ALBUM_MBIDS,
    tag::LOUDNESS,
    tag::SIDE_FILES,
    tag::GHOSTS,
    tag::JOURNAL,
];

fn mbid_text(k: u8) -> String {
    format!("0b1e5b0a-1111-4222-8333-4444555566{k:02x}")
}

/// Every optional section the baker writes is present: a literal name, an
/// exotic rate, a playlist, a disc subtitle, an escaped long string, uids +
/// uid index, audio keys, album uids, both MBID sections, loudness, side files
/// (with a paired lyrics file), ghosts and the journal.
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
    tracks[2].sample_rate = 37_800; // two RATES rows: a key can be duplicated
    tracks[1].disc_subtitle = "Second".into();
    tracks[2].title = "L".repeat(300);
    tracks[2].file_name = format!("01 - {}.flac", "L".repeat(300));
    for (k, t) in tracks.iter_mut().enumerate() {
        t.uid = 100 - k as u32; // uid order is the reverse of input order
        t.audio_key = 0x8000_0000_0000_0000 | k as u64;
        t.mbid = mbid_text(k as u8);
        t.loudness = Some(LoudnessRec {
            integrated_lufs: -10.0 - k as f32,
            ..Default::default()
        });
    }
    let mut input = CatalogInput {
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
        side_files: vec![
            SideFileInput {
                album: 0,
                name: "Scans/Back.jpg".into(),
                kind: SideKind::Image,
                role: SideRole::Back,
                size: 1 << 33,
                detail: SideDetail::Image {
                    format: Some(ImageFormat::Png),
                    width: 640,
                    height: 480,
                },
                ..Default::default()
            },
            SideFileInput {
                album: 0,
                name: "1-01 - Aria.lrc".into(),
                kind: SideKind::Lyrics,
                detail: SideDetail::Lyrics {
                    track: Some(0),
                    flags: LYRICS_SYNCED,
                },
                ..Default::default()
            },
            SideFileInput {
                album: 1,
                name: "info.txt".into(),
                kind: SideKind::Info,
                ..Default::default()
            },
        ],
        ghosts: vec![GhostInput {
            uid: 7,
            folder: 1,
            name: "gone.flac".into(),
            title: "Gone".into(),
            ..Default::default()
        }],
        journal: vec![("a/x.flac".into(), "b/x.flac".into())],
        ..Default::default()
    };
    input.albums[0].uid = 50;
    input.albums[0].mb_album_id = mbid_text(0xA0);
    input.albums[1].mb_album_id = mbid_text(0xA1);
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
        let _ = rdr.track_uid(i);
        let _ = rdr.id_for_uid(i);
        let _ = rdr.id_for_uid(100 - i);
        let _ = rdr.audio_key(i);
        let _ = rdr.album_uid(i);
        let _ = rdr.mbid(i);
        let _ = rdr.album_mbid(i);
        let _ = rdr.loudness(i);
        let _ = rdr.side_file_count(i);
        for k in 0..4 {
            if let Ok(sf) = rdr.side_file(i, k) {
                let _ = rdr.resolve_str(sf.name, &mut buf);
            }
        }
        let _ = rdr.lyrics_for(i);
        let _ = rdr.segment(i);
        if let Ok(g) = rdr.ghost(i) {
            for x in [g.name, g.title, g.artist, g.album] {
                let _ = rdr.resolve_str(x, &mut buf);
            }
        }
        if let Ok(j) = rdr.journal_entry(i) {
            let _ = rdr.resolve_str(j.old, &mut buf);
            let _ = rdr.resolve_str(j.new, &mut buf);
        }
    }
    let _ = (
        rdr.ghost_count(),
        rdr.journal_len(),
        rdr.id_for_uid(u32::MAX),
    );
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
        let _ = rdr.resolve_locator_at(key, Some(1));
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
    for t in OPTIONAL {
        assert!(rdr.section_len(t).is_some(), "tag {t:#x}");
    }
    assert_eq!(rdr.id_for_uid(100), Some(0), "input 0 (Aria) is TrackId 0");
    assert!(rdr.lyrics_for(0).is_some());
    assert_eq!(
        (rdr.ghost_count(), rdr.journal_len(), rdr.side_file_count(0)),
        (1, 1, 2)
    );
}

fn set_len(b: &mut [u8], t: u16, len: u32) {
    let e = dir_entry_offset(b, t);
    b[e + 8..e + 12].copy_from_slice(&len.to_le_bytes());
}

fn len_of(b: &[u8], t: u16) -> u32 {
    let e = dir_entry_offset(b, t);
    u32::from_le_bytes(b[e + 8..e + 12].try_into().unwrap())
}

/// Each v9 optional feature's accessor on the fixture: `true` = it answers.
fn feature_answers(r: &IndexReader<SliceSource<'_>>, t: u16) -> bool {
    match t {
        tag::UIDS | tag::UID_INDEX => r.track_uid(0).is_some() || r.id_for_uid(100).is_some(),
        tag::AUDIO_KEYS => (0..3).any(|i| r.audio_key(i).is_some()),
        tag::ALBUM_UIDS => r.album_uid(0).is_some(),
        tag::TRACK_MBIDS => (0..3).any(|i| r.mbid(i).is_some()),
        tag::ALBUM_MBIDS => r.album_mbid(1).is_some(),
        tag::LOUDNESS => (0..3).any(|i| r.loudness(i).is_some()),
        tag::SIDE_FILES => (0..2).any(|a| r.side_file(a, 0).is_ok()),
        tag::GHOSTS => r.ghost_count() > 0,
        tag::JOURNAL => r.journal_len() > 0,
        _ => unreachable!(),
    }
}

#[test]
fn a_malformed_optional_section_reads_as_absent_and_the_catalog_survives() {
    let b = fixture();
    for t in OPTIONAL {
        let l = len_of(&b, t);
        for bad in [l - 1, l + 1] {
            let mut c = b.clone();
            set_len(&mut c, t, bad);
            let r = open(&c);
            assert!(
                r.is_current(),
                "tag {t:#x} len {bad}: the catalog stays readable"
            );
            assert_eq!(r.track_count(), 3, "tag {t:#x} len {bad}");
            assert_eq!(r.section_len(t), None, "tag {t:#x} len {bad}: dropped");
            assert!(
                !feature_answers(&r, t),
                "tag {t:#x} len {bad}: reads as absent"
            );
        }
    }
    // The uid pair is all-or-nothing: an index without UIDS (or the reverse) is dropped.
    for (gone, other) in [(tag::UIDS, tag::UID_INDEX), (tag::UID_INDEX, tag::UIDS)] {
        let mut c = b.clone();
        let e = dir_entry_offset(&c, gone);
        c[e..e + 2].copy_from_slice(&0x7777u16.to_le_bytes());
        let r = open(&c);
        assert_eq!(r.section_len(other), None, "{other:#x} without {gone:#x}");
        assert_eq!((r.track_uid(0), r.id_for_uid(100)), (None, None));
    }
    // A sparse section claiming more rows than there are entities.
    let mut c = b.clone();
    set_len(&mut c, tag::TRACK_MBIDS, 4 * 18);
    assert_eq!(
        open(&c).section_len(tag::TRACK_MBIDS),
        None,
        "4 mbid rows for 3 tracks"
    );
}

/// Every binary-searched lookup on `r` agrees with the undamaged `good`
/// reader or misses — it never answers with another entity's value.
fn lookups_miss_or_agree(
    good: &IndexReader<SliceSource<'_>>,
    r: &IndexReader<SliceSource<'_>>,
    what: &str,
) {
    let mut a = [0u8; 600];
    let mut g = [0u8; 600];
    for id in 0..4 {
        let pairs = [
            (r.mbid(id).map(|m| m.0), good.mbid(id).map(|m| m.0)),
            (
                r.album_mbid(id).map(|m| m.0),
                good.album_mbid(id).map(|m| m.0),
            ),
        ];
        for (got, want) in pairs {
            assert!(got.is_none() || got == want, "{what}: id {id}");
        }
        let (got, want) = (r.loudness(id), good.loudness(id));
        assert!(got.is_none() || got == want, "{what}: loudness {id}");
        if let Ok(t) = r.track(id) {
            assert_eq!(Ok(t), good.track(id), "{what}: track {id} (rate)");
        }
        if let Ok(n) = r.file_name(id, &mut a) {
            let k = good.file_name(id, &mut g).unwrap();
            assert_eq!(&a[..n], &g[..k], "{what}: file name {id}");
        }
    }
    for uid in [97, 98, 99, 100, 101] {
        let (got, want) = (r.id_for_uid(uid), good.id_for_uid(uid));
        assert!(
            got.is_none() || got == want,
            "{what}: uid {uid}: {got:?} vs {want:?}"
        );
    }
}

/// `(off, len)` of section `t`.
fn section(b: &[u8], t: u16) -> (usize, usize) {
    let e = dir_entry_offset(b, t);
    let off = u32::from_le_bytes(b[e + 4..e + 8].try_into().unwrap()) as usize;
    (off, len_of(b, t) as usize)
}

#[test]
fn misordered_or_duplicated_lookup_keys_miss_but_never_return_another_entitys_row() {
    let b = fixture();
    let good = open(&b);
    let w = 2usize;
    // (section, row size, key bytes at the row start); UID_INDEX rows are the key.
    let keyed = [
        (tag::UID_INDEX, w, w),
        (tag::TRACK_MBIDS, w + 16, w),
        (tag::ALBUM_MBIDS, w + 16, w),
        (tag::LOUDNESS, w + 10, w),
        (tag::RATES, w + 4, w),
    ];
    for (t, row, key) in keyed {
        let (off, len) = section(&b, t);
        let rows = len / row;
        assert!(rows >= 2, "tag {t:#x} needs two rows");
        for i in 0..rows {
            for j in 0..rows {
                if i == j {
                    continue;
                }
                // Swapped rows (out of order).
                let mut c = b.clone();
                for k in 0..row {
                    c.swap(off + i * row + k, off + j * row + k);
                }
                lookups_miss_or_agree(&good, &open(&c), &format!("tag {t:#x} swap {i}<->{j}"));
                // Row j's key overwritten with row i's (duplicate key; sorted
                // but not strictly when the rows are adjacent).
                let mut c = b.clone();
                c.copy_within(off + i * row..off + i * row + key, off + j * row);
                lookups_miss_or_agree(&good, &open(&c), &format!("tag {t:#x} key {i}->{j}"));
            }
        }
    }
    // A uid duplicated inside UIDS (the confirm of `id_for_uid`).
    let (off, len) = section(&b, tag::UIDS);
    for i in 0..len / 4 {
        for j in 0..len / 4 {
            if i != j {
                let mut c = b.clone();
                c.copy_within(off + 4 * i..off + 4 * i + 4, off + 4 * j);
                lookups_miss_or_agree(&good, &open(&c), &format!("UIDS {i}->{j}"));
            }
        }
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

#[test]
fn unknown_side_codes_read_as_corrupt() {
    let b = fixture();
    let (off, _) = section(&b, tag::SIDE_FILES);
    let (row, c) = (side_row(2), side_cols(2));
    // Rows: album 0 = [Back.jpg (Image), Aria.lrc (Lyrics)], album 1 = [info.txt (Info)].
    for (album, k, col, v) in [(0u32, 0u32, c.fmt, 200u8), (1, 0, c.role, 200)] {
        let at = off + (album as usize * 2 + k as usize) * row + col;
        let mut x = b.clone();
        x[at] = v;
        let r = open(&x);
        assert_eq!(
            r.side_file(album, k),
            Err(CatalogError::Corrupt),
            "album {album} col {col}"
        );
    }
}
