# Rust — toolchain, no_std, style

## Toolchain

1. `rust-toolchain.toml` pins the exact channel (today `1.93.1`), the components (`rustfmt`,
   `clippy`, `llvm-tools`, `rust-src`) and the `thumbv7em-none-eabihf` target. `rustup`
   installs them on first use.
2. The pin is exact so local and CI clippy agree. Bump it in one PR that only does that, and fix
   the new lints there.
3. Workflows never select another toolchain (`dtolnay/rust-toolchain`, `rustup default`,
   `cargo +<x>`, `RUSTUP_TOOLCHAIN`). One exception: the `cargo audit` job runs a prebuilt
   binary on `stable` (`ci-security.yml`). ADR 0012 checks this.
4. Edition 2024; workspace MSRV `rust-version = "1.85"` (`Cargo.toml`).

## Invariants of the shared layer

1. T0 crates are `#![no_std]`, allocate nothing, and `#![forbid(unsafe_code)]`. T1 may use
   `alloc`. No `std`-only dependency below the std-adapter tier (ADR 0001, 0002).
2. The reader path never allocates (ADR 0003, `no_alloc.rs` counts allocations).
3. No `todo!` / `unimplemented!` anywhere. In the DAP crates, `unwrap` / `expect` / `panic!` /
   `unreachable!` only within the audited budget (ADR 0007, `panic_budget.rs`). Prefer a typed
   error.
4. Untrusted input (files, tags, indexes) never panics: return an error or a clamped value.
5. Ports never force an owned collection across them: callers pass buffers, readers page.
6. `serde` only behind an optional feature in no_std crates.
7. Dependencies are checked by `cargo-deny` (`deny.toml`): licenses, bans, sources. Keep the
   kernel allowlists in `layering.rs` exact.

## Style

1. `cargo fmt --all`. The pre-commit hook formats staged files.
2. `cargo clippy --all-targets -- -D warnings` is clean. Workspace lints: `clippy::all` warn.
   `#[allow(...)]` needs a comment that says why.
3. Public items have doc comments. Rustdoc builds with `-D warnings` for the data-layer crates:
   no broken or private intra-doc links.
4. Keep a file under 400 lines ([ADR 0012](../adr/0012-size-limits-and-the-toolchain-pin-are-gates.md)).
   Split a large module into submodules before it grows. Files in
   `docs/guardrails/size-baseline.json` may only shrink.
5. Constants for magic numbers; name the spec section they come from (e.g. `// ISO 14496-3 4.6.2`).

## Performance

1. The decode hot path (DSD decimation, resampler) is `-O3` in dev/test via the
   `[profile.dev.package.soul-audio-core]` override. Consumers need the same override.
2. Release profile: `opt-level = "s"`, fat LTO, one codegen unit, debuginfo kept for `defmt`.
3. Bench budgets for the index and catalog: `cargo xtask bench-check` (`bench-repository.txt`).
