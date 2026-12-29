# Testing

## Where tests live

1. Unit tests: `#[cfg(test)] mod tests` next to the code.
2. Integration tests: `crates/<crate>/tests/*.rs`.
3. Cross-crate fitness functions: `crates/architecture-tests/tests/` (layering, tiers, no-alloc,
   panic budget, sealed entry points, signal integrity, doc claims, ADR wiring, size, toolchain).
   The scoped gate runs them on every code change.
4. Benches: `crates/<crate>/benches/`; budgets: `cargo xtask bench-check`.
5. Fixtures: `testdata/` (full clips, see `testdata/README.md`) and `crates/<crate>/testdata/`
   (small decoder golden vectors, loaded with `include_bytes!`).

## Rules

1. A bug fix starts with a test that fails. Then fix the code.
2. Decoders are bit-exact where the format allows. A new codec path comes with fixtures and
   goldens checked against an independent reference (ffmpeg, libopus, RFC/spec vectors).
3. Generate a fixture independently of this crate (ffmpeg or by construction), never by our
   own decoder. Record how in the matching `testdata/README.md`.
4. Lossy formats compare by SNR against the reference, with the threshold in the test.
5. Never commit license-restricted or large conformance sets. They are git-ignored and their
   tests skip when absent (`testdata/fetch-*.sh`, `testdata/generate-*.sh`).
6. No empty test and no `#[ignore]` in `architecture-tests` (the ADR meta-test fails on both).
   Elsewhere, `#[ignore]` only for manual or hardware tests, with the reason in a comment
   (e.g. `cargo xtask real-lib-check`, device probes).
7. Tests run without an audio device: the `render` path writes PCM to a file and
   `crates/cli/tests/e2e.rs` checks it (gapless, resampling, channel map, FFT analysis).
8. `cargo xtask qa-audio` is the manual by-ear check through a real device. Never in a gate.
9. The DSD/resampler hot path is built at `-O3` even in dev/test (`Cargo.toml` profile
   override); `dsd_decodes_faster_than_real_time` guards it.
10. Test threads get 16 MiB stack (`RUST_MIN_STACK` in `.cargo/config.toml`) because the
    by-value `AnyDecoder` is large.

## Commands

1. `cargo test` — host tests for the default members.
2. `cargo test -p <package>` — one crate (package names are `soul-audio-<dir>`).
3. `cargo test -p soul-audio-index --features build` (also artbake) and
   `cargo test -p soul-audio-tags --features std` — feature-gated suites the default run skips.
4. `cargo test -p soul-audio-core --features embedded-profile` — the DAP decoder profile.
5. `cargo test -p architecture-tests` — all fitness functions.
6. `cargo xtask verify` / `cargo xtask ci` — the gates ([gates.md](gates.md)).
