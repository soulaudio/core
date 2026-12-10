//! `.soulidx` repository **DAP I/O** benchmark — measured, not modeled.
//!
//! `soul-audio-index`'s own `reader` bench (Part 2, "DAP I/O model") proves
//! the *format* is cheap by wrapping a `SliceSource` in `Metered`, a hand-rolled
//! `Read+Seek` decorator that models an LRU page cache in a `RefCell`. That is
//! useful for the format's own gate, but it does not exercise the real
//! read-through cache DAP firmware actually ships: `soul-audio-repository`'s
//! `CachedSource<S, const N>`, a fixed-capacity CLOCK block cache behind
//! `Repository::open`.
//!
//! This bench reuses the same idea — wrap the underlying bytes in a counting
//! source — but swaps the *modeled* cache for the real one: it runs the same
//! DAP-shaped workload (mount, render an album screen, scroll, jump-to,
//! open-a-track) through `Repository`'s sanctioned slices (`tracks()` /
//! `albums()` / `folders()`) at a handful of real `CachedSource` cache sizes
//! `N`, over a realistic synthetic `.soulidx`.
//!
//! `CachedSource` only ever calls down to its inner source on a cache
//! **miss**. The counter underneath it therefore tracks two different things,
//! and they answer two different questions:
//!
//! - **`fetches`** — a plain count of physical `read()` calls that reached
//!   the inner source, i.e. actual "SD card" transactions. This is "SD
//!   reads" in the sense that matters: at `N = 0` (no caching) every logical
//!   read — including re-reading the *same* folder's path chain once per
//!   track in that folder — is a separate physical fetch; as `N` grows,
//!   repeat visits to an already-cached block become hits, and this count
//!   drops. **This is the metric the cache is supposed to improve, and the
//!   one the regression gate below is keyed on.**
//! - **`blocks`** — the distinct set of 512-byte spans ever touched (the
//!   dedup-by-`BTreeSet` approach `soul-audio-index`'s `reader` bench uses
//!   for its modeled cache). This is a *footprint* metric, not a reads
//!   metric: since every block's first touch is necessarily a miss no matter
//!   how big the cache is, this set's size is, by construction, the SAME for
//!   every `N >= 1` — growing `N` only reduces *repeat* fetches (`fetches`
//!   above), never the footprint of blocks that were ever needed at all. It
//!   is reported for context (and as a sanity invariant: it must not vary
//!   across `N >= 1`), not as the cache-benefit proof.
//!
//! Dependency-free (no criterion), matching `soul-audio-index`'s `reader`
//! bench and `soul-audio-core`'s `throughput` bench.
//!
//! Run: `cargo bench -p soul-audio-repository --bench dap_io`

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use embedded_io::{ErrorType, Read, Seek, SeekFrom};
use soul_audio_catalog::{BrowseAxis, Catalog, TrackId};
use soul_audio_core::SliceSource;
use soul_audio_index::build::synth::synth;
use soul_audio_index::build::write_index;
use soul_audio_repository::{CachedSource, IndexReader, Repository};

/// SD read granularity used for *measuring* reads — distinct 512-byte spans
/// touched. This is the real card's transfer unit, unrelated to
/// `CachedSource`'s own 4 KiB cache-frame size.
const SD_BLOCK: u64 = 512;

/// A typical e-ink list screen.
const ROWS: u32 = 20;
/// Fast-scroll depth: enough screens to show the warm-cache steady state.
const SCROLL_SCREENS: u32 = 50;

// ---------------------------------------------------------------------------
// A counting source: delegates to `S`, tallying both physical fetches and
// the distinct `SD_BLOCK`-byte spans touched into shared, caller-held cells.
// ---------------------------------------------------------------------------

/// A shared tally pair, cloned out of a [`Counter`] before it's moved into a
/// `CachedSource`/`Repository` so the bench can read it back out.
#[derive(Clone)]
struct Tally {
    /// Physical `read()` calls that reached the inner source (actual "SD"
    /// transactions) — the cache-benefit metric.
    fetches: Rc<Cell<u64>>,
    /// Distinct `SD_BLOCK`-sized spans ever touched — a footprint metric,
    /// not a reads metric (see the module doc).
    blocks: Rc<RefCell<BTreeSet<u64>>>,
}

impl Tally {
    fn new() -> Self {
        Self {
            fetches: Rc::new(Cell::new(0)),
            blocks: Rc::new(RefCell::new(BTreeSet::new())),
        }
    }

    fn fetches(&self) -> u64 {
        self.fetches.get()
    }

    fn footprint(&self) -> u64 {
        self.blocks.borrow().len() as u64
    }
}

/// Wraps any `Read + Seek` source `S` (here, a `SliceSource`) and records
/// every physical read against it into a shared [`Tally`].
struct Counter<S> {
    inner: S,
    pos: u64,
    tally: Tally,
}

impl<S> Counter<S> {
    /// Wraps `inner` with a fresh, empty tally. Returns the counter plus a
    /// clone of the tally, so the caller can read the counts back out after
    /// the counter itself has been moved into a `CachedSource`.
    fn new(inner: S) -> (Self, Tally) {
        let tally = Tally::new();
        let handle = tally.clone();
        (
            Self {
                inner,
                pos: 0,
                tally,
            },
            handle,
        )
    }
}

impl<S: ErrorType> ErrorType for Counter<S> {
    type Error = S::Error;
}

impl<S: Read> Read for Counter<S> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.tally.fetches.set(self.tally.fetches.get() + 1);
            let first = self.pos / SD_BLOCK;
            let last = (self.pos + n as u64 - 1) / SD_BLOCK;
            let mut blocks = self.tally.blocks.borrow_mut();
            for b in first..=last {
                blocks.insert(b);
            }
        }
        self.pos += n as u64;
        Ok(n)
    }
}

impl<S: Seek> Seek for Counter<S> {
    fn seek(&mut self, from: SeekFrom) -> Result<u64, Self::Error> {
        let p = self.inner.seek(from)?;
        self.pos = p;
        Ok(p)
    }
}

// ---------------------------------------------------------------------------
// DAP-shaped actions, walked through the real `Repository` facade.
// ---------------------------------------------------------------------------

/// Reads one on-screen row's data: the track record, its folder path, and
/// its file name. (Title/artist text resolution is not on the
/// `Tracks`/`Albums` facade — `resolve_str` is a raw `Catalog` primitive the
/// sanctioned per-entity slices don't re-expose — so this mirrors exactly the
/// fields `Tracks`/`Folders` do expose.)
fn read_row<C: Catalog>(repo: &Repository<C>, axis: BrowseAxis, i: u32) {
    let tracks = repo.tracks();
    let tid = tracks.order(axis, i).expect("row in range");
    let rec = tracks.by_id(tid).expect("track exists");
    let mut path = [0u8; 256];
    let mut name = [0u8; 128];
    let _ = repo.folders().path(rec.folder, &mut path);
    let _ = tracks.file_name(tid, &mut name);
}

/// Renders a screen of `rows` rows starting at `start`, in `axis` order.
fn render_screen<C: Catalog>(
    repo: &Repository<C>,
    axis: BrowseAxis,
    start: u32,
    rows: u32,
    len: u32,
) {
    for i in start..(start + rows).min(len) {
        read_row(repo, axis, i);
    }
}

/// Everything needed to open a track for playback: its folder path + file name.
fn open_track<C: Catalog>(repo: &Repository<C>, tid: TrackId) {
    let tracks = repo.tracks();
    let rec = tracks.by_id(tid).expect("track exists");
    let mut path = [0u8; 256];
    let mut name = [0u8; 128];
    let _ = repo.folders().path(rec.folder, &mut path);
    let _ = tracks.file_name(tid, &mut name);
}

/// A binary-search-shaped walk of the Title order toward `target_rank`,
/// touching the order table and the track record at each probe — the I/O
/// shape of a DAP jump-to search. (The facade has no `resolve_str`, so this
/// probes by rank instead of comparing resolved title text; the access
/// pattern over `order`/`track` — the part that touches blocks — is the
/// same.)
fn jump_to<C: Catalog>(repo: &Repository<C>, len: u32, target_rank: u32) -> TrackId {
    let tracks = repo.tracks();
    let (mut lo, mut hi) = (0u32, len);
    let mut last = tracks.order(BrowseAxis::Title, 0).expect("nonempty");
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let tid = tracks.order(BrowseAxis::Title, mid).expect("row in range");
        let _ = tracks.by_id(tid).expect("track exists");
        last = tid;
        if mid < target_rank {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    last
}

// ---------------------------------------------------------------------------
// One simulated DAP session over a `Repository`, tallying physical fetches
// per key action (and the running total) from a shared `Tally`.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Session {
    mount: u64,
    first_screen: u64,
    scroll_per_screen: f64,
    jump_to: u64,
    open_track: u64,
    /// Physical fetches over the WHOLE session (not a sum of the per-action
    /// deltas above, since later actions reuse blocks earlier ones already
    /// warmed) — the cache-benefit number.
    fetches_total: u64,
    /// Distinct `SD_BLOCK` spans ever touched, over the whole session — a
    /// footprint, not a reads count (see the module doc); reported for
    /// context, flat across every `N >= 1` by construction.
    footprint: u64,
}

fn run_session<C: Catalog>(repo: &Repository<C>, tally: &Tally) -> Session {
    // Mount = open + read the header/counts the UI needs to show anything.
    let before = tally.fetches();
    let _ = repo.tracks().count();
    let _ = repo.albums().count();
    let album_len = repo.tracks().order_len(BrowseAxis::Album);
    let mount = tally.fetches() - before;

    // Render the first album screen, cold.
    let before = tally.fetches();
    render_screen(repo, BrowseAxis::Album, 0, ROWS, album_len);
    let first_screen = tally.fetches() - before;

    // Scroll SCROLL_SCREENS screens — the real fast-scroll feel, cache warm.
    let before = tally.fetches();
    for s in 0..SCROLL_SCREENS {
        render_screen(repo, BrowseAxis::Album, s * ROWS, ROWS, album_len);
    }
    let scroll_delta = tally.fetches() - before;

    // A jump-to-track search over the Title order.
    let title_len = repo.tracks().order_len(BrowseAxis::Title);
    let before = tally.fetches();
    let _ = jump_to(repo, title_len, title_len / 3);
    let jump_delta = tally.fetches() - before;

    // Open a track for playback (its folder path + file name).
    let before = tally.fetches();
    let tid = repo.tracks().order(BrowseAxis::Album, 0).expect("nonempty");
    open_track(repo, tid);
    let open_delta = tally.fetches() - before;

    Session {
        mount,
        first_screen,
        scroll_per_screen: scroll_delta as f64 / f64::from(SCROLL_SCREENS),
        jump_to: jump_delta,
        open_track: open_delta,
        fetches_total: tally.fetches(),
        footprint: tally.footprint(),
    }
}

/// Runs the session through a real `CachedSource<_, N>`-backed `Repository`,
/// cold (a freshly constructed cache every call).
fn run_cached<const N: usize>(bytes: &[u8]) -> Session {
    let (counter, tally) = Counter::new(SliceSource::new(bytes));
    let repo: Repository<IndexReader<CachedSource<Counter<SliceSource<'_>>, N>>> =
        Repository::open(counter);
    run_session(&repo, &tally)
}

/// Runs the session with NO cache at all — a direct reader over the same
/// `Counter`-wrapped source. The no-cache baseline `CachedSource<_, 0>` must
/// fetch (and touch) exactly what this does.
fn run_baseline(bytes: &[u8]) -> Session {
    let (counter, tally) = Counter::new(SliceSource::new(bytes));
    let repo = Repository::from_catalog(IndexReader::new(counter));
    run_session(&repo, &tally)
}

// ---------------------------------------------------------------------------

/// Cache sizes to compare, in frames (`soul_audio_repository::BLOCK` = 4 KiB
/// each): 0 = passthrough, up to 256 frames = 1 MiB.
fn run_scale(scale: u32) {
    let bytes = write_index(&synth(scale, 1, true)).expect("bake synthetic index");
    println!(
        "\nscale = {scale:>7} tracks   index = {:.2} MiB\n",
        bytes.len() as f64 / (1 << 20) as f64
    );

    let baseline = run_baseline(&bytes);
    let n0 = run_cached::<0>(&bytes);
    assert_eq!(
        (n0.fetches_total, n0.footprint),
        (baseline.fetches_total, baseline.footprint),
        "N=0 CachedSource must fetch (and touch) exactly what a direct, uncached reader does"
    );

    let rows: [(usize, Session); 4] = [
        (0, n0),
        (16, run_cached::<16>(&bytes)),
        (64, run_cached::<64>(&bytes)),
        (256, run_cached::<256>(&bytes)),
    ];

    println!(
        "  {:>5}  {:>8}  {:>8}  {:>11}  {:>7}  {:>8}  {:>9}  {:>9}  {:>9}",
        "N",
        "mount",
        "1st scrn",
        "scroll/scrn",
        "jump-to",
        "open-trk",
        "fetches",
        "% of N=0",
        "footprint"
    );
    let base_fetches = rows[0].1.fetches_total.max(1) as f64;
    for (n, s) in &rows {
        println!(
            "  {n:>5}  {:>8}  {:>8}  {:>11.2}  {:>7}  {:>8}  {:>9}  {:>8.1}%  {:>9}",
            s.mount,
            s.first_screen,
            s.scroll_per_screen,
            s.jump_to,
            s.open_track,
            s.fetches_total,
            100.0 * s.fetches_total as f64 / base_fetches,
            s.footprint,
        );
    }

    // The regression gate: growing the cache must never issue MORE physical
    // fetches over the same session (fewer evictions as N grows -> fewer
    // repeat fetches of a block that was already seen once).
    for i in 1..rows.len() {
        let (prev_n, prev) = rows[i - 1];
        let (n, cur) = rows[i];
        assert!(
            cur.fetches_total <= prev.fetches_total,
            "scale {scale}: cache size {n} issued MORE fetches ({}) than size {prev_n} ({}) \
             — a bigger cache made SD reads worse",
            cur.fetches_total,
            prev.fetches_total
        );
    }

    // Sanity invariant (not the cache-benefit proof, see module doc): the
    // FOOTPRINT of distinct blocks ever touched does not depend on N once
    // N >= 1 — only the number of repeat fetches of an already-seen block
    // does. If this ever differs across N >= 1, the same logical read
    // sequence stopped being independent of cache capacity, which would be
    // a real bug.
    for pair in rows[1..].windows(2) {
        let (a_n, a) = pair[0];
        let (b_n, b) = pair[1];
        assert_eq!(
            a.footprint, b.footprint,
            "scale {scale}: footprint differs between N={a_n} and N={b_n} — the logical read \
             sequence should not depend on cache capacity"
        );
    }
}

fn main() {
    // `CachedSource<_, 256>` holds its 256 frames (`BLOCK` = 4 KiB each) inline
    // — a ~1 MiB value that, between construction and the moves into
    // `Repository`/`IndexReader`, can exceed the default ~1 MiB main-thread
    // stack on Windows. Run the actual work on a thread with a generous stack
    // instead of relying on the platform default.
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            println!(
                "\n.soulidx repository — measured DAP block-cache hit rates (real CachedSource, N frames x 4 KiB)\n"
            );
            // 2,000 ~= the downloaded library's track count; 100,000 is a stress scale.
            for &scale in &[2_000u32, 100_000u32] {
                run_scale(scale);
            }
        })
        .expect("spawn bench thread")
        .join()
        .expect("bench thread panicked");
}
