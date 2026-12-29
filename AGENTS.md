# AGENTS.md

**Soul Audio Core** is the audio engine of Soul Audio: decode, resample, DSP, gapless playback,
the `.soulidx` catalog index. One `no_std`, no-alloc, `forbid(unsafe_code)` core runs on the
desktop and on an STM32 e-ink DAP. Public repo (Apache-2.0). Overview: `README.md`; committed
architecture: `docs/ARCHITECTURE.md`.

- YOU MUST READ `docs/guardrails/workflow.md` when you start work, branch, write a commit
  message, or open or merge a PR.
- YOU MUST READ `docs/guardrails/gates.md` when you commit, push, change `lefthook.yml`,
  `xtask/src/gate.rs` or a workflow, or claim work done.
- YOU MUST READ `docs/guardrails/layout.md` when you look for where code lives, or add, move or
  rename a crate, module or directory.
- YOU MUST READ `docs/guardrails/naming.md` when you name a crate, file, test, feature, fixture,
  branch or ADR.
- YOU MUST READ `docs/guardrails/rust.md` when you write or review Rust, add a dependency, or
  touch `rust-toolchain.toml`, `Cargo.toml` or `deny.toml`.
- YOU MUST READ `docs/guardrails/embedded.md` when you touch a no_std crate, the firmware, a
  cross-build, or a feature profile (`embedded-profile`).
- YOU MUST READ `docs/guardrails/testing.md` when you write or fix a test, add a fixture, or fix
  a bug.
- YOU MUST READ `docs/guardrails/adr.md` when you add, change or supersede an ADR, or write an
  architecture test.
- YOU MUST READ `docs/guardrails/agent-config.md` when you add a skill, MCP server, plugin or
  hook, or touch `.claude/`.

ADRs: before an architecture change, read `docs/ARCHITECTURE.md` and the relevant
`docs/adr/NNNN-*.md`. Every ADR is enforced by a test in `crates/architecture-tests/tests/`
(from ADR 0010 on: `adr_NNNN_<topic>.rs`); adding or changing an ADR means adding or changing
its test in the same change. `cargo test -p architecture-tests` runs them.
