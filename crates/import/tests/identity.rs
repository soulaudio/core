//! Move-proof identity end to end: real files on disk, real scans.

use std::fs;
use std::path::{Path, PathBuf};

use soul_audio_catalog::Catalog;
use soul_audio_core::SliceSource;
use soul_audio_import::{
    MatchRule, RelinkError, ScanCache, ScanOutcome, journal, purge_ghosts, relink, scan_incremental,
};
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

#[test]
fn journal_moves_win_over_ambiguous_keys_and_are_consumed() {
    let r = root("journal");
    put(&r, "A/x.flac", &flac("Same", "A", 7, 3));
    put(&r, "A/y.flac", &flac("Same", "A", 7, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (ux, uy) = (uid(&s0, &r, "A/x.flac"), uid(&s0, &r, "A/y.flac"));
    // The organizer renamed them crosswise; keys alone cannot tell.
    mv(&r, "A/x.flac", "B/2.flac");
    mv(&r, "A/y.flac", "B/1.flac");
    journal::record(&r, &[("A/x.flac", "B/2.flac"), ("A/y.flac", "B/1.flac")]).unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (uid(&s1, &r, "B/2.flac"), uid(&s1, &r, "B/1.flac")),
        (ux, uy)
    );
    assert!(s1.moves.iter().all(|m| m.rule == MatchRule::Journal));
    assert!(s1.journal_ignored.is_empty());
    // Scanning only reads; truncating is the head's step after persisting.
    assert!(journal::path(&r).exists());
    assert!(journal::truncate(&r, &s1.journal_mark).unwrap());
    assert!(!journal::path(&r).exists());
    let bytes = write_index(&s1.input).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    assert_eq!(rdr.journal_len(), 2);
    let e = rdr.journal_entry(0).unwrap();
    let mut b = [0u8; 64];
    let n = rdr.resolve_str(e.old, &mut b).unwrap();
    assert_eq!(
        &b[..n],
        b"a/y.flac",
        "moves are sorted by new path; keys are normalized"
    );
    assert!(journal::record(&r, &[("a\tb", "c")]).is_err());
    assert!(
        !journal::path(&r).exists(),
        "an invalid record writes nothing"
    );
}

#[test]
fn the_journal_wins_even_when_the_content_changed_too() {
    let r = root("journal-edit");
    put(&r, "A/x.flac", &flac("X", "A", 1, 3));
    put(&r, "A/y.flac", &flac("Y", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (ux, uy) = (uid(&s0, &r, "A/x.flac"), uid(&s0, &r, "A/y.flac"));
    // x moved and its audio was re-mastered (new key, other duration); the
    // journal is the only link. y moves with no journal: the key rule.
    fs::remove_file(r.join("A/x.flac")).unwrap();
    put(&r, "B/new-x.flac", &flac("X", "A", 50, 5));
    mv(&r, "A/y.flac", "C/zzz.flac");
    journal::record(&r, &[("A/x.flac", "B/new-x.flac")]).unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_eq!(uid(&s1, &r, "B/new-x.flac"), ux);
    assert_eq!(
        uid(&s1, &r, "C/zzz.flac"),
        uy,
        "the key rule still handles the rest"
    );
    assert_eq!(
        s1.moves
            .iter()
            .filter(|m| m.rule == MatchRule::Journal)
            .count(),
        1
    );
}

#[test]
fn unusable_journal_entries_are_reported_never_fatal() {
    let r = root("journal-bad");
    put(&r, "A/x.flac", &flac("X", "A", 1, 3));
    let s0 = scan(&r, &ScanCache::default());
    let ux = uid(&s0, &r, "A/x.flac");
    mv(&r, "A/x.flac", "B/x.flac");
    journal::record(
        &r,
        &[
            ("Nope/q.flac", "B/x.flac"),    // old path unknown
            ("A/x.flac", "Missing/x.flac"), // new path absent
        ],
    )
    .unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_eq!(s1.journal_ignored.len(), 2);
    assert_eq!(uid(&s1, &r, "B/x.flac"), ux, "the key rule still found it");
    assert_eq!(s1.moves[0].rule, MatchRule::AudioKey);
}

#[test]
fn a_torn_journal_line_is_ignored_and_cut_before_the_next_append() {
    let r = root("journal-torn");
    put(&r, "A/x.flac", &flac("Same", "A", 7, 3));
    put(&r, "A/y.flac", &flac("Same", "A", 7, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (ux, uy) = (uid(&s0, &r, "A/x.flac"), uid(&s0, &r, "A/y.flac"));
    mv(&r, "A/x.flac", "B/2.flac");
    mv(&r, "A/y.flac", "B/1.flac");
    journal::record(&r, &[("A/x.flac", "B/2.flac")]).unwrap();
    // Power loss mid-line: no LF, and the text would even look valid.
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(journal::path(&r))
        .unwrap();
    std::io::Write::write_all(&mut f, b"A/y.flac\tB/1.fl").unwrap();
    drop(f);
    let s1 = scan(&r, &s0.cache);
    assert_eq!(uid(&s1, &r, "B/2.flac"), ux);
    assert!(
        s1.journal_ignored.is_empty(),
        "a torn line is not even an entry"
    );
    // The next record starts on a clean line (the torn bytes are gone).
    journal::record(&r, &[("A/y.flac", "B/1.flac")]).unwrap();
    let text = fs::read_to_string(journal::path(&r)).unwrap();
    assert_eq!(text, "A/x.flac\tB/2.flac\nA/y.flac\tB/1.flac\n");
    let s2 = scan(&r, &s0.cache);
    assert_eq!(
        (uid(&s2, &r, "B/2.flac"), uid(&s2, &r, "B/1.flac")),
        (ux, uy)
    );
}

#[test]
fn truncate_keeps_lines_appended_after_the_scan_read_them() {
    let r = root("journal-trunc");
    journal::record(&r, &[("A/x.flac", "B/x.flac")]).unwrap();
    let mark = scan(&r, &ScanCache::default()).journal_mark;
    journal::record(&r, &[("C/y.flac", "D/y.flac")]).unwrap();
    assert!(journal::truncate(&r, &mark).unwrap());
    assert_eq!(
        fs::read_to_string(journal::path(&r)).unwrap(),
        "C/y.flac\tD/y.flac\n"
    );
    // A journal someone rewrote is left alone.
    assert!(!journal::truncate(&r, &mark).unwrap());
    assert!(journal::path(&r).exists());
}

#[test]
fn purge_and_manual_relink() {
    let r = root("purge");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    put(&r, "A/02.flac", &flac("Two", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let u1 = uid(&s0, &r, "A/01.flac");
    fs::remove_file(r.join("A/01.flac")).unwrap();
    let s1 = scan(&r, &s0.cache);
    let mut purged = s1.cache.clone();
    assert_eq!(purge_ghosts(&mut purged, &[u1, 999]), 1);
    assert!(purged.ghosts().is_empty());
    assert!(scan(&r, &purged).input.ghosts.is_empty());
    // A purged uid is never handed out again.
    put(&r, "A/03.flac", &flac("Three", "A", 3, 3));
    let s_new = scan(&r, &purged);
    assert!(uid(&s_new, &r, "A/03.flac") > u1);
    // A re-rip (different audio) the user says is the same track.
    put(&r, "A/01 (re-rip).flac", &flac("One", "A", 99, 3));
    let s2 = scan(&r, &s1.cache);
    let rerip = r.join("A/01 (re-rip).flac");
    let displaced = s2.cache.uid_of(&rerip).unwrap();
    let mut c = s2.cache.clone();
    assert_eq!(relink(&mut c, u1, &rerip), Ok(Some(displaced)));
    assert_eq!(c.uid_of(&rerip), Some(u1));
    // The displaced uid is kept as a ghost, not destroyed.
    assert_eq!(
        c.ghosts().iter().map(|g| g.uid).collect::<Vec<_>>(),
        [displaced]
    );
    assert_eq!(
        relink(&mut c, 12_345, &r.join("A/02.flac")),
        Err(RelinkError::UnknownGhost(12_345))
    );
    let s3 = scan(&r, &c);
    assert_eq!(uid(&s3, &r, "A/01 (re-rip).flac"), u1);
    // The displaced uid is retired, not reissued.
    put(&r, "A/04.flac", &flac("Four", "A", 4, 3));
    let s4 = scan(&r, &s3.cache);
    assert!(uid(&s4, &r, "A/04.flac") > displaced);
}

#[test]
fn relink_refuses_unknown_paths_and_consumes_the_ghost() {
    let r = root("relink-bad");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    put(&r, "A/02.flac", &flac("Two", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let u1 = uid(&s0, &r, "A/01.flac");
    fs::remove_file(r.join("A/01.flac")).unwrap();
    let s1 = scan(&r, &s0.cache);
    let mut c = s1.cache.clone();
    let nowhere = r.join("A/nowhere.flac");
    assert_eq!(
        relink(&mut c, u1, &nowhere),
        Err(RelinkError::UnknownPath(nowhere))
    );
    assert_eq!(c.ghosts().len(), 1, "a refused relink changes nothing");
    // A ghost relinks once: afterwards its uid is live and the ghost gone, so
    // a second relink cannot give the uid to another path.
    relink(&mut c, u1, &r.join("A/02.flac")).unwrap();
    assert_eq!(
        relink(&mut c, u1, &r.join("A/02.flac")),
        Err(RelinkError::UnknownGhost(u1))
    );
}

// ---- Fix round 1 ----

#[test]
fn concurrent_recorders_and_truncates_lose_nothing() {
    let r = root("journal-lock");
    let truncated = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for t in 0..4 {
            let (r, done) = (&r, &done);
            s.spawn(move || {
                for i in 0..25 {
                    let (o, n) = (format!("A{t}/{i}.flac"), format!("B{t}/{i}.flac"));
                    journal::record(r, &[(&o, &n)]).unwrap();
                }
                done.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            });
        }
        s.spawn(|| {
            while done.load(std::sync::atomic::Ordering::SeqCst) < 4 {
                let m = scan(&r, &ScanCache::default()).journal_mark;
                assert!(
                    journal::truncate(&r, &m).unwrap(),
                    "journal rewritten under us"
                );
                truncated.fetch_add(m.lines(), std::sync::atomic::Ordering::SeqCst);
            }
        });
    });
    let left = fs::read_to_string(journal::path(&r)).unwrap_or_default();
    assert!(left.is_empty() || left.ends_with('\n'));
    assert!(
        left.lines().all(|l| l.split('\t').count() == 2),
        "corrupt line in {left:?}"
    );
    assert_eq!(
        truncated.load(std::sync::atomic::Ordering::SeqCst) + left.lines().count(),
        100,
        "an entry was lost or duplicated"
    );
}

/// Swap the contents of `A/x` and `A/y` on disk through a temp path; returns
/// the uids `(x_content, y_content)` and the scan after the swap.
fn swapped(
    tag: &str,
    journal_entries: Option<&[(&str, &str)]>,
) -> (u32, u32, ScanOutcome, PathBuf) {
    let r = root(tag);
    put(&r, "A/x.flac", &flac("X", "A", 1, 3));
    put(&r, "A/y.flac", &flac("Yyyyyy", "A", 2, 4));
    let s0 = scan(&r, &ScanCache::default());
    let (ux, uy) = (uid(&s0, &r, "A/x.flac"), uid(&s0, &r, "A/y.flac"));
    mv(&r, "A/x.flac", "A/t.flac");
    mv(&r, "A/y.flac", "A/x.flac");
    mv(&r, "A/t.flac", "A/y.flac");
    if let Some(e) = journal_entries {
        journal::record(&r, e).unwrap();
    }
    let s1 = scan(&r, &s0.cache);
    (ux, uy, s1, r)
}

#[test]
fn a_journal_swap_cycle_is_sequential_and_never_pins_the_wrong_audio() {
    // No journal: the audio keys find the swap.
    let (ux, uy, s, r) = swapped("cycle-none", None);
    assert_eq!((uid(&s, &r, "A/y.flac"), uid(&s, &r, "A/x.flac")), (ux, uy));
    // A naive simultaneous record (x->y, y->x) read sequentially is a no-op
    // chain x->x: dropped and reported, the result is the same as no journal.
    let (ux, uy, s, r) = swapped(
        "cycle-naive",
        Some(&[("A/x.flac", "A/y.flac"), ("A/y.flac", "A/x.flac")]),
    );
    assert_eq!((uid(&s, &r, "A/y.flac"), uid(&s, &r, "A/x.flac")), (ux, uy));
    assert!(!s.journal_ignored.is_empty());
    // The same swap recorded through a temp path is exact.
    let (ux, uy, s, r) = swapped(
        "cycle-tmp",
        Some(&[
            ("A/x.flac", "A/t.flac"),
            ("A/y.flac", "A/x.flac"),
            ("A/t.flac", "A/y.flac"),
        ]),
    );
    assert_eq!((uid(&s, &r, "A/y.flac"), uid(&s, &r, "A/x.flac")), (ux, uy));
    assert!(s.moves.iter().all(|m| m.rule == MatchRule::Journal) && s.moves.len() == 2);
    assert!(s.journal_ignored.is_empty());
}

#[test]
fn a_stale_applied_prefix_does_not_hide_a_later_move() {
    let r = root("journal-stale");
    put(&r, "A/a.flac", &flac("X", "A", 1, 3));
    let s0 = scan(&r, &ScanCache::default());
    let ua = uid(&s0, &r, "A/a.flac");
    mv(&r, "A/a.flac", "B/b.flac");
    journal::record(&r, &[("A/a.flac", "B/b.flac")]).unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_eq!(uid(&s1, &r, "B/b.flac"), ua);
    // The identity was persisted, the process died before truncating; then the
    // organizer moved b -> c and re-encoded (only the journal links them).
    fs::remove_file(r.join("B/b.flac")).unwrap();
    put(&r, "C/c.flac", &flac("X", "A", 3, 5));
    journal::record(&r, &[("B/b.flac", "C/c.flac")]).unwrap();
    let s2 = scan(&r, &s1.cache);
    assert_eq!(uid(&s2, &r, "C/c.flac"), ua);
    assert_eq!(s2.moves[0].rule, MatchRule::Journal);
    assert_eq!(
        s2.journal_ignored.len(),
        1,
        "the stale A->B line is reported"
    );
}

#[test]
fn journal_paths_are_re_read_even_when_their_stamps_did_not_change() {
    let r = root("journal-stamp");
    put(&r, "A/x.flac", &flac("X", "A", 1, 3));
    put(&r, "A/y.flac", &flac("Y", "A", 2, 3)); // same size as x
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    for f in ["A/x.flac", "A/y.flac"] {
        fs::File::options()
            .write(true)
            .open(r.join(f))
            .unwrap()
            .set_modified(t)
            .unwrap();
    }
    let s0 = scan(&r, &ScanCache::default());
    let (ux, uy) = (uid(&s0, &r, "A/x.flac"), uid(&s0, &r, "A/y.flac"));
    mv(&r, "A/x.flac", "A/t.flac");
    mv(&r, "A/y.flac", "A/x.flac");
    mv(&r, "A/t.flac", "A/y.flac");
    journal::record(
        &r,
        &[
            ("A/x.flac", "A/t.flac"),
            ("A/y.flac", "A/x.flac"),
            ("A/t.flac", "A/y.flac"),
        ],
    )
    .unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_eq!(
        (uid(&s1, &r, "A/y.flac"), uid(&s1, &r, "A/x.flac")),
        (ux, uy)
    );
}

#[test]
fn a_ghost_relinked_through_the_journal_is_logged_as_a_move() {
    let r = root("journal-ghost");
    put(&r, "A/a.flac", &flac("X", "A", 1, 3));
    let s0 = scan(&r, &ScanCache::default());
    let ua = uid(&s0, &r, "A/a.flac");
    fs::remove_file(r.join("A/a.flac")).unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_eq!(s1.cache.ghosts().len(), 1);
    put(&r, "C/c.flac", &flac("X", "A", 3, 5)); // remastered: only the journal links it
    journal::record(&r, &[("A/a.flac", "C/c.flac")]).unwrap();
    let s2 = scan(&r, &s1.cache);
    assert_eq!(
        s2.relinked,
        [(ua, r.join("C/c.flac"))],
        "ghost relinks are reported in `relinked`, not `moves`"
    );
    assert!(s2.moves.is_empty());
    assert_eq!(uid(&s2, &r, "C/c.flac"), ua);
    let bytes = write_index(&s2.input).unwrap();
    assert_eq!(IndexReader::new(SliceSource::new(&bytes)).journal_len(), 1);
}

#[test]
fn record_rejects_drive_escapes_and_an_empty_record_writes_nothing() {
    let r = root("journal-paths");
    for bad in [
        "C:x", "a/C:/b", "../x", "/abs", "a//b", "a/./b", "./a", "a\\b", "",
    ] {
        assert!(
            journal::record(&r, &[(bad, "B/x.flac")]).is_err(),
            "{bad:?}"
        );
        assert!(
            journal::record(&r, &[("B/x.flac", bad)]).is_err(),
            "{bad:?}"
        );
    }
    journal::record(&r, &[]).unwrap();
    assert!(!journal::path(&r).exists());
}

#[test]
fn relink_onto_an_established_track_ghosts_its_old_uid() {
    let r = root("relink-displace");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    put(&r, "A/02.flac", &flac("Two", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (u1, u2) = (uid(&s0, &r, "A/01.flac"), uid(&s0, &r, "A/02.flac"));
    fs::remove_file(r.join("A/01.flac")).unwrap();
    let s1 = scan(&r, &s0.cache);
    let mut c = s1.cache.clone();
    let two = r.join("A/02.flac");
    assert_eq!(relink(&mut c, u1, &two), Ok(Some(u2)));
    assert_eq!(c.uid_of(&two), Some(u1));
    let g = c
        .ghosts()
        .iter()
        .find(|g| g.uid == u2)
        .expect("displaced uid is a ghost");
    assert_eq!((g.path.as_path(), g.title.as_str()), (two.as_path(), "Two"));
    assert!(c.ghosts().iter().all(|g| g.uid != u1));
    // It survives a scan, and uids stay unique.
    let s2 = scan(&r, &c);
    assert_eq!(uid(&s2, &r, "A/02.flac"), u1);
    assert!(s2.cache.ghosts().iter().any(|g| g.uid == u2));
}

// ---- Fix round 2 ----

#[test]
fn a_relink_survives_delete_and_re_add_of_the_same_audio() {
    let r = root("relink-readd");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    put(&r, "A/02.flac", &flac("Two", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (u1, u2) = (uid(&s0, &r, "A/01.flac"), uid(&s0, &r, "A/02.flac"));
    fs::remove_file(r.join("A/01.flac")).unwrap();
    let s1 = scan(&r, &s0.cache);
    let mut c = s1.cache.clone();
    assert_eq!(relink(&mut c, u1, &r.join("A/02.flac")), Ok(Some(u2)));
    let s2 = scan(&r, &c);
    // The relinked track goes away in one scan and its audio comes back in a later one.
    fs::remove_file(r.join("A/02.flac")).unwrap();
    let s3 = scan(&r, &s2.cache);
    put(&r, "B/two-again.flac", &flac("Two", "A", 2, 3));
    let s4 = scan(&r, &s3.cache);
    assert_eq!(
        uid(&s4, &r, "B/two-again.flac"),
        u1,
        "the user's relink must not be reversed"
    );
    let g = s4
        .cache
        .ghosts()
        .iter()
        .find(|g| g.uid == u2)
        .expect("displaced ghost still listed");
    assert_eq!(g.title, "Two");
}

#[test]
fn unreadable_journal_lines_are_reported() {
    let r = root("journal-invalid");
    put(&r, "A/x.flac", &flac("X", "A", 1, 3));
    let s0 = scan(&r, &ScanCache::default());
    let p = journal::path(&r);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, "C:x\tA/x.flac\nno tab here\n../up\tB/x.flac\n").unwrap();
    let s1 = scan(&r, &s0.cache);
    assert_eq!(s1.journal_ignored.len(), 3, "{:?}", s1.journal_ignored);
    assert!(
        s1.journal_ignored
            .contains(&(PathBuf::from("C:x"), PathBuf::from("A/x.flac")))
    );
    assert!(
        s1.journal_ignored
            .contains(&(PathBuf::from("no tab here"), PathBuf::new()))
    );
}

#[test]
fn the_journal_prefers_the_latest_keyed_ghost_at_a_shared_path() {
    let r = root("journal-shared-ghost-path");
    put(&r, "A/01.flac", &flac("One", "A", 1, 3));
    put(&r, "A/02.flac", &flac("Two", "A", 2, 3));
    let s0 = scan(&r, &ScanCache::default());
    let (u1, u2) = (uid(&s0, &r, "A/01.flac"), uid(&s0, &r, "A/02.flac"));
    fs::remove_file(r.join("A/01.flac")).unwrap();
    let s1 = scan(&r, &s0.cache);
    let mut c = s1.cache.clone();
    // u2 is displaced: a keyless ghost at A/02.flac.
    assert_eq!(relink(&mut c, u1, &r.join("A/02.flac")), Ok(Some(u2)));
    let s2 = scan(&r, &c);
    // The relinked file is deleted: u1 is now a ghost at the same path.
    let bytes = fs::read(r.join("A/02.flac")).unwrap();
    fs::remove_file(r.join("A/02.flac")).unwrap();
    let s3 = scan(&r, &s2.cache);
    let at_two: Vec<u32> = s3
        .cache
        .ghosts()
        .iter()
        .filter(|g| g.path == r.join("A/02.flac"))
        .map(|g| g.uid)
        .collect();
    assert_eq!(at_two.len(), 2, "both uids are ghosts at A/02.flac");
    // It comes back elsewhere and the journal names the old path.
    put(&r, "B/02.flac", &bytes);
    journal::record(&r, &[("A/02.flac", "B/02.flac")]).unwrap();
    let s4 = scan(&r, &s3.cache);
    assert_eq!(uid(&s4, &r, "B/02.flac"), u1, "not the displaced u2");
    assert!(s4.cache.ghosts().iter().any(|g| g.uid == u2));
}
