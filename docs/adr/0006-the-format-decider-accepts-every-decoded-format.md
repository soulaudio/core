# ADR 0006: The format-decider accepts every format the workspace decodes

- **Status:** Accepted
- **Date:** 2026-12-07
- **Deciders:** project maintainer
- **Enforced by:** `every_fixture_format_is_scannable` and `the_parser_and_fixture_scan_find_what_they_claim` (`crates/architecture-tests/tests/extension_lists.rs`).

## Context

Two places independently decide "what is an audio file": the decoder layer (what
the workspace can actually decode) and the importer / scanner (which files a user
is shown and allowed to add). If those two lists drift apart, the result is a
silent, confusing bug: the workspace gains the ability to decode a format but the
scanner never offers it, or the scanner offers a format nothing can play. Either
way the two must agree, and a committed test fixture exists for each supported
format so the claim is grounded in a real file.

## Decision

The crate that decides which files a user sees must accept **every** format the
workspace decodes:

1. **Every fixture format is scannable** (`every_fixture_format_is_scannable`):
   for each committed audio fixture, the scanner accepts its extension.
2. **The parser and the fixture scan find what they claim**
   (`the_parser_and_fixture_scan_find_what_they_claim`): the supported-extension
   list the test parses and the set discovered by scanning the fixtures match, so
   neither the list nor the fixtures can silently fall out of sync.

## Consequences

**Positive**

- Adding a decoder without teaching the scanner (or vice versa) fails CI with
  this ADR named, instead of shipping a format users cannot reach or a listed
  format that cannot play.
- The supported set stays grounded in committed fixtures, not a hand-maintained
  list that rots.

**Negative and trade-offs**

- A new supported format requires both a committed fixture and the scanner
  update; that coupling is deliberate, since it is exactly the drift being
  prevented.

## Alternatives considered

- **One hand-maintained extension list, documented.** Rejected: the two
  concerns (decode vs. show-to-user) live in different crates and drift; the test
  reconciles them against real fixtures.
- **No fixtures, just string lists.** Rejected: a string list can claim support
  for a format no committed file exercises; fixtures keep the claim honest.
