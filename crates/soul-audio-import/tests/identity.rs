//! Move-proof identity end to end: real files on disk, real scans.

use std::fs;
use std::path::{Path, PathBuf};

use soul_audio_catalog::Catalog;
use soul_audio_core::SliceSource;
use soul_audio_import::{MatchRule, ScanCache, ScanOutcome, scan_incremental};
use soul_audio_index::IndexReader;
use soul_audio_index::build::write_index;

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
    let comments = [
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
    let d = std::env::temp_dir().join(format!("import-id-{}-{tag}", std::process::id()));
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

fn scan(root: &Path, prior: &ScanCache) -> ScanOutcome {
    scan_incremental(root, prior, 2, &mut |_| {}).unwrap()
}

fn uid(o: &ScanOutcome, root: &Path, rel: &str) -> u32 {
    o.cache
        .uid_of(&root.join(rel))
        .unwrap_or_else(|| panic!("no uid for {rel}"))
}

#[test]
fn rename_and_folder_move_keep_the_uid() {
    let r = root("rename");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    put(&r, "A/02.flac", &flac("Two", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let u = uid(&s0, &r, "A/01.flac");
    mv(&r, "A/01.flac", "A/01 - One.flac");
    let s1 = scan(&r, &s0.cache);
    assert_eq!(uid(&s1, &r, "A/01 - One.flac"), u);
    assert_eq!((s1.moves.len(), s1.moves[0].rule), (1, MatchRule::AudioKey));
    assert!(s1.ghosts.is_empty());
    mv(&r, "A/01 - One.flac", "B/x.flac");
    let s2 = scan(&r, &s1.cache);
    assert_eq!(uid(&s2, &r, "B/x.flac"), u);
}

#[test]
fn retag_in_place_and_move_plus_retag_keep_the_uid() {
    let r = root("retag");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    let s0 = scan(&r, &ScanCache::default());
    let u = uid(&s0, &r, "A/01.flac");
    put(&r, "A/01.flac", &flac("One (2011 Remaster)", "A", 1, 3));
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (uid(&s1, &r, "A/01.flac"), s1.changed.len(), s1.moves.len()),
        (u, 1, 0)
    );
    fs::remove_file(r.join("A/01.flac")).unwrap();
    put(&r, "C/uno.flac", &flac("Uno", "C", 1, 3));
    let s2 = scan(&r, &s1.cache);
    assert_eq!(
        (uid(&s2, &r, "C/uno.flac"), s2.moves[0].rule),
        (u, MatchRule::AudioKey)
    );
}

#[test]
fn a_format_change_with_the_same_stem_keeps_the_uid() {
    let r = root("format");
    put(&r, "A/01 - One.flac", &flac("One", "A", 1, 3));
    let s0 = scan(&r, &ScanCache::default());
    let u = uid(&s0, &r, "A/01 - One.flac");
    fs::remove_file(r.join("A/01 - One.flac")).unwrap();
    let ogg = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/complex-vorbis.ogg");
    fs::copy(ogg, r.join("A/01 - One.ogg")).unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (uid(&s1, &r, "A/01 - One.ogg"), s1.moves[0].rule),
        (u, MatchRule::FormatChange)
    );
}

fn testdata(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(name)
}

#[test]
fn a_real_re_encode_keeps_the_uid() {
    let r = root("reencode");
    fs::create_dir_all(r.join("A")).unwrap();
    fs::copy(testdata("complex.flac"), r.join("A/01 - Chirp.flac")).unwrap();
    let s0 = scan(&r, &ScanCache::default());
    let u = uid(&s0, &r, "A/01 - Chirp.flac");
    fs::remove_file(r.join("A/01 - Chirp.flac")).unwrap();
    fs::copy(testdata("complex.mp3"), r.join("A/01 - Chirp.mp3")).unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (uid(&s1, &r, "A/01 - Chirp.mp3"), s1.moves[0].rule),
        (u, MatchRule::FormatChange)
    );
}

#[test]
fn an_unrelated_file_with_the_same_stem_gets_a_fresh_uid() {
    let r = root("unrelated-stem");
    put(&r, "A/01.flac", &flac("Long", "A", 1, 200));
    let s0 = scan(&r, &ScanCache::default());
    let u = uid(&s0, &r, "A/01.flac");
    fs::remove_file(r.join("A/01.flac")).unwrap();
    fs::copy(testdata("complex.mp3"), r.join("A/01.mp3")).unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_ne!(
        uid(&s1, &r, "A/01.mp3"),
        u,
        "a 3 s mp3 is not the 200 s flac"
    );
    assert_eq!((s1.moves.len(), s1.ghosts.clone()), (0, vec![u]));
    // A garbage file (no key, no duration) never inherits the ghost either.
    fs::remove_file(r.join("A/01.mp3")).unwrap();
    put(&r, "A/01.ogg", b"not audio at all");
    let s2 = scan(&r, &s1.cache);
    assert!(s2.relinked.is_empty() && s2.moves.is_empty());
    assert_ne!(uid(&s2, &r, "A/01.ogg"), u);
    // Nor does an unrelated file at the ghost's exact path.
    put(&r, "A/01.flac", &flac("Other", "A", 9, 200));
    let s3 = scan(&r, &s2.cache);
    assert!(s3.relinked.is_empty());
    assert_ne!(uid(&s3, &r, "A/01.flac"), u);
}

#[test]
fn an_in_place_payload_edit_with_the_same_duration_keeps_the_uid() {
    // mp3gain / a VBR-header fix / a remux / a re-encode with a zero MD5:
    // same path, same tags, same duration, other audio bytes → other key.
    let r = root("inplace");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    put(&r, "A/02.flac", &flac("Two", "A", 2, 4));
    let s0 = scan(&r, &ScanCache::default());
    let (u1, u2) = (uid(&s0, &r, "A/01.flac"), uid(&s0, &r, "A/02.flac"));
    put(&r, "A/01.flac", &flac("One", "A", 77, 3));
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (uid(&s1, &r, "A/01.flac"), uid(&s1, &r, "A/02.flac")),
        (u1, u2)
    );
    assert!(s1.ghosts.is_empty() && s1.moves.is_empty());
    // Another length is another recording: fresh uid, the old one a ghost.
    put(&r, "A/01.flac", &flac("One", "A", 78, 9));
    let s2 = scan(&r, &s1.cache);
    assert_ne!(uid(&s2, &r, "A/01.flac"), u1);
    assert_eq!(s2.ghosts, vec![u1]);
}

#[test]
fn a_renumber_shift_keeps_each_recording_its_uid() {
    // 02 → 03, then 01 → 02: path 02 now holds another recording.
    let r = root("shift");
    put(&r, "A/01.flac", &flac("X", "A", 1, 3));
    put(&r, "A/02.flac", &flac("Y", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (ux, uy) = (uid(&s0, &r, "A/01.flac"), uid(&s0, &r, "A/02.flac"));
    mv(&r, "A/02.flac", "A/03.flac");
    mv(&r, "A/01.flac", "A/02.flac");
    // A rename keeps the mtime and here the size too: touch the size so the
    // stamp of path 02 is seen to change, as it would for real files.
    put(&r, "A/02.flac", &flac("X!", "A", 1, 3));
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (uid(&s1, &r, "A/02.flac"), uid(&s1, &r, "A/03.flac")),
        (ux, uy)
    );
    assert!(s1.ghosts.is_empty());
}

#[test]
fn a_name_swap_swaps_the_uids_with_the_audio() {
    let r = root("swap");
    put(&r, "A/x.flac", &flac("X", "A", 1, 3));
    put(&r, "A/y.flac", &flac("Yy", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (ux, uy) = (uid(&s0, &r, "A/x.flac"), uid(&s0, &r, "A/y.flac"));
    mv(&r, "A/x.flac", "A/tmp.flac");
    mv(&r, "A/y.flac", "A/x.flac");
    mv(&r, "A/tmp.flac", "A/y.flac");
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (uid(&s1, &r, "A/y.flac"), uid(&s1, &r, "A/x.flac")),
        (ux, uy)
    );
    assert!(s1.ghosts.is_empty());
    let mut rules: Vec<MatchRule> = s1.moves.iter().map(|m| m.rule).collect();
    rules.dedup();
    assert_eq!(rules, [MatchRule::AudioKey]);
}

#[test]
fn duplicate_audio_keeps_each_uid_with_its_name() {
    let r = root("dupes");
    put(&r, "A/x.flac", &flac("Same", "A", 7, 3));
    put(&r, "A/y.flac", &flac("Same", "A", 7, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (ux, uy) = (uid(&s0, &r, "A/x.flac"), uid(&s0, &r, "A/y.flac"));
    assert_ne!(ux, uy);
    mv(&r, "A/x.flac", "B/x.flac");
    mv(&r, "A/y.flac", "B/y.flac");
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (uid(&s1, &r, "B/x.flac"), uid(&s1, &r, "B/y.flac")),
        (ux, uy)
    );
}

#[test]
fn duplicate_audio_in_two_folders_follows_its_folder_when_both_move() {
    // One recording on its album and on a compilation, same file name. Both
    // folders move under new parents whose sort order is the reverse of the
    // old one: each copy must keep its own uid (no swap, no merge).
    let r = root("dupes-folders");
    put(&r, "Album/07.flac", &flac("Hit", "Album", 7, 3));
    put(&r, "Comp/07.flac", &flac("Hit", "Comp", 7, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (ua, uc) = (uid(&s0, &r, "Album/07.flac"), uid(&s0, &r, "Comp/07.flac"));
    assert_ne!(ua, uc);
    mv(&r, "Album", "Z/Album");
    mv(&r, "Comp", "A/Comp");
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (
            uid(&s1, &r, "Z/Album/07.flac"),
            uid(&s1, &r, "A/Comp/07.flac")
        ),
        (ua, uc)
    );
    assert_eq!(s1.moves.len(), 2);
    // Only one copy moves: the other is untouched, the mover keeps its uid.
    mv(&r, "A/Comp/07.flac", "A/Comp/07 - Hit.flac");
    let s2 = scan(&r, &s1.cache);
    assert_eq!(
        (
            uid(&s2, &r, "Z/Album/07.flac"),
            uid(&s2, &r, "A/Comp/07 - Hit.flac")
        ),
        (ua, uc)
    );
    // The same scan, run again from the same prior cache, decides the same way.
    let again = scan(&r, &s1.cache);
    assert_eq!(again.moves, s2.moves);
}

#[test]
fn a_vanished_track_is_a_ghost_until_it_reappears() {
    let r = root("ghost");
    let aside = root("ghost-aside");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    put(&r, "A/02.flac", &flac("Two", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let u = uid(&s0, &r, "A/01.flac");
    fs::rename(r.join("A/01.flac"), aside.join("01.flac")).unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (
            s1.ghosts.clone(),
            s1.input.tracks.len(),
            s1.input.ghosts.len()
        ),
        (vec![u], 1, 1)
    );
    let s2 = scan(&r, &s1.cache);
    assert_eq!(s2.cache.ghosts().len(), 1, "ghosts are never auto-purged");
    fs::create_dir_all(r.join("Elsewhere")).unwrap();
    fs::rename(aside.join("01.flac"), r.join("Elsewhere/01.flac")).unwrap();
    let s3 = scan(&r, &s2.cache);
    assert_eq!(uid(&s3, &r, "Elsewhere/01.flac"), u);
    assert_eq!(s3.relinked, vec![(u, r.join("Elsewhere/01.flac"))]);
    assert!(s3.cache.ghosts().is_empty());
}

#[test]
fn uids_are_never_reused() {
    let r = root("reuse");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    let s0 = scan(&r, &ScanCache::default());
    let u1 = uid(&s0, &r, "A/01.flac");
    fs::remove_file(r.join("A/01.flac")).unwrap();
    put(&r, "A/09.flac", &flac("Nine", "A", 9, 4));
    let s1 = scan(&r, &s0.cache);
    assert!(uid(&s1, &r, "A/09.flac") > u1);
    assert_eq!(s1.ghosts, vec![u1]);
}

#[test]
fn album_uid_survives_a_rename_and_follows_the_larger_part() {
    let r = root("album");
    for n in 1..=5u8 {
        put(
            &r,
            &format!("Album/0{n}.flac"),
            &flac(&format!("T{n}"), "Album", n, 3),
        );
    }
    let s0 = scan(&r, &ScanCache::default());
    let au = s0.input.albums[0].uid;
    assert_ne!(au, 0);
    mv(&r, "Album", "Album (2019)");
    let s1 = scan(&r, &s0.cache);
    assert_eq!((s1.input.albums.len(), s1.input.albums[0].uid), (1, au));
    for n in 1..=3 {
        mv(
            &r,
            &format!("Album (2019)/0{n}.flac"),
            &format!("Split/0{n}.flac"),
        );
    }
    let s2 = scan(&r, &s1.cache);
    let by = |name: &str| {
        s2.input
            .albums
            .iter()
            .find(|a| s2.input.folders[a.folder as usize].path == name)
            .unwrap()
            .uid
    };
    assert_eq!(
        by("Split"),
        au,
        "3 of 5 tracks: the larger part keeps the album uid"
    );
    assert_ne!(by("Album (2019)"), au);
}

#[test]
fn source_uid_is_minted_once_and_kept() {
    let r = root("source");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    let s0 = scan(&r, &ScanCache::default());
    let su = s0.cache.source_uid();
    assert_ne!(su, 0);
    assert_eq!(s0.input.source_uid, su);
    assert_eq!(scan(&r, &s0.cache).cache.source_uid(), su);
    assert_eq!(scan(&r, &ScanCache::ephemeral()).input.source_uid, 0);
    assert_eq!(
        scan(&r, &ScanCache::with_source_uid(42)).input.source_uid,
        42
    );
}

#[test]
fn the_baked_index_carries_uids_and_ghosts() {
    let r = root("baked");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    put(&r, "A/02.flac", &flac("Two", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (gone, kept) = (uid(&s0, &r, "A/01.flac"), uid(&s0, &r, "A/02.flac"));
    fs::remove_file(r.join("A/01.flac")).unwrap();
    let s1 = scan(&r, &s0.cache);
    let bytes = write_index(&s1.input).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert_eq!((rdr.ghost_count(), rdr.ghost(0).unwrap().uid), (1, gone));
    assert_eq!(rdr.track_uid(rdr.id_for_uid(kept).unwrap()), Some(kept));
    assert_eq!(rdr.source_uid(), s1.cache.source_uid());
    assert_ne!(rdr.album_uid(0), None);
}
