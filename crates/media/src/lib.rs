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
//! (`decode.rs`), ThumbHash generation (`thumbhash.rs`), the byte-budgeted RGBA
//! memory cache (`mem.rs`), the content-addressed disk thumb cache (`disk.rs`),
//! deterministic generated covers (`generated.rs`), the `RemoteMediaSource` seam
//! (`remote.rs`), per-request retrieval (`retrieve.rs`), the custom-art store
//! (`custom.rs`) and the priority decode pool (`pool.rs`) are all wired together
//! behind the public `MediaStore` facade (`store.rs` -- [`MediaStore`]/
//! [`MediaConfig`]), the crate's primary API.
//!
//! Phase 2 layers on top of that facade: every resolved [`MediaFrame`] carries
//! an [`ArtSource`] provenance signal (`source`/[`MediaFrame::is_real_art`]) so
//! a caller can tell real art (embedded/external/remote/custom) from the
//! deterministic generated fallback, even on a warm mem hit. Custom-art
//! identity moved from an index file to [`AlbumKey`] (a durable `.soulidx` uid
//! pair, or an app-supplied path key for an ephemeral source); [`CustomStore`]
//! loads by directly SCANNING its root for the app's own `albumuid-`/`albumid-`/
//! `artist-` filename scheme (no index.tsv, so an app-written cover is
//! recognized in place with zero migration), and exposes `rekey_*`/`copy_*` for
//! an identity move or duplicate that never overwrites an occupied destination.
//! [`decode_local_image`] adds an uncached, on-demand decode of an arbitrary
//! local file for a crop/preview flow that should not pollute the mem/disk
//! caches.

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
pub use generated::{album_seed, artist_seed, playlist_seed};
pub use remote::{EncodedImage, RemoteMediaSource};
pub use request::*;
pub use store::{MediaConfig, MediaStore};
