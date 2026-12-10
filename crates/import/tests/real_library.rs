//! Read-only check against a real library (`cargo xtask real-lib-check`).
//!
//! Never writes under the library: the index goes to a temp dir, and a
//! before/after snapshot (every path, size, mtime) proves nothing changed or
//! appeared. The library is `SOUL_REAL_LIB` (default `E:\audio-library`); the
//! check skips with a message when it is absent (CI machines).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use soul_audio_catalog::Catalog;
use soul_audio_core::SliceSource;
use soul_audio_import::{ScanCache, load_covers, scan_incremental};
use soul_audio_index::IndexReader;
use soul_audio_index::build::write_index_to;

type Snap = Vec<(PathBuf, u64, Option<SystemTime>)>;

fn snapshot(root: &Path) -> Snap {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let m = e.metadata().unwrap();
            if m.is_dir() {
                stack.push(e.path());
            }
            out.push((e.path(), m.len(), m.modified().ok()));
        }
    }
    out.sort();
    out
}

fn assert_unmodified(root: &Path, before: &Snap) {
    let after = snapshot(root);
    if &after != before {
        let b: std::collections::BTreeSet<_> = before.iter().collect();
        let a: std::collections::BTreeSet<_> = after.iter().collect();
        for x in b.difference(&a).take(10) {
            eprintln!("changed/removed: {x:?}");
        }
        for x in a.difference(&b).take(10) {
            eprintln!("changed/created: {x:?}");
        }
        panic!("the library was modified");
    }
}

fn text(rdr: &impl Catalog, s: soul_audio_catalog::StrRef) -> String {
    let mut b = vec![0u8; 1024];
    let n = rdr.resolve_str(s, &mut b).unwrap();
    String::from_utf8(b[..n].to_vec()).unwrap()
}

#[test]
#[ignore = "needs a real library (SOUL_REAL_LIB, default E:/audio-library); run `cargo xtask real-lib-check`"]
fn real_library_is_lean_attributed_and_untouched() {
    let root = PathBuf::from(
        std::env::var("SOUL_REAL_LIB").unwrap_or_else(|_| r"E:\audio-library".into()),
    );
    if !root.is_dir() {
        eprintln!("SKIP: real library {root:?} is not a directory (set SOUL_REAL_LIB)");
        return;
    }
    let before = snapshot(&root);
    let t = std::time::Instant::now();
    let cold = scan_incremental(&root, &ScanCache::default(), 16, &mut |_| {}).unwrap();
    println!(
        "cold scan {:.1}s, stats {:?}",
        t.elapsed().as_secs_f64(),
        cold.stats
    );
    let mut input = cold.input.clone();
    let covers = load_covers(&cold.covers);
    let with_cover = covers.iter().filter(|c| c.is_some()).count();
    input.covers = covers;

    let dir = std::env::temp_dir().join(format!("real-lib-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let idx = dir.join("index.sidx");
    let stats = write_index_to(&input, &[], &idx).unwrap();
    let per_track = stats.bytes as f64 / input.tracks.len() as f64;

    let bytes = std::fs::read(&idx).unwrap();
    let rdr = IndexReader::new(SliceSource::new(&bytes));
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut roles: BTreeMap<String, usize> = BTreeMap::new();
    let mut side_total = 0;
    for a in 0..rdr.album_count() {
        for i in 0..rdr.side_file_count(a) {
            let s = rdr.side_file(a, i).unwrap();
            side_total += 1;
            *kinds.entry(format!("{:?}", s.kind)).or_default() += 1;
            if matches!(s.kind, soul_audio_catalog::SideKind::Image) {
                *roles.entry(format!("{:?}", s.role)).or_default() += 1;
            }
        }
    }
    println!(
        "real library: {} tracks, {} albums, {side_total} side rows, {with_cover} covers, {per_track:.1} B/track",
        rdr.track_count(),
        rdr.album_count()
    );
    println!("side kinds {kinds:?}\nimage roles {roles:?}");

    // Every track's locator resolves back to that very track.
    let mut unresolved = Vec::new();
    for t in 0..rdr.track_count() {
        let rec = rdr.track(t).unwrap();
        let mut fb = vec![0u8; 4096];
        let n = rdr.folder_path(rec.folder, &mut fb).unwrap();
        let folder = String::from_utf8(fb[..n].to_vec())
            .unwrap()
            .replace('\\', "/");
        let mut nb = vec![0u8; 1024];
        let n = rdr.file_name(t, &mut nb).unwrap();
        let name = String::from_utf8(nb[..n].to_vec()).unwrap();
        let key = if folder.is_empty() {
            name
        } else {
            format!("{folder}/{name}")
        }
        .to_lowercase();
        if rdr.resolve_locator(&key) != Some(t) {
            unresolved.push(key);
        }
        let _ = text(&rdr, rec.title);
    }
    assert!(
        unresolved.is_empty(),
        "{} locators did not resolve, e.g. {:?}",
        unresolved.len(),
        &unresolved[..unresolved.len().min(5)]
    );

    // Warm rescan opens nothing.
    let warm = scan_incremental(&root, &cold.cache, 16, &mut |_| {}).unwrap();
    println!("warm stats {:?}", warm.stats);
    assert_eq!(
        (warm.stats.files_opened, warm.stats.side_headers_read),
        (0, 0)
    );

    assert_unmodified(&root, &before);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(rdr.album_count(), 52, "albums");
    assert_eq!(rdr.track_count(), 2047, "tracks");
    assert_eq!(side_total, 139, "every side file is attributed");
    let k = |m: &BTreeMap<String, usize>, n: &str| m.get(n).copied().unwrap_or(0);
    assert_eq!(
        (k(&kinds, "Image"), k(&kinds, "Info"), k(&kinds, "Lyrics")),
        (132, 5, 2),
        "kinds {kinds:?}"
    );
    let want = [
        ("Booklet", 74),
        ("Front", 51),
        ("Medium", 2),
        ("Obi", 2),
        ("Back", 1),
        ("Box", 1),
        ("Other", 1),
    ];
    assert_eq!(roles.values().sum::<usize>(), 132);
    for (r, n) in want {
        assert_eq!(k(&roles, r), n, "role {r}: {roles:?}");
    }
    assert_eq!(with_cover, 52, "52/52 albums have a cover");
    assert!(per_track <= 100.0, "{per_track:.1} B/track > 100");
}
