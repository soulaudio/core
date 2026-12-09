# ADR 0003: The reader path never allocates at runtime

- **Status:** Accepted
- **Date:** 2026-12-07
- **Deciders:** project maintainer
- **Enforced by:** `core_io_does_not_allocate` and `index_reader_does_not_allocate` (`crates/architecture-tests/tests/no_alloc.rs`).

## Context

The DAP is an STM32 with no heap worth the name. The kernel tier (T0) is
therefore `no_std` and **no-alloc**: the `.soulidx` reader and the core I/O
plumbing must read a catalog and feed the decoder without ever touching a global
allocator. "It compiles under `no_std`" is necessary but not sufficient, since a
crate can be `no_std` and still allocate through `alloc`. The runtime behaviour
has to be proven, not assumed.

## Decision

The core I/O path and the `.soulidx` `IndexReader` read path **allocate nothing
at runtime**. This is proven by installing a counting global allocator and
asserting the per-thread allocation counter does not move while:

1. core I/O runs (`SliceSource` / `BufReader` reads), and
2. the `IndexReader` read path runs.

Baking (the `build` feature, std) may allocate freely; the invariant is about
the *reader* surface that runs on the device.

## Consequences

**Positive**

- The read path provably runs on a heap-less target; a new allocation on it is a
  loud test failure, not a field crash on the DAP.
- Keeps the kernel honest about the no-alloc claim rather than trusting that
  `no_std` implies it.

**Negative and trade-offs**

- Reader-path code must thread buffers and slices rather than reaching for a
  `Vec`; that constraint is inherent to the target, and the test makes a
  regression immediate.

## Alternatives considered

- **Trust `no_std` plus review.** Rejected: `no_std` + `alloc` still allocates;
  only a runtime probe catches an accidental allocation on the reader path.
- **Only cross-compile for the DAP.** Rejected: the cross-build proves it links,
  not that a given read performs zero allocations; the counting allocator proves
  the behaviour.
