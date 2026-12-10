//! **A real DSD file, through the real exclusive output path, to a DoP device** —
//! headless and bit-exact.
//!
//! This is the testable half of issue #58's "wire DoP into a host's exclusive
//! output path". What was already covered, and what was not:
//!
//! * `exclusive_engine_contract.rs` writes **synthetic** DoP words into the sink
//!   at a hardcoded rate and proves the Float32 round-trip and the smoothed gain
//!   leave them untouched at unity volume. That is the sink's half.
//! * Nothing drove an actual `.dsf` through `open_track_dsd(…, Dop)` into that
//!   sink, with the device opened at the rate and format the *stream* demands.
//!   That is the chain a host has to assemble, and the part issue #58 says is
//!   unverified.
//!
//! The claim under test is the one the issue's own notes make — that DoP needs
//! **no new engine code**, because a DoP decoder reports the *carrier* as its
//! stream rate, so the existing native-rate switch asks the device for 176.4 kHz
//! and the format picker lands on a ≥24-bit integer word by itself. These tests
//! assert exactly that, by agreement between three independent things: what
//! `dop::plan` decides from the device's advertised formats, what the decoder
//! reports, and what the device is actually set to.
//!
//! Why bit-exactness is the only acceptable bar here: a DoP word carries the
//! `0x05`/`0xFA` marker in its **top byte**, so any scaling at all — a volume at
//! 0.99, a resample, a 16-bit truncation — does not make the music quieter, it
//! turns the stream into full-level noise the DAC can no longer recognise as
//! DSD. #152 was precisely that: the framer emitted unsigned 24-bit patterns,
//! the deck's clamp replaced every `0xFA` word with `0x7F_FFFF`, and half of
//! every DoP stream was destroyed before it reached a device.
//!
//! What this still does **not** prove, and why #58 stays open: that a real
//! DoP-capable DAC locks to DSD when handed this stream. `FakeHal` models what
//! the driver does with rates, formats and hog mode — it cannot model a DAC's
//! marker detector. The value here is that everything up to the device's
//! doorstep is now known-good, so a listening test starts from a known state.
//!
//! No `#![cfg(feature = "test-util")]` gate here, deliberately, matching
//! `exclusive_engine_contract.rs`: the fake HAL is switched on for this crate's
//! own dev builds by a self dev-dependency, so a plain `cargo test` — what the
//! gate runs — compiles and runs this file. A `cfg` gate would instead make the
//! whole suite *silently disappear* if that arrangement ever changed, where
//! without one it fails to compile and says so.

use soul_audio_core::dop;
use soul_audio_core::model::{DsdMode, DsdRate, SampleFormat};
use soul_audio_core::{Decoder, Sink};
use soul_audio_desktop::exclusive_engine::ExclusiveEngine;
use soul_audio_desktop::exclusive_policy::{PhysFormat, dop_capabilities};
use soul_audio_desktop::fake_hal::{DeviceProfile, FakeHal, HogSupport};
use soul_audio_desktop::open_track_dsd;
use std::path::PathBuf;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(name)
}

/// A DAC that takes 24-bit integer up to `max_rate` — the shape a DoP-capable
/// USB DAC advertises. `rate_min`/`rate_max` span the family so the policy can
/// pick 176.4 kHz for DSD64 and 352.8 kHz for DSD128.
fn dop_dac(name: &str, max_rate: u32) -> DeviceProfile {
    DeviceProfile {
        name: name.into(),
        transport: "usb".into(),
        formats: vec![
            PhysFormat {
                rate_min: 44_100,
                rate_max: max_rate,
                float: false,
                bits: 24,
                channels: 2,
            },
            // A 16-bit format too, so the picker has something *wrong* available
            // and has to prefer the 24-bit one. DoP in 16 bits is noise.
            PhysFormat {
                rate_min: 44_100,
                rate_max: max_rate,
                float: false,
                bits: 16,
                channels: 2,
            },
        ],
        nominal_rate: 44_100,
        hog: HogSupport::Supported,
        fixed_rate: false,
    }
}

/// The system needs somewhere for the default device to move when ours is
/// hogged, exactly as on a real host.
fn world(main: DeviceProfile) -> (FakeHal, String) {
    let name = main.name.clone();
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
    (FakeHal::new(vec![main, spare]), name)
}

/// Pull everything rendered and convert Float32 back to canonical-24 integers.
fn rendered_canonical(hal: &FakeHal, frames: usize) -> Vec<i32> {
    hal.render(frames)
        .into_iter()
        .map(|f| (f * (1 << 23) as f32) as i32)
        .collect()
}

/// Decode a DSD file as DoP, returning `(carrier_rate, channels, words)`.
///
/// On a 64 MiB-stack thread: `OwnedDecoder` is a large by-value struct (it owns
/// its arena) and overflows the default test stack in a debug build — the same
/// reason `vorbis_conformance.rs` spawns one.
fn decode_dop(file: &str, max_frames: usize) -> (u32, u16, Vec<i32>) {
    let file = file.to_owned();
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            let mut dec = open_track_dsd(&testdata(&file), DsdMode::Dop)
                .unwrap_or_else(|e| panic!("open {file} as DoP: {e}"));
            let info = dec.stream_info();
            let ch = info.channels.max(1);
            let mut words = Vec::new();
            let mut buf = vec![0i32; 4096 * usize::from(ch)];
            while words.len() < max_frames * usize::from(ch) {
                let n = dec.decode_into(&mut buf).expect("decode DoP");
                if n == 0 {
                    break;
                }
                words.extend_from_slice(&buf[..n]);
            }
            (info.sample_rate, ch, words)
        })
        .expect("spawn decode thread")
        .join()
        .expect("decode thread panicked")
}

/// Every word's top byte must be one of the two DoP markers, alternating per
/// frame. Checked on both sides of the sink, because "bit-exact" against a
/// reference that was *itself* wrong would prove nothing — #152 is why that
/// matters.
fn assert_dop_framing(words: &[i32], channels: usize, what: &str) {
    assert!(!words.is_empty(), "{what}: no DoP words at all");
    let mut seen = [0usize; 2];
    for (f, frame) in words.chunks_exact(channels).enumerate() {
        for (c, &s) in frame.iter().enumerate() {
            let marker = ((s as u32) >> 16) & 0xFF;
            match marker {
                0x05 => seen[0] += 1,
                0xFA => seen[1] += 1,
                other => {
                    panic!("{what}: frame {f} channel {c} has marker {other:#04x}, not 0x05/0xFA")
                }
            }
        }
    }
    // Both markers must actually occur: a stream stuck on one of them is not DoP
    // and would also satisfy a per-word check on its own.
    assert!(
        seen[0] > 0 && seen[1] > 0,
        "{what}: markers did not alternate (0x05×{}, 0xFA×{})",
        seen[0],
        seen[1]
    );
}

/// DSD64 and DSD128 from real files: the plan, the decoder and the device all
/// agree on the carrier rate, and every word survives the trip to the driver.
#[test]
fn a_real_dsd_file_reaches_a_dop_device_bit_exact() {
    for (file, dsd_rate, want_carrier) in [
        ("tone.dsf", DsdRate::Dsd64, 176_400),
        ("tone-dsd128.dsf", DsdRate::Dsd128, 352_800),
    ] {
        let (carrier, ch, words) = decode_dop(file, 2048);
        assert_eq!(
            carrier, want_carrier,
            "{file}: a DoP decoder must report the CARRIER as its stream rate — \
             that is what makes the existing native-rate switch ask the device \
             for the right thing with no DoP-specific code"
        );
        assert_dop_framing(&words, usize::from(ch), &format!("{file} (decoder)"));

        // The decision, from what the device advertises — not from a guess.
        let dac = dop_dac("Reference DoP DAC", 384_000);
        let caps = dop_capabilities(&dac.formats, u32::from(ch), true, true);
        let plan = dop::plan(dsd_rate, &caps, DsdMode::Dop);
        assert_eq!(
            plan.mode,
            DsdMode::Dop,
            "{file}: plan refused DoP: {plan:?}"
        );
        assert_eq!(
            plan.device_rate, carrier,
            "{file}: the plan's device rate and the decoder's stream rate must \
             be the same number, or a host has to special-case DoP"
        );
        assert_eq!(
            plan.format,
            SampleFormat::Int { bits: 24 },
            "{file}: DoP must be delivered as 24-bit integer"
        );
        assert!(!plan.fell_back, "{file}: plan fell back unexpectedly");
        assert!(
            plan.bit_exact_dsd,
            "{file}: plan does not claim bit-exact DSD"
        );

        // The real sink, opened at exactly that rate.
        let (hal, name) = world(dac);
        let mut sink = ExclusiveEngine::open_with(hal.clone(), Some(&name), plan.device_rate, ch)
            .unwrap_or_else(|e| panic!("{file}: open exclusive at {carrier}: {e:?}"));
        assert!(sink.exclusive(), "{file}: sink is not exclusive");
        assert!(
            !sink.modifies_samples(),
            "{file}: sink reports it alters samples at unity volume — for DoP \
             that is noise, not attenuation"
        );
        assert_eq!(
            sink.stream_info().sample_rate,
            carrier,
            "{file}: sink opened at the wrong rate"
        );

        let frames = words.len() / usize::from(ch);
        sink.write(&words).expect("write DoP to exclusive sink");
        let got = rendered_canonical(&hal, frames);

        assert_eq!(
            got.len(),
            words.len(),
            "{file}: the driver received {} samples, not {}",
            got.len(),
            words.len()
        );
        if let Some(i) = got.iter().zip(&words).position(|(a, b)| a != b) {
            panic!(
                "{file}: word {i} reached the driver as {:#08x}, not {:#08x} — a \
                 DoP stream altered anywhere is full-level noise, not quieter audio",
                got[i] as u32, words[i] as u32
            );
        }
        assert_dop_framing(&got, usize::from(ch), &format!("{file} (at the driver)"));
    }
}

/// The device must be driven at the carrier rate with **no hidden resampling**.
/// A sample-rate conversion in the path would reconstruct the DoP words as
/// interpolated garbage while every individual value still looked plausible, so
/// this is asserted from the driver's own view of the stream rather than
/// inferred from the samples.
#[test]
fn the_dop_carrier_runs_the_device_with_no_hidden_resampling() {
    let (carrier, ch, words) = decode_dop("tone.dsf", 512);
    let (hal, name) = world(dop_dac("Reference DoP DAC", 384_000));
    let mut sink =
        ExclusiveEngine::open_with(hal.clone(), Some(&name), carrier, ch).expect("open exclusive");
    sink.write(&words).expect("write");

    let log = hal.log().join("\n");
    assert!(
        log.contains(&carrier.to_string()),
        "the driver was never asked for {carrier} Hz; log:\n{log}"
    );
    // `stream_rates` is the driver's own `(client, device)` pair: equal ⇔ no
    // hidden SRC. Inferring this from the samples is not possible — a resampler
    // fed a DoP stream produces values that all still look like plausible
    // 24-bit words.
    let (client, device) = sink
        .stream_rates()
        .expect("a running stream must report its rates");
    assert_eq!(
        (client, device),
        (carrier, carrier),
        "client {client} / device {device} disagree with the {carrier} Hz \
         carrier — something is resampling"
    );
}

/// The decision is **data-driven**, which is the part that keeps a non-DoP
/// device safe: handing DoP words to a DAC that does not recognise them is
/// full-level noise at whatever volume the user had set. Each of these devices
/// must be refused for DoP for its own reason.
#[test]
fn a_device_that_cannot_carry_dop_is_refused_rather_than_fed_noise() {
    let ch = 2u32;
    let cases: Vec<(&str, Vec<PhysFormat>, bool, bool)> = vec![
        // Rate ceiling below the 176.4 kHz carrier.
        (
            "96 kHz ceiling",
            dop_dac("Cheap DAC", 96_000).formats,
            true,
            true,
        ),
        // 16-bit only: the marker needs the 24th bit.
        (
            "16-bit only",
            vec![PhysFormat {
                rate_min: 44_100,
                rate_max: 384_000,
                float: false,
                bits: 16,
                channels: 2,
            }],
            true,
            true,
        ),
        // Float only: holds the bits, but no DAC documents DoP-as-float, so the
        // policy is deliberately conservative.
        (
            "float only",
            vec![PhysFormat {
                rate_min: 44_100,
                rate_max: 384_000,
                float: true,
                bits: 32,
                channels: 2,
            }],
            true,
            true,
        ),
        // Capable hardware, but not exclusive: the OS mixer would rewrite the
        // markers on their way out.
        (
            "no exclusive mode",
            dop_dac("Shared DAC", 384_000).formats,
            false,
            true,
        ),
        // Capable and exclusive, but nothing says it understands DoP. Nothing in
        // the stream tells a DAC apart from noise, so this must come from the
        // device or the user.
        (
            "DoP not declared",
            dop_dac("Unknown DAC", 384_000).formats,
            true,
            false,
        ),
    ];

    for (why, formats, exclusive, declared) in cases {
        let caps = dop_capabilities(&formats, ch, exclusive, declared);
        let plan = dop::plan(DsdRate::Dsd64, &caps, DsdMode::Dop);
        assert_ne!(
            plan.mode,
            DsdMode::Dop,
            "{why}: DoP was chosen for a device that cannot carry it — a DAC \
             that does not pattern-match the markers plays this as full-level \
             noise"
        );
        assert_eq!(
            plan.mode,
            DsdMode::Decimate,
            "{why}: the fallback must be decimated PCM, which plays anywhere"
        );
        assert!(
            plan.fell_back,
            "{why}: a fallback must be flagged so the UI can say the stream is \
             not bit-exact DSD rather than silently sounding different"
        );
        assert!(
            !plan.bit_exact_dsd,
            "{why}: decimated PCM is not bit-exact DSD"
        );
    }
}

/// A DoP-capable device still decimates when the **user** asked for PCM. The
/// plan follows the preference; it does not upgrade a stream behind the user's
/// back onto a path whose failure mode is noise.
#[test]
fn a_dop_device_still_honours_a_decimate_preference() {
    let dac = dop_dac("Reference DoP DAC", 384_000);
    let caps = dop_capabilities(&dac.formats, 2, true, true);
    let plan = dop::plan(DsdRate::Dsd64, &caps, DsdMode::Decimate);
    assert_eq!(plan.mode, DsdMode::Decimate);
    assert!(
        !plan.fell_back,
        "choosing the mode the user asked for is not a fallback"
    );
}
