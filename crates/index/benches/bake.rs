//! Bake budgets (spec §5) over the synthetic library (`build::synth`, `full`):
//! in-memory bake time at 100k and 1M (no disk, no fsync: 2 warm-ups + 5 runs,
//! gated on the minimum), the streamed to-file bake (byte-equal to the
//! in-memory one; one run, loose limit), allocator-counted peak transient
//! memory of the streamed 1M bake (a child process per run, max of 3), and
//! index bytes per track (`full` = every section; `core` = the device core).
//!
//! Prints `BENCH <metric> <value>` lines for `cargo xtask bench-check`.
//! Run: `cargo bench -p soul-audio-index --features build --bench bake`

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use soul_audio_index::build::benchkit::{measure, time_ms};
use soul_audio_index::build::synth::synth;
use soul_audio_index::build::{write_index, write_index_to};

static CUR: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

/// Counts live heap bytes and their high-water mark.
struct Counting;

// SAFETY: every method forwards to the system allocator with the caller's
// pointer and layout unchanged; the counters are bookkeeping only.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: forwarding to the system allocator with the same layout.
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            PEAK.fetch_max(CUR.fetch_add(l.size(), Relaxed) + l.size(), Relaxed);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        // SAFETY: forwarding to the system allocator with the same layout.
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            PEAK.fetch_max(CUR.fetch_add(l.size(), Relaxed) + l.size(), Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: forwarding to the system allocator with the same ptr/layout.
        unsafe { System.dealloc(p, l) };
        CUR.fetch_sub(l.size(), Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        // SAFETY: forwarding to the system allocator with the same ptr/layout.
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            if new > l.size() {
                let grow = new - l.size();
                PEAK.fetch_max(CUR.fetch_add(grow, Relaxed) + grow, Relaxed);
            } else {
                CUR.fetch_sub(l.size() - new, Relaxed);
            }
        }
        q
    }
}

#[global_allocator]
static GA: Counting = Counting;

const SEED: u64 = 42;
const PEAK_RUNS: usize = 3;
const PEAK_CHILD: &str = "--peak-child";

fn temp_index(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("sidx-bench-{tag}-{}.sidx", std::process::id()))
}

fn mib(bytes: usize) -> f64 {
    bytes as f64 / f64::from(1u32 << 20)
}

/// Child process: the transient heap of one streamed 1M bake (the input is
/// built first and excluded), printed as `PEAK <MiB>`.
fn peak_child() {
    let input = synth(1_000_000, SEED, true);
    let path = temp_index("peak");
    let base = CUR.load(Relaxed);
    PEAK.store(base, Relaxed);
    write_index_to(&input, &[], &path).expect("streamed bake");
    let peak = PEAK.load(Relaxed) - base;
    let _ = std::fs::remove_file(&path);
    println!("PEAK {:.1}", mib(peak));
}

/// The max over [`PEAK_RUNS`] child processes (each starts from a clean heap).
fn peak_mb() -> f64 {
    let exe = std::env::current_exe().expect("bench executable");
    (0..PEAK_RUNS)
        .map(|_| {
            let o = Command::new(&exe)
                .arg(PEAK_CHILD)
                .output()
                .expect("spawning the peak child");
            assert!(o.status.success(), "peak child failed: {o:?}");
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .find_map(|l| l.strip_prefix("PEAK ")?.trim().parse::<f64>().ok())
                .expect("PEAK line")
        })
        .fold(0.0, f64::max)
}

fn main() {
    if std::env::args().any(|a| a == PEAK_CHILD) {
        peak_child();
        return;
    }

    let input = synth(100_000, SEED, true);
    let s = measure(2, 5, || {
        time_ms(|| {
            black_box(write_index(black_box(&input)).unwrap());
        })
    });
    println!("{}", s.line("bake_100k_ms"));
    drop(input);

    let input = synth(1_000_000, SEED, true);
    let s = measure(2, 5, || {
        time_ms(|| {
            black_box(write_index(black_box(&input)).unwrap());
        })
    });
    println!("{}", s.line("bake_1m_ms"));

    // The streamed to-file path: same bytes as in memory; disk-bound, so one
    // run against a loose limit.
    let mem = write_index(&input).unwrap();
    let path = temp_index("file");
    let ms = time_ms(|| {
        write_index_to(&input, &[], &path).unwrap();
    });
    let on_disk = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(on_disk == mem, "write_index_to differs from write_index");
    println!("BENCH bake_1m_file_ms {ms:.1}");

    let tracks = input.tracks.len() as f64;
    println!("BENCH bytes_per_track_1m {:.1}", mem.len() as f64 / tracks);
    drop((input, mem, on_disk));
    let core = write_index(&synth(1_000_000, SEED, false)).unwrap().len();
    println!("BENCH bytes_per_track_1m_core {:.1}", core as f64 / 1e6);

    println!("BENCH bake_1m_peak_mb {:.1}", peak_mb());
}
