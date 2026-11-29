//! Seek accuracy across the **sample-rate / channel-count space**, bit-exact.
//!
//! `tests/seek.rs` already checks seeking on the committed fixtures. Those are
//! all ≤48 kHz, and a decoder's block size — the unit a seek lands inside —
//! scales with the sample rate: FLAC's subset allows 4608 at ≤48 kHz and 16384
//! above it, WavPack's encoder picks roughly half a second per block, ALAC's
//! frame length is whatever the encoder chose. So the fixtures exercise one
//! corner of the space the format actually spans, and a seek bug that only
//! appears at 96 or 192 kHz has nowhere to show up.
//!
//! This sweep decodes each file linearly as its own reference, then seeks to a
//! spread of targets — including the exact block boundaries 4607/4608,
//! 8191/8192, 16383/16384 — and asserts the samples that come out are
//! **bit-identical** to the reference slice at the position the decoder says it
//! landed on. Lossless formats only, so "close enough" is never the answer.
//!
//! The corpus is pink noise: every sample is distinctive, so a seek landing one
//! frame early is a mismatch rather than something that hides inside a smooth
//! waveform.
//!
//! # Running it
//!
//! ```sh
//! bash testdata/generate-seek-corpus.sh       # needs ffmpeg
//! cargo test -p soul-audio-core --release --test seek_corpus -- --ignored --nocapture
//! ```
//!
//! `#[ignore]`d because it needs a generated corpus (ffmpeg is not on CI). It
//! looks in `testdata/seek-corpus-local/` by default, or `SEEK_CORPUS`.
//!
//! Current coverage: 45 files — 5 rates (8 kHz … 192 kHz) × 3 channel counts ×
//! FLAC/WavPack/ALAC — giving **495 bit-exact seeks**, with nothing declined at
//! open.
//!
//! It was 462 seeks and 3 declines until #170 was fixed. Those three were
//! ffmpeg-encoded hi-res WavPack, refused because every sub-block was held to
//! the decoder's multichannel staging/output split point rather than to the
//! buffer it actually had. That they now *seek* bit-exactly, and not merely
//! open, is the useful part: 33 new seeks across blocks four times larger than
//! anything previously exercised, each checked against a linear decode of the
//! same file.
//!
//! It also found its own blind spot. The first version of the generator passed
//! `-sample_fmt s16` to every encoder, but ffmpeg's wavpack and alac accept
//! only *planar* formats — so the corpus held **mono-only** WavPack and ALAC,
//! and the sweep's first "264 seeks bit-exact" covered stereo and 5.1 for FLAC
//! alone while looking complete. Worth remembering when reading any sweep's
//! headline number: check what the corpus actually contains (the generator now
//! prints its coverage and every skip).

use soul_audio_core::{Decoder, SliceSource, decoder_scratch_len, open_seekable};
use std::path::{Path, PathBuf};

/// Frames decoded and compared after each seek.
const WINDOW_FRAMES: usize = 512;

/// Seek targets, in frames. The block boundaries are deliberate: landing one
/// sample either side of a block edge is where off-by-one anchoring shows.
const TARGETS: &[u64] = &[
    0, 1, 7, 1000, 4607, 4608, 8191, 8192, 16_383, 16_384, 50_000,
];

fn corpus_dir() -> Option<PathBuf> {
    if let Ok(d) = std::env::var("SEEK_CORPUS") {
        return Some(PathBuf::from(d));
    }
    let local = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/seek-corpus-local");
    local.is_dir().then_some(local)
}

#[test]
#[ignore = "needs a generated corpus; run `bash testdata/generate-seek-corpus.sh` first"]
fn seeking_is_bit_exact_across_rates_and_channel_counts() {
    let Some(dir) = corpus_dir() else {
        println!(
            "SKIP: no corpus — run `bash testdata/generate-seek-corpus.sh` \
             (or set SEEK_CORPUS)"
        );
        return;
    };

    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| matches!(x, "flac" | "wv" | "m4a"))
        })
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "corpus at {} holds no lossless files",
        dir.display()
    );

    let mut problems: Vec<String> = Vec::new();
    let mut declined: Vec<String> = Vec::new();
    let mut seeks = 0usize;
    let mut scratch = vec![0i32; decoder_scratch_len()];

    for path in &files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let bytes = std::fs::read(path).expect("read corpus file");
        assert!(!bytes.is_empty(), "{name} is empty — regenerate the corpus");

        // Reference: the file decoded start to end.
        let mut dec = match open_seekable(SliceSource::new(&bytes), scratch.as_mut_slice()) {
            Ok(d) => d,
            // A decoder *declining* a file is not a seek defect, so it is
            // reported rather than failing this sweep — which measures seek
            // accuracy, not format coverage. Keeping it visible matters,
            // though: this is how the WavPack hi-res limit surfaced, and a
            // silent skip would have hidden it.
            Err(soul_audio_core::DecodeError::Unsupported) => {
                declined.push(name.to_string());
                continue;
            }
            Err(e) => {
                problems.push(format!("{name}: open failed: {e:?}"));
                continue;
            }
        };
        let channels = usize::from(dec.stream_info().channels).max(1);
        let mut reference: Vec<i32> = Vec::new();
        let mut buf = vec![0i32; 1 << 16];
        loop {
            match dec.decode_into(&mut buf) {
                Ok(0) => break,
                Ok(n) => reference.extend_from_slice(&buf[..n]),
                Err(e) => {
                    problems.push(format!("{name}: linear decode failed: {e:?}"));
                    break;
                }
            }
        }
        let frames = reference.len() / channels;
        if frames == 0 {
            problems.push(format!("{name}: decoded nothing"));
            continue;
        }

        for &want_target in TARGETS {
            let target = want_target.min(frames as u64 - 1);
            // A fresh decoder per seek: a stale one would also be testing
            // whatever state the previous seek left behind.
            let mut d = open_seekable(SliceSource::new(&bytes), scratch.as_mut_slice())
                .expect("reopen a file that already opened");
            let landed = match d.seek_to(target) {
                Ok(l) => l,
                Err(e) => {
                    problems.push(format!("{name}: seek({target}) failed: {e:?}"));
                    continue;
                }
            };
            if landed > target {
                problems.push(format!(
                    "{name}: seek({target}) landed at {landed} — past the target"
                ));
                continue;
            }
            let mut got = vec![0i32; WINDOW_FRAMES * channels];
            let n = match d.decode_into(&mut got) {
                Ok(n) => n,
                Err(e) => {
                    problems.push(format!("{name}: decode after seek({target}): {e:?}"));
                    continue;
                }
            };
            if n == 0 {
                continue; // landed at the very end; nothing to compare
            }
            let start = landed as usize * channels;
            if start >= reference.len() {
                problems.push(format!(
                    "{name}: seek({target}) landed at {landed}, past the {frames}-frame end"
                ));
                continue;
            }
            let end = (start + n).min(reference.len());
            let want = &reference[start..end];
            let have = &got[..end - start];
            if want != have {
                let at = want
                    .iter()
                    .zip(have)
                    .position(|(a, b)| a != b)
                    .unwrap_or_default();
                problems.push(format!(
                    "{name}: seek({target}) -> {landed}: sample {at} after the seek is \
                     {} but the linear decode has {}",
                    have[at], want[at]
                ));
                continue;
            }
            seeks += 1;
        }
    }

    println!(
        "seek sweep: {} file(s), {seeks} seeks bit-exact, {} problem(s), \
         {} declined at open",
        files.len(),
        problems.len(),
        declined.len()
    );
    for d in &declined {
        println!("  DECLINED {d} (the decoder refuses this file; not a seek defect)");
    }
    for p in problems.iter().take(25) {
        println!("  {p}");
    }
    assert!(
        problems.is_empty(),
        "{} seek problem(s) — see the list above",
        problems.len()
    );
}
