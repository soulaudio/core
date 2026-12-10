# ADR 0009: Crate directories mirror package names

- **Status:** Accepted
- **Date:** 2026-12-10
- **Deciders:** project maintainer
- **Enforced by:** `crate_directory_matches_package_name` (`crates/architecture-tests/tests/crate_layout.rs`).

## Context

Inside this repository the `soul-audio-` prefix on a crate's *directory* is
redundant: everything under `crates/` is soul-audio. So the directories are the
short form (`crates/queue`, `crates/core`) while the package `name` keeps the
prefix (`soul-audio-queue`, `soul-audio-core`) for crates.io namespacing and
unambiguous `use` paths in consumers.

That split only works if the relationship is exact and stable, because tooling
maps a crate's directory to its package and back:

- the gate's file-to-crate scope classifier (`xtask/src/gate.rs`) turns a
  changed `crates/<dir>/...` path into the package `soul-audio-<dir>`;
- `panic_budget.rs` keys each crate's panic budget by its directory;
- test fixtures join `crates/<dir>/testdata` paths.

When the directories were first shortened, three such mappings broke at once
(one silently): each had baked in the assumption that a crate's directory equals
its package name. A convention nobody checks is one that drifts, so this is
recorded as a decision and machine-checked.

## Decision

Every workspace member under `crates/` is the package `soul-audio-<directory>`.
`architecture-tests` and `xtask` are the only members whose directory equals
their (unprefixed) package name; both are tooling, not shipped crates.

Checked against the resolved workspace (`cargo_metadata`): for each member,
either it is one of those two tools with a matching bare name, or its package
name is exactly `soul-audio-` followed by its directory name.

## Consequences

- Tooling may derive a package name from a directory (and the reverse) instead of
  hardcoding either. The gate relies on this to scope correctly.
- Adding a crate, or renaming a directory without renaming the package to match
  (or vice versa), fails the gate immediately with a pointer here, rather than
  surfacing later as a stale path or a `cargo -p <name>` that does not resolve.
- Reintroducing a `crates/soul-audio-<x>` directory also fails, keeping the
  short-directory layout from regressing.
