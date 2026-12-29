//! ADR 0010: commits and PR titles follow the shared convention.
//!
//! The checker itself is `xtask/src/commit_msg.rs`; it is compiled into this
//! test too, so the shared vectors run as part of the architecture suite.

use std::path::{Path, PathBuf};

#[path = "../../../xtask/src/commit_msg.rs"]
#[allow(dead_code)]
mod commit_msg;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel))
        .unwrap_or_else(|e| panic!("ADR 0010: read {rel}: {e}"))
}

#[test]
fn adr_0010_the_checker_passes_every_shared_vector() {
    let path = root().join("docs/guardrails/commit-vectors.json");
    let (ok, total, fails) = commit_msg::run_vectors(&path).expect("ADR 0010: read the vectors");
    assert!(
        fails.is_empty() && total == 53,
        "ADR 0010: the commit checker must pass all 53 shared cases, got {ok}/{total}:\n{}",
        fails.join("\n")
    );
}

#[test]
fn adr_0010_hooks_and_ci_run_the_checker() {
    let lefthook = read("lefthook.yml");
    let title = read(".github/workflows/pr-title.yml");
    let guard = read(".github/workflows/ci-guardrails.yml");
    let wired = [
        (
            lefthook.contains("cargo xtask check-commit-msg {1}"),
            "lefthook commit-msg",
        ),
        (
            lefthook.contains("cargo xtask commit-vectors"),
            "lefthook pre-push vectors",
        ),
        (title.contains("cargo xtask check-pr-title"), "pr-title.yml"),
        (
            guard.contains("cargo xtask check-commits"),
            "ci-guardrails.yml PR commits",
        ),
        (
            guard.contains("cargo xtask check-main"),
            "ci-guardrails.yml main headers",
        ),
        (
            guard.contains("cargo xtask commit-vectors"),
            "ci-guardrails.yml vectors",
        ),
    ];
    let missing: Vec<&str> = wired
        .iter()
        .filter(|(ok, _)| !ok)
        .map(|(_, w)| *w)
        .collect();
    assert!(
        missing.is_empty(),
        "ADR 0010: the commit checker is not wired into: {missing:?}"
    );
}
