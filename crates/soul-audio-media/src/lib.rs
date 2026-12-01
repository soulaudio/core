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
//! Phase 1 is complete: the request model (`request.rs`), the decode path
//! (`decode.rs`, Task 6), ThumbHash generation (`thumbhash.rs`, Task 7), the
//! byte-budgeted RGBA memory cache (`mem.rs`, Task 8), the content-addressed
//! disk thumb cache (`disk.rs`, Task 9), deterministic generated covers
//! (`generated.rs`, Task 10), the `RemoteMediaSource` seam (`remote.rs`, Task
//! 11), per-request retrieval (`retrieve.rs`, Task 12), the custom-art store
//! (`custom.rs`, Task 13) and the priority decode pool (`pool.rs`, Task 14) are
//! all wired together behind the public `MediaStore` facade (`store.rs`, Task
//! 15 -- [`MediaStore`]/[`MediaConfig`]), the crate's primary API.

mod custom;
mod decode;
mod disk;
mod generated;
mod mem;
mod pool;
mod remote;
mod request;
mod retrieve;
mod store;
mod thumbhash;

pub use custom::{COVER_EXTS, COVER_MAX_BYTES, CustomStore};
pub use decode::decode_local_image;
pub use generated::{album_seed, artist_seed};
pub use remote::{EncodedImage, RemoteMediaSource};
pub use request::*;
pub use store::{MediaConfig, MediaStore};
