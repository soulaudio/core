# Embedded — the DAP build

## Target

1. The DAP is an STM32H743 (`thumbv7em-none-eabihf`). Firmware: `crates/firmware` (Embassy,
   async only here, for DMA / SAI / I²S).
2. The core stays runtime-agnostic and sync. Concrete sinks and sources live in the shells:
   cpal on the desktop, SAI DMA on the DAP. `Deck` and `Engine` are the same on both.

## Commands

1. `cargo check-embedded` — core, no_std, for the target (alias in `.cargo/config.toml`).
2. `cargo fw` — build the firmware; `cargo fw-run` — flash and run with `probe-rs`
   (`--chip STM32H743ZITx`). Needs a debug probe.
3. `cargo xtask ci` — every no_std cross-build the DAP depends on ([gates.md](gates.md)).
4. The linker flags (`link.x`, `defmt.x`, `--nmagic`) are in `.cargo/config.toml`.

## Rules

1. A crate that the firmware uses must cross-build for the target with `--no-default-features`.
   Add the build to `verify()` in `xtask/src/main.rs` and the crate to `SHARED_CRATES` in
   `xtask/src/gate.rs`.
2. A crate with an optional `serde` surface cross-builds twice: without and with
   `--features serde`.
3. The firmware never depends on a std adapter (ADR 0001, `tiers.rs`).
4. SRAM is the budget. The `embedded-profile` feature drops large decoder variants (surround
   Opus, stereo-only pipeline). `size_of::<AnyDecoder<S>>()` has a guard test; keep it green.
5. `vorbis-embedded-profile` caps channels and block size for the DAP. Test both profiles
   (`cargo test -p soul-audio-core --features embedded-profile`).
6. No new panics in the DAP crates (ADR 0007). A panic on the device is a dead player.
7. The DAP reads one `.soulidx` from the SD card with no allocation (ADR 0003). Art is the 1-bit
   `art.blob` (e-ink).

## The build is enforced in five layers

1. The toolchain file installs the target.
2. Compile-time no_std gate (the cross-builds).
3. Runtime no-alloc proof (`no_alloc.rs`).
4. Dependency layering (`tiers.rs`, `layering.rs`).
5. CI runs all of it.
