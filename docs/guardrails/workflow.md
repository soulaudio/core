# Workflow — issues, branches, commits, PRs

## Issues

1. Maintainers track their work in the maintainers' tracker. GitHub issues on this repo are for
   bug reports and feature requests (use the issue templates).
2. Security issues: never a public issue. See `SECURITY.md`.
3. A change that spans this repo and `soulaudio/player`: file the implementation issue here and
   the integration issue there, and cross-link them (`CONTRIBUTING.md`).

## Branches

1. Never commit to `main`. Branch first.
2. Branch from `origin/main`, not from a local `main`: `git fetch` and
   `git checkout -b <type>/<slug> origin/main` (maintainers may use `<key>-<n>-<slug>`).
3. Do not force-push a shared branch. Prefer a WIP commit over a bare `git stash`.

## Commits

The rules are the maintainers' shared commit convention, based on Conventional Commits 1.0.0.
Decision: [ADR 0010](../adr/0010-commits-and-pr-titles-follow-the-shared-convention.md).

1. Header `<type>(<scope>)!: <subject>`, max 100 characters.
2. Types: `feat fix perf refactor docs test build ci chore revert style deps release ops content
   ux seo`.
3. Scope is optional and lower case: `a-z 0-9 . _ / , -`. Several scopes: `fix(tags,import): ...`.
4. `!` before the colon (or a `BREAKING CHANGE:` footer) marks a breaking change.
5. The subject is not empty, has no final `.`, and is not ALL CAPS. Any other case is fine, so
   `AIFF`, `ALAC` or `DSD` may come first. Write it in the imperative ("add", not "added").
6. One blank line before the body. Body lines have no length limit (logs and URLs are fine).
7. An issue key goes in a footer when there is one: `Refs: KEY-12`.
8. **No AI attribution.** No `Co-Authored-By:` naming an AI tool, no "Generated with ..." line.
   Co-author lines for real people are fine.
9. Always valid: git's own `Merge ...` and `Revert "..."`, and `fixup!` / `squash!` commits.
10. One logical change per commit. Never `--no-verify`.

## Pull requests

1. The PR title is a valid commit header (above), max 90 characters, so the squash commit
   (`<title> (#<n>)`) stays within 100.
2. A trailing issue key in parentheses is optional: `feat(index): add segments (KEY-12)`.
   Outside contributors leave it out. CI runs the title check with `KEY_OPTIONAL=1`.
3. Write the body as short numbered points: Context, Change, Proof (commands and results), Not
   done. Fill in `.github/pull_request_template.md`.
4. Before you ask for a merge: `git diff --stat origin/main...HEAD` shows only the intended
   files, and every required check is green ([gates.md](gates.md)).
5. **Merge by squash only.** The commit on `main` is `<PR title> (#<n>)`.
6. A person merges. Agents never merge.

## How the convention is checked

1. `xtask/src/commit_msg.rs` is the one checker (pure Rust, same result on every OS).
2. `commit-msg` hook: `cargo xtask check-commit-msg <file>`.
3. CI `PR - Title`: `cargo xtask check-pr-title "<title>"` (required check
   `conventional + clean`).
4. CI `CI - Guardrails`: every PR commit (`cargo xtask check-commits origin/main..HEAD`), and
   every header that lands on `main` (`cargo xtask check-main <before>..HEAD`).
5. `docs/guardrails/commit-vectors.json` holds the 53 shared cases. The checker must accept
   every `valid` case and reject every `invalid` one: `cargo xtask commit-vectors` (pre-push +
   CI) and ADR 0010's test. The file is a byte-identical copy of the maintainers' shared
   contract. Do not edit it here; re-copy it when the shared file changes.
