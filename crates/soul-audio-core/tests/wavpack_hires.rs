//! Hi-res WavPack: **ffmpeg-encoded 192 kHz** stereo and mono, bit-exact.
//!
//! These are the files #170 was about. ffmpeg's WavPack encoder picks roughly
//! half a second per block, so its first block carries 96 000 interleaved
//! samples at 192 kHz — 48 000 frames × 2 channels for stereo, 96 000 × 1 for
//! mono. The decoder staged every sub-block inside a *fixed* 65 536-slot region
//! and declined anything larger, so both of these were `Unsupported`: a
//! perfectly ordinary hi-res download would not play, with the rate and the
//! encoder together deciding whether it worked.
//!
//! The limit was real but misplaced. 65 536 was the staging/output **split
//! point**, which only exists for multichannel frames: a >2-channel frame is
//! assembled from ≤2-channel sub-blocks staged below the split and interleaved
//! above it. A mono or stereo stream is decoded in place and never uses the
//! region above the split at all, so for those the bound is simply the storage
//! the caller provided.
//!
//! What this means per profile, and why the mono case is here twice over:
//!
//! | profile | staging storage | largest stereo block |
//! |---|---|---|
//! | desktop | 327 680 i32 (`decoder_scratch_len`) | 163 840 frames — 0.85 s at 192 kHz |
//! | `embedded-profile` | 65 536 i32 | 32 768 frames — 0.17 s at 192 kHz |
//!
//! So the desktop decodes these and the player cannot: on the DAP the SRAM
//! genuinely is not there, and declining is the honest answer rather than a
//! silent truncation. This test asserts **both** behaviours against the same
//! two fixtures, so neither claim can rot — the embedded arm is what keeps the
//! documented limit true rather than aspirational.
//!
//! Goldens are ffmpeg's own decode of the same stream (interleaved s16le), so
//! "lossless" is checked against an independent implementation and not against
//! ourselves.

#[cfg(not(feature = "embedded-profile"))]
use soul_audio_core::Decoder;
use soul_audio_core::{SliceSource, decoder_scratch_len, open};

const STEREO: &[u8] = include_bytes!("../testdata/tone-wv-192k-stereo.wv");
const STEREO_REF: &[u8] = include_bytes!("../testdata/tone-wv-192k-stereo.ref.pcm");
const MONO: &[u8] = include_bytes!("../testdata/tone-wv-192k-mono.wv");
const MONO_REF: &[u8] = include_bytes!("../testdata/tone-wv-192k-mono.ref.pcm");
const FALSE_STEREO: &[u8] = include_bytes!("../testdata/tone-wv-false-stereo-bigblock.wv");

/// The over-cap block size these fixtures exist to carry. If a regenerated
/// fixture dropped below this, the test would pass without exercising anything.
const OVER_CAP_SLOTS: usize = 65_536;

/// Interleaved sample slots in the fixture's first audio block, read straight
/// from its 32-byte block header (`block_samples` at byte 20, flags at 24).
fn first_block_slots(wv: &[u8]) -> usize {
    let flags = u32::from_le_bytes([wv[24], wv[25], wv[26], wv[27]]);
    // MONO (0x4) or FALSE_STEREO (0x4000_0000) means one channel of samples.
    let channels = usize::from(flags & 0x4000_0004 == 0) + 1;
    first_block_samples(wv) * channels
}

/// `block_samples` — frames per channel in the first audio block.
fn first_block_samples(wv: &[u8]) -> usize {
    assert_eq!(&wv[0..4], b"wvpk", "not a WavPack stream");
    u32::from_le_bytes([wv[20], wv[21], wv[22], wv[23]]) as usize
}

/// Both fixtures must carry a first block larger than the old fixed cap —
/// otherwise this file tests nothing and would keep passing if the bug came
/// back.
#[test]
fn the_fixtures_still_carry_an_over_cap_block() {
    for (name, wv) in [("stereo", STEREO), ("mono", MONO)] {
        let slots = first_block_slots(wv);
        assert!(
            slots > OVER_CAP_SLOTS,
            "the {name} fixture's first block is {slots} slots, which fits the \
             old {OVER_CAP_SLOTS}-slot cap — regenerate it with ffmpeg at \
             192 kHz, or this test proves nothing"
        );
    }
}

#[cfg(not(feature = "embedded-profile"))]
fn decode_all(bytes: &[u8]) -> (u16, u32, Vec<i32>) {
    let mut dec =
        open(SliceSource::new(bytes), vec![0i32; decoder_scratch_len()]).expect("open fixture");
    let channels = dec.stream_info().channels;
    let rate = dec.stream_info().sample_rate;
    let mut pcm = Vec::new();
    let mut buf = vec![0i32; 4096 * usize::from(channels.max(1))];
    loop {
        let n = dec.decode_into(&mut buf).expect("decode");
        if n == 0 {
            break;
        }
        pcm.extend_from_slice(&buf[..n]);
    }
    (channels, rate, pcm)
}

#[cfg(not(feature = "embedded-profile"))]
fn assert_bit_exact(name: &str, fixture: &[u8], golden_bytes: &[u8], channels: u16) {
    let (ch, rate, ours) = decode_all(fixture);
    assert_eq!(ch, channels, "{name}: unexpected channel count");
    assert_eq!(rate, 192_000, "{name}: unexpected sample rate");

    let golden: Vec<i32> = golden_bytes
        .chunks_exact(2)
        .map(|b| i32::from(i16::from_le_bytes([b[0], b[1]])))
        .collect();
    assert_eq!(
        ours.len(),
        golden.len(),
        "{name}: decoded {} samples, ffmpeg decoded {} — a block was dropped \
         or truncated",
        ours.len(),
        golden.len()
    );
    if let Some(i) = ours.iter().zip(&golden).position(|(a, b)| a != b) {
        panic!(
            "{name}: sample {i} (frame {}, channel {}) is {} but ffmpeg says {} \
             — WavPack is lossless, so any difference is a decode bug",
            i / usize::from(channels),
            i % usize::from(channels),
            ours[i],
            golden[i]
        );
    }
}

/// 192 kHz stereo from ffmpeg — first block 48 000 frames × 2 channels.
#[test]
#[cfg(not(feature = "embedded-profile"))]
fn ffmpeg_192k_stereo_decodes_bit_exact() {
    assert_bit_exact("192k stereo", STEREO, STEREO_REF, 2);
}

/// 192 kHz mono from ffmpeg — first block 96 000 frames × 1 channel. Mono
/// blocks are twice as long in frames for the same slot count, which is why the
/// old cap bit mono only above 96 kHz while stereo broke above 48.
#[test]
#[cfg(not(feature = "embedded-profile"))]
fn ffmpeg_192k_mono_decodes_bit_exact() {
    assert_bit_exact("192k mono", MONO, MONO_REF, 1);
}

/// On the DAP these files are declined, and that is deliberate: the staging
/// buffer is 65 536 i32 of SRAM, a 96 000-slot block does not fit, and there is
/// nowhere to put it. `Unsupported` is the honest answer — the failure to avoid
/// is decoding half a block and calling it audio.
#[test]
#[cfg(feature = "embedded-profile")]
fn the_embedded_profile_declines_blocks_its_sram_cannot_hold() {
    for (name, wv) in [("stereo", STEREO), ("mono", MONO)] {
        let err = open(SliceSource::new(wv), vec![0i32; decoder_scratch_len()])
            .err()
            .unwrap_or_else(|| {
                panic!(
                    "the {name} fixture opened under embedded-profile, whose \
                     staging buffer is {} i32 — if the budget grew, update the \
                     claim in formats::wavpack and this test together",
                    decoder_scratch_len()
                )
            });
        assert!(
            matches!(err, soul_audio_core::DecodeError::Unsupported),
            "{name}: expected Unsupported for a block that cannot fit, got {err:?}"
        );
    }
    let _ = (
        STEREO_REF,
        MONO_REF,
        first_block_slots as fn(&[u8]) -> usize,
    );
}

/// A **multichannel** stream whose sub-blocks are larger than the staging/output
/// split point must decline, and must do so cleanly.
///
/// This is the other half of the change above, and the reason the fix is two
/// bounds rather than one. Sub-blocks are now bounded by the whole buffer, which
/// is right for mono/stereo — but a multichannel frame also assembles its output
/// *above* the split, and `interleave_subblock` reads the staged sub-block from
/// below it. A sub-block staged past the split would be read out of its own
/// region: an index panic, on a file.
///
/// The fixture is not synthetic. The reference `wavpack` CLI with
/// `--blocksize=40000` on 4-channel input emits sub-blocks of 40 000 frames —
/// 80 000 slots, comfortably past the 65 536 split — while the assembled frame
/// (160 000) still fits above it, so the output-region check alone lets it
/// through. Encoders left to themselves do not pick block sizes like this
/// (ffmpeg halves them for 5.1, giving 48 000 slots at 192 kHz), but the format
/// allows it and a file is untrusted input.
///
/// Declining is not a regression: before the fix this file was refused by the
/// per-sub-block bound. Supporting it would mean planning both regions from
/// `block_samples` — possible, since 240 000 slots fit the desktop buffer — but
/// that is a layout change in a bit-exact decoder, and no encoder in the wild
/// asks for it.
#[test]
fn a_multichannel_block_past_the_split_declines_instead_of_panicking() {
    const BIGBLOCK: &[u8] = include_bytes!("../testdata/tone-wv-quad-bigblock.wv");
    // The bound the guard applies is `block_samples · 2 ≤ split`, since a
    // sub-block carries at most two channels. This fixture's first sub-block is
    // mono (40 000 slots, under the split on its own) and its second is stereo
    // at the same 40 000 frames — 80 000 slots, past it. So check the frame
    // count against the guard's own arithmetic, not the first block's slots.
    let bsamp = first_block_samples(BIGBLOCK);
    assert!(
        bsamp * 2 > OVER_CAP_SLOTS,
        "the fixture's sub-blocks are {bsamp} frames, which still fit the \
         {OVER_CAP_SLOTS}-slot split — regenerate it with \
         `wavpack --blocksize=40000` on 4-channel input, or this proves nothing"
    );
    let r = open(
        SliceSource::new(BIGBLOCK),
        vec![0i32; decoder_scratch_len()],
    );
    match r {
        Err(soul_audio_core::DecodeError::Unsupported) => {}
        Err(e) => panic!("expected Unsupported for an oversized multichannel block, got {e:?}"),
        Ok(_) => panic!(
            "a multichannel stream whose sub-blocks exceed the staging split \
             opened — `interleave_subblock` would read past the staging region"
        ),
    }
}

/// A **FALSE_STEREO** block decodes one channel and then duplicates it to two
/// in place, so it writes twice as many slots as it decodes. Bounding on the
/// decoded count instead of the written one was an out-of-bounds index — a
/// panic on a file, not a declined file.
///
/// The fixture is a stereo stream whose channels are identical (so the encoder
/// marks every block FALSE_STEREO) with `--blocksize=40000`: the first block
/// decodes 40 000 samples and writes 80 000. The bug predates the #170 fix and
/// is independent of it — on `embedded-profile`, whose staging buffer is exactly
/// 65 536, the old bound let this block through and the duplication indexed past
/// the end. A panic in the decoder is a dead player mid-album on the DAP.
///
/// The two profiles get different right answers: the desktop has the room, so it
/// must decode without panicking; the player does not, so it must decline.
///
/// This checks the **bound**, not the samples. Writing it turned up a second,
/// unrelated defect — false-stereo blocks decode to the wrong values — which is
/// `a_false_stereo_block_decodes_bit_exact` below, tracked as #183.
#[test]
fn a_false_stereo_block_is_bounded_by_what_it_writes_not_what_it_decodes() {
    let bsamp = first_block_samples(FALSE_STEREO);
    assert!(
        bsamp * 2 > OVER_CAP_SLOTS && bsamp <= OVER_CAP_SLOTS,
        "the fixture must decode within {OVER_CAP_SLOTS} slots ({bsamp}) but \
         write past it ({}) — that gap is the bug; regenerate with \
         `wavpack --blocksize=40000` on identical stereo channels",
        bsamp * 2
    );

    let r = open(
        SliceSource::new(FALSE_STEREO),
        vec![0i32; decoder_scratch_len()],
    );
    #[cfg(not(feature = "embedded-profile"))]
    assert!(
        r.is_ok(),
        "the desktop buffer holds {} slots, so an 80 000-slot block fits: {:?}",
        decoder_scratch_len(),
        r.err()
    );
    #[cfg(feature = "embedded-profile")]
    {
        let err = r
            .err()
            .expect("a block writing 80 000 slots cannot fit a 65 536-slot buffer");
        assert!(
            matches!(err, soul_audio_core::DecodeError::Unsupported),
            "expected Unsupported, got {err:?}"
        );
    }
}

/// A false-stereo stream decodes **bit-exact** — the regression test for #183,
/// where it decoded to the wrong samples from sample 0.
///
/// The cause was not in the false-stereo handling at all. `ID_OPTIONAL` (0x20)
/// is part of a metadata sub-block's *identity* — the reference switches on the
/// full low six bits — and this parser masked it off before dispatching. So an
/// optional sub-block aliased onto whichever mandatory id shared its low five
/// bits: in this fixture an optional `0x25` was parsed as `ID_ENTROPY_VARS`,
/// which overwrote the entropy medians *and* left the read position mid-payload,
/// after which the real `ID_WV_BITSTREAM` header was read as a zero-length
/// sub-block. The entropy decoder then returned 40 000 zeros and the
/// decorrelation passes converged to a near-DC hum. Every sample was wrong
/// because no sample was ever decoded.
///
/// Worth noting what that implies: the failure was never specific to
/// false-stereo. Any stream carrying an optional sub-block whose low five bits
/// collide with a mandatory id decodes to garbage, and which files those are is
/// an encoder-version detail. The flag just made it reproducible.
///
/// The assertions below are deliberately more than "equals the golden": they
/// also pin that both channels are identical (the duplication) and that the
/// signal is not silence, since an all-zero decode would otherwise match an
/// all-zero golden and this test would have passed through the whole bug.
#[test]
#[cfg(not(feature = "embedded-profile"))]
fn a_false_stereo_block_decodes_bit_exact() {
    const FS_REF: &[u8] = include_bytes!("../testdata/tone-wv-false-stereo-bigblock.ref.pcm");
    let (ch, _rate, ours) = decode_all(FALSE_STEREO);
    assert_eq!(ch, 2, "a false-stereo stream is still two channels out");
    let golden: Vec<i32> = FS_REF
        .chunks_exact(2)
        .map(|b| i32::from(i16::from_le_bytes([b[0], b[1]])))
        .collect();
    assert_eq!(ours.len(), golden.len(), "sample count");
    // The duplication itself works — both channels match — so the defect is in
    // the decode of the single stored channel, not the expansion.
    assert!(
        ours.chunks_exact(2).all(|f| f[0] == f[1]),
        "FALSE_STEREO means the two channels are identical"
    );
    // The bug produced 40 000 zeros out of the entropy decoder. An all-zero
    // decode must not be able to satisfy this test by matching an all-zero
    // golden, so require real signal on both sides.
    assert!(
        ours.iter().any(|&v| v != 0) && golden.iter().any(|&v| v != 0),
        "the fixture decoded to silence — it would match any golden"
    );
    if let Some(i) = ours.iter().zip(&golden).position(|(a, b)| a != b) {
        panic!(
            "sample {i} (frame {}, ch {}) is {} but ffmpeg says {}",
            i / 2,
            i % 2,
            ours[i],
            golden[i]
        );
    }
}
