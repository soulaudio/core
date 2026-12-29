# Gates — hooks, CI, "done"

## Local hooks (`lefthook.yml`)

1. Install the `lefthook` binary, then run `lefthook install` once per clone. If your machine
   has a global `core.hooksPath` dispatcher that runs lefthook, do not run `lefthook install`.
2. **pre-commit** (staged `*.rs` / `*.toml`):
   1. `rustfmt --edition 2024` formats the staged Rust files and re-stages them.
   2. `cargo xtask precommit`: tree-wide `fmt --check`, then `clippy -D warnings` scoped to the
      staged crates (a shared no_std or workspace change runs full clippy).
3. **commit-msg**: `cargo xtask check-commit-msg {1}` ([workflow.md](workflow.md)).
4. **pre-push**, in order:
   1. `cargo xtask verify`: the change-scoped gate (below).
   2. `cargo xtask commit-vectors`: the commit checker vs the 53 shared cases.
   3. `cargo test -p architecture-tests --test adr --test adr_0010_commit_convention
      --test adr_0011_agent_config --test adr_0012_size_and_toolchain`: ADR wiring, the
      per-ADR tests, size limits, toolchain pin.
   4. `python3 scripts/guardrails/agent-config-check.py .` ([agent-config.md](agent-config.md)).
5. Never skip a hook (`--no-verify`). Fix the cause.

## The two build gates (`xtask`)

1. `cargo xtask verify` (scoped) always runs `fmt --check`. Then:
   1. only docs changed (`*.md`, `docs/`, `LICENSE`): nothing more;
   2. only leaf host crates changed: `clippy` + tests for those crates, plus
      `architecture-tests` always;
   3. a shared no_std crate (`SHARED_CRATES` in `xtask/src/gate.rs`) or a workspace-level file
      (`xtask/`, `.github/`, `Cargo.*`, `rust-toolchain.toml`, `lefthook.yml`, ...): the full
      gate.
2. `cargo xtask ci` (full, authoritative): fmt, clippy (also `--features build` for index and
   artbake), rustdoc `-D warnings` for the data-layer crates, generated-table checks, all host
   tests plus the feature-profile tests, and every `thumbv7em-none-eabihf` cross-build
   (core, artbake, engine, queue, control, dsp, playlist, history, tags, loudness, firmware).
3. Regenerate a table with `cargo xtask gen-<name>-tables`; `ci` fails if a checked-in table
   drifts from its generator.

## CI (GitHub Actions)

1. `CI - Rust` / `gate (full on main · scoped on dev)`: `cargo xtask ci` for PRs into and pushes
   to `main` (docs-only PRs: fmt only); `cargo xtask verify` for other targets.
2. `CI - Guardrails`: commit vectors, PR commits or landed `main` headers, ADR + size + toolchain
   tests, agent-config check. Runs on docs-only changes too.
3. `PR - Title` / `conventional + clean`: the PR title.
4. `CI - Security`: `cargo audit`, `cargo-deny` (`deny.toml`), SBOM.
5. `CI - Actions lockfile`: every action ref is pinned in `.github/workflows/actions.lock`.
   After you add or change an action, run `gh actions-lock` and commit the lockfile.
6. Platform jobs: Windows, Linux audio, macOS audio, iOS, CodeQL, Scorecard.
7. `bench budgets` (`cargo xtask bench-check`) runs for `main` only; never part of `ci`.
8. `cd-release.yml` releases. Do not edit or trigger it for normal work.
9. Required checks on `main`: `gate (...)`, `conventional + clean`, `cargo audit`, `cargo-deny`,
   `SBOM`.

## Done means

1. `cargo xtask verify` (or `cargo xtask ci` for a shared or workspace change) passes locally,
   or you say which part you left to CI and why.
2. The new behaviour has a test; a bug fix has a test that failed before the fix
   ([testing.md](testing.md)).
3. Every required check on the PR is green.
4. Docs, ADRs and `docs/ARCHITECTURE.md` match the change.
