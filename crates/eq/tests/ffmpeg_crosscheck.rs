//! Opt-in cross-check of our RBJ biquad design against **ffmpeg's** independent
//! implementation of the same Audio EQ Cookbook (`af_biquads.c`: `equalizer`, `bass`,
//! `treble`). ffmpeg is a widely trusted, industry-grade reference, so agreeing with it
//! is strong evidence our filters are "the correct pattern other apps use" — not merely
//! self-consistent.
//!
//! Method: run a unit impulse through our [`Equalizer`] and through ffmpeg's matching
//! filter, FFT each impulse response, and compare the magnitude (`|H(f)|`) at a spread
//! of frequencies. Magnitude is shift-invariant, so any filter latency is irrelevant.
//!
//! **Peaking** bands are held to a tight bound: ffmpeg's `equalizer` and our design are
//! the identical RBJ peaking cookbook (`alpha = sin(w0)/(2Q)`), so they agree to f32
//! rounding. **Shelf** bands are checked only loosely: our shelves use the cookbook's
//! Q-form (`2·sqrt(A)·alpha`) — the same convention EqualizerAPO / AutoEQ use, the
//! ecosystem whose profiles we import — whereas ffmpeg's `bass`/`treble` `t=q` uses a
//! different (also valid) shelf-Q convention, so they differ by up to ~1 dB in the
//! transition band by design. Shelf *fidelity* (applied == our analytical plot) is
//! proven exactly in `tests/response.rs`; here we only guard against a gross regression.
//!
//! `#[ignore]`d — it shells out to `ffmpeg`, so it is not part of the default gate. Run:
//!
//!   cargo test -p soul-audio-eq --test ffmpeg_crosscheck -- --ignored --nocapture
//!
//! If `ffmpeg` is not on PATH the test logs and returns (a soft skip), so it never fails
//! a machine that simply lacks the tool.

use std::io::Write;
use std::process::Command;

use rustfft::{FftPlanner, num_complex::Complex};
use soul_audio_core::Equalizer;
use soul_audio_eq::{Band, BandKind, band_magnitude_db, design};

const FSF: f32 = 48_000.0;
const N: usize = 32_768;
/// Peaking agreement bound (dB): identical cookbook, so only f32-vs-f64 rounding spreads
/// them — tight enough to catch a wrong formula.
const TOL_PEAKING_DB: f32 = 0.75;
/// Shelf agreement bound (dB): looser, absorbing the documented ffmpeg-vs-EqualizerAPO
/// shelf-Q convention difference while still catching a gross regression.
const TOL_SHELF_DB: f32 = 1.5;

fn band(kind: BandKind, freq: f32, gain_db: f32, q: f32) -> Band {
    Band {
        kind,
        freq,
        gain_db,
        q,
        enabled: true,
    }
}

/// Our applied impulse response: design the band, run a unit impulse through the real
/// [`Equalizer`].
fn our_impulse_response(b: &Band) -> Vec<f32> {
    let mut eq: Equalizer<1> = Equalizer::new();
    eq.set_band(0, design(b, FSF));
    let mut buf = vec![0.0f32; N];
    buf[0] = 1.0;
    eq.process(&mut buf, 1);
    buf
}

/// ffmpeg's applied impulse response for the equivalent filter, or `None` if ffmpeg is
/// missing / errored. Pipes a raw-f32 impulse in and reads raw-f32 out, so there is no
/// WAV container to parse and no dither.
fn ffmpeg_impulse_response(filter: &str) -> Option<Vec<f32>> {
    let mut input = Vec::with_capacity(N * 4);
    input.extend_from_slice(&1.0f32.to_le_bytes());
    input.resize(N * 4, 0u8);

    let tmp = std::env::temp_dir().join(format!(
        "soul_eq_xcheck_{}_{}.raw",
        std::process::id(),
        filter.len()
    ));
    let mut child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "f32le",
            "-ar",
            "48000",
            "-ac",
            "1",
            "-i",
            "pipe:0",
            "-af",
            filter,
            "-f",
            "f32le",
            "-ac",
            "1",
        ])
        .arg(tmp.as_os_str())
        .arg("-y")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(&input).ok()?;
    let status = child.wait().ok()?;
    if !status.success() {
        return None;
    }
    let bytes = std::fs::read(&tmp).ok()?;
    let _ = std::fs::remove_file(&tmp);
    let mut out: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    out.resize(N, 0.0);
    Some(out)
}

/// Magnitude spectrum (dB) of a real impulse response (the impulse's spectrum is flat at
/// 1.0, so the output spectrum *is* `|H(f)|`).
fn magnitude_db(ir: &[f32]) -> Vec<f32> {
    let mut c: Vec<Complex<f32>> = ir.iter().map(|&re| Complex { re, im: 0.0 }).collect();
    FftPlanner::new().plan_fft_forward(N).process(&mut c);
    c.iter().map(|z| 20.0 * z.norm().log10()).collect()
}

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[test]
#[ignore = "shells out to ffmpeg; run with --ignored --nocapture"]
fn our_rbj_biquads_match_ffmpeg() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg not on PATH");
        return;
    }

    // (our band, the equivalent ffmpeg filter, the agreement bound). ffmpeg's
    // equalizer/bass/treble take t=q (Q width) + g (dB) like our design; peaking is the
    // identical cookbook (tight bound), shelves differ by convention (loose bound).
    let cases: &[(Band, String, f32)] = &[
        (
            band(BandKind::Peaking, 1_000.0, 6.0, 1.0),
            "equalizer=f=1000:t=q:w=1:g=6".into(),
            TOL_PEAKING_DB,
        ),
        (
            band(BandKind::Peaking, 3_150.0, -8.0, 4.0),
            "equalizer=f=3150:t=q:w=4:g=-8".into(),
            TOL_PEAKING_DB,
        ),
        (
            band(BandKind::Peaking, 250.0, 10.0, 2.0),
            "equalizer=f=250:t=q:w=2:g=10".into(),
            TOL_PEAKING_DB,
        ),
        (
            band(BandKind::LowShelf, 200.0, 6.0, 0.707),
            "bass=f=200:t=q:w=0.707:g=6".into(),
            TOL_SHELF_DB,
        ),
        (
            band(BandKind::HighShelf, 5_000.0, -6.0, 0.707),
            "treble=f=5000:t=q:w=0.707:g=-6".into(),
            TOL_SHELF_DB,
        ),
    ];
    let freqs = [
        40.0f32, 80.0, 160.0, 315.0, 630.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 12_000.0, 16_000.0,
    ];

    let mut checked = 0usize;
    for (b, filter, tol) in cases {
        let ours = magnitude_db(&our_impulse_response(b));
        let theirs = magnitude_db(
            &ffmpeg_impulse_response(filter)
                .unwrap_or_else(|| panic!("ffmpeg failed for filter {filter}")),
        );
        let mut worst = 0.0f32;
        for &f in &freqs {
            let bin = ((f / FSF) * N as f32).round() as usize;
            // Skip deep stopbands (notch nulls etc.) where the f32 FFT floor dominates;
            // our own analytical plot marks those regions.
            if band_magnitude_db(b, f, FSF) < -35.0 {
                continue;
            }
            let diff = (ours[bin] - theirs[bin]).abs();
            assert!(
                diff < *tol,
                "{:?} @ {f:.0} Hz: ours {:.2} dB vs ffmpeg {:.2} dB (|Δ|={diff:.2} > {tol})",
                b.kind,
                ours[bin],
                theirs[bin]
            );
            worst = worst.max(diff);
            checked += 1;
        }
        eprintln!(
            "ok: {:?} matches `{filter}` (worst |Δ|={worst:.2} dB)",
            b.kind
        );
    }
    assert!(checked > 30, "too few comparison points ({checked})");
}
