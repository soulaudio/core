//! The v9 reader path over REAL baked bytes allocates nothing. The
//! architecture-tests probe only sees an empty header, so this one exercises
//! templated + literal file names, folder paths, discs, the locator and an
//! order axis end to end (bake first, then measure the reads).
#![cfg(feature = "build")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

struct Counting;
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.with(|c| c.set(c.get().wrapping_add(1)));
        // SAFETY: forwarding to the system allocator with the same layout.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: forwarding to the system allocator with the same ptr/layout.
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static GA: Counting = Counting;

#[test]
fn v9_reader_paths_do_not_allocate() {
    use soul_audio_catalog::{BrowseAxis, Catalog, NO_FOLDER, PackedDate, SideKind, SideRole};
    use soul_audio_core::SliceSource;
    use soul_audio_index::IndexReader;
    use soul_audio_index::build::{
        AlbumMeta, CatalogInput, FolderInput, GhostInput, SegmentInput, SideFileInput, TrackInput,
        write_index,
    };

    let input = CatalogInput {
        tracks: vec![
            TrackInput {
                title: "Dawn".into(),
                folder: 1,
                disc_no: 2,
                track_no: 1,
                file_name: "2-01 - Dawn.flac".into(),
                disc_subtitle: "Mondstadt".into(),
                uid: 5,
                ..Default::default()
            },
            TrackInput {
                title: "Dusk".into(),
                folder: 1,
                disc_no: 1,
                track_no: 1,
                file_name: "odd name.flac".into(),
                uid: 6,
                ..Default::default()
            },
            // A virtual track (embedded cue sheet: no cue side file).
            TrackInput {
                title: "Part".into(),
                folder: 1,
                disc_no: 2,
                track_no: 2,
                file_name: "Image.flac".into(),
                uid: 7,
                segment: Some(SegmentInput {
                    start_sample: 588,
                    end_sample: 0,
                    cue_track: 1,
                    cue_side: None,
                    flags: 0,
                }),
                ..Default::default()
            },
        ],
        artists: vec!["HOYO-MiX".into()],
        genres: vec!["Game".into()],
        albums: vec![AlbumMeta {
            title: "Suite".into(),
            folder: 1,
            disc_count: 2,
            original_date: PackedDate::UNKNOWN,
            ..Default::default()
        }],
        folders: vec![
            FolderInput {
                path: String::new(),
                parent: NO_FOLDER,
            },
            FolderInput {
                path: "Suite".into(),
                parent: 0,
            },
        ],
        side_files: vec![SideFileInput {
            album: 0,
            name: "Scans/Back.jpg".into(),
            kind: SideKind::Image,
            role: SideRole::Back,
            ..Default::default()
        }],
        ghosts: vec![GhostInput {
            uid: 9,
            name: "gone.flac".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let bytes = write_index(&input).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    let mut buf = [0u8; 64];

    let before = ALLOCS.with(Cell::get);
    let t = rdr.track(1).unwrap();
    let templated = rdr.file_name(1, &mut buf).unwrap();
    let literal = rdr.file_name(0, &mut buf).unwrap();
    let p = rdr.folder_path(t.folder, &mut buf).unwrap();
    let d = rdr.disc(0, 2).unwrap();
    let sub = rdr.resolve_str(d.subtitle, &mut buf).unwrap();
    let hit = rdr.resolve_locator("suite/2-01 - dawn.flac");
    let first = rdr.order(BrowseAxis::Title, 0).unwrap();
    let u = rdr.id_for_uid(6);
    let sf = rdr.side_file(0, 0).unwrap();
    let g = rdr.ghost(0).unwrap();
    let seg = rdr.segment(2).map(|s| s.start_sample);
    let virt = rdr.resolve_locator_at("suite/image.flac", Some(1));
    let flagged = rdr.is_segmented(2) && rdr.resolve_locator("suite/image.flac").is_none();
    let after = ALLOCS.with(Cell::get);

    assert_eq!(before, after, "the v9 reader path allocated");
    assert_eq!(
        (templated, literal, p, sub, hit, first),
        (16, 13, 5, 9, Some(1), 1)
    );
    assert_eq!((u, sf.album, g.uid), (Some(0), 0, 9));
    assert_eq!((seg, virt, flagged), (Some(588), Some(2), true));
}
