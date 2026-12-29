# Contributing to Soul Audio Core

Thanks for your interest! This is a `no_std`, no-alloc, `#![forbid(unsafe_code)]`
audio library - contributions are welcome as long as they keep those invariants.

## Getting started

```sh
# Run the full gate locally (what CI runs):
cargo xtask verify          # fmt, clippy -D warnings, tests, no_std cross-builds

# Or the individual pieces:
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all
```

The pinned toolchain is in `rust-toolchain.toml`; `rustup` installs it (and the
`thumbv7em-none-eabihf` target) automatically.

## Ground rules

- **No `unsafe`** in `soul-audio-core` - it is `#![forbid(unsafe_code)]`. The
  library must also stay **`no_std` and allocation-free**; `cargo xtask verify`
  cross-builds for `thumbv7em-none-eabihf` to enforce this.
- **Decoders are bit-exact** where the format allows. New codec work must come
  with fixtures and goldens cross-checked against a reference (ffmpeg, libopus,
  the relevant RFC/spec vectors).
- **Format the code** (`cargo fmt`) and keep `clippy -D warnings` clean.

## Commit & PR conventions

- Commit messages and **PR titles** follow
  [Conventional Commits](https://www.conventionalcommits.org): `feat(core): …`,
  `fix(tags): …`, `deps: …`, etc. Header max 100 characters, PR title max 90.
  The full rules are in [docs/guardrails/workflow.md](docs/guardrails/workflow.md).
- The repo **squash-merges only**, so the PR title becomes the commit on `main`.
  A trailing issue key like ` (KEY-12)` is optional; leave it out if you have none.
- Keep history free of tool attribution - no `Co-Authored-By` for AI tools, no
  "Generated with …" lines. Co-author lines for real people are fine.
- A local `commit-msg` hook (via [lefthook](https://github.com/evilmartians/lefthook))
  checks each message, and CI checks the PR title and every PR commit. Run
  `lefthook install` once after cloning.
- One logical change per PR. Include tests. Make sure `cargo xtask verify`
  passes before opening it.

## Reporting bugs / proposing features

Use the issue templates. For **security** issues, do **not** open a public
issue - see [SECURITY.md](SECURITY.md).

## Working across the two repos

Soul Audio is split across two repositories:

- **[soulaudio/core](https://github.com/soulaudio/core)** (this repo) implements the
  engine: decode, resample, DSP, indexing, gapless playback.
- **[soulaudio/player](https://github.com/soulaudio/player)** is the desktop player
  that consumes the engine and provides the UI and visualization.

When a change spans both, file the **implementation** issue here and the
**integration / UX** issue in the player repo, then cross-reference them with a
full `owner/repo#number` link in a "Related" line (GitHub renders those as live
cross-repo links). Tag core issues that are driven by or block the player with the
**`player`** label; the player repo uses a matching **`needs-core`** label for
issues waiting on engine work here. Note this is about *issue* titles and labels:
PR titles still follow Conventional Commits (see above).

## Licensing

Soul Audio is licensed under the **[Apache License 2.0](LICENSE)**.

By contributing, you agree that your contributions are licensed under the Apache
License 2.0, the same as the project, with no additional terms. You keep the
copyright in your own contribution. You must have the right to submit the code
you contribute (it is your own work, or you have permission to contribute it).
