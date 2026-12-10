//! Shared run statistics for the budget benches (`cargo xtask bench-check`):
//! warm-ups, then a timed run set gated on its MINIMUM (median and spread
//! reported); a set whose spread exceeds [`MAX_SPREAD_PCT`] is retried once
//! and both sets are pooled. Not a public API.

use std::format;
use std::prelude::rust_2024::*;
use std::time::Instant;

/// Spread (`(max - min) / min`) above which a run set is retried once.
pub const MAX_SPREAD_PCT: f64 = 10.0;

/// Statistics of one run set, in the unit of its samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    pub min: f64,
    pub median: f64,
    /// `(max - min) / min`, in percent.
    pub spread_pct: f64,
}

impl Stats {
    /// # Panics
    ///
    /// Panics on an empty slice.
    #[must_use]
    pub fn of(samples: &[f64]) -> Stats {
        let mut s = samples.to_vec();
        s.sort_by(f64::total_cmp);
        let (min, max) = (s[0], s[s.len() - 1]);
        Stats {
            min,
            median: s[s.len() / 2],
            spread_pct: if min > 0.0 {
                (max - min) / min * 100.0
            } else {
                0.0
            },
        }
    }

    /// The `BENCH` line `cargo xtask bench-check` parses (gated on the minimum).
    #[must_use]
    pub fn line(&self, metric: &str) -> String {
        format!(
            "BENCH {metric} {:.1} median={:.1} spread={:.1}%",
            self.min, self.median, self.spread_pct
        )
    }
}

/// Run `sample` `warmups` times untimed, then `runs` times; retry the run set
/// once when its spread exceeds [`MAX_SPREAD_PCT`] (pooling both sets).
pub fn measure(warmups: usize, runs: usize, mut sample: impl FnMut() -> f64) -> Stats {
    for _ in 0..warmups {
        sample();
    }
    let mut all: Vec<f64> = (0..runs).map(|_| sample()).collect();
    if Stats::of(&all).spread_pct > MAX_SPREAD_PCT {
        all.extend((0..runs).map(|_| sample()));
    }
    Stats::of(&all)
}

/// Wall time of `f`, in milliseconds.
pub fn time_ms(f: impl FnOnce()) -> f64 {
    let t = Instant::now();
    f();
    t.elapsed().as_secs_f64() * 1e3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_are_min_median_and_relative_spread() {
        let s = Stats::of(&[12.0, 10.0, 11.0, 15.0, 10.5]);
        assert_eq!((s.min, s.median), (10.0, 11.0));
        assert!((s.spread_pct - 50.0).abs() < 1e-9, "{}", s.spread_pct);
        assert_eq!(
            s.line("bake_1m_ms"),
            "BENCH bake_1m_ms 10.0 median=11.0 spread=50.0%"
        );
    }

    #[test]
    fn a_noisy_run_set_is_retried_once() {
        let mut calls = 0;
        let mut t = [5.0, 5.0, 10.0, 10.0, 10.0, 10.0, 20.0].into_iter().cycle();
        let s = measure(2, 5, || {
            calls += 1;
            t.next().unwrap()
        });
        assert_eq!(calls, 2 + 5 + 5, "warm-ups, one run set, one retry");
        assert_eq!(s.min, 5.0);
    }
}
