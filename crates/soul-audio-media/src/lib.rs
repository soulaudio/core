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
//! This is the scaffold: only the request model (`request.rs`) is wired up.
//! The modules below land task-by-task per
//! `docs/superpowers/plans/2026-12-01-soul-audio-media-phase1.md`:
//!
//! ```text
//! mod decode;    // Task 6  -- decode -> RGBA + downscale (image + jxl-oxide)
//! mod thumbhash; // Task 7  -- ThumbHash gen + blur placeholder
//! mod mem;       // Task 8  -- byte-budgeted RGBA memory cache
//! mod disk;      // Task 9  -- content-addressed disk thumb cache
//! mod generated; // Task 10 -- deterministic generated covers
//! mod remote;    // Task 11 -- the RemoteMediaSource trait
//! mod custom;    // Task 13 -- custom-art store
//! mod retrieve;  // Task 12 -- per-request byte retrieval
//! mod pool;      // Task 14 -- priority decode worker pool
//! // Task 15 adds the MediaStore facade (MediaConfig/MediaStore) to this file.
//! ```

mod request;

pub use request::*;
