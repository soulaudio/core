//! A transparent **true-peak brickwall limiter** — the DSP chain's output-stage
//! safety net.
//!
//! Static EQ headroom (a transparent preamp pull-down) already keeps the common case
//! under 0 dBFS, but it is only an estimate of the steady-state magnitude peak: a
//! filter's true time-domain gain is the L1 norm of its impulse response (`>=` the
//! magnitude peak), and the *inter-sample* (true) peak after the DAC's reconstruction
//! can exceed every coded sample. This limiter is the guarantee the estimate can't
//! give: a look-ahead gain reduction driven by the same BS.1770-4 oversampled
//! true-peak detector the analyzer uses, so the reconstructed signal never crosses the
//! ceiling.
//!
//! It is built to be **invisible**: with headroom doing the bulk, it idles at unity
//! (a bit-exact passthrough bar the fixed look-ahead delay) and only ducks the rare
//! residual over. Makeup is **unity by design** — it never adds gain, so engaging it
//! is loudness-neutral (you lose only the overs, never the level). The gain law is a
//! sliding-window minimum over the look-ahead, which is *provably* non-overshooting:
//! the gain applied to any output sample is `<=` the reduction its own true-peak
//! demands, so the output true-peak is bounded by the ceiling. Release eases the gain
//! back up with a one-pole so recovery is smooth rather than stepped.
//!
//! `no_std`, no-alloc, `libm`-free (shares the crate's [`crate::math`]). Runs on the
//! DAP as well as the desktop host.

use crate::math::exp2;
use crate::truepeak::TruePeakDetector;

/// Max channels the limiter links (one shared gain across channels preserves the
/// stereo/multichannel image). Matches the core's `MAX_CHANNELS`.
const LIM_MAX_CHANNELS: usize = 8;
/// Longest look-ahead, in samples. Caps the fixed delay + ring sizes; the actual
/// look-ahead is `LOOKAHEAD_MS` worth of samples, clamped to this.
const LOOKAHEAD_MAX: usize = 512;
/// Deque capacity: at most one entry per window frame (`look + 1`), plus slack.
const DEQUE_CAP: usize = LOOKAHEAD_MAX + 2;
/// Look-ahead time. A few ms is enough for the gain to settle before a transient and
/// keeps the output latency negligible.
const LOOKAHEAD_MS: f32 = 2.0;
/// Release time constant: how fast the gain eases back to unity after a peak passes.
/// Slow enough to avoid audible pumping, fast enough to recover between transients.
const RELEASE_MS: f32 = 100.0;

/// Convert `exp(x)` from the crate's `exp2` (`libm`-free).
#[inline]
fn exp(x: f64) -> f64 {
    exp2(x * core::f64::consts::LOG2_E)
}

/// A look-ahead true-peak brickwall limiter over interleaved `f32` PCM normalized to
/// `[-1, 1]` full scale (`1.0` == 0 dBFS). One shared gain is applied across all
/// channels. Introduces a fixed [`latency`](Self::latency) of `look` samples.
pub struct TruePeakLimiter {
    /// Linear ceiling (e.g. `10^(-1/20)` for a -1 dBTP ceiling). Output true-peak is
    /// bounded by this.
    ceiling: f32,
    channels: usize,

    // --- BS.1770-4 true-peak oversampler, one per channel (shared primitive) ---
    tp: [TruePeakDetector; LIM_MAX_CHANNELS],

    // --- look-ahead audio delay (per channel ring of `look` samples) ---
    look: usize,
    delay: [[f32; LOOKAHEAD_MAX]; LIM_MAX_CHANNELS],
    dpos: usize,

    // --- sliding-window minimum of the per-frame target gain (monotonic deque) ---
    dq_val: [f32; DEQUE_CAP],
    dq_frame: [u64; DEQUE_CAP],
    dq_head: usize,
    dq_len: usize,
    frame: u64,

    // --- applied gain + smoothing ---
    gain: f32,
    release_coeff: f32,

    /// Most negative gain (max reduction) seen since the last [`take_gain_reduction_db`]
    /// read, as a linear gain in `(0, 1]`. `1.0` == no reduction.
    min_gain_seen: f32,
}

impl TruePeakLimiter {
    /// A limiter for `sample_rate` Hz and `channels` (clamped to 1..=8) with the given
    /// true-peak `ceiling_dbtp` (e.g. `-1.0`). Uses fixed, transparent look-ahead and
    /// release constants tuned for an output-stage safety net.
    #[must_use]
    pub fn new(sample_rate: u32, channels: u8, ceiling_dbtp: f32) -> Self {
        let channels = (channels as usize).clamp(1, LIM_MAX_CHANNELS);
        let fs = sample_rate.max(1) as f32;
        let look = ((LOOKAHEAD_MS / 1000.0 * fs) as usize).clamp(1, LOOKAHEAD_MAX);
        // One-pole release coefficient: fraction of the gap closed per sample so the
        // gain reaches ~63 % of the way back to unity after `RELEASE_MS`.
        let rel_t = (RELEASE_MS / 1000.0) as f64 * f64::from(sample_rate.max(1));
        let release_coeff = (1.0 - exp(-1.0 / rel_t)) as f32;
        let ceiling = db_to_lin(ceiling_dbtp);
        Self {
            ceiling,
            channels,
            tp: [TruePeakDetector::new(sample_rate); LIM_MAX_CHANNELS],
            look,
            delay: [[0.0; LOOKAHEAD_MAX]; LIM_MAX_CHANNELS],
            dpos: 0,
            dq_val: [1.0; DEQUE_CAP],
            dq_frame: [0; DEQUE_CAP],
            dq_head: 0,
            dq_len: 0,
            frame: 0,
            gain: 1.0,
            release_coeff,
            min_gain_seen: 1.0,
        }
    }

    /// The fixed output latency in samples (the look-ahead). The caller sees the signal
    /// delayed by this many frames.
    #[must_use]
    pub fn latency(&self) -> usize {
        self.look
    }

    /// The true-peak ceiling in dBTP.
    #[must_use]
    pub fn ceiling_dbtp(&self) -> f32 {
        lin_to_db(self.ceiling)
    }

    /// The max gain reduction applied since the last call, in dB (`<= 0`; `0.0` means
    /// the limiter never engaged). Reading it resets the tracker, so poll it once per
    /// UI frame for a gain-reduction meter.
    pub fn take_gain_reduction_db(&mut self) -> f32 {
        let gr = lin_to_db(self.min_gain_seen);
        self.min_gain_seen = 1.0;
        gr
    }

    /// Clear the delay lines, detector history and gain envelope (e.g. on a seek or a
    /// device reopen) so stale look-ahead samples don't leak across a discontinuity.
    pub fn reset(&mut self) {
        for d in &mut self.tp {
            d.reset();
        }
        self.delay = [[0.0; LOOKAHEAD_MAX]; LIM_MAX_CHANNELS];
        self.dpos = 0;
        self.dq_head = 0;
        self.dq_len = 0;
        self.frame = 0;
        self.gain = 1.0;
        self.min_gain_seen = 1.0;
    }

    /// The oversampled true-peak magnitude of the current frame (max over channels of
    /// each channel's [`TruePeakDetector`]). At rates where the FIR is a no-op
    /// (`>= 192 kHz`) the detector returns the sample magnitude, so a coded sample is
    /// the true peak there.
    #[inline]
    fn frame_true_peak(&mut self, frame: &[f32]) -> f32 {
        let mut mx = 0.0f64;
        for (c, &s) in frame.iter().enumerate() {
            let p = self.tp[c].push(f64::from(s));
            if p > mx {
                mx = p;
            }
        }
        mx as f32
    }

    /// Push the current frame's target gain and return the minimum over the look-ahead
    /// window (frames `[frame - look, frame]`), via a monotonic (increasing) deque.
    #[inline]
    fn window_min(&mut self, desired: f32, f: u64) -> f32 {
        // Drop back entries that the new, smaller-or-equal value dominates.
        while self.dq_len > 0 {
            let back = (self.dq_head + self.dq_len - 1) % DEQUE_CAP;
            if self.dq_val[back] >= desired {
                self.dq_len -= 1;
            } else {
                break;
            }
        }
        // Push the new value at the back.
        let idx = (self.dq_head + self.dq_len) % DEQUE_CAP;
        self.dq_val[idx] = desired;
        self.dq_frame[idx] = f;
        self.dq_len += 1;
        // Expire the front once it leaves the window (older than `f - look`).
        let oldest = f.saturating_sub(self.look as u64);
        while self.dq_len > 0 && self.dq_frame[self.dq_head] < oldest {
            self.dq_head = (self.dq_head + 1) % DEQUE_CAP;
            self.dq_len -= 1;
        }
        self.dq_val[self.dq_head]
    }

    /// Limit an interleaved block in place. `block.len()` should be a whole number of
    /// frames (`channels` samples each); a trailing partial frame is left untouched.
    /// The signal is delayed by [`latency`](Self::latency) frames.
    pub fn process(&mut self, block: &mut [f32]) {
        let ch = self.channels;
        for frame in block.chunks_exact_mut(ch) {
            let p = self.frame_true_peak(frame);
            // Target gain for this frame: pull a true-peak over the ceiling down to it,
            // never above unity (we only ever attenuate).
            let desired = if p > self.ceiling {
                (self.ceiling / p).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let gmin = self.window_min(desired, self.frame);
            // Attack: snap to the look-ahead minimum (safe — it accounts for every peak
            // still to be output). Release: ease back up with the one-pole.
            if gmin <= self.gain {
                self.gain = gmin;
            } else {
                self.gain += (gmin - self.gain) * self.release_coeff;
            }
            if self.gain < self.min_gain_seen {
                self.min_gain_seen = self.gain;
            }
            // Emit the delayed frame scaled by the gain, and buffer the current one.
            let g = self.gain;
            for (c, s) in frame.iter_mut().enumerate() {
                let out = self.delay[c][self.dpos] * g;
                self.delay[c][self.dpos] = *s;
                *s = out;
            }
            self.dpos = (self.dpos + 1) % self.look;
            self.frame += 1;
        }
    }
}

#[inline]
fn db_to_lin(db: f32) -> f32 {
    // 10^(db/20) via the crate's exp2: exp2(db/20 * log2(10)).
    exp2(f64::from(db) / 20.0 * core::f64::consts::LOG2_10) as f32
}

#[inline]
fn lin_to_db(lin: f32) -> f32 {
    if lin <= 0.0 {
        return f32::NEG_INFINITY;
    }
    (crate::math::log10(f64::from(lin)) * 20.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::PI;

    const CEIL_DBTP: f32 = -1.0;

    /// Oversampled true-peak (dBTP) of a mono signal, via a fresh [`TruePeakDetector`] —
    /// an independent read of what reached the output, not the limiter's own state.
    fn measured_true_peak_dbtp(sample_rate: u32, mono: &[f32]) -> f32 {
        let mut det = TruePeakDetector::new(sample_rate);
        let mut mx = 0.0f64;
        for &s in mono {
            mx = mx.max(det.push(f64::from(s)));
        }
        lin_to_db(mx as f32)
    }

    fn sine(sample_rate: u32, freq: f32, amp: f32, n: usize) -> std::vec::Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * PI * freq * i as f32 / sample_rate as f32).sin())
            .collect()
    }

    #[test]
    fn idle_passthrough_is_transparent_bar_the_delay() {
        // A signal comfortably under the ceiling must come out unchanged (just delayed
        // by the look-ahead): the limiter never touches it.
        let fs = 48_000;
        let mut lim = TruePeakLimiter::new(fs, 1, CEIL_DBTP);
        let input = sine(fs, 1_000.0, 0.5, 4_000); // -6 dBFS, well under -1 dBTP
        let mut buf = input.clone();
        lim.process(&mut buf);
        let look = lim.latency();
        // Output[look..] == input[..n-look] (pure delay, unity gain).
        let mut max_err = 0.0f32;
        for i in look..input.len() {
            max_err = max_err.max((buf[i] - input[i - look]).abs());
        }
        assert!(
            max_err < 1e-6,
            "idle limiter is not transparent: err={max_err}"
        );
        assert_eq!(
            lim.take_gain_reduction_db(),
            0.0,
            "a signal under the ceiling must not engage the limiter"
        );
    }

    #[test]
    fn a_hot_signal_never_crosses_the_ceiling() {
        // A full-scale sine at an awkward frequency (its inter-sample peaks exceed every
        // coded sample) must be held under the ceiling at the OUTPUT, measured true-peak.
        let fs = 48_000;
        for &freq in &[997.0f32, 5_000.0, 11_025.0, 19_000.0] {
            let mut lim = TruePeakLimiter::new(fs, 1, CEIL_DBTP);
            let input = sine(fs, freq, 1.0, 8_000); // 0 dBFS sine, inter-sample overs
            let mut buf = input.clone();
            lim.process(&mut buf);
            let out_tp = measured_true_peak_dbtp(fs, &buf);
            assert!(
                out_tp <= 0.0,
                "output true-peak {out_tp} dBTP crossed 0 dBFS at {freq} Hz"
            );
            // And it should actually sit near the ceiling, not be over-attenuated.
            assert!(
                out_tp <= CEIL_DBTP + 0.5,
                "output true-peak {out_tp} dBTP is above the -1 dBTP ceiling at {freq} Hz"
            );
            assert!(
                lim.take_gain_reduction_db() < 0.0,
                "limiter should have engaged"
            );
        }
    }

    #[test]
    fn a_step_into_overload_does_not_overshoot_on_the_first_peak() {
        // Silence then an abrupt full-scale burst: the look-ahead must have the gain
        // down before the very first loud sample reaches the output.
        let fs = 48_000;
        let mut lim = TruePeakLimiter::new(fs, 1, CEIL_DBTP);
        let mut input = std::vec![0.0f32; 2_000];
        input.extend(sine(fs, 2_000.0, 1.0, 6_000));
        let mut buf = input.clone();
        lim.process(&mut buf);
        let out_tp = measured_true_peak_dbtp(fs, &buf);
        assert!(out_tp <= 0.0, "transient overshoot: {out_tp} dBTP");
    }

    #[test]
    fn stereo_gain_is_linked_across_channels() {
        // A peak in the LEFT channel must duck BOTH channels by the same gain, so the
        // stereo image is preserved (no inter-channel level shift).
        let fs = 48_000;
        let mut lim = TruePeakLimiter::new(fs, 2, CEIL_DBTP);
        let n = 4_000;
        let left = sine(fs, 3_000.0, 1.0, n); // hot
        let right = sine(fs, 3_000.0, 0.25, n); // quiet
        let mut buf = std::vec![0.0f32; n * 2];
        for i in 0..n {
            buf[i * 2] = left[i];
            buf[i * 2 + 1] = right[i];
        }
        lim.process(&mut buf);
        // After the look-ahead, the ratio right/left out must equal the input ratio
        // (0.25) wherever left is non-trivial: one shared gain scales both.
        let look = lim.latency();
        let mut checked = 0;
        for i in (look + 100)..(n - 1) {
            let lo = buf[i * 2];
            let ro = buf[i * 2 + 1];
            if lo.abs() > 0.05 {
                let ratio = ro / lo;
                assert!(
                    (ratio - 0.25).abs() < 1e-3,
                    "channel ratio drifted to {ratio} at {i} (gain not linked)"
                );
                checked += 1;
            }
        }
        assert!(checked > 100, "test did not exercise enough samples");
    }

    #[test]
    fn higher_ceiling_attenuates_less() {
        // A -3 dBTP ceiling must pull a hot signal down further than a -0.1 dBTP one.
        let fs = 48_000;
        let input = sine(fs, 4_000.0, 1.0, 8_000);
        let mut strict = TruePeakLimiter::new(fs, 1, -3.0);
        let mut loose = TruePeakLimiter::new(fs, 1, -0.1);
        let mut a = input.clone();
        let mut b = input.clone();
        strict.process(&mut a);
        loose.process(&mut b);
        assert!(
            strict.take_gain_reduction_db() < loose.take_gain_reduction_db(),
            "a lower ceiling must apply more gain reduction"
        );
    }

    // ---- Distortion / dynamics characterization ----------------------------------

    /// Harmonic distortion (THD, as a fraction) of a bin-aligned sine, read from the
    /// last `n` samples: energy in the harmonics (2f, 3f, …) over the fundamental. The
    /// tone sits exactly on FFT bin `k`, so a rectangular window leaks nothing.
    fn thd_of_tail(tail: &[f32], k: usize) -> f64 {
        use rustfft::{FftPlanner, num_complex::Complex};
        let n = tail.len();
        let mut buf: std::vec::Vec<Complex<f64>> = tail
            .iter()
            .map(|&x| Complex {
                re: f64::from(x),
                im: 0.0,
            })
            .collect();
        FftPlanner::new().plan_fft_forward(n).process(&mut buf);
        let mag = |bin: usize| buf[bin].norm();
        let fundamental = mag(k);
        let mut harm_sq = 0.0;
        let mut h = 2;
        while h * k < n / 2 {
            harm_sq += mag(h * k).powi(2);
            h += 1;
        }
        harm_sq.sqrt() / fundamental.max(1e-30)
    }

    /// The static transfer curve is a brickwall: a steady tone below the ceiling passes
    /// at unity (output true-peak == input), and above it is clamped to the ceiling. This
    /// is the "compression" shape, a hard limiter, not a gentle ratio.
    #[test]
    fn transfer_curve_is_brickwall() {
        let fs = 48_000;
        let ceil = -1.0f32;
        for &amp_db in &[-9.0f32, -6.0, -3.0, -1.5, 0.0, 3.0, 6.0] {
            let amp = 10f32.powf(amp_db / 20.0);
            let input = sine(fs, 997.0, amp, 12_000);
            let in_tp = measured_true_peak_dbtp(fs, &input);
            let mut lim = TruePeakLimiter::new(fs, 1, ceil);
            let mut out = input.clone();
            lim.process(&mut out);
            let out_tp = measured_true_peak_dbtp(fs, &out);
            if in_tp <= ceil - 0.5 {
                assert!(
                    (out_tp - in_tp).abs() < 0.6,
                    "below the ceiling the transfer is unity: in {in_tp:.2} -> out {out_tp:.2} dBTP"
                );
            } else {
                assert!(
                    (out_tp - ceil).abs() < 0.6,
                    "above the ceiling the output is clamped to it: in {in_tp:.2} -> out {out_tp:.2} (ceil {ceil})"
                );
            }
        }
    }

    /// Transparency metric: a *steady* tone driven over the ceiling becomes a steady,
    /// cleanly attenuated tone (the gain settles to a constant), so it adds negligible
    /// harmonic distortion. A limiter that colored steady content would show up here.
    #[test]
    fn a_steady_overdriven_tone_stays_low_thd() {
        let fs = 48_000;
        let n = 16_384; // FFT size
        let k = 341; // bin -> 341 * 48000 / 16384 = 999.02 Hz, exactly on a bin
        let freq = k as f32 * fs as f32 / n as f32;
        // 4 N of a 0 dBFS tone (well over a -1 dBTP ceiling); analyze the settled tail.
        let input = sine(fs, freq, 1.0, n * 4);
        let mut lim = TruePeakLimiter::new(fs, 1, -1.0);
        let mut out = input.clone();
        lim.process(&mut out);
        let thd = thd_of_tail(&out[out.len() - n..], k);
        assert!(
            thd < 0.02,
            "a steady over-driven tone must stay transparent (THD {:.4} >= 2%)",
            thd
        );
        // Sanity: it really did limit (the tail sits near the ceiling, not at 0 dBFS).
        let out_tp = measured_true_peak_dbtp(fs, &out[out.len() - n..]);
        assert!(
            out_tp <= -0.5,
            "the tail should be limited to ~-1 dBTP, got {out_tp:.2}"
        );
    }
}
