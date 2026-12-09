# ADR 0007: The DAP crates add no new panicking constructs

- **Status:** Accepted
- **Date:** 2026-12-07
- **Deciders:** project maintainer
- **Enforced by:** `production_code_adds_no_new_panicking_constructs` and `no_unfinished_branches_anywhere` (`crates/architecture-tests/tests/panic_budget.rs`).

## Context

On the STM32 DAP there is no unwinder and no operator: a panic is a hard fault,
not a stack trace. Code that runs on the device therefore has to avoid the panic-
prone constructs that are idiomatic elsewhere (`unwrap`, `expect`, indexing that
can be out of range, `todo!` / `unimplemented!`, arithmetic that can overflow in
a panicking build). The goal is a bounded, non-growing panic surface in the
crates the DAP runs, enforced as a budget so the number can only go down.

## Decision

Production code in the DAP-reachable crates **adds no new panicking constructs**:

1. `production_code_adds_no_new_panicking_constructs` scans production code (test
   code stripped) for the forbidden panicking constructs and holds the count to
   the committed budget, so a new `unwrap` / `expect` / panicking macro in a
   DAP crate fails the build.
2. `no_unfinished_branches_anywhere` forbids `todo!` / `unimplemented!` (and the
   like) outright: an unfinished branch must never reach the device.

## Consequences

**Positive**

- The DAP's panic surface is bounded and can only shrink; a casual `unwrap` on a
  hot path is a loud failure citing this ADR, not a field hard-fault.
- Forces the device-reachable code toward `Result` and checked access.

**Negative and trade-offs**

- Device-reachable code is more verbose (explicit error handling instead of
  `unwrap`). The budget mechanism allows the existing, audited panics to remain
  while blocking new ones, so the rule does not demand a big-bang rewrite.

## Alternatives considered

- **`#![deny(clippy::unwrap_used)]` only.** Rejected: clippy lints are per-crate
  and easy to `allow`; a workspace-walking budget that counts and pins the total
  is harder to erode and covers the macros clippy does not.
- **No rule, rely on review.** Rejected: a single missed `unwrap` on the device
  is a hard fault with no diagnostics; the cost of catching it late is too high.
