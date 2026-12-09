# ADR 0002: The shared layer stays dependency-lean; the index is reached only through the repository

- **Status:** Accepted
- **Date:** 2026-12-07
- **Deciders:** project maintainer
- **Enforced by:** `core_only_depends_on_allowlist`, `catalog_stays_lean`, `index_sits_on_core_and_catalog_only`, `shells_depend_on_core_not_the_reverse`, and `index_is_only_reached_through_the_repository_or_internal_bakers` (`crates/architecture-tests/tests/layering.rs`).

## Context

Tier classification (ADR 0001) keeps edges flowing downward, but it does not by
itself keep the *shared* crates lean. `soul-audio-core`, `soul-audio-catalog`,
and `soul-audio-index` have to stay platform-agnostic and minimal so they build
for the DAP and stay reusable; a stray convenience dependency in core is a slow
way to lose that.

Separately, the card index (`soul-audio-index`) is a low-level reader. Reaching
it directly from a shell or adapter bypasses the sanctioned read path (the
repository and the internal bakers), which is where identity, caching, and the
aggregate live (see ADR 0004).

## Decision

The shared layer is held to exact dependency allowlists, and the index is
reached only through its sanctioned callers. Checked against the resolved graph
(`cargo_metadata`):

1. **`soul-audio-core` depends only on its allowlist**; **`soul-audio-catalog`
   stays lean**; **`soul-audio-index` sits on core and catalog only** and its
   default (reader) surface carries no art/build dependencies.
2. **Shells depend on core, not the reverse** (core never depends on the shared
   data layer above it).
3. **The index is only reached through the repository or internal bakers**
   (`index_is_only_reached_through_the_repository_or_internal_bakers`): no other
   crate takes a direct dependency on `soul-audio-index`'s reader to go around
   the repository.

## Consequences

**Positive**

- The shared crates stay small enough to build for the DAP and reusable across
  the three bodies.
- There is one sanctioned path to the index, so identity and caching cannot be
  silently bypassed by a direct reader dependency.

**Negative and trade-offs**

- The allowlists are explicit: a genuinely needed new dependency in core or
  catalog is a deliberate edit to `layering.rs`, reviewed as an architecture
  change (ARCHITECTURE.md §10), not a casual `cargo add`.

## Alternatives considered

- **Allow any crate to depend on the index reader.** Rejected: it reopens the
  bypass that ADR 0004 and the repository exist to close.
- **Keep the lean rule as a convention.** Rejected: dependency creep is exactly
  the kind of drift a graph assertion catches cheaply and review misses.
