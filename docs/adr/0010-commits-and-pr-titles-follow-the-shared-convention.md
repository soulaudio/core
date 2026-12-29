# ADR 0010: Commits and PR titles follow the shared convention

- **Status:** Accepted
- **Date:** 2026-12-28
- **Deciders:** project maintainer
- **Enforced by:** `adr_0010_the_checker_passes_every_shared_vector`, `adr_0010_hooks_and_ci_run_the_checker` (`crates/architecture-tests/tests/adr_0010_commit_convention.rs`).

## Context

The repo squash-merges, so a PR title becomes the commit on `main`. The
maintainers use one commit convention across all their repositories, so that
history, changelogs and tooling read the same everywhere. The older local
checker had its own type list and banned the bare word "AI" in subjects; it
disagreed with the shared rule set.

## Decision

1. Commit headers are `<type>(<scope>)!: <subject>`, max 100 characters, with
   the shared type list. Subject: no final `.`, not all upper case.
2. One blank line before the body. No AI attribution (no AI `Co-Authored-By`,
   no "Generated with" line). Human co-authors are fine.
3. A PR title is a valid header, max 90 characters. A trailing issue key
   ` (KEY-12)` is optional here: this is a public repo and outside contributors
   have no key.
4. `xtask/src/commit_msg.rs` is the checker. It passes every case in
   `docs/guardrails/commit-vectors.json`, the shared contract (53 cases).
5. The `commit-msg` hook checks each message. CI checks the PR title, every
   PR commit (merge-base..HEAD) and every header that lands on `main`.

## Consequences

- One checker for hooks and CI, pure Rust, same result on every OS.
- `commit-vectors.json` is a copy of the shared file with two example values
  (a URL and a co-author address) replaced by `example.com` values, because
  this repo is public. The cases and their meaning are unchanged.
- Changing the rules means changing the shared vectors first.

## Alternatives considered

- commitlint: needs Node in a Rust-only repo.
- Keep the old checker: it rejects valid shared headers (`deps:`, human
  co-authors) and would drift further.
