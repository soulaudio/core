//! Integration tests for the production cue [`Segmenter`]
//! (`soul_audio_import::cue_segmenter`): sidecar `.cue` discovery and the
//! single-image-FILE cut. Mirrors the harness in `tests/segments.rs` (the
//! in-memory FLAC builder, the `scan_incremental_with` + `ScanCache` setup,
//! and reading produced track rows straight off `ScanOutcome.input.tracks`).

use std::fs;
use std::path::{Path, PathBuf};

use soul_audio_import::{ScanCache, cue_segmenter, scan_incremental_with};

/// A FLAC whose tags are TITLE/ALBUM/ARTIST and whose "audio" is 8 KiB of
/// `seed` (zero STREAMINFO MD5 → the key is the payload hash).
fn flac(title: &str, album: &str, seed: u8, seconds: u64) -> Vec<u8> {
    let mut v = b"fLaC".to_vec();
    v.extend_from_slice(&[0x00, 0, 0, 34]);
    let mut si = [0u8; 34];
    let (sr, ch, bps, total): (u32, u32, u32, u64) = (44_100, 2, 16, 44_100 * seconds);
    si[10] = (sr >> 12) as u8;
    si[11] = (sr >> 4) as u8;
    si[12] = (((sr & 0xF) as u8) << 4) | ((((ch - 1) & 7) as u8) << 1) | (((bps - 1) >> 4) as u8);
    si[13] = ((((bps - 1) & 0xF) as u8) << 4) | (((total >> 32) & 0xF) as u8);
    si[14..18].copy_from_slice(&(total as u32).to_be_bytes());
    v.extend_from_slice(&si);
    let comments = vec![
        format!("TITLE={title}"),
        format!("ALBUM={album}"),
        "ARTIST=Tester".to_owned(),
    ];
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
    v.extend(std::iter::repeat_n(seed, 8192));
    v
}

fn root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("import-cue-images-{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

#[test]
fn an_external_cue_splits_an_image_into_virtual_tracks() {
    let r = root("split");
    put(&r, "Album/Album.flac", &flac("ignored", "Album", 1, 300));
    put(
        &r,
        "Album/Album.cue",
        b"FILE \"Album.flac\" WAVE\n\
          TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n\
          TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 04:00:00\n",
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["One", "Two", "Three"],
        "the single-file image splits into 3 virtual tracks, not 1 whole-file track"
    );
    assert_eq!(
        s.input.tracks[0].duration_ms, 120_000,
        "track 1 runs 00:00:00 -> 02:00:00"
    );
}

#[test]
fn a_multi_file_cue_is_not_an_image() {
    let r = root("multi");
    put(&r, "Disc/A.flac", &flac("A", "Disc", 1, 300));
    put(&r, "Disc/B.flac", &flac("B", "Disc", 2, 300));
    put(
        &r,
        "Disc/disc.cue",
        b"FILE \"A.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n\
          FILE \"B.flac\" WAVE\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\n",
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input.tracks.len(),
        2,
        "A.flac and B.flac each stay a single whole-file track"
    );
    assert!(
        s.input.tracks.iter().all(|t| t.segment.is_none()),
        "a multi-FILE cue is per-track, not an image: no segmentation"
    );
}

#[test]
fn a_cue_whose_file_line_has_the_wrong_extension_still_matches() {
    let r = root("wrongext");
    put(&r, "Album/Album.flac", &flac("ignored", "Album", 1, 300));
    // The cue's FILE line names "Album.wav" (wrong extension) but the same stem
    // as the FLAC actually on disk.
    put(
        &r,
        "Album/Album.cue",
        b"FILE \"Album.wav\" WAVE\n\
          TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n",
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["One", "Two"],
        "stem match ('Album' == 'Album') wins despite the mismatched extension"
    );
}

#[test]
fn an_unrelated_audio_file_beside_a_cue_image_stays_whole_file() {
    let r = root("unrelated");
    put(&r, "Album/Album.flac", &flac("ignored", "Album", 1, 300));
    put(
        &r,
        "Album/Album.cue",
        b"FILE \"Album.flac\" WAVE\n\
          TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n\
          TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 04:00:00\n",
    );
    // Bonus.flac is not named by the cue at all; the last-resort lone-cue
    // branch must not grab it just because it's the folder's only `.cue`.
    put(&r, "Album/Bonus.flac", &flac("Bonus", "Album", 2, 3));
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    let titles: Vec<&str> = s.input.tracks.iter().map(|t| t.title.as_str()).collect();
    assert!(
        titles.contains(&"One") && titles.contains(&"Two") && titles.contains(&"Three"),
        "Album.flac still splits into its virtual tracks: {titles:?}"
    );
    let bonus = s
        .input
        .tracks
        .iter()
        .find(|t| t.title == "Bonus")
        .expect("Bonus.flac stays a whole-file track named by its own tag");
    assert!(
        bonus.segment.is_none(),
        "Bonus.flac must not be segmented with Album's cue boundaries"
    );
}

#[test]
fn a_malformed_cue_leaves_a_whole_file_track() {
    let r = root("malformed");
    put(&r, "Album/Album.flac", &flac("Whole", "Album", 1, 300));
    put(
        &r,
        "Album/Album.cue",
        b"this is not a cue sheet\njust garbage, no FILE or TRACK lines\n",
    );
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 2, &mut |_| {}, cue_segmenter()).unwrap();
    assert_eq!(
        s.input.tracks.len(),
        1,
        "cut_cue_image returns None for an unparseable cue -> whole-file fallback"
    );
    assert!(s.input.tracks[0].segment.is_none());
}
