# ADR 0012: Size limits and the toolchain pin are gates

- **Status:** Accepted
- **Date:** 2026-12-28
- **Deciders:** project maintainer
- **Enforced by:** `adr_0012_code_files_fit_or_only_shrink`, `adr_0012_router_and_guardrail_docs_fit`, `adr_0012_the_toolchain_is_pinned_exactly` (`crates/architecture-tests/tests/adr_0012_size_and_toolchain.rs`).

## Context

Long files are hard to review and hard for agents to read in one pass. A
floating toolchain once let CI's newer clippy flag lints that local builds
never saw (see `rust-toolchain.toml`).

## Decision

1. A tracked code file (`.rs .py .sh .c .cpp .h .toml .yml .yaml .ps1`) has max
   400 lines. Generated files (first line starts with `// @generated`) are
   exempt.
2. `docs/guardrails/size-baseline.json` lists the files that were over the
   limit when this ADR landed, with their line count. A listed file may only
   shrink. When it fits, or is deleted, its entry must go.
3. `AGENTS.md` has max 40 lines; each `docs/guardrails/*.md` max 150.
4. `rust-toolchain.toml` pins an exact `X.Y.Z` channel. Workflows do not
   install or select another toolchain, except the RustSec audit job, which
   runs a prebuilt binary on `stable` (documented in `ci-security.yml`).

## Consequences

- New code is split before it grows past 400 lines; old large files get no
  larger.
- A toolchain bump is one explicit change to `rust-toolchain.toml`.

## Alternatives considered

- A lint for function length only: does not keep files readable.
- Exempting tests: test files are read as often as code.
