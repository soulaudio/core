# Layout — where things live

## Top level

1. `crates/<dir>/` — workspace crates. Package name is `soul-audio-<dir>`
   ([ADR 0009](../adr/0009-crate-directories-mirror-package-names.md)).
2. `xtask/` — pure-Rust automation (`cargo xtask <cmd>`): gates, commit checker, table
   generators, benches, QA.
3. `docs/ARCHITECTURE.md` — the committed architecture, single source of truth.
4. `docs/adr/` — decision records; `docs/guardrails/` — rules for working here.
5. `docs/superpowers/specs/` and `plans/` — design specs and implementation plans per subsystem.
6. `testdata/` — full playable fixtures and their generator scripts.
7. `scripts/guardrails/` — the vendored agent-config checker.
8. `.github/workflows/` — CI; `.github/workflows/actions.lock` — pinned action commits.
9. `.claude/` — shared agent config ([agent-config.md](agent-config.md)).

## Crates by tier (ADR 0001, `crates/architecture-tests/tests/tiers.rs`)

1. **T0 kernel** (`no_std`, no-alloc, `forbid(unsafe)`): `core` (decoders, resampler, `Sink`,
   `Deck`), `tags`, `catalog`, `index` (reader surface; `build` feature = std baker),
   `repository`, `loudness`.
2. **T1** (`no_std` + `alloc`): `queue`, `engine`, `control`, `eq`, `dsp`, `playlist`,
   `history`. Optional `serde` only behind a feature.
3. **Firmware**: `firmware` — STM32H743 + Embassy, `thumbv7em-none-eabihf`. Never depends on a
   std adapter.
4. **Std adapters**: `desktop`, `cli`, `import`, `organize`, `artbake`, `multicatalog`,
   `library`, `lyrics`, `media` (plus reserved `remote`, `server`, `mutable`).
5. **Tests**: `architecture-tests`. Nothing depends on it.
6. The exact tier of each crate is the manifest in `tiers.rs`, not this list. An unclassified
   crate fails the build.

## Placement rule

1. The build target decides. Code that compiles under `no_std` + no-alloc +
   `forbid(unsafe_code)` for `thumbv7em-none-eabihf` belongs in the shared layer. Code that
   cannot is a platform adapter.
2. Dependencies flow downward only: a crate depends on its own tier or lower.
3. Consumers use two entry points only: `Library` / `Repository` for catalog data and
   `MediaStore` for images (ADR 0004).
4. A new crate: add it to `Cargo.toml` `members` (and `default-members` unless it is
   firmware), classify it in `tiers.rs`, add it to `SHARED_CRATES` in `xtask/src/gate.rs` if
   it feeds the DAP build, and to the cross-builds in `xtask/src/main.rs` if it is no_std.

## Generated code

1. Tables in `crates/core/src/**/*_tables.rs` come from `xtask/src/*_tables.rs`
   (`cargo xtask gen-<name>-tables`). They start with `// @generated`. Never edit them by hand.
