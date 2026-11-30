//! Headless test doubles: a no-op sink and a constant-sample decoder, so the
//! whole player stack runs in unit tests without an audio device or real files.

use std::sync::{Arc, Mutex};

use soul_audio_core::{
    DecodeError, Decoder, SampleFormat, SeekableDecoder, Sink, SinkError, StreamInfo,
};

/// A [`Sink`] that discards output — no device, no backpressure. The deck reads
/// its `stream_info` once to configure rate/channels.
pub(crate) struct NullSink {
    pub rate: u32,
    pub channels: u16,
}

impl NullSink {
    pub(crate) fn new(rate: u32, channels: u16) -> Self {
        Self { rate, channels }
    }
}

impl Sink for NullSink {
    fn stream_info(&self) -> StreamInfo {
        StreamInfo {
            sample_rate: self.rate,
            channels: self.channels,
            format: SampleFormat::Int { bits: 24 },
        }
    }
    fn write(&mut self, _frames: &[i32]) -> Result<(), SinkError> {
        Ok(())
    }
    fn flush(&mut self) -> Result<(), SinkError> {
        Ok(())
    }
}

/// A [`Sink`] that records every rate the deck asks it to reopen at, and then
/// reports that rate as its own.
///
/// The deck performs a **native-rate switch** when a track's rate differs from
/// the device's, by calling [`Sink::reopen`] — whose default implementation
/// returns `Ok(())` and changes nothing, so a plain [`NullSink`] silently
/// accepts any rate while still claiming its original one. That makes it unable
/// to witness the one thing a DSD-delivery test cares about: which rate the
/// device was actually driven at. A DoP stream is only DSD if the carrier rate
/// reaches the hardware.
pub(crate) struct ReopenSink {
    rate: u32,
    channels: u16,
    reopens: Arc<Mutex<Vec<u32>>>,
}

impl ReopenSink {
    /// Returns the sink and a handle to its reopen log (the sink itself moves
    /// onto the pump thread).
    pub(crate) fn new(rate: u32, channels: u16) -> (Self, Arc<Mutex<Vec<u32>>>) {
        let reopens = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                rate,
                channels,
                reopens: Arc::clone(&reopens),
            },
            reopens,
        )
    }
}

impl Sink for ReopenSink {
    fn stream_info(&self) -> StreamInfo {
        StreamInfo {
            sample_rate: self.rate,
            channels: self.channels,
            format: SampleFormat::Int { bits: 24 },
        }
    }
    fn write(&mut self, _frames: &[i32]) -> Result<(), SinkError> {
        Ok(())
    }
    fn flush(&mut self) -> Result<(), SinkError> {
        Ok(())
    }
    fn reopen(&mut self, rate: u32) -> Result<(), SinkError> {
        self.reopens.lock().expect("reopen log").push(rate);
        self.rate = rate;
        Ok(())
    }
}

/// A decoder emitting `frames` per-channel frames of a constant sample, then EOF.
/// Seekable (clamps to the total) so it satisfies `SeekableDecoder`.
pub(crate) struct ConstDecoder {
    rate: u32,
    channels: u16,
    total: u64,
    pos: u64,
    value: i32,
}

impl ConstDecoder {
    pub(crate) fn new(rate: u32, channels: u16, frames: u64, value: i32) -> Self {
        Self {
            rate,
            channels,
            total: frames,
            pos: 0,
            value,
        }
    }
}

impl Decoder for ConstDecoder {
    fn stream_info(&self) -> StreamInfo {
        StreamInfo {
            sample_rate: self.rate,
            channels: self.channels,
            format: SampleFormat::Int { bits: 24 },
        }
    }
    fn decode_into(&mut self, out: &mut [i32]) -> Result<usize, DecodeError> {
        let ch = self.channels as u64;
        let remaining_frames = self.total.saturating_sub(self.pos);
        let want_frames = (out.len() as u64 / ch).min(remaining_frames);
        let n = (want_frames * ch) as usize;
        for s in &mut out[..n] {
            *s = self.value;
        }
        self.pos += want_frames;
        Ok(n)
    }
}

impl SeekableDecoder for ConstDecoder {
    fn seek_to(&mut self, sample: u64) -> Result<u64, DecodeError> {
        self.pos = sample.min(self.total);
        Ok(self.pos)
    }
    fn total_frames(&self) -> Option<u64> {
        Some(self.total)
    }
}
