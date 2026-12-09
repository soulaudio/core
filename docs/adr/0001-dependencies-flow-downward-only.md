# ADR 0001: Dependencies flow downward only; every crate is tier-classified

- **Status:** Accepted
- **Date:** 2026-12-07
- **Deciders:** project maintainer
- **Enforced by:** `every_crate_is_classified`, `dependencies_flow_downward_only`, and `nothing_depends_on_the_tests_crate` (`crates/architecture-tests/tests/tiers.rs`).

## Context

Soul Audio is one `no_std` brain consumed by three bodies (desktop app, e-ink
DAP, server). The organizing principle (ARCHITECTURE.md §1) is that the build
target is the arbiter: if code compiles under `no_std` + no-alloc +
`forbid(unsafe)` + `thumbv7em-none-eabihf`, it belongs in the shared layer;
if it cannot, it is by definition a platform adapter.

That only holds if the dependency graph respects the tiers (ARCHITECTURE.md §3):
kernel (T0), no_std+alloc (T1), firmware, std-adapter, tests. A single upward
edge (a kernel crate reaching for a std adapter, or a no_std tier pulling a
std-only dependency) silently breaks the DAP build and dissolves the layering.

## Decision

Dependencies flow **downward only**: a crate may depend on its own tier or lower,
never higher. Concretely, and checked against the resolved graph
(`cargo_metadata`):

1. **Every workspace crate is classified** in the tier manifest
   (`tiers.rs`); an unclassified crate fails the build. Planned crates are
   reserved in the manifest so a new crate can only land in its documented tier.
2. **Edges flow downward.** Kernel normal-deps are allowlisted to
   `{embedded-io}` and lower; no_std tiers carry no std-only dependency; the
   firmware binary never depends on a std adapter.
3. **Nothing depends on the `architecture-tests` crate** (it is the guardrail,
   not a dependency).

The compile-time half (that T0/T1 actually build `no_std` for the DAP) is the
`thumbv7em-none-eabihf --no-default-features` cross-build in the xtask gate;
this ADR's tests are the dependency-graph half.

## Consequences

**Positive**

- The DAP build cannot be broken by an accidental upward or std dependency; it
  fails CI at the graph level before the cross-build.
- Crate placement is a test result, not a matter of taste.

**Negative and trade-offs**

- A new crate must be added to the manifest before it builds, and a dependency
  that would cross a tier forces an explicit adapter rather than a quick import.
  That friction is the point.

## Alternatives considered

- **Rely on the cross-build alone.** Rejected: it catches a broken `no_std` but
  not an upward edge between two std-capable tiers, and it fails later and more
  cryptically than a graph assertion naming the offending edge.
- **Document the tiers without enforcing them.** Rejected: ARCHITECTURE.md §10
  makes the test the guardrail precisely because documentation alone drifts.
