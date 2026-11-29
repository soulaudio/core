#![cfg_attr(not(test), no_std)]
//! The sanctioned, caching, per-entity read API over a baked `.soulidx`.
//!
//! Nothing outside this crate should read the index directly — construct a
//! [`Repository`] and go through its per-entity slices.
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
