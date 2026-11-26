//! Side files are discovered in the walk, attributed to their album root,
//! classified, and baked as side rows (lyrics paired to their track).

use std::fs;
use std::path::{Path, PathBuf};

use soul_audio_catalog::{
    Catalog, ImageFormat, InfoKind, LYRICS_SYNCED, SideDetail, SideKind, SideRole,
};
use soul_audio_core::SliceSource;
use soul_audio_import::{ScanCache, scan_incremental};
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
