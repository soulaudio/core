# ADR 0008: Specification docs are machine-checked against the code

- **Status:** Accepted
- **Date:** 2026-12-07
- **Deciders:** project maintainer
- **Enforced by:** `the_architecture_doc_states_the_current_index_format_version`, `the_architecture_doc_points_at_a_spec_that_exists`, `every_container_open_handles_is_in_the_readme_table`, and `the_readme_discloses_the_aac_feature_gate` (`crates/architecture-tests/tests/doc_claims.rs`).

## Context

ARCHITECTURE.md declares itself the committed single source of truth, and the
README documents the supported containers and the AAC feature gate. Documentation
that is treated as a specification rots the moment code moves unless something
checks it. A stale `.soulidx` version number in the architecture doc, a dead spec
link, a container the code opens but the README omits, or an undocumented AAC gate
are all small drifts that erode trust in the docs being authoritative.

## Decision

The docs that are specifications must agree with the code they specify, checked
by `doc_claims.rs`:

1. **ARCHITECTURE.md states the current index format version**
   (`the_architecture_doc_states_the_current_index_format_version`): the version
   named in the doc matches the code's actual `.soulidx` version.
2. **ARCHITECTURE.md's spec links resolve**
   (`the_architecture_doc_points_at_a_spec_that_exists`): a referenced spec file
   exists.
3. **Every container the code opens is in the README table**
   (`every_container_open_handles_is_in_the_readme_table`).
4. **The README discloses the AAC feature gate**
   (`the_readme_discloses_the_aac_feature_gate`).

## Consequences

**Positive**

- The authoritative docs cannot silently drift from the code: a version bump, a
  new container, or a moved spec that is not reflected in the docs fails CI with
  this ADR named.
- Keeps ARCHITECTURE.md trustworthy as the single source of truth it claims to
  be (ARCHITECTURE.md §10).

**Negative and trade-offs**

- A code change that moves one of these facts must update the doc in the same PR.
  That coupling is the intent: the doc is a specification, not a loose note.

## Alternatives considered

- **Treat the docs as best-effort prose.** Rejected: ARCHITECTURE.md is declared
  normative; a normative doc that drifts is worse than none.
- **Generate the docs from code.** Rejected as heavier than warranted here; the
  facts are few and a handful of assertions keep the hand-written docs honest
  without a generation pipeline.
