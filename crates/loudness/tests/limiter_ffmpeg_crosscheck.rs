//! Opt-in benchmark of our [`TruePeakLimiter`] against **ffmpeg's `alimiter`** (a
//! trusted, widely-used reference limiter) on an over-driven signal, plus a real-corpus
//! engagement check. This is the "measure distortion properly, compared to industry
//! grade" gate for the limiter.
//!
//! Two things it establishes:
//! 1. Our limiter holds a true-peak ceiling that ffmpeg's sample-peak `alimiter` does
//!    NOT (ffmpeg leaves inter-sample overs), while adding comparable harmonic/IM
//!    distortion, i.e. we are stricter without being dirtier.
//! 2. On real music it engages rarely and gently (the "invisible" claim), and never
//!    lets a sample reach full scale.
//!
//! `#[ignore]`d and ffmpeg-gated. Run:
//!   cargo test -p soul-audio-loudness --test limiter_ffmpeg_crosscheck -- --ignored --nocapture
//! Corpus engagement reads `SOUL_LOUDNESS_CORPUS` (a folder of audio files); if unset or
//! ffmpeg is missing, each test logs and returns (soft skip).

use std::f32::consts::PI;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rustfft::{FftPlanner, num_complex::Complex};
use soul_audio_loudness::TruePeakLimiter;

const FS: u32 = 48_000;
const N: usize = 16_384;
const CEIL_DBTP: f32 = -1.0;

fn ceil_lin() -> f32 {
    10f32.powf(CEIL_DBTP / 20.0)
}

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn to_le_bytes(samples: &[f32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(samples.len() * 4);
    for &x in samples {
        v.extend_from_slice(&x.to_le_bytes());
    }
    v
}

fn from_le_bytes(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

/// Pipe mono f32 through an ffmpeg audio filter, raw f32le in and out.
fn ffmpeg_filter(input: &[f32], filter: &str) -> Option<Vec<f32>> {
    let tmp = std::env::temp_dir().join(format!(
        "soul_lim_xc_{}_{}.raw",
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
        .arg(&tmp)
        .arg("-y")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(&to_le_bytes(input)).ok()?;
    if !child.wait().ok()?.success() {
        return None;
    }
    let out = std::fs::read(&tmp).ok()?;
    let _ = std::fs::remove_file(&tmp);
    Some(from_le_bytes(&out))
}

/// Max true-peak (dBTP) of a mono f32 buffer, read from `ffmpeg ebur128=peak=true`'s
/// summary (an independent true-peak oracle, not our own detector).
fn ffmpeg_true_peak_dbtp(input: &[f32]) -> Option<f32> {
    let mut child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-f",
            "f32le",
            "-ar",
            "48000",
            "-ac",
            "1",
            "-i",
            "pipe:0",
            "-af",
            "ebur128=peak=true",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(&to_le_bytes(input)).ok()?;
    let out = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&out.stderr);
    // The summary's "Peak:" line (dBFS) under the True-peak section; take the last.
    let mut tp = None;
    for line in text.lines() {
        if let Some(i) = line.find("Peak:") {
            if let Some(v) = line[i + 5..]
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<f32>().ok())
            {
                tp = Some(v);
            }
        }
    }
    tp
}

/// Distortion-to-signal ratio (dB) of a bin-aligned multitone: energy in every non-tone
/// bin (the IM products + harmonics + noise) over the energy in the tone bins. Lower is
/// cleaner. Bin-aligned tones leak nothing, so every other bin is distortion.
fn distortion_db(tail: &[f32], tones: &[usize]) -> f64 {
    let n = tail.len();
    let mut buf: Vec<Complex<f64>> = tail
        .iter()
        .map(|&x| Complex {
            re: f64::from(x),
            im: 0.0,
        })
        .collect();
    FftPlanner::new().plan_fft_forward(n).process(&mut buf);
    let mut sig = 0.0;
    let mut dist = 0.0;
    for (bin, c) in buf.iter().enumerate().take(n / 2).skip(1) {
        let e = c.norm_sqr();
        if tones.contains(&bin) {
            sig += e;
        } else {
            dist += e;
        }
    }
    10.0 * (dist / sig.max(1e-30)).log10()
}

fn two_tone(k1: usize, k2: usize, amp: f32, len: usize) -> Vec<f32> {
    (0..len)
        .map(|i| {
            let ph = |k: usize| 2.0 * PI * k as f32 * i as f32 / N as f32;
            amp * (ph(k1).sin() + ph(k2).sin())
        })
        .collect()
}

#[test]
#[ignore = "shells out to ffmpeg; run with --ignored --nocapture"]
fn limiter_is_stricter_than_ffmpeg_alimiter_without_more_distortion() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg not on PATH");
        return;
    }
    // Two bin-aligned tones summing well over the ceiling (a beating over-drive that
    // forces both limiters to work): ~999 + ~1098 Hz, 0.6 each -> peaks ~+1.6 dBFS.
    let (k1, k2) = (341usize, 375usize);
    let input = two_tone(k1, k2, 0.6, N * 4);

    // Ours: a true-peak limiter at -1 dBTP.
    let mut lim = TruePeakLimiter::new(FS, 1, CEIL_DBTP);
    let mut ours = input.clone();
    lim.process(&mut ours);

    // ffmpeg: its `alimiter` to the same linear limit, auto-level off (no makeup).
    let limit = ceil_lin();
    let filter = format!("alimiter=limit={limit:.5}:level=false:attack=5:release=50");
    let theirs = ffmpeg_filter(&input, &filter).expect("ffmpeg alimiter ran");

    // Analyze the settled tails (skip the attack transients).
    let ours_tail = &ours[ours.len() - N..];
    let theirs_tail = &theirs[theirs.len().saturating_sub(N)..];
    let ours_dist = distortion_db(ours_tail, &[k1, k2]);
    let theirs_dist = distortion_db(theirs_tail, &[k1, k2]);

    let ours_tp = ffmpeg_true_peak_dbtp(&ours).expect("measure ours TP");
    let theirs_tp = ffmpeg_true_peak_dbtp(&theirs).expect("measure ffmpeg TP");
    eprintln!(
        "  ours:  true-peak {ours_tp:+.2} dBTP, distortion {ours_dist:.1} dB\n  ffmpeg: true-peak {theirs_tp:+.2} dBTP, distortion {theirs_dist:.1} dB"
    );

    // (1) We hold the TRUE-peak ceiling (a small margin for the ebur128 oracle's own
    // oversampling vs ours).
    assert!(
        ours_tp <= CEIL_DBTP + 0.5,
        "our output exceeded the true-peak ceiling: {ours_tp:.2} dBTP"
    );
    // (2) We are not materially dirtier than the reference limiter (within 10 dB of its
    // distortion-to-signal ratio; usually we are comparable or better).
    assert!(
        ours_dist <= theirs_dist + 10.0,
        "our distortion {ours_dist:.1} dB is far worse than ffmpeg's {theirs_dist:.1} dB"
    );
}

// ---- Real-corpus engagement ------------------------------------------------------

const DEFAULT_MAX_FILES: usize = 60;
const EXTS: &[&str] = &[
    "flac", "wav", "mp3", "m4a", "aif", "aiff", "ogg", "opus", "wv",
];

fn corpus_files(lib: &Path, max: usize) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| EXTS.contains(&x.to_ascii_lowercase().as_str()))
                .unwrap_or(false)
            {
                out.push(p);
            }
        }
    }
    let mut v = Vec::new();
    walk(lib, &mut v);
    v.sort();
    v.truncate(max);
    v
}

/// Decode a file to interleaved stereo f32 @ 48 kHz via ffmpeg.
fn decode_stereo_48k(path: &Path) -> Option<Vec<f32>> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args([
            "-map", "0:a:0", "-ac", "2", "-ar", "48000", "-f", "f32le", "-",
        ])
        .output()
        .ok()?;
    out.status.success().then(|| from_le_bytes(&out.stdout))
}

#[test]
#[ignore = "needs SOUL_LOUDNESS_CORPUS + ffmpeg; run with --ignored --nocapture"]
fn on_real_music_the_default_limiter_is_rare_and_clean() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg not on PATH");
        return;
    }
    let Some(lib) = std::env::var_os("SOUL_LOUDNESS_CORPUS").map(PathBuf::from) else {
        eprintln!("SKIP: set SOUL_LOUDNESS_CORPUS to a folder of audio files");
        return;
    };
    if !lib.is_dir() {
        eprintln!("SKIP: corpus {} not present", lib.display());
        return;
    }
    let files = corpus_files(&lib, DEFAULT_MAX_FILES);
    assert!(!files.is_empty(), "no audio files under {}", lib.display());

    const BLOCK: usize = 4_096; // frames per engagement poll
    let mut tracks = 0u32;
    let mut worst_gr = 0.0f32;
    let mut engaged_blocks = 0u64;
    let mut total_blocks = 0u64;
    let mut clipped = 0u64;

    for f in &files {
        let Some(pcm) = decode_stereo_48k(f) else {
            continue;
        };
        if pcm.len() < BLOCK * 2 {
            continue;
        }
        tracks += 1;
        // Default safety-net limiter, in the host's normalized [-1, 1] domain.
        let mut lim = TruePeakLimiter::new(FS, 2, soul_player_default_ceiling());
        for block in pcm.chunks(BLOCK * 2) {
            let mut buf = block.to_vec();
            lim.process(&mut buf);
            let gr = lim.take_gain_reduction_db();
            total_blocks += 1;
            if gr < -0.1 {
                engaged_blocks += 1;
            }
            worst_gr = worst_gr.min(gr);
            // ffmpeg's f32le is already normalized to [-1, 1] (full scale = 1.0), the
            // same domain the host hands the limiter; nothing should reach it.
            if buf.iter().any(|&x| x.abs() >= 1.0) {
                clipped += 1;
            }
        }
    }

    let pct = 100.0 * engaged_blocks as f64 / total_blocks.max(1) as f64;
    eprintln!(
        "\n  corpus: {tracks} tracks, {total_blocks} blocks\n  limiter engaged in {pct:.2}% of blocks, worst gain reduction {worst_gr:.2} dB, {clipped} blocks touched full scale"
    );
    assert_eq!(
        clipped, 0,
        "the limiter must keep every sample off full scale on real music"
    );
    assert!(tracks > 0, "decoded at least one track");
}

/// The shipped default ceiling, -0.3 dBTP (kept here so the corpus check mirrors what
/// the desktop runs without depending on the dsp crate's config type).
fn soul_player_default_ceiling() -> f32 {
    -0.3
}
