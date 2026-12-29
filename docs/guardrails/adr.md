# ADRs and architecture tests

Full contract: [docs/adr/README.md](../adr/README.md). Architecture: `docs/ARCHITECTURE.md`.

## Before you change architecture

1. Read `docs/ARCHITECTURE.md` §2 (decisions) and §3 (tiers), and the relevant `docs/adr/*.md`.
2. Change process (ARCHITECTURE.md §10): discuss, edit §2/§3 and the spec, update the
   architecture tests, and only then change code.
3. A PR that changes tiers, ports or the `.soulidx` format without touching
   `docs/ARCHITECTURE.md` and `tiers.rs` / `layering.rs` is wrong by construction.

## Writing an ADR

1. File: `docs/adr/NNNN-kebab-case-title.md`, next free number.
2. Line 1: `# ADR NNNN: Title`. Line 2: blank. **Line 3: `- **Status:** Proposed | Accepted |
   Deprecated | Superseded by ADR MMMM`.** Then `Date`, `Deciders`, `Enforced by`.
3. Sections: Context, Decision, Consequences, Alternatives considered.
4. `Enforced by` names the test function(s) in backticks, or says `review only`.
5. Add the ADR to the index table in `docs/adr/README.md` in the same change.
6. Superseding keeps the old file; set its status to `Superseded by ADR MMMM`.

## Testing an ADR

1. Every Accepted ADR is enforced by a test, added or changed in the same change as the ADR.
2. From ADR 0010 on, each ADR has its own file:
   `crates/architecture-tests/tests/adr_NNNN_<topic>.rs`, with test names starting
   `adr_NNNN_`. ADRs 0001-0009 keep their topic files (`layering.rs`, `tiers.rs`,
   `no_alloc.rs`, `sealed_*.rs`, `signal_integrity.rs`, `extension_lists.rs`,
   `panic_budget.rs`, `doc_claims.rs`, `crate_layout.rs`).
3. Every architecture test's failure message cites `ADR NNNN`, so a failure points at the reason.
4. The coverage gate is `crates/architecture-tests/tests/adr.rs`. It fails when:
   1. a test cites an ADR that has no file;
   2. an Accepted ADR names a test that does not exist, or names none;
   3. no test cites an Accepted ADR back;
   4. line 3 of an ADR is not a valid Status line;
   5. the README index misses an ADR or links a missing file;
   6. an architecture test is empty or `#[ignore]`d.
5. Run them: `cargo test -p architecture-tests` (all), or the guardrail subset in
   [gates.md](gates.md).

## Current ADRs

1. 0001 dependencies flow downward; every crate is tier-classified.
2. 0002 the shared layer stays dependency-lean; the index only through the repository.
3. 0003 the reader path never allocates.
4. 0004 each capability is sealed to one crate.
5. 0005 a bypassed stage is bit-exact identity; EQ is deterministic.
6. 0006 the format decider accepts every decoded format.
7. 0007 the DAP crates add no new panics.
8. 0008 spec docs are machine-checked against the code.
9. 0009 crate directories mirror package names.
10. 0010 commits and PR titles follow the shared convention.
11. 0011 agent config lives in the repo.
12. 0012 size limits and the toolchain pin are gates.
