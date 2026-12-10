#![cfg_attr(not(test), no_std)]
//! The sanctioned, caching, per-entity read API over a baked `.soulidx`.
//!
//! This is the Kernel-tier (`no_std`) read surface for the catalog index.
//! Nothing outside this crate should construct a raw [`IndexReader`] or
//! otherwise read the index directly: build a [`Repository`] over a source
//! and read through its per-entity slices instead. That is the sealing
//! intent — readers are *constructed* here, not by consumers, so
//! block-cache correctness and invalidation stay in one place rather than
//! being re-derived at every call site.
//!
//! # Three pieces
//!
//! - **[`CachedSource`]** wraps any [`SeekSource`](soul_audio_core::SeekSource)
//!   in a fixed-capacity CLOCK (second-chance) block cache, `N` frames of
//!   [`BLOCK`] (4 KiB) bytes each. `N = 0` is a zero-cost passthrough — reads
//!   go straight to the inner source with no copy through the cache, since a
//!   zero-frame `BlockCache` has nothing to serve from. `N > 0` trades an
//!   inline `N x 4 KiB` frame array (heap- or static-allocate it for a large
//!   `N`, e.g. `N = 256` ~ 1 MiB — never hold it in a stack-local
//!   `Repository`) for fewer re-reads of hot blocks, such as the folder-path
//!   chain-walk. Invalidation ([`Invalidate::invalidate_all`]) is O(1): it
//!   bumps a generation counter rather than scanning or clearing frames;
//!   stale frames are reclaimed lazily as CLOCK evicts them on a later
//!   `put`.
//! - **[`Repository`]** wraps any [`Catalog`](soul_audio_catalog::Catalog) —
//!   a single cached [`IndexReader`] opened via [`Repository::open`], or a
//!   multi-source aggregate such as `MultiCatalog` — and hands out the
//!   per-entity read slices: [`Tracks`], [`Albums`], [`Artists`],
//!   [`Folders`]. [`Repository::catalog`] is the
//!   escape hatch for callers whose projections need the full `Catalog`
//!   trait (ordered iteration, `resolve_str`, an aggregate's own inherent
//!   methods) rather than a slice method; it still goes through the
//!   `Repository` — the point of the seal is that no reader is *constructed*
//!   outside this crate, not that every read is a slice call.
//! - **[`Invalidate`]** drops cached state after a reindex, re-bake, or
//!   data-source change ([`Repository::invalidate`]), or
//!   [`Repository::reset_source`] rebuilds the reader over a new source
//!   outright, discarding the old reader and its cache.
//!
//! # Example
//!
//! ```no_run
//! use soul_audio_core::SliceSource;
//! use soul_audio_repository::{CachedSource, IndexReader, Repository};
//!
//! // Bytes of an already-baked `.soulidx` (e.g. loaded from disk).
//! let bytes = std::fs::read("library.soulidx").unwrap();
//!
//! // `N = 0`: zero-cost passthrough. Bump it to cache hot reads (e.g. the
//! // folder-path chain-walk) at the cost of an `N x 4 KiB` inline buffer.
//! let repo: Repository<IndexReader<CachedSource<SliceSource<'_>, 0>>> =
//!     Repository::open(SliceSource::new(&bytes));
//!
//! let tracks = repo.tracks();
//! if tracks.count() > 0 {
//!     let first = tracks.by_id(0).unwrap();
//!     println!("track 0: {} ms", first.duration_ms);
//! }
//! ```
#[cfg(feature = "alloc")]
extern crate alloc;

mod albums;
mod artists;
mod cache;
mod folders;
mod invalidate;
mod repository;
mod tracks;

pub use albums::Albums;
pub use artists::Artists;
pub use cache::{BLOCK, CachedSource};
pub use folders::Folders;
pub use invalidate::Invalidate;
pub use repository::Repository;
pub use tracks::Tracks;

// Re-exported so callers (e.g. `soul-audio-firmware`) can name the reader type
// that backs `Repository::open` without taking a direct dependency on
// `soul-audio-index` themselves — this crate is the sanctioned owner of that
// dependency; everyone else reaches the index only through here.
pub use soul_audio_index::IndexReader;
