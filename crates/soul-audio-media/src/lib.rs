//! `soul-audio-media` — the sanctioned std/server visual-media layer.
//!
//! Owns retrieval, decode, caching (memory + disk), deterministic generation
//! and the custom-art store behind a single `MediaStore` API. This crate is
//! the `soul-audio-media` row of `docs/ARCHITECTURE.md` §3 (StdAdapter tier):
//! it may depend on `soul-audio-library`/`-catalog`/`-tags` and other
//! std-adapter crates, but nothing no_std may depend on it.
//!
//! # Status
//!
//! This is the scaffold: the request model (`request.rs`), the decode path
//! (`decode.rs`, Task 6), ThumbHash generation (`thumbhash.rs`, Task 7), the
//! byte-budgeted RGBA memory cache (`mem.rs`, Task 8), the content-addressed
//! disk thumb cache (`disk.rs`, Task 9), deterministic generated covers
//! (`generated.rs`, Task 10), and the `RemoteMediaSource` seam (`remote.rs`,
//! Task 11) are wired up. The modules below land task-by-task per
//! `docs/superpowers/plans/2026-12-01-soul-audio-media-phase1.md`:
//!
//! ```text
//! mod custom;    // Task 13 -- custom-art store
//! mod retrieve;  // Task 12 -- per-request byte retrieval
//! mod pool;      // Task 14 -- priority decode worker pool
//! // Task 15 adds the MediaStore facade (MediaConfig/MediaStore) to this file.
//! ```

mod custom;
mod decode;
mod disk;
mod generated;
mod mem;
mod pool;
mod remote;
mod request;
mod retrieve;
mod thumbhash;

pub use custom::{COVER_EXTS, COVER_MAX_BYTES, CustomStore};
pub use generated::{album_seed, artist_seed};
pub use remote::{EncodedImage, RemoteMediaSource};
pub use request::*;
