#![no_std]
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

pub use cache::{BLOCK, CachedSource};
pub use invalidate::Invalidate;
