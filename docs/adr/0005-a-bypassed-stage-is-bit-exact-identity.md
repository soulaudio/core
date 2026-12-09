# ADR 0005: A bypassed audio stage is bit-exact identity; EQ is deterministic

- **Status:** Accepted
- **Date:** 2026-12-07
- **Deciders:** project maintainer
- **Enforced by:** `a_disabled_equalizer_is_bit_exact_identity`, `an_enabled_but_fully_bypassed_equalizer_is_bit_exact_identity`, `an_inactive_chain_is_identity_even_just_inside_the_tolerance`, and `an_inactive_deck_dsp_chain_is_identity_and_an_active_one_is_declared` (`crates/architecture-tests/tests/signal_integrity.rs`).

## Context

Soul Audio makes an audiophile claim: it does not touch the signal unless you
ask it to. For that claim to be true (not merely approximately true), a stage
that is disabled, or enabled but fully bypassed, or inactive within tolerance,
must be a **true identity**, sample for sample, not a near-identity that
introduces rounding, dither, or a gain of 0.999. A DSP chain that reports itself
inactive must pass the signal through unchanged, and when active must declare so.

These are fitness functions: they encode the product promise as a gate, so a
refactor that quietly makes "bypass" a lossy path fails CI instead of shipping.

## Decision

Bypass is **bit-exact identity**, and EQ behaviour is deterministic:

1. A **disabled** equalizer is a bit-exact identity over a test signal.
2. An **enabled but fully bypassed** equalizer is a bit-exact identity.
3. An **inactive chain** is identity even when parameters sit just inside the
   active/inactive tolerance.
4. An **inactive deck DSP chain** is identity, and an **active** one is declared
   active (the chain reports its own state truthfully).

Equality is asserted sample-for-sample (bit-identical), not within an epsilon.

## Consequences

**Positive**

- The "we do not alter the signal unless asked" promise is machine-verified; a
  stage that silently becomes lossy is a loud failure citing this ADR.
- The desktop preview and the DAP play the same samples for a bypassed chain.

**Negative and trade-offs**

- Bypass paths must be written as genuine pass-throughs, not "apply a unity
  transform"; the tests forbid the easy-but-lossy shortcut.

## Alternatives considered

- **Assert within a tolerance.** Rejected: a tolerance is exactly how a
  near-identity (dither, 0.999 gain) sneaks in; bit-exactness is the claim.
- **Trust that bypass is bypass.** Rejected: it is easy to route a "bypassed"
  signal through a transform that is identity only in theory; the test proves it
  in practice.
