//! Pure lyric parsing for soul-audio. Turns `.lrc` / plain / embedded lyric TEXT
//! into a timed-line [`Lyrics`] model. This crate does NO I/O: callers
//! (`soul-audio-library`) read the bytes and hand them here. LRC and SYLT
//! timestamp parsing is sealed to this crate (see architecture-tests).
#![forbid(unsafe_code)]

mod decode;
mod model;

pub use decode::decode_bytes;
pub use model::{LyricLine, LyricWord, Lyrics, LyricsKind, LyricsMeta};
