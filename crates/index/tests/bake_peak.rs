//! Peak heap of a bake whose titles all tie on their 16-byte key prefix: the
//! tie refinement must stay within a bounded key budget instead of holding a
//! full collation key per track. Its own test binary (one test) so the
//! counting allocator sees no concurrent test.
#![cfg(feature = "build")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use soul_audio_catalog::NO_FOLDER;
use soul_audio_index::build::{AlbumMeta, CatalogInput, FolderInput, TrackInput, write_index_to};

struct Counting;
static CUR: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to `System`; only adds relaxed counters.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            PEAK.fetch_max(CUR.fetch_add(l.size(), Relaxed) + l.size(), Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        CUR.fetch_sub(l.size(), Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, n) };
        if !q.is_null() {
            // A moving realloc holds old + new at once: count the worst case.
            PEAK.fetch_max(CUR.fetch_add(n, Relaxed) + n, Relaxed);
            CUR.fetch_sub(l.size(), Relaxed);
        }
        q
    }
}

#[global_allocator]
static A: Counting = Counting;

#[test]
fn a_giant_tie_run_bakes_within_a_bounded_transient() {
    const N: u32 = 200_000;
    let shared =
        "Symphony No. 5 in C minor, Op. 67 — complete recording, remastered edition, movement ";
    let mut input = CatalogInput {
        artists: vec!["Beethoven".into()],
        genres: vec!["Classical".into()],
        folders: vec![FolderInput {
            path: String::new(),
            parent: NO_FOLDER,
        }],
        albums: vec![AlbumMeta {
            title: "Box".into(),
            disc_count: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    for k in 0..N {
        let title = format!("{shared}{:06}", (u64::from(k) * 7_919) % u64::from(N));
        input.tracks.push(TrackInput {
            title,
            track_no: 1,
            disc_no: 1,
            file_name: "x.flac".into(),
            ..Default::default()
        });
    }
    let title_bytes: usize = input.tracks.iter().map(|t| t.title.len()).sum();
    let dir = std::env::temp_dir().join(format!("sidx_peak_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.sidx");

    let base = CUR.load(Relaxed);
    PEAK.store(base, Relaxed);
    write_index_to(&input, &[], &path).unwrap();
    let transient = PEAK.load(Relaxed) - base;
    let _ = std::fs::remove_dir_all(&dir);

    // The plan necessarily holds the title heap (~title_bytes) plus ~40 B of
    // per-track arrays (~0.4x title_bytes here); full keys for the run would
    // add ~2.5x title_bytes on top (measured 92 MB before the bound).
    assert!(
        transient < title_bytes * 2,
        "transient peak {transient} B vs {title_bytes} B of titles"
    );
}
