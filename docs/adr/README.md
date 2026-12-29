# Architecture Decision Records

This directory holds Soul Audio's Architecture Decision Records (ADRs): one file
per settled, load-bearing decision about how the workspace is structured.

[docs/ARCHITECTURE.md](../ARCHITECTURE.md) remains the committed, single-source-
of-truth description of the whole architecture (its §2 lists the committed
decisions, §3 the tier model, §7 the invariant-to-test table). The ADRs are the
per-decision depth behind it, each pinned to the architecture test that enforces
it. When the two disagree, that is a bug to reconcile, not a drift to accept.

## Format

Each ADR is `NNNN-kebab-case-title.md` with a zero-padded, increasing number,
following the Nygard template:

```
# ADR NNNN: Title

- **Status:** Proposed | Accepted | Superseded by ADR MMMM
- **Date:** YYYY-MM-DD
- **Deciders:** who
- **Enforced by:** the test(s) that mechanically check this, or `review only`

## Context
## Decision
## Consequences
## Alternatives considered
```

## The enforcement contract

The architecture is machine-enforced (ARCHITECTURE.md §7); the ADRs are wired to
that enforcement in both directions, and a meta-test keeps the wiring honest:

1. Every ADR names its enforcing test(s) in its **Enforced by** line (by
   function name, in backticks). A decision that genuinely cannot be checked by a
   machine says `review only`.
2. Every architecture test points back at its ADR: its failure (panic / assert)
   message carries the `ADR NNNN` id, so a developer who trips it is sent to the
   rationale.
3. The meta-test `every_adr_is_backed_and_every_citation_resolves`
   (`crates/architecture-tests/tests/adr.rs`) fails the build if that drifts: a
   cited `ADR NNNN` with no file, an Accepted ADR whose named test does not
   exist, or an Accepted ADR no test cites back.
4. The same file also checks that line 3 of every ADR is a valid `Status`
   line, that the index below lists every ADR, and that no architecture test
   is empty or `#[ignore]`d.
5. ADRs added with the repo standard (0010 onward) each have their own test
   file, `crates/architecture-tests/tests/adr_NNNN_<topic>.rs`. ADRs 0001-0009
   keep their topic files (`layering.rs`, `tiers.rs`, ...), named in their
   **Enforced by** line.

## Adding or changing an ADR

Per ARCHITECTURE.md §10, changing the architecture means editing §2/§3 of that
document and the enforcing test first. Recording that decision here is the same
act: copy the template, take the next number, name the enforcing test in
**Enforced by**, and add the `ADR NNNN` citation to that test's failure message.
The meta-test rejects a half-wired ADR. Superseding keeps the old file (status
`Superseded by ADR MMMM`).

## Index

| ADR | Title | Status |
| --- | --- | --- |
| [0001](0001-dependencies-flow-downward-only.md) | Dependencies flow downward only; every crate is tier-classified | Accepted |
| [0002](0002-the-shared-layer-stays-dependency-lean.md) | The shared layer stays dependency-lean; the index is reached only through the repository | Accepted |
| [0003](0003-the-reader-path-never-allocates.md) | The reader path never allocates at runtime | Accepted |
| [0004](0004-each-capability-is-sealed-to-one-crate.md) | Each capability is sealed to one sanctioned crate | Accepted |
| [0005](0005-a-bypassed-stage-is-bit-exact-identity.md) | A bypassed audio stage is bit-exact identity; EQ is deterministic | Accepted |
| [0006](0006-the-format-decider-accepts-every-decoded-format.md) | The format-decider accepts every format the workspace decodes | Accepted |
| [0007](0007-dap-crates-add-no-new-panics.md) | The DAP crates add no new panicking constructs | Accepted |
| [0008](0008-spec-docs-are-machine-checked.md) | Specification docs are machine-checked against the code | Accepted |
| [0009](0009-crate-directories-mirror-package-names.md) | Crate directories mirror package names | Accepted |
| [0010](0010-commits-and-pr-titles-follow-the-shared-convention.md) | Commits and PR titles follow the shared convention | Accepted |
| [0011](0011-agent-config-lives-in-the-repo.md) | Agent config lives in the repo | Accepted |
| [0012](0012-size-limits-and-the-toolchain-pin-are-gates.md) | Size limits and the toolchain pin are gates | Accepted |
