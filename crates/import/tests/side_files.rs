//! Side files are discovered in the walk, attributed to their album root,
//! classified, and baked as side rows (lyrics paired to their track).

use std::fs;
use std::path::{Path, PathBuf};

use soul_audio_catalog::{
    Catalog, ImageFormat, InfoKind, LYRICS_SYNCED, SideDetail, SideKind, SideRole,
};
use soul_audio_core::SliceSource;
use soul_audio_import::{CoverChoice, ScanCache, scan_incremental};
use soul_audio_index::IndexReader;
use soul_audio_index::build::write_index;

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

/// A FLAC with TITLE + ALBUM (+ distinct audio bytes).
fn flac(title: &str, album: &str, seed: u8) -> Vec<u8> {
    // STREAMINFO: 44.1 kHz, stereo, 16-bit, 88,200 samples.
    let mut v = b"fLaC".to_vec();
    v.extend_from_slice(&[0x00, 0, 0, 34]);
    let mut si = [0u8; 34];
    si[10] = 0x0A;
    si[11] = 0xC4;
    si[12] = 0x42;
    si[13] = 0xF0;
    si[14..18].copy_from_slice(&88_200u32.to_be_bytes());
    v.extend_from_slice(&si);
    let comments = [format!("TITLE={title}"), format!("ALBUM={album}")];
    let mut vc = 6u32.to_le_bytes().to_vec();
    vc.extend_from_slice(b"vendor");
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in &comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    v.push(0x84);
    v.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
    v.extend_from_slice(&vc);
    v.extend(std::iter::repeat_n(seed, 4096));
    v
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
    v.extend_from_slice(b"IHDR");
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&[8, 2, 0, 0, 0]);
    v
}

fn jpeg(w: u16, h: u16) -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08];
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&[0u8; 12]);
    v
}

/// The survey-shaped tree. Expected rows: 10 for "Album A", 2 for "Box".
fn tree(tag: &str) -> PathBuf {
    let r = std::env::temp_dir().join(format!("import-side-{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&r);
    put(&r, "Artist/folder.jpg", &png(10, 10)); // above two albums: unattributed
    put(
        &r,
        "Artist/Album A/01 - One.flac",
        &flac("One", "Album A", 1),
    );
    put(
        &r,
        "Artist/Album A/02 - Two.flac",
        &flac("Two", "Album A", 2),
    );
    put(&r, "Artist/Album A/cover.jpg", &png(600, 600)); // PNG bytes behind a .jpg name
    put(
        &r,
        "Artist/Album A/Album A.log",
        b"Exact Audio Copy V1.6 from 23. October 2020",
    );
    put(
        &r,
        "Artist/Album A/Album A.cue",
        b"FILE \"01 - One.flac\" WAVE\n  TRACK 01 AUDIO\n",
    );
    put(&r, "Artist/Album A/01 - One.lrc", b"[00:01.00]hello");
    put(&r, "Artist/Album A/02 - Two.txt", b"plain words");
    put(&r, "Artist/Album A/notes.txt", b"liner notes");
    put(&r, "Artist/Album A/Scans/Back.jpg", &jpeg(1200, 1190));
    put(
        &r,
        "Artist/Album A/Scans/Booklet 01.jxl",
        &[0xFF, 0x0A, 0x07, 0x0E],
    );
    put(&r, "Artist/Album A/Scans/obi.tif", b"II*\0\x08\0\0\0\0\0");
    put(
        &r,
        "Artist/Album A/booklet.pdf",
        b"%PDF-1.4 2 0 obj << /Type /Pages /Kids [] /Count 3 >> endobj",
    );
    put(&r, "Artist/Album A/Thumbs.db", b"junk");
    put(&r, "Artist/Box/CD1/01 - A.flac", &flac("A", "Box", 3));
    put(&r, "Artist/Box/CD2/01 - B.flac", &flac("B", "Box", 4));
    put(&r, "Artist/Box/CD1/Box.log", b"log");
    put(&r, "Artist/Box/Scans/CD2.jpg", &jpeg(800, 800));
    put(&r, "Loose/x.flac", &flac("X", "X", 5)); // two albums share "Loose"
    put(&r, "Loose/y.flac", &flac("Y", "Y", 6));
    put(&r, "Loose/shared.jpg", &png(5, 5));
    r
}

fn reader(bytes: Vec<u8>) -> IndexReader<SliceSource<'static>> {
    IndexReader::new(SliceSource::new(Box::leak(bytes.into_boxed_slice())))
}

fn album_named(rdr: &impl Catalog, want: &str) -> u32 {
    let mut b = [0u8; 64];
    (0..rdr.album_count())
        .find(|&a| {
            let n = rdr
                .resolve_str(rdr.album(a).unwrap().title, &mut b)
                .unwrap();
            &b[..n] == want.as_bytes()
        })
        .unwrap()
}

fn rows(rdr: &impl Catalog, album: u32) -> Vec<(String, SideKind, SideRole, u8, SideDetail)> {
    (0..rdr.side_file_count(album))
        .map(|i| {
            let s = rdr.side_file(album, i).unwrap();
            let mut b = [0u8; 128];
            let n = rdr.resolve_str(s.name, &mut b).unwrap();
            (
                String::from_utf8(b[..n].to_vec()).unwrap(),
                s.kind,
                s.role,
                s.disc,
                s.detail,
            )
        })
        .collect()
}

#[test]
fn side_files_are_attributed_classified_and_paired() {
    let r = tree("main");
    let out = scan_incremental(&r, &ScanCache::default(), 2, &mut |_| {}).unwrap();
    assert_eq!(
        out.input.side_files.len(),
        12,
        "Artist/folder.jpg and Loose/shared.jpg stay unattributed"
    );
    let rdr = reader(write_index(&out.input).unwrap());
    let a = album_named(&rdr, "Album A");
    let got = rows(&rdr, a);
    let find = |name: &str| {
        got.iter()
            .find(|r| r.0 == name)
            .unwrap_or_else(|| panic!("{name} missing: {got:?}"))
            .clone()
    };
    assert_eq!(got.len(), 10);
    assert_eq!(
        find("cover.jpg").4,
        SideDetail::Image {
            format: Some(ImageFormat::Png),
            width: 600,
            height: 600
        }
    );
    assert_eq!(find("cover.jpg").2, SideRole::Front);
    assert_eq!(find("Album A.log").4, SideDetail::Info(InfoKind::EacLog));
    assert_eq!(find("Album A.cue").4, SideDetail::Info(InfoKind::Cue));
    assert_eq!(find("notes.txt").4, SideDetail::Info(InfoKind::Txt));
    assert_eq!(
        (find("Scans/Back.jpg").2, find("Scans/Back.jpg").4),
        (
            SideRole::Back,
            SideDetail::Image {
                format: Some(ImageFormat::Jpeg),
                width: 1200,
                height: 1190
            }
        )
    );
    assert_eq!(find("Scans/Booklet 01.jxl").2, SideRole::Booklet);
    assert_eq!(find("Scans/obi.tif").2, SideRole::Obi);
    assert_eq!(find("booklet.pdf").4, SideDetail::Pdf { pages: 3 });
    let one = (0..rdr.track_count())
        .find(|&t| {
            let mut b = [0u8; 64];
            let n = rdr.file_name(t, &mut b).unwrap();
            &b[..n] == b"01 - One.flac"
        })
        .unwrap();
    let lrc = rdr.lyrics_for(one).unwrap();
    assert_eq!(
        (lrc.kind, lrc.detail),
        (
            SideKind::Lyrics,
            SideDetail::Lyrics {
                track: Some(one),
                flags: LYRICS_SYNCED
            }
        )
    );
    assert_eq!(
        find("02 - Two.txt").1,
        SideKind::Lyrics,
        "a stem-paired .txt is lyrics"
    );
    let b = album_named(&rdr, "Box");
    let box_rows = rows(&rdr, b);
    assert_eq!(
        box_rows
            .iter()
            .map(|r| (r.0.as_str(), r.3))
            .collect::<Vec<_>>(),
        [("CD1/Box.log", 1), ("Scans/CD2.jpg", 2)]
    );
    assert_eq!(rdr.side_file_count(album_named(&rdr, "X")), 0);
}

#[test]
fn side_headers_are_read_once_per_stamp() {
    let r = tree("stamps");
    let cold = scan_incremental(&r, &ScanCache::default(), 2, &mut |_| {}).unwrap();
    assert!(cold.stats.side_headers_read >= 9);
    let warm = scan_incremental(&r, &cold.cache, 2, &mut |_| {}).unwrap();
    assert_eq!(warm.stats.side_headers_read, 0);
    assert_eq!(warm.input.side_files.len(), cold.input.side_files.len());
    put(&r, "Artist/Album A/cover.jpg", &png(700, 700));
    let again = scan_incremental(&r, &warm.cache, 2, &mut |_| {}).unwrap();
    assert_eq!(again.stats.side_headers_read, 1);
}

// ---- Fix round 1 ----

fn named(rdr: &impl Catalog, album: &str) -> Vec<(String, SideKind, SideRole, u8, SideDetail)> {
    rows(rdr, album_named(rdr, album))
}

fn track_named(rdr: &impl Catalog, folder_tail: &str, file: &str) -> u32 {
    (0..rdr.track_count())
        .find(|&t| {
            let mut b = [0u8; 128];
            let n = rdr.file_name(t, &mut b).unwrap();
            let f = rdr.track(t).unwrap().folder;
            let m = rdr.folder_path(f, &mut b[n..]).unwrap();
            &b[..n] == file.as_bytes() && b[n..n + m].ends_with(folder_tail.as_bytes())
        })
        .unwrap()
}

#[test]
fn shared_root_subfolders_stay_unattributed_and_lyrics_pair_within_the_album() {
    let r = tree("fr1-pairing");
    put(&r, "Loose/Scans/x.jpg", &png(5, 5));
    put(&r, "Artist/Album A/Lyrics/02 - Two.lrc", b"[00:01.00]two");
    put(&r, "Artist/Set/CD1/01.flac", &flac("S1", "Set", 7));
    put(&r, "Artist/Set/CD2/01.flac", &flac("S2", "Set", 8));
    put(&r, "Artist/Set/CD2/01.lrc", b"[00:01.00]disc two");
    put(&r, "Artist/Set/Lyrics/01.lrc", b"ambiguous");
    let out = scan_incremental(&r, &ScanCache::default(), 2, &mut |_| {}).unwrap();
    let rdr = reader(write_index(&out.input).unwrap());
    let a = named(&rdr, "Album A");
    let two = track_named(&rdr, "Album A", "02 - Two.flac");
    let lrc = a.iter().find(|r| r.0 == "Lyrics/02 - Two.lrc").unwrap();
    assert_eq!(
        lrc.4,
        SideDetail::Lyrics {
            track: Some(two),
            flags: LYRICS_SYNCED
        },
        "a Lyrics/ subfolder pairs by stem within the album"
    );
    let set = named(&rdr, "Set");
    let cd2 = track_named(&rdr, "Set/CD2", "01.flac");
    let find = |n: &str| {
        set.iter()
            .find(|r| r.0 == n)
            .unwrap_or_else(|| panic!("{n}: {set:?}"))
            .clone()
    };
    assert_eq!(
        find("CD2/01.lrc").4,
        SideDetail::Lyrics {
            track: Some(cd2),
            flags: LYRICS_SYNCED
        },
        "the same folder wins"
    );
    assert_eq!(
        find("Lyrics/01.lrc").4,
        SideDetail::Lyrics {
            track: None,
            flags: 0
        },
        "two tracks share the stem: unpaired"
    );
    assert!(
        out.input
            .side_files
            .iter()
            .all(|s| !s.name.ends_with("x.jpg")),
        "a shared root's subfolder is attributed to none"
    );
}

#[test]
fn rows_follow_adds_removes_renames_and_txt_flips() {
    let r = tree("fr1-changes");
    let s0 = scan_incremental(&r, &ScanCache::default(), 2, &mut |_| {}).unwrap();
    let names = |o: &soul_audio_import::ScanOutcome| -> Vec<String> {
        let mut v: Vec<String> = o.input.side_files.iter().map(|s| s.name.clone()).collect();
        v.sort();
        v
    };
    // Add, remove, rename.
    put(&r, "Artist/Album A/back.png", &png(3, 3));
    fs::remove_file(r.join("Artist/Album A/notes.txt")).unwrap();
    fs::rename(
        r.join("Artist/Album A/booklet.pdf"),
        r.join("Artist/Album A/Booklet full.pdf"),
    )
    .unwrap();
    let s1 = scan_incremental(&r, &s0.cache, 2, &mut |_| {}).unwrap();
    let n1 = names(&s1);
    assert!(n1.contains(&"back.png".to_owned()) && n1.contains(&"Booklet full.pdf".to_owned()));
    assert!(!n1.contains(&"notes.txt".to_owned()) && !n1.contains(&"booklet.pdf".to_owned()));
    assert_eq!(
        s1.stats.side_headers_read, 2,
        "only the new and the renamed file are read"
    );
    // A .txt becomes lyrics when a track with its stem appears, and info again when it goes.
    put(&r, "Artist/Album A/03 - Three.txt", b"[00:02.00]three");
    let s2 = scan_incremental(&r, &s1.cache, 2, &mut |_| {}).unwrap();
    let kind = |o: &soul_audio_import::ScanOutcome| {
        let s = o
            .input
            .side_files
            .iter()
            .find(|s| s.name == "03 - Three.txt")
            .unwrap();
        (s.kind, s.detail)
    };
    assert_eq!(kind(&s2), (SideKind::Info, SideDetail::Info(InfoKind::Txt)));
    put(
        &r,
        "Artist/Album A/03 - Three.flac",
        &flac("Three", "Album A", 9),
    );
    let s3 = scan_incremental(&r, &s2.cache, 2, &mut |_| {}).unwrap();
    assert_eq!(
        s3.stats.side_headers_read, 0,
        "the txt's stamp did not change"
    );
    let three = s3
        .input
        .tracks
        .iter()
        .position(|t| t.file_name == "03 - Three.flac")
        .unwrap() as u32;
    assert_eq!(
        kind(&s3),
        (
            SideKind::Lyrics,
            SideDetail::Lyrics {
                track: Some(three),
                flags: LYRICS_SYNCED
            }
        )
    );
    fs::remove_file(r.join("Artist/Album A/03 - Three.flac")).unwrap();
    let s4 = scan_incremental(&r, &s3.cache, 2, &mut |_| {}).unwrap();
    assert_eq!(kind(&s4), (SideKind::Info, SideDetail::Info(InfoKind::Txt)));
}

#[test]
fn discovery_progress_fires_per_listed_directory() {
    let r = tree("fr1-progress");
    let mut discovering = 0;
    let out = scan_incremental(&r, &ScanCache::default(), 2, &mut |p| {
        if p.phase == soul_audio_import::ScanPhase::Discovering {
            discovering += 1;
        }
    })
    .unwrap();
    assert_eq!(discovering, out.stats.dirs_listed);
}

#[cfg(windows)]
#[test]
fn a_junction_cycle_terminates_without_duplicates() {
    let r = tree("fr1-junction");
    let link = r.join("Artist/Album A/Scans/loop");
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(r.join("Artist/Album A"))
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "mklink /J");
    let out = scan_incremental(&r, &ScanCache::default(), 2, &mut |_| {}).unwrap();
    assert_eq!(out.input.side_files.len(), 12);
    assert_eq!(out.input.tracks.len(), 6);
}

#[cfg(windows)]
#[test]
fn a_side_file_that_cannot_be_opened_is_retried_next_scan() {
    use std::os::windows::fs::OpenOptionsExt;
    let r = tree("fr1-locked");
    let cover = r.join("Artist/Album A/cover.jpg");
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&cover)
        .unwrap();
    let s0 = scan_incremental(&r, &ScanCache::default(), 2, &mut |_| {}).unwrap();
    let dims = |o: &soul_audio_import::ScanOutcome| {
        o.input
            .side_files
            .iter()
            .find(|s| s.name == "cover.jpg")
            .unwrap()
            .detail
    };
    assert_eq!(
        dims(&s0),
        SideDetail::Image {
            format: None,
            width: 0,
            height: 0
        }
    );
    drop(lock);
    let s1 = scan_incremental(&r, &s0.cache, 2, &mut |_| {}).unwrap();
    assert_eq!(s1.stats.side_headers_read, 1);
    assert_eq!(
        dims(&s1),
        SideDetail::Image {
            format: Some(ImageFormat::Png),
            width: 600,
            height: 600
        }
    );
}

#[test]
fn a_warm_rescan_opens_no_file() {
    let r = tree("warm-opens");
    let cold = scan_incremental(&r, &ScanCache::default(), 2, &mut |_| {}).unwrap();
    assert!(cold.covers.iter().any(|c| !c.is_empty()));
    let warm = scan_incremental(&r, &cold.cache, 2, &mut |_| {}).unwrap();
    assert_eq!(
        (warm.stats.files_opened, warm.stats.side_headers_read),
        (0, 0),
        "no tag, header or cover read on a warm rescan"
    );
    assert_eq!(warm.input.side_files.len(), cold.input.side_files.len());
    assert_eq!(warm.covers, cold.covers);
    put(&r, "Artist/Album A/Scans/Front.jpg", &jpeg(1000, 1000));
    let after = scan_incremental(&r, &warm.cache, 2, &mut |_| {}).unwrap();
    assert_eq!(
        after.input.side_files.len(),
        cold.input.side_files.len() + 1,
        "a new scan is found"
    );
}

/// A JPEG of `w`×`h` padded to `len` bytes.
fn jpeg_len(w: u16, h: u16, len: usize) -> Vec<u8> {
    let mut v = jpeg(w, h);
    v.resize(len, 0);
    v
}

#[test]
fn an_in_place_rewrite_in_an_artwork_folder_updates_the_row_and_the_cover() {
    let r = tree("in-place");
    // `Box` has no root cover: its `Scans/Front*` decides, tiered by
    // cover-stem priority (exact `front` beats a numbered `front-N`),
    // unified with the display path.
    put(&r, "Artist/Box/Scans/Front.jpg", &jpeg_len(300, 300, 100));
    put(&r, "Artist/Box/Scans/Front-2.jpg", &jpeg_len(500, 500, 200));
    let box_cover = |o: &soul_audio_import::ScanOutcome| {
        let a = o
            .input
            .albums
            .iter()
            .position(|a| a.title == "Box")
            .unwrap();
        o.covers[a].first().cloned()
    };
    let front = |o: &soul_audio_import::ScanOutcome| {
        o.input
            .side_files
            .iter()
            .find(|s| s.name == "Scans/Front.jpg")
            .map(|s| (s.size, s.detail))
            .unwrap()
    };
    let cold = scan_incremental(&r, &ScanCache::default(), 2, &mut |_| {}).unwrap();
    assert_eq!(
        box_cover(&cold),
        Some(CoverChoice::File(r.join("Artist/Box/Scans/Front.jpg")))
    );
    let warm = scan_incremental(&r, &cold.cache, 2, &mut |_| {}).unwrap();
    // Rewritten in place (same name, new bytes): the folder's mtime is unchanged.
    std::thread::sleep(std::time::Duration::from_millis(20));
    put(&r, "Artist/Box/Scans/Front.jpg", &jpeg_len(2000, 1500, 400));
    let after = scan_incremental(&r, &warm.cache, 2, &mut |_| {}).unwrap();
    assert_eq!(
        front(&after),
        (
            400,
            SideDetail::Image {
                format: Some(ImageFormat::Jpeg),
                width: 2000,
                height: 1500
            }
        )
    );
    assert_eq!(after.stats.side_headers_read, 1);
    assert_eq!(
        box_cover(&after),
        Some(CoverChoice::File(r.join("Artist/Box/Scans/Front.jpg")))
    );
}
