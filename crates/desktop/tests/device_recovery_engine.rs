//! **Device-recovery engine e2e**: a real [`Deck`] driving an exclusive sink
//! ([`ExclusiveEngine`] over the scriptable [`FakeHal`]) through a device loss
//! and back, with no device and no clock.
//!
//! This is the integration vehicle for the deck's self-heal mechanism (core task
//! A9). A desktop test can reach BOTH the core `Deck` and the desktop
//! `ExclusiveEngine<FakeHal>`, so it exercises the real write path: the fake HAL
//! fires a mid-play rate change (that the engine cannot re-assert) or an unplug,
//! the deck's pump reports a recoverable loss as idle silence rather than a hard
//! error, and the caller drives [`Deck::recover_output`] (here the test drives
//! the cadence directly, no timer) until the device is back and playback
//! resumes. Everything is pulled by the test, so it is deterministic and bounded:
//! no loop here is unbounded, so a regression fails fast instead of hanging.

use std::time::Duration;

use soul_audio_core::{
    BACKOFF_START, Deck, DecodeError, Decoder, Progress, Quality, SampleFormat, SeekableDecoder,
    SinkError, StreamInfo, next_backoff,
};
use soul_audio_desktop::exclusive_engine::ExclusiveEngine;
use soul_audio_desktop::exclusive_policy::PhysFormat;
use soul_audio_desktop::fake_hal::{DeviceProfile, FakeHal, Faults, HogSupport};

/// A decoder emitting a constant non-zero 24-bit sample forever (a few hours of
/// frames), so a bounded test never runs the track out. 24-bit so the deck's
/// normalization is the identity (`norm = 2^(24-24) = 1`).
struct ToneDecoder {
    rate: u32,
    pos: u64,
}

const TONE_FRAMES: u64 = 10_000_000_000;
const TONE_VALUE: i32 = 1 << 20;

impl Decoder for ToneDecoder {
    fn stream_info(&self) -> StreamInfo {
        StreamInfo {
            sample_rate: self.rate,
            channels: 2,
            format: SampleFormat::Int { bits: 24 },
        }
    }
    fn decode_into(&mut self, out: &mut [i32]) -> Result<usize, DecodeError> {
        let want = ((out.len() / 2) as u64).min(TONE_FRAMES - self.pos) as usize;
        for s in &mut out[..want * 2] {
            *s = TONE_VALUE;
        }
        self.pos += want as u64;
        Ok(want * 2)
    }
}
impl SeekableDecoder for ToneDecoder {
    fn seek_to(&mut self, sample: u64) -> Result<u64, DecodeError> {
        self.pos = sample.min(TONE_FRAMES);
        Ok(self.pos)
    }
    fn total_frames(&self) -> Option<u64> {
        Some(TONE_FRAMES)
    }
}

fn tone(rate: u32) -> ToneDecoder {
    ToneDecoder { rate, pos: 0 }
}

/// A world with one exclusive-capable stereo DAC (integer, 44.1 kHz through
/// 192 kHz) as the system default, plus a spare so hogging the default has
/// somewhere to move the system default to (macOS behaviour). Returns the HAL and
/// the DAC's name.
fn single_device(nominal: u32) -> (FakeHal, String) {
    let name = "Test DAC".to_string();
    let dac = DeviceProfile {
        name: name.clone(),
        transport: "usb".into(),
        formats: vec![PhysFormat {
            rate_min: 44_100,
            rate_max: 192_000,
            float: false,
            bits: 24,
            channels: 2,
        }],
        nominal_rate: nominal,
        hog: HogSupport::Supported,
        fixed_rate: false,
    };
    let spare = DeviceProfile {
        name: "Spare Output".into(),
        transport: "built-in".into(),
        formats: vec![PhysFormat {
            rate_min: 48_000,
            rate_max: 48_000,
            float: true,
            bits: 32,
            channels: 2,
        }],
        nominal_rate: 48_000,
        hog: HogSupport::Supported,
        fixed_rate: false,
    };
    (FakeHal::new(vec![dac, spare]), name)
}

/// Build a deck playing `track` into a fresh exclusive engine opened at `rate`.
fn deck_on_exclusive(
    hal: &FakeHal,
    name: &str,
    rate: u32,
    track: ToneDecoder,
) -> Deck<ExclusiveEngine<FakeHal>, ToneDecoder, 1> {
    let engine = ExclusiveEngine::open_with(hal.clone(), Some(name), rate, 2)
        .expect("open the fake exclusive device");
    let mut deck: Deck<_, _, 1> = Deck::new(engine, Quality::Fast);
    deck.load(track).expect("load the track");
    deck.play();
    deck
}

/// Pump `n` blocks, draining the device's ring each time. There is no real-time
/// thread in the fake (the test IS the device clock), so the deck's blocking
/// write would eventually fill the ~200 ms ring and block without this drain.
/// Returns the last pump's progress and asserts no pump hard-errored.
fn pump_and_drain(
    deck: &mut Deck<ExclusiveEngine<FakeHal>, ToneDecoder, 1>,
    hal: &FakeHal,
    n: usize,
) -> Progress {
    let mut last = Progress::Idle;
    for _ in 0..n {
        last = deck.pump().expect("pump must not hard-error");
        let _ = hal.render(1024);
    }
    last
}

/// A mid-play device rate change the exclusive engine cannot re-assert surfaces
/// as a recoverable loss (idle, not an error); once the device is healthy again
/// a `recover_output` reopens it and playback resumes.
///
/// The exclusive engine's job on an external rate change is to re-assert ITS own
/// native rate (it holds the device); a bare change it CAN re-assert never
/// reaches the deck. This models the case where it genuinely cannot: an AirPods
/// SCO drop to 16 kHz when the mic opens, where the device refuses to go back to
/// our rate until the mic closes. That refusal is what makes the write report the
/// device lost, which is the deck's recovery trigger.
#[test]
fn a_rate_change_that_breaks_the_stream_is_recovered_by_reopening() {
    let (hal, name) = single_device(96_000);
    // 44.1 kHz track into a 96 kHz device: resampling, so recovery must rebuild
    // the resampler too, not just reopen.
    let mut deck = deck_on_exclusive(&hal, &name, 96_000, tone(44_100));
    assert_eq!(pump_and_drain(&mut deck, &hal, 5), Progress::Played);
    assert_eq!(
        hal.streaming(),
        Some((96_000, 2)),
        "streaming at the native rate before the change"
    );
    assert!(!deck.is_recovering());

    // The device rate changes under us AND will not go back to our rate while the
    // condition holds, so the engine's re-assert fails and the sink reports the
    // device lost.
    hal.set_faults(Faults {
        refuse_rates: vec![96_000],
        ..Faults::default()
    });
    hal.external_rate_change(&name, 48_000);

    let p = deck
        .pump()
        .expect("a recoverable device loss is not a hard error");
    assert_eq!(p, Progress::Idle, "pump yields idle silence, not an error");
    assert!(
        deck.is_recovering(),
        "the deck flipped to recovering on the lost write"
    );

    // Retrying while the device is still stuck keeps failing; the deck stays
    // recovering, so the caller keeps backing off.
    assert_eq!(
        deck.recover_output(),
        Err(SinkError::Unsupported),
        "cannot reopen while the device refuses our rate"
    );
    assert!(
        deck.is_recovering(),
        "still recovering after a failed retry"
    );

    // The condition clears (the device is healthy again); the next retry reopens
    // it and clears the recovering flag.
    hal.set_faults(Faults::default());
    deck.recover_output()
        .expect("device is back: reopen succeeds");
    assert!(!deck.is_recovering(), "recovered");

    // Playback resumes and the device streams again at the engine's native rate
    // (an exclusive sink re-asserts ITS rate rather than adopting the OS's).
    assert_eq!(
        pump_and_drain(&mut deck, &hal, 5),
        Progress::Played,
        "playback resumes after recovery"
    );
    assert_eq!(
        hal.streaming(),
        Some((96_000, 2)),
        "streaming again at the native rate"
    );
    assert_eq!(hal.nominal(&name), 96_000, "hardware reopened at our rate");
}

/// An unplugged DAC is a recoverable loss too: the deck cannot recover while it
/// is gone (the retry keeps failing), and recovers the moment it returns.
#[test]
fn an_unplugged_device_recovers_only_once_it_returns() {
    let (hal, name) = single_device(96_000);
    // Rate-matched 96 kHz track: the bit-perfect pass-through write path.
    let mut deck = deck_on_exclusive(&hal, &name, 96_000, tone(96_000));
    assert_eq!(pump_and_drain(&mut deck, &hal, 5), Progress::Played);
    assert!(hal.streaming().is_some(), "streaming before the unplug");
    assert!(!deck.is_recovering());

    // The DAC is yanked mid-play.
    hal.unplug(&name);
    let p = deck
        .pump()
        .expect("an unplug is a recoverable loss, not a hard error");
    assert_eq!(p, Progress::Idle);
    assert!(deck.is_recovering(), "recovering after the lost write");

    // It cannot recover while it is gone: the retry fails and it stays recovering.
    assert_eq!(
        deck.recover_output(),
        Err(SinkError::Closed),
        "a gone device cannot be reopened"
    );
    assert!(deck.is_recovering());

    // The DAC comes back; the next retry reopens it and playback resumes.
    hal.replug(&name);
    deck.recover_output().expect("the device is back");
    assert!(!deck.is_recovering(), "recovered on the device's return");
    assert_eq!(
        pump_and_drain(&mut deck, &hal, 5),
        Progress::Played,
        "audio flows again"
    );
    assert_eq!(
        hal.streaming(),
        Some((96_000, 2)),
        "streaming again at the native rate"
    );
}

/// The recovery backoff the caller drives (the deck owns no clock): 250 ms,
/// doubling, capped at 4 s. Exercises the core policy through its public
/// re-export from `soul-audio-core`.
#[test]
fn backoff_doubles_from_250ms_and_caps_at_4s() {
    let mut d = BACKOFF_START;
    assert_eq!(d, Duration::from_millis(250));
    d = next_backoff(d);
    assert_eq!(d, Duration::from_millis(500));
    for _ in 0..10 {
        d = next_backoff(d);
    }
    assert_eq!(d, Duration::from_secs(4));
}
