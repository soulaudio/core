//! The **ITU-R BS.1770-4 true-peak** oversampler, factored out as a reusable per-channel
//! detector. Shared by the loudness analyzer (which maxes it over a track), the
//! [`TruePeakLimiter`](crate::TruePeakLimiter) (which reads it per frame to drive gain),
//! and any future dynamics processor that needs inter-sample peak detection. Keeping one
//! implementation means all of them measure true-peak identically, and the detector is
//! the natural building block to lift into a shared `dynamics` module if the DSP kit
//! grows a compressor / character limiter.
//!
//! `no_std`, no-alloc, `libm`-free (via [`crate::math`]).

use core::f64::consts::PI;

use crate::math::{cos, sin};

/// BS.1770-4 Annex 2 true-peak interpolation FIR: a 48-tap windowed-sinc,
/// polyphase-decomposed into `factor` phases (the libebur128 / sdroege design).
const TP_TAPS: usize = 48;
/// Max oversampling factor (4× below 96 kHz) → up to 4 polyphase sub-filters.
pub(crate) const TP_MAX_PHASES: usize = 4;
/// Max taps per phase = `TP_TAPS / min_factor` = 48 / 2 = 24 (the 2× case).
pub(crate) const TP_MAX_SUBTAPS: usize = 24;

/// Build the true-peak polyphase FIR for `sample_rate`: returns the oversampling
/// `factor` (4 below 96 kHz, 2 below 192 kHz, 1 at/above — sample peak suffices),
/// the taps-per-phase, and the per-phase coefficients. A 48-tap Hann-windowed sinc
/// (libebur128 / sdroege design), de-interleaved into `factor` sub-filters and
/// normalized to unity DC gain per phase so a constant passes through unchanged.
fn build_tp_fir(sample_rate: u32) -> (usize, usize, [[f64; TP_MAX_SUBTAPS]; TP_MAX_PHASES]) {
    let factor = if sample_rate < 96_000 {
        4
    } else if sample_rate < 192_000 {
        2
    } else {
        1
    };
    let mut coefs = [[0.0f64; TP_MAX_SUBTAPS]; TP_MAX_PHASES];
    if factor < 2 {
        return (factor, 0, coefs);
    }
    let subtaps = TP_TAPS / factor;
    for j in 0..TP_TAPS {
        let m = j as f64 - (TP_TAPS as f64) / 2.0;
        let arg = m * PI / factor as f64;
        let sinc = if m.abs() < 1e-6 { 1.0 } else { sin(arg) / arg };
        let hann = 0.5 * (1.0 - cos(2.0 * PI * j as f64 / TP_TAPS as f64));
        coefs[j % factor][j / factor] = sinc * hann;
    }
    // Normalize each phase to unity DC gain (so a DC/full-scale signal reconstructs
    // at the correct amplitude — the reference filters are near-unity; this pins it).
    for phase in coefs.iter_mut().take(factor) {
        let sum: f64 = phase[..subtaps].iter().sum();
        if sum != 0.0 {
            for c in &mut phase[..subtaps] {
                *c /= sum;
            }
        }
    }
    (factor, subtaps, coefs)
}

/// A single channel's true-peak oversampler. Push one sample at a time; get back the
/// max oversampled magnitude around it (the inter-sample peak). At rates where the FIR
/// is a no-op (`>= 192 kHz`) it returns the sample's own magnitude, since a coded sample
/// already is the true peak there.
#[derive(Clone, Copy)]
pub(crate) struct TruePeakDetector {
    factor: usize,
    subtaps: usize,
    coefs: [[f64; TP_MAX_SUBTAPS]; TP_MAX_PHASES],
    /// Input delay line, newest at `[0]`.
    delay: [f64; TP_MAX_SUBTAPS],
}

impl TruePeakDetector {
    /// A detector for `sample_rate`.
    pub(crate) fn new(sample_rate: u32) -> Self {
        let (factor, subtaps, coefs) = build_tp_fir(sample_rate);
        Self {
            factor,
            subtaps,
            coefs,
            delay: [0.0; TP_MAX_SUBTAPS],
        }
    }

    /// The oversampling factor (4 / 2 / 1). `< 2` means the FIR is a no-op and
    /// [`push`](Self::push) returns the plain sample magnitude.
    pub(crate) fn factor(&self) -> usize {
        self.factor
    }

    /// Clear the delay line (e.g. across a seek / device reopen).
    pub(crate) fn reset(&mut self) {
        self.delay = [0.0; TP_MAX_SUBTAPS];
    }

    /// Push one sample and return the max oversampled magnitude for it. Identical to the
    /// loudness analyzer's historical inline computation: shift the delay line, then take
    /// the max `|.|` over the polyphase sub-filter outputs (the integer-position phase
    /// reconstructs the sample itself, so the raw sample need not be folded in separately).
    pub(crate) fn push(&mut self, x: f64) -> f64 {
        if self.factor < 2 {
            return x.abs();
        }
        let d = &mut self.delay;
        for i in (1..self.subtaps).rev() {
            d[i] = d[i - 1];
        }
        d[0] = x;
        let d = &self.delay;
        let mut mx = 0.0;
        for p in 0..self.factor {
            let cp = &self.coefs[p];
            let mut acc = 0.0;
            for k in 0..self.subtaps {
                acc += cp[k] * d[k];
            }
            let a = if acc < 0.0 { -acc } else { acc };
            if a > mx {
                mx = a;
            }
        }
        mx
    }
}
