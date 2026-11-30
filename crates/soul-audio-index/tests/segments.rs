//! Cue images: the SEGMENTS section, segment-aware locators and the cue-image
//! side-file subtype, driven by hand-built segment tables (no cue parser).
#![cfg(feature = "build")]

use soul_audio_catalog::{
    Catalog, FLAG_SEGMENTED, InfoKind, NO_FOLDER, SEGMENT_HTOA, Segment, SideDetail, SideKind,
};
use soul_audio_core::SliceSource;
use soul_audio_index::IndexReader;
use soul_audio_index::build::{
    AlbumMeta, BakeError, CatalogInput, FolderInput, SegmentInput, SideFileInput, TrackInput,
    write_index,
};
use soul_audio_index::layout::{DIR_ENTRY_SIZE, segment_row, tag};

/// One image + cue album (3 virtual tracks) and one ordinary track in the same folder.
fn image_album() -> CatalogInput {
    let seg = |n: u8, start: u64, end: u64| TrackInput {
        title: format!("Part {n}"),
        disc_no: 1,
        track_no: u16::from(n),
        folder: 1,
        file_name: "Album.flac".into(),
        segment: Some(SegmentInput {
            start_sample: start,
            end_sample: end,
            cue_track: n,
            cue_side: Some(0),
            flags: if n == 1 { SEGMENT_HTOA } else { 0 },
        }),
        ..Default::default()
    };
    CatalogInput {
        tracks: vec![
            seg(1, 0, 44_100 * 60),
            seg(2, 44_100 * 60, 44_100 * 125),
            seg(3, 44_100 * 125, 0),
            TrackInput {
                title: "Bonus".into(),
                disc_no: 1,
                track_no: 4,
                folder: 1,
                file_name: "04 - Bonus.flac".into(),
                ..Default::default()
            },
        ],
        artists: vec!["A".into()],
        genres: vec!["G".into()],
        albums: vec![AlbumMeta {
            title: "Image".into(),
            folder: 1,
            disc_count: 1,
            ..Default::default()
        }],
        folders: vec![
            FolderInput {
                path: String::new(),
                parent: NO_FOLDER,
            },
            FolderInput {
                path: "Image".into(),
                parent: 0,
            },
        ],
        side_files: vec![SideFileInput {
            album: 0,
            name: "Album.cue".into(),
            kind: SideKind::Info,
            detail: SideDetail::CueImage {
                first_track: 0,
                count: 3,
            },
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn segments_round_trip_and_share_one_name() {
    let bytes = write_index(&image_album()).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert_eq!(
        rdr.segment(0),
        Some(Segment {
            start_sample: 0,
            end_sample: 2_646_000,
            cue_track: 1,
            cue: Some(0),
            flags: SEGMENT_HTOA
        })
    );
    assert_eq!(
        rdr.segment(2).map(|s| (s.start_sample, s.end_sample)),
        Some((5_512_500, 0))
    );
    assert_eq!(rdr.segment(3), None, "an ordinary track has no segment");
    assert!((0..3).all(|t| rdr.is_segmented(t)) && !rdr.is_segmented(3));
    assert!((0..3).all(|t| rdr.track(t).unwrap().flags & FLAG_SEGMENTED != 0));
    let mut b = [0u8; 64];
    for t in 0..3 {
        let n = rdr.file_name(t, &mut b).unwrap();
        assert_eq!(&b[..n], b"Album.flac");
    }
    let lit = rdr.section_len(tag::LITERAL_NAMES).unwrap() as usize;
    assert_eq!(
        lit,
        3 * soul_audio_index::layout::literal_row(2),
        "one row per virtual track…"
    );
    let once = bytes
        .windows(b"Album.flac".len())
        .filter(|w| *w == b"Album.flac")
        .count();
    assert_eq!(once, 1, "…all pointing at one heap string");
    assert_eq!(
        rdr.side_file(0, 0).unwrap().detail,
        SideDetail::CueImage {
            first_track: 0,
            count: 3
        }
    );
    assert!(rdr.section_len(tag::SEGMENTS).is_some());
}

#[test]
fn locators_address_segments() {
    let bytes = write_index(&image_album()).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert_eq!(rdr.resolve_locator_at("image/album.flac", Some(2)), Some(1));
    assert_eq!(rdr.resolve_locator_at("image/album.flac", Some(9)), None);
    assert_eq!(
        rdr.resolve_locator("image/album.flac"),
        None,
        "the image is never a whole-file track"
    );
    assert_eq!(rdr.resolve_locator("image/04 - bonus.flac"), Some(3));
    assert_eq!(
        rdr.resolve_locator_at("image/04 - bonus.flac", None),
        Some(3)
    );
    assert_eq!(
        rdr.resolve_locator_at("image/04 - bonus.flac", Some(4)),
        None,
        "a whole-file track has no segment 4"
    );
}

#[test]
fn no_segments_no_section() {
    let mut i = image_album();
    for t in &mut i.tracks {
        t.segment = None;
    }
    i.side_files[0].detail = SideDetail::Info(InfoKind::Cue);
    let bytes = write_index(&i).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert_eq!(rdr.section_len(tag::SEGMENTS), None);
    assert_eq!(
        rdr.side_file(0, 0).unwrap().detail,
        SideDetail::Info(InfoKind::Cue),
        "a cue-info side file"
    );
}

#[test]
fn an_embedded_cuesheet_has_no_cue_side_file() {
    let mut i = image_album();
    for t in &mut i.tracks[..3] {
        t.segment.as_mut().unwrap().cue_side = None;
    }
    i.side_files.clear();
    let bytes = write_index(&i).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert_eq!(
        rdr.segment(1).map(|s| (s.cue_track, s.cue)),
        Some((2, None))
    );
}

#[test]
fn three_byte_ids_round_trip() {
    let mut i = image_album();
    // 70,000 artists force w = 3.
    i.artists = (0..70_000).map(|k| format!("A{k}")).collect();
    let bytes = write_index(&i).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert_eq!(rdr.id_width(), 3);
    assert_eq!(
        rdr.section_len(tag::SEGMENTS),
        Some(3 * segment_row(3) as u32)
    );
    assert_eq!(
        rdr.segment(1).map(|s| (s.start_sample, s.cue_track, s.cue)),
        Some((2_646_000, 2, Some(0)))
    );
    assert_eq!(rdr.resolve_locator_at("image/album.flac", Some(3)), Some(2));
}

fn refused(what: &str, edit: &dyn Fn(&mut CatalogInput)) {
    let mut i = image_album();
    edit(&mut i);
    let e = write_index(&i).expect_err(what);
    assert!(
        matches!(
            e,
            BakeError::BadRef { .. }
                | BakeError::FieldOverflow { .. }
                | BakeError::BadSegment { .. }
        ),
        "{what}: {e}"
    );
    assert!(e.to_string().contains(what), "{what}: {e}");
}

fn seg(i: &mut CatalogInput, t: usize) -> &mut SegmentInput {
    i.tracks[t].segment.as_mut().unwrap()
}

#[test]
fn bad_segment_tables_are_bake_errors() {
    refused("segment.end_sample", &|i| seg(i, 0).end_sample = 0);
    refused("segment.end_sample", &|i| {
        seg(i, 1).end_sample = 44_100 * 60
    });
    refused("segment.start_sample", &|i| {
        seg(i, 2).start_sample = 1 << 40;
    });
    refused("segment.end_sample", &|i| seg(i, 1).end_sample = 1 << 40);
    // Overlap: track 2 starts before track 1 ends.
    refused("segment (overlaps", &|i| {
        seg(i, 1).start_sample = 44_100 * 59
    });
    // Unordered: cue TRACK numbers must rise with the start sample.
    refused("segment (out of order", &|i| {
        seg(i, 0).cue_track = 2;
        seg(i, 1).cue_track = 1;
    });
    refused("segment (out of order", &|i| seg(i, 1).cue_track = 1);
    // The image is never also a whole-file track.
    refused("segment (image also a whole-file track", &|i| {
        i.tracks[3].file_name = "Album.flac".into();
    });
    refused("segment.cue_side", &|i| seg(i, 0).cue_side = Some(1));
    // The cue must be a cue-image side file of the track's own album.
    refused("segment.cue_side", &|i| {
        i.side_files[0].detail = SideDetail::Info(InfoKind::Cue);
        for t in &mut i.tracks[..3] {
            t.segment.as_mut().unwrap().cue_side = Some(0);
        }
    });
    refused("segment.cue_side", &|i| {
        i.albums.push(AlbumMeta {
            title: "Other".into(),
            folder: 1,
            ..Default::default()
        });
        i.side_files[0].album = 1;
    });
    // A cue-image row must name exactly the virtual tracks that point at it.
    refused("side.cue_image", &|i| {
        i.side_files[0].detail = SideDetail::CueImage {
            first_track: 0,
            count: 2,
        }
    });
    refused("side.cue_image", &|i| {
        i.side_files[0].detail = SideDetail::CueImage {
            first_track: 1,
            count: 3,
        }
    });
    refused("side.cue_image", &|i| {
        i.side_files[0].detail = SideDetail::CueImage {
            first_track: 9,
            count: 3,
        }
    });
    refused("side.cue_image", &|i| {
        i.side_files[0].detail = SideDetail::Info(InfoKind::CueImage);
    });
    // Not contiguous in TrackId order: another track sorts between them.
    refused("side.cue_image", &|i| i.tracks[3].track_no = 2);
    refused("side.detail", &|i| i.side_files[0].kind = SideKind::Other);
    assert_eq!(
        BakeError::BadSegment {
            what: "segment (overlaps the previous one)",
            index: 2
        }
        .to_string(),
        "track #2: segment (overlaps the previous one)"
    );
}

#[test]
fn segment_order_follows_samples_not_input_order() {
    let mut i = image_album();
    i.tracks.swap(0, 2);
    // Input order no longer matches sample order; the table is still valid.
    i.side_files[0].detail = SideDetail::CueImage {
        first_track: 2,
        count: 3,
    };
    let bytes = write_index(&i).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert_eq!(rdr.resolve_locator_at("image/album.flac", Some(1)), Some(0));
    assert_eq!(rdr.segment(0).map(|s| s.start_sample), Some(0));
}

// ── a damaged SEGMENTS section reads as absent, never as a wrong segment ──

fn dir_entry(b: &[u8], t: u16) -> usize {
    let count = u32::from_le_bytes(b[56..60].try_into().unwrap()) as usize;
    let dir = u32::from_le_bytes(b[52..56].try_into().unwrap()) as usize;
    (0..count)
        .map(|i| dir + i * DIR_ENTRY_SIZE)
        .find(|&o| u16::from_le_bytes([b[o], b[o + 1]]) == t)
        .unwrap()
}

fn section(b: &[u8], t: u16) -> (usize, usize) {
    let e = dir_entry(b, t);
    let off = u32::from_le_bytes(b[e + 4..e + 8].try_into().unwrap()) as usize;
    let len = u32::from_le_bytes(b[e + 8..e + 12].try_into().unwrap()) as usize;
    (off, len)
}

/// Every segment lookup on `bytes` agrees with the undamaged index or misses.
fn segments_miss_or_agree(good: &[u8], bytes: &[u8], what: &str) {
    let (g, r) = (
        IndexReader::new(SliceSource::new(good)),
        IndexReader::new(SliceSource::new(bytes)),
    );
    for id in 0..5 {
        let got = r.segment(id);
        assert!(got.is_none() || got == g.segment(id), "{what}: track {id}");
    }
    for n in 0..5 {
        let got = r.resolve_locator_at("image/album.flac", Some(n));
        assert!(
            got.is_none() || got == g.resolve_locator_at("image/album.flac", Some(n)),
            "{what}: segment {n}"
        );
    }
}

#[test]
fn a_malformed_segments_section_reads_as_absent() {
    let b = write_index(&image_album()).unwrap();
    let e = dir_entry(&b, tag::SEGMENTS);
    let len = section(&b, tag::SEGMENTS).1 as u32;
    // Not whole rows, and more rows than tracks.
    for bad in [len - 1, len + 1, 5 * segment_row(2) as u32] {
        let mut c = b.clone();
        c[e + 8..e + 12].copy_from_slice(&bad.to_le_bytes());
        let r = IndexReader::new(SliceSource::new(&c));
        assert!(r.is_current(), "len {bad}");
        assert_eq!(r.section_len(tag::SEGMENTS), None, "len {bad}: dropped");
        assert_eq!(r.segment(0), None);
        assert_eq!(r.resolve_locator_at("image/album.flac", Some(2)), None);
        assert_eq!(r.track_count(), 4);
        // The track rows still say "virtual": never a whole-file track.
        assert!((0..3).all(|t| r.is_segmented(t)) && !r.is_segmented(3));
        assert_eq!(
            r.resolve_locator("image/album.flac"),
            None,
            "len {bad}: a dropped section never resolves the image as a whole file"
        );
        assert_eq!(r.resolve_locator("image/04 - bonus.flac"), Some(3));
    }
}

#[test]
fn a_missing_segment_row_never_reads_as_a_whole_file() {
    let good = write_index(&image_album()).unwrap();
    let (off, _) = section(&good, tag::SEGMENTS);
    let row = segment_row(2);
    // Row 2 (TrackId 2) re-keyed to an id past every track: no row for 2.
    let mut c = good.clone();
    c[off + 2 * row..off + 2 * row + 2].copy_from_slice(&0xFFF0u16.to_le_bytes());
    let r = IndexReader::new(SliceSource::new(&c));
    assert!(r.is_segmented(2));
    assert_eq!(r.segment(2), None);
    assert_eq!(r.resolve_locator_at("image/album.flac", Some(3)), None);
    assert_eq!(r.resolve_locator("image/album.flac"), None);
    assert_eq!(r.resolve_locator_at("image/album.flac", Some(1)), Some(0));
}

#[test]
fn a_cue_index_naming_another_kind_of_side_file_is_a_miss() {
    let mut i = image_album();
    i.side_files.push(SideFileInput {
        album: 0,
        name: "x.jpg".into(),
        kind: SideKind::Image,
        ..Default::default()
    });
    let good = write_index(&i).unwrap();
    let (off, _) = section(&good, tag::SEGMENTS);
    let mut c = good.clone();
    c[off + 12..off + 14].copy_from_slice(&1u16.to_le_bytes()); // TrackId 0's cue -> x.jpg
    let r = IndexReader::new(SliceSource::new(&c));
    assert_eq!(r.segment(0), None);
    assert_eq!(r.resolve_locator_at("image/album.flac", Some(1)), None);
    assert_eq!(r.resolve_locator("image/album.flac"), None);
}

#[test]
fn misordered_duplicated_or_invalid_segment_rows_miss() {
    let good = write_index(&image_album()).unwrap();
    let (off, len) = section(&good, tag::SEGMENTS);
    let row = segment_row(2);
    let rows = len / row;
    assert_eq!(rows, 3);
    for i in 0..rows {
        for j in 0..rows {
            if i == j {
                continue;
            }
            let mut c = good.clone();
            for k in 0..row {
                c.swap(off + i * row + k, off + j * row + k);
            }
            segments_miss_or_agree(&good, &c, &format!("swap {i}<->{j}"));
            let mut c = good.clone();
            c.copy_within(off + i * row..off + i * row + 2, off + j * row);
            segments_miss_or_agree(&good, &c, &format!("key {i}->{j}"));
        }
    }
    // Row contents that cannot be a segment: end before start, a cue index
    // past the album's side files.
    let r1 = off + row; // TrackId 1: start at +2, end at +7, cue at +12
    let mut c = good.clone();
    c[r1 + 7..r1 + 12].copy_from_slice(&[1, 0, 0, 0, 0]);
    let rdr = IndexReader::new(SliceSource::new(&c));
    assert_eq!(rdr.segment(1), None, "end <= start");
    assert_eq!(rdr.resolve_locator_at("image/album.flac", Some(2)), None);
    assert_eq!(
        rdr.resolve_locator("image/album.flac"),
        None,
        "a damaged segment row is no whole-file track either"
    );
    let mut c = good.clone();
    c[r1 + 12..r1 + 14].copy_from_slice(&5u16.to_le_bytes());
    assert_eq!(
        IndexReader::new(SliceSource::new(&c)).segment(1),
        None,
        "cue past the album's side files"
    );
}

#[test]
fn a_damaged_cue_image_row_reads_as_corrupt() {
    use soul_audio_index::layout::{side_cols, side_row};
    let good = write_index(&image_album()).unwrap();
    let (off, len) = section(&good, tag::SIDE_FILES);
    assert_eq!(len, side_row(2));
    let c = side_cols(2);
    let mut b = good.clone();
    b[off + c.ext..off + c.ext + 4].copy_from_slice(&3u32.to_le_bytes()); // 3 + 3 > 4 tracks
    let rdr = IndexReader::new(SliceSource::new(&b));
    assert!(rdr.side_file(0, 0).is_err());
    let mut b = good.clone();
    b[off + c.fmt] = 0; // count 0
    assert!(
        IndexReader::new(SliceSource::new(&b))
            .side_file(0, 0)
            .is_err()
    );
}
