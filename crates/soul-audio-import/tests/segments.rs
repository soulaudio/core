//! Cue images without a cue parser: a hand-built segmenter cuts an image file
//! into virtual tracks; their uids survive rescans, moves and cue edits.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use soul_audio_catalog::{Catalog, SideDetail, SideKind};
use soul_audio_core::SliceSource;
use soul_audio_import::{
    RawTrack, ScanCache, ScanOutcome, SegmentSpec, Segmenter, scan_incremental,
    scan_incremental_with,
};
use soul_audio_index::IndexReader;
use soul_audio_index::build::write_index;

/// A FLAC whose tags are TITLE/ALBUM/ARTIST and whose "audio" is 8 KiB of
/// `seed` (zero STREAMINFO MD5 → the key is the payload hash).
fn flac(title: &str, album: &str, seed: u8, seconds: u64) -> Vec<u8> {
    flac_with(title, album, seed, seconds, &[])
}

/// [`flac`] with extra Vorbis comments (`KEY=value`).
fn flac_with(title: &str, album: &str, seed: u8, seconds: u64, extra: &[&str]) -> Vec<u8> {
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
    let mut comments = vec![
        format!("TITLE={title}"),
        format!("ALBUM={album}"),
        "ARTIST=Tester".to_owned(),
    ];
    comments.extend(extra.iter().map(|c| (*c).to_owned()));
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
    let d = std::env::temp_dir().join(format!("import-seg-{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

fn mv(root: &Path, from: &str, to: &str) {
    let t = root.join(to);
    fs::create_dir_all(t.parent().unwrap()).unwrap();
    fs::rename(root.join(from), t).unwrap();
}

/// Hand-built "cue": a sibling `<stem>.segs` file with lines `track start_sample title`.
fn segmenter(
    calls: &AtomicUsize,
) -> impl Fn(&Path, &RawTrack) -> Option<Vec<SegmentSpec>> + Sync + '_ {
    move |p: &Path, _r: &RawTrack| {
        let segs = p.with_extension("segs");
        let text = fs::read_to_string(&segs).ok()?;
        calls.fetch_add(1, Ordering::SeqCst);
        let mut v: Vec<SegmentSpec> = text
            .lines()
            .map(|l| {
                let mut it = l.splitn(3, ' ');
                let n: u8 = it.next().unwrap().parse().unwrap();
                let start: u64 = it.next().unwrap().parse().unwrap();
                SegmentSpec {
                    start_sample: start,
                    end_sample: 0,
                    cue_track: n,
                    title: it.next().unwrap().into(),
                    performer: None,
                    album: None,
                    album_artist: None,
                    flags: 0,
                    cue: Some(segs.clone()),
                }
            })
            .collect();
        for k in 0..v.len().saturating_sub(1) {
            v[k].end_sample = v[k + 1].start_sample;
        }
        Some(v)
    }
}

fn scan_seg(r: &Path, prior: &ScanCache, calls: &AtomicUsize) -> ScanOutcome {
    let cut = segmenter(calls);
    let seg = Segmenter {
        id: "segs-test/1",
        cut: &cut,
    };
    scan_incremental_with(r, prior, 2, &mut |_| {}, seg).unwrap()
}

fn with<'a>(
    cut: &'a (dyn Fn(&Path, &RawTrack) -> Option<Vec<SegmentSpec>> + Sync),
) -> Segmenter<'a> {
    Segmenter { id: "test", cut }
}

fn seg_uid(o: &ScanOutcome, title: &str) -> u32 {
    o.input
        .tracks
        .iter()
        .find(|t| t.title == title)
        .unwrap_or_else(|| panic!("no track {title}"))
        .uid
}

#[test]
fn an_image_expands_into_virtual_tracks_with_stable_uids() {
    let r = root("segs");
    let calls = AtomicUsize::new(0);
    put(&r, "Img/Album.flac", &flac("ignored", "Img", 1, 300));
    put(
        &r,
        "Img/Album.segs",
        b"1 0 Intro\n2 2646000 Middle\n3 5512500 End",
    );
    let s0 = scan_seg(&r, &ScanCache::default(), &calls);
    assert_eq!(
        s0.input
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["Intro", "Middle", "End"]
    );
    assert!(
        s0.input
            .tracks
            .iter()
            .all(|t| t.file_name == "Album.flac" && t.segment.is_some())
    );
    assert_eq!(s0.input.tracks[1].duration_ms, 65_000);
    assert_eq!(
        s0.input.tracks[2].duration_ms,
        300_000 - 125_000,
        "the last segment runs to the end of the file"
    );
    let (u1, u2, u3) = (
        seg_uid(&s0, "Intro"),
        seg_uid(&s0, "Middle"),
        seg_uid(&s0, "End"),
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Unchanged image + cue: the segmenter is not run again.
    let s1 = scan_seg(&r, &s0.cache, &calls);
    assert_eq!(
        (calls.load(Ordering::SeqCst), seg_uid(&s1, "Middle")),
        (1, u2)
    );

    // Move image + cue together: every virtual track keeps its uid.
    mv(&r, "Img", "Moved Img");
    let s2 = scan_seg(&r, &s1.cache, &calls);
    assert_eq!(
        (
            seg_uid(&s2, "Intro"),
            seg_uid(&s2, "Middle"),
            seg_uid(&s2, "End")
        ),
        (u1, u2, u3)
    );
    let mut moved: Vec<u32> = s2.moves.iter().map(|m| m.uid).collect();
    moved.sort_unstable();
    assert_eq!(moved, [u1, u2, u3], "one move per virtual track");
    assert!(s2.ghosts.is_empty());
    assert_eq!(
        s2.input.journal.len(),
        1,
        "the journal logs the file move once"
    );

    // Edit the cue: track 2 starts later. Matched by cue TRACK number.
    put(
        &r,
        "Moved Img/Album.segs",
        b"1 0 Intro\n2 2700000 Middle (fixed)\n3 5512500 End",
    );
    let s3 = scan_seg(&r, &s2.cache, &calls);
    assert_eq!(
        (
            seg_uid(&s3, "Intro"),
            seg_uid(&s3, "Middle (fixed)"),
            seg_uid(&s3, "End")
        ),
        (u1, u2, u3)
    );
    assert!(s3.ghosts.is_empty() && s3.moves.is_empty());
    write_index(&s3.input).unwrap();
    // A virtual track's key derives from the image key and its start sample.
    let keys: Vec<u64> = s3.input.tracks.iter().map(|t| t.audio_key).collect();
    assert!(keys.iter().all(|&k| k != 0) && keys[0] != keys[1]);

    // Drop a segment: it becomes a ghost.
    put(
        &r,
        "Moved Img/Album.segs",
        b"1 0 Intro\n2 2700000 Middle (fixed)",
    );
    let s4 = scan_seg(&r, &s3.cache, &calls);
    assert_eq!(s4.ghosts, vec![u3]);
    let g = &s4.cache.ghosts()[0];
    assert_eq!(
        (g.path.clone(), g.title.as_str(), g.audio_key),
        (r.join("Moved Img/Album.flac"), "End", keys[2])
    );
    write_index(&s4.input).unwrap();
}

#[test]
fn the_cue_side_row_drives_the_virtual_tracks() {
    let r = root("segs-side");
    let calls = AtomicUsize::new(0);
    put(&r, "Img/Album.flac", &flac("ignored", "Img", 1, 300));
    put(&r, "Img/Album.segs", b"1 0 Intro\n2 2646000 Middle");
    let s0 = scan_seg(&r, &ScanCache::default(), &calls);
    let cue = s0
        .input
        .side_files
        .iter()
        .find(|s| s.name == "Album.segs")
        .unwrap();
    assert_eq!(
        cue.detail,
        SideDetail::CueImage {
            first_track: 0,
            count: 2
        }
    );
    assert_eq!(cue.kind, SideKind::Info);
    assert!(
        s0.input
            .tracks
            .iter()
            .all(|t| t.segment.unwrap().cue_side == Some(0))
    );
}

#[test]
fn the_baked_image_resolves_by_segment_only() {
    let r = root("segs-bake");
    let calls = AtomicUsize::new(0);
    put(&r, "Img/Album.flac", &flac("ignored", "Img", 1, 300));
    put(
        &r,
        "Img/Album.segs",
        b"1 0 Intro\n2 2646000 Middle\n3 5512500 End",
    );
    put(&r, "Img/Bonus.flac", &flac("Bonus", "Img", 2, 3));
    let s0 = scan_seg(&r, &ScanCache::default(), &calls);
    let bytes = write_index(&s0.input).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert_eq!(rdr.track_count(), 4);
    assert_eq!(rdr.resolve_locator("img/album.flac"), None);
    let t2 = rdr.resolve_locator_at("img/album.flac", Some(2)).unwrap();
    let mut b = [0u8; 64];
    let n = rdr
        .resolve_str(rdr.track(t2).unwrap().title, &mut b)
        .unwrap();
    assert_eq!(&b[..n], b"Middle");
    let seg = rdr.segment(t2).unwrap();
    assert_eq!((seg.start_sample, seg.end_sample), (2_646_000, 5_512_500));
    let cue = rdr
        .side_file(rdr.track(t2).unwrap().album, seg.cue.unwrap())
        .unwrap();
    let n = rdr.resolve_str(cue.name, &mut b).unwrap();
    assert_eq!(&b[..n], b"Album.segs");
    assert!(matches!(cue.detail, SideDetail::CueImage { count: 3, .. }));
    assert!(rdr.resolve_locator("img/bonus.flac").is_some());
    assert_eq!(rdr.track_uid(t2), Some(seg_uid(&s0, "Middle")));
}

#[test]
fn a_deleted_image_comes_back_with_its_virtual_uids() {
    let r = root("segs-relink");
    let calls = AtomicUsize::new(0);
    put(&r, "Img/Album.flac", &flac("ignored", "Img", 1, 300));
    put(&r, "Img/Album.segs", b"1 0 Intro\n2 2646000 Middle");
    let s0 = scan_seg(&r, &ScanCache::default(), &calls);
    let (u1, u2) = (seg_uid(&s0, "Intro"), seg_uid(&s0, "Middle"));
    fs::rename(r.join("Img"), r.with_extension("away")).unwrap();
    let s1 = scan_seg(&r, &s0.cache, &calls);
    let mut gone = s1.ghosts.clone();
    gone.sort_unstable();
    assert_eq!(gone, [u1, u2]);
    assert!(s1.input.tracks.is_empty());
    // Back under another name: the virtual keys relink both ghosts.
    fs::rename(r.with_extension("away"), r.join("Back")).unwrap();
    let s2 = scan_seg(&r, &s1.cache, &calls);
    assert_eq!((seg_uid(&s2, "Intro"), seg_uid(&s2, "Middle")), (u1, u2));
    let mut relinked: Vec<u32> = s2.relinked.iter().map(|x| x.0).collect();
    relinked.sort_unstable();
    assert_eq!(relinked, [u1, u2]);
    assert!(s2.cache.ghosts().is_empty());
}

#[test]
fn a_file_that_gains_and_loses_a_cue_keeps_its_whole_file_uid() {
    let r = root("segs-toggle");
    let calls = AtomicUsize::new(0);
    put(&r, "Img/Album.flac", &flac("Whole", "Img", 1, 300));
    let s0 = scan_seg(&r, &ScanCache::default(), &calls);
    let whole = seg_uid(&s0, "Whole");
    // A cue appears next to the unchanged file: it becomes an image.
    put(&r, "Img/Album.cue", b"");
    put(&r, "Img/Album.segs", b"1 0 Intro\n2 2646000 Middle");
    let s1 = scan_seg(&r, &s0.cache, &calls);
    assert_eq!(s1.input.tracks.len(), 2, "the image is no whole-file track");
    assert_eq!(
        s1.ghosts,
        vec![whole],
        "the whole-file uid is kept as a ghost"
    );
    let (u1, u2) = (seg_uid(&s1, "Intro"), seg_uid(&s1, "Middle"));
    assert!(![u1, u2].contains(&whole));
    // The cue goes away: the whole-file track is back with its uid.
    fs::remove_file(r.join("Img/Album.segs")).unwrap();
    fs::remove_file(r.join("Img/Album.cue")).unwrap();
    let s2 = scan_seg(&r, &s1.cache, &calls);
    assert_eq!(seg_uid(&s2, "Whole"), whole);
    let mut gone = s2.ghosts.clone();
    gone.sort_unstable();
    assert_eq!(gone, [u1, u2]);
    assert_eq!(s2.relinked, vec![(whole, r.join("Img/Album.flac"))]);
}

#[test]
fn an_invalid_segment_table_leaves_a_whole_file_track() {
    let r = root("segs-bad");
    put(&r, "Img/Album.flac", &flac("Whole", "Img", 1, 300));
    let overlapping = |_: &Path, _: &RawTrack| {
        Some(vec![
            SegmentSpec {
                start_sample: 0,
                end_sample: 100,
                cue_track: 1,
                title: "A".into(),
                performer: None,
                album: None,
                album_artist: None,
                flags: 0,
                cue: None,
            },
            SegmentSpec {
                start_sample: 50,
                end_sample: 0,
                cue_track: 2,
                title: "B".into(),
                performer: None,
                album: None,
                album_artist: None,
                flags: 0,
                cue: None,
            },
        ])
    };
    let s = scan_incremental_with(
        &r,
        &ScanCache::default(),
        1,
        &mut |_| {},
        with(&overlapping),
    )
    .unwrap();
    assert_eq!(s.input.tracks.len(), 1);
    assert!(s.input.tracks[0].segment.is_none());
    write_index(&s.input).unwrap();
    // An empty table is no table either.
    let empty = |_: &Path, _: &RawTrack| Some(Vec::new());
    let s = scan_incremental_with(&r, &ScanCache::default(), 1, &mut |_| {}, with(&empty)).unwrap();
    assert_eq!(s.input.tracks.len(), 1);
}

#[test]
fn performer_and_embedded_cue_without_a_side_file() {
    let r = root("segs-embedded");
    put(&r, "Img/Album.flac", &flac("Whole", "Img", 1, 300));
    let embedded = |_: &Path, _: &RawTrack| {
        Some(vec![
            SegmentSpec {
                start_sample: 588,
                end_sample: 44_100,
                cue_track: 1,
                title: "A".into(),
                performer: Some("Guest".into()),
                album: None,
                album_artist: None,
                flags: soul_audio_catalog::SEGMENT_HTOA,
                cue: None,
            },
            SegmentSpec {
                start_sample: 44_100,
                end_sample: 0,
                cue_track: 2,
                title: "B".into(),
                performer: None,
                album: None,
                album_artist: None,
                flags: 0,
                cue: None,
            },
        ])
    };
    let s =
        scan_incremental_with(&r, &ScanCache::default(), 1, &mut |_| {}, with(&embedded)).unwrap();
    let artist = |i: usize| s.input.artists[s.input.tracks[i].artist as usize].as_str();
    assert_eq!((artist(0), artist(1)), ("Guest", "Tester"));
    let seg = s.input.tracks[0].segment.unwrap();
    assert_eq!(
        (
            seg.cue_side,
            seg.flags,
            seg.cue_track,
            s.input.tracks[0].track_no
        ),
        (None, soul_audio_catalog::SEGMENT_HTOA, 1, 1)
    );
    let bytes = write_index(&s.input).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert_eq!(rdr.segment(0).map(|g| g.cue), Some(None));
}

#[test]
fn the_default_scan_has_no_segments() {
    let r = root("segs-default");
    put(&r, "Img/Album.flac", &flac("Whole", "Img", 1, 300));
    put(&r, "Img/Album.segs", b"1 0 Intro\n2 2646000 Middle");
    let s = scan_incremental(&r, &ScanCache::default(), 1, &mut |_| {}).unwrap();
    assert_eq!(s.input.tracks.len(), 1);
    assert!(s.input.tracks[0].segment.is_none());
    assert!(
        s.cache
            .identity()
            .track(&r.join("Img/Album.flac"))
            .unwrap()
            .segments
            .is_empty()
    );
}

#[test]
fn a_cue_whose_tracks_would_not_be_consecutive_stays_unlinked() {
    let r = root("segs-stray");
    let calls = AtomicUsize::new(0);
    put(&r, "Img/Album.flac", &flac("ignored", "Img", 1, 300));
    put(
        &r,
        "Img/Album.segs",
        b"1 0 A
2 2646000 B
3 5512500 C",
    );
    // Same album, track 2: it sorts between the virtual tracks 2 and 3.
    put(
        &r,
        "Img/Stray.flac",
        &flac_with("Stray", "Img", 2, 3, &["TRACKNUMBER=2"]),
    );
    let s = scan_seg(&r, &ScanCache::default(), &calls);
    assert_eq!(s.input.tracks.len(), 4);
    let cue = s
        .input
        .side_files
        .iter()
        .find(|x| x.name == "Album.segs")
        .unwrap();
    assert!(!matches!(cue.detail, SideDetail::CueImage { .. }));
    assert!(
        s.input
            .tracks
            .iter()
            .filter_map(|t| t.segment)
            .all(|g| g.cue_side.is_none())
    );
    let bytes = write_index(&s.input).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert!(rdr.resolve_locator_at("img/album.flac", Some(3)).is_some());
}

#[test]
fn an_image_back_from_offline_with_an_edited_cue_keeps_every_uid() {
    let r = root("segs-offline-edit");
    let calls = AtomicUsize::new(0);
    put(&r, "Img/Album.flac", &flac("ignored", "Img", 1, 300));
    put(&r, "Img/Album.segs", b"1 0 A1\n2 2646000 A2\n3 5512500 A3");
    let s0 = scan_seg(&r, &ScanCache::default(), &calls);
    let u = [seg_uid(&s0, "A1"), seg_uid(&s0, "A2"), seg_uid(&s0, "A3")];
    // Offline for one scan: all three become ghosts.
    let away = r.with_extension("offline");
    fs::rename(r.join("Img"), &away).unwrap();
    let s1 = scan_seg(&r, &s0.cache, &calls);
    assert_eq!(s1.ghosts.len(), 3);
    // Back at the same path, track 2's start edited (A2's virtual key changes).
    fs::rename(&away, r.join("Img")).unwrap();
    put(&r, "Img/Album.segs", b"1 0 A1\n2 2700000 A2\n3 5512500 A3");
    let s2 = scan_seg(&r, &s1.cache, &calls);
    assert_eq!(
        [seg_uid(&s2, "A1"), seg_uid(&s2, "A2"), seg_uid(&s2, "A3")],
        u
    );
    assert!(s2.cache.ghosts().is_empty());
    // A ghost carries its image key (the cue TRACK fallback's key).
    assert!(
        s1.cache
            .ghosts()
            .iter()
            .all(|g| g.image_key != 0 && g.cue_track.is_some())
    );
}

#[test]
fn a_cue_in_the_album_root_re_segments_its_disc_folders() {
    let r = root("segs-parent-cue");
    let calls = AtomicUsize::new(0);
    put(&r, "Box/CD1/Disc.flac", &flac("Disc", "Box", 1, 300));
    put(&r, "Box/CD1/Extra.flac", &flac("Extra", "Box", 2, 3));
    // The "cue" lives in the album root, above the image.
    let cut = |p: &Path, _: &RawTrack| {
        if p.file_name()? != "Disc.flac" {
            return None;
        }
        let cue = p.parent()?.parent()?.join("Box.cue");
        let text = fs::read_to_string(&cue).ok()?;
        calls.fetch_add(1, Ordering::SeqCst);
        Some(
            text.lines()
                .map(|l| {
                    let mut it = l.splitn(3, ' ');
                    let n: u8 = it.next().unwrap().parse().unwrap();
                    let start: u64 = it.next().unwrap().parse().unwrap();
                    SegmentSpec {
                        start_sample: start,
                        end_sample: 0,
                        cue_track: n,
                        title: it.next().unwrap().into(),
                        performer: None,
                        album: None,
                        album_artist: None,
                        flags: 0,
                        cue: Some(cue.clone()),
                    }
                })
                .collect::<Vec<_>>(),
        )
    };
    let seg = Segmenter {
        id: "parent",
        cut: &cut,
    };
    let s0 = scan_incremental_with(&r, &ScanCache::default(), 1, &mut |_| {}, seg).unwrap();
    assert_eq!(s0.input.tracks.len(), 2);
    put(&r, "Box/Box.cue", b"1 0 Whole");
    let s1 = scan_incremental_with(&r, &s0.cache, 1, &mut |_| {}, seg).unwrap();
    assert!(
        s1.input
            .tracks
            .iter()
            .any(|t| t.title == "Whole" && t.segment.is_some()),
        "a new cue in the album root re-runs the segmenter below it"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_new_segmenter_re_segments_an_unchanged_library() {
    let r = root("segs-new-segmenter");
    let calls = AtomicUsize::new(0);
    put(&r, "Img/Album.flac", &flac("Whole", "Img", 1, 300));
    put(&r, "Img/Album.segs", b"1 0 Intro\n2 2646000 Middle");
    // Built with the default hook (no segments) ...
    let s0 = scan_incremental(&r, &ScanCache::default(), 1, &mut |_| {}).unwrap();
    assert_eq!(s0.input.tracks.len(), 1);
    // ... a scan with a real segmenter re-segments the unchanged file once.
    let s1 = scan_seg(&r, &s0.cache, &calls);
    assert_eq!(
        (s1.input.tracks.len(), calls.load(Ordering::SeqCst)),
        (2, 1)
    );
    let s2 = scan_seg(&r, &s1.cache, &calls);
    assert_eq!(
        (s2.input.tracks.len(), calls.load(Ordering::SeqCst)),
        (2, 1)
    );
    // And back to the default hook: whole-file again.
    let s3 = scan_incremental(&r, &s2.cache, 1, &mut |_| {}).unwrap();
    assert_eq!(s3.input.tracks.len(), 1);
}
