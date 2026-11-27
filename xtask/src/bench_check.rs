//! `cargo xtask bench-check`: run the release benches and enforce the v9
//! budgets (spec §5). Time budgets carry a 1.5× CI margin; deterministic
//! metrics (bytes, blocks, allocator-counted memory) are exact.
//!
//! Methodology (each bench prints `BENCH <metric> <value> [median=<m>
//! spread=<s>%]` lines): wall times are the MINIMUM of 5 timed runs after 2
//! warm-ups (median and spread reported; a run set with spread > 10% is
//! retried once); a bake is timed in memory (no disk, no fsync) and the
//! to-file path gets a byte-equality check and a loose limit; peak memory is
//! counted by a global allocator in a child process, the max of 3 runs.
//!
//! Never part of `cargo xtask ci`: it builds the release profile and takes
//! minutes, so CI runs it as its own job.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::process::Command;

/// Gated metrics: `(metric, max, why)`. A metric must be reported and `<= max`.
pub(crate) const BUDGETS: &[(&str, f64, &str)] = &[
    (
        "bake_1m_ms",
        3000.0,
        "in-memory re-bake at 1M <= 2 s (+50% CI margin)",
    ),
    (
        "bake_100k_ms",
        375.0,
        "in-memory 100k bake <= 250 ms (+50%)",
    ),
    (
        "bake_1m_peak_mb",
        250.0,
        "1M streamed bake transient <= 250 MB (allocator-counted)",
    ),
    (
        "bake_1m_file_ms",
        15000.0,
        "1M bake to a file incl. fsync: loose limit (disk-bound)",
    ),
    (
        "multi_1m_k4_ms",
        3000.0,
        "MultiCatalog 1M k=4 merge <= 2 s (+50%)",
    ),
    (
        "multi_1m_k1_ms",
        250.0,
        "MultiCatalog k=1 fast path: no merge",
    ),
    // Cold 20-row Album screen at 1M on the realistic synthetic library (user
    // decision 2026-11-27): an absolute cap, never worse than v8 on the same
    // data (v8 recorded once, see `V8_COLD_SCREEN_*` in the reader bench), and
    // the spec's 8 blocks on the uniform reader data.
    (
        "dap_cold_screen_blocks_1m",
        16.0,
        "cold 20-row screen (realistic data) <= 16 blocks",
    ),
    (
        "dap_cold_screen_over_v8_1m",
        0.0,
        "cold first screen: v9 - v8 on the same data <= 0",
    ),
    (
        "dap_cold_screen_mean_over_v8_1m",
        0.0,
        "cold screen over 500 start rows: v9 - v8 mean <= 0",
    ),
    (
        "dap_cold_screen_blocks_1m_uniform",
        8.0,
        "cold 20-row screen (uniform data) <= 8 blocks",
    ),
    (
        "dap_random_track_blocks_1m",
        1.1,
        "random track ~1 block (row straddles ~5%)",
    ),
    (
        "bytes_per_track_1m",
        135.0,
        "index <= 135 B/track at 1M synthetic, every section (real library: <= 100 via real-lib-check)",
    ),
    (
        "warm_rescan_files_opened",
        0.0,
        "warm rescan with zero changes opens no file",
    ),
    (
        "warm_rescan_side_headers_read",
        0.0,
        "warm rescan reads no side-file header",
    ),
];

/// Reported, not enforced (spec goals without a CI budget).
pub(crate) const REPORTED: &[&str] = &[
    "bytes_per_track_1m_core",
    "dap_cold_screen_blocks_1m_mean",
    "warm_rescan_ms",
];

/// One reported metric: the gated value plus the run statistics, if any.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sample {
    pub value: f64,
    pub median: Option<f64>,
    pub spread_pct: Option<f64>,
}

/// Every well-formed `BENCH <metric> <value> [median=<m>] [spread=<s>%]` line.
pub(crate) fn parse_samples(out: &str) -> BTreeMap<String, Sample> {
    out.lines()
        .filter_map(|l| {
            let mut it = l.strip_prefix("BENCH ")?.split_whitespace();
            let name = it.next()?.to_owned();
            let mut s = Sample {
                value: it.next()?.parse().ok()?,
                median: None,
                spread_pct: None,
            };
            for kv in it {
                if let Some(v) = kv.strip_prefix("median=") {
                    s.median = v.parse().ok();
                } else if let Some(v) = kv.strip_prefix("spread=") {
                    s.spread_pct = v.trim_end_matches('%').parse().ok();
                }
            }
            Some((name, s))
        })
        .collect()
}

/// The gated value of every reported metric.
pub(crate) fn parse(out: &str) -> BTreeMap<String, f64> {
    parse_samples(out)
        .into_iter()
        .map(|(k, s)| (k, s.value))
        .collect()
}

pub(crate) fn check(
    m: &BTreeMap<String, f64>,
    budgets: &[(&str, f64, &str)],
) -> Result<(), String> {
    let mut fails = Vec::new();
    for (k, max, why) in budgets {
        match m.get(*k) {
            None => fails.push(format!("{k}: not reported")),
            Some(v) if v > max => fails.push(format!("{k} = {v} > {max} ({why})")),
            Some(_) => {}
        }
    }
    if fails.is_empty() {
        Ok(())
    } else {
        Err(format!("bench budgets exceeded:\n  {}", fails.join("\n  ")))
    }
}

/// The result table: metric, measured min (the gated value), median, spread,
/// budget and verdict; `info` rows are reported only.
pub(crate) fn table(
    m: &BTreeMap<String, Sample>,
    budgets: &[(&str, f64, &str)],
    info: &[&str],
) -> String {
    let opt = |v: Option<f64>, suffix: &str| v.map_or("-".to_owned(), |v| format!("{v}{suffix}"));
    let mut t = String::new();
    let _ = writeln!(
        t,
        "{:<30} {:>10} {:>10} {:>8} {:>9}  result",
        "metric", "min", "median", "spread", "budget"
    );
    for (k, max, _) in budgets {
        let (min, med, spr, verdict) = match m.get(*k) {
            None => (
                "-".to_owned(),
                "-".to_owned(),
                "-".to_owned(),
                "FAIL (missing)",
            ),
            Some(s) => (
                format!("{}", s.value),
                opt(s.median, ""),
                opt(s.spread_pct, "%"),
                if s.value <= *max { "PASS" } else { "FAIL" },
            ),
        };
        let _ = writeln!(
            t,
            "{k:<30} {min:>10} {med:>10} {spr:>8} {max:>9}  {verdict}"
        );
    }
    for k in info {
        if let Some(s) = m.get(*k) {
            let _ = writeln!(
                t,
                "{k:<30} {:>10} {:>10} {:>8} {:>9}  info",
                s.value,
                opt(s.median, ""),
                opt(s.spread_pct, "%"),
                '-'
            );
        }
    }
    t
}

fn capture(args: &[&str]) -> Result<String, String> {
    println!("+ cargo {}", args.join(" "));
    let o = Command::new(env!("CARGO"))
        .args(args)
        .output()
        .map_err(|e| format!("spawning cargo: {e}"))?;
    eprint!("{}", String::from_utf8_lossy(&o.stderr));
    let stdout = String::from_utf8_lossy(&o.stdout).into_owned();
    print!("{stdout}");
    if o.status.success() {
        Ok(stdout)
    } else {
        Err(format!("`cargo {}` failed ({})", args.join(" "), o.status))
    }
}

pub fn run() -> Result<(), String> {
    let mut out = String::new();
    for args in [
        &[
            "bench",
            "-p",
            "soul-audio-index",
            "--features",
            "build",
            "--bench",
            "bake",
        ][..],
        &[
            "bench",
            "-p",
            "soul-audio-index",
            "--features",
            "build",
            "--bench",
            "reader",
            "--",
            "--budgets",
        ][..],
        &["bench", "-p", "soul-audio-multicatalog", "--bench", "merge"][..],
        &[
            "bench",
            "-p",
            "soul-audio-import",
            "--bench",
            "scan",
            "--",
            "--budgets",
        ][..],
    ] {
        out.push_str(&capture(args)?);
    }
    println!(
        "\nbench-check:\n{}",
        table(&parse_samples(&out), BUDGETS, REPORTED)
    );
    check(&parse(&out), BUDGETS)?;
    println!("bench-check: OK");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bench_lines_only() {
        let m =
            parse("noise\nBENCH bake_1m_ms 1834.2\nBENCH bytes_per_track_1m 112\nBENCH broken\n");
        assert_eq!(m.len(), 2);
        assert_eq!(m["bake_1m_ms"], 1834.2);
    }

    #[test]
    fn checks_every_budget_and_reports_missing_ones() {
        let budgets = [("a", 10.0, "x"), ("b", 1.0, "y")];
        assert!(check(&parse("BENCH a 9\nBENCH b 1\n"), &budgets).is_ok());
        let e = check(&parse("BENCH a 11\n"), &budgets).unwrap_err();
        assert!(e.contains("a = 11") && e.contains("b: not reported"), "{e}");
    }

    #[test]
    fn the_budget_table_matches_the_spec() {
        let get = |k: &str| BUDGETS.iter().find(|b| b.0 == k).unwrap().1;
        assert_eq!(get("bake_1m_ms"), 3000.0);
        assert_eq!(get("bake_100k_ms"), 375.0);
        assert_eq!(get("bake_1m_peak_mb"), 250.0);
        assert_eq!(get("multi_1m_k4_ms"), 3000.0);
        // Realistic synthetic library (user decision 2026-11-27): absolute
        // cap 16, never worse than v8 on the same data, spec 8 on uniform data.
        assert_eq!(get("dap_cold_screen_blocks_1m"), 16.0);
        assert_eq!(get("dap_cold_screen_over_v8_1m"), 0.0);
        assert_eq!(get("dap_cold_screen_mean_over_v8_1m"), 0.0);
        assert_eq!(get("dap_cold_screen_blocks_1m_uniform"), 8.0);
        assert_eq!(get("dap_random_track_blocks_1m"), 1.1);
        assert_eq!(get("bytes_per_track_1m"), 135.0);
    }

    #[test]
    fn the_table_shows_min_median_spread_budget_and_verdict() {
        let out = "BENCH a 9 median=9.5 spread=4.2%\nBENCH b 2\nBENCH info 92.5\n";
        let t = table(
            &parse_samples(out),
            &[("a", 10.0, "x"), ("b", 1.0, "y")],
            &["info"],
        );
        let row = |k: &str| t.lines().find(|l| l.starts_with(k)).unwrap().to_owned();
        let a = row("a ");
        assert!(
            a.contains("9") && a.contains("9.5") && a.contains("4.2%") && a.contains("PASS"),
            "{a}"
        );
        assert!(row("b ").contains("FAIL"), "{t}");
        assert!(row("info").contains("info"), "{t}");
    }
}
