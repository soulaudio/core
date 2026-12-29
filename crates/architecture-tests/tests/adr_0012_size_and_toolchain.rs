//! ADR 0012: size limits (with a shrink-only baseline) and the toolchain pin.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const CODE_LIMIT: usize = 400;
const AGENTS_LIMIT: usize = 40;
const GUARDRAIL_LIMIT: usize = 150;
const CODE_EXT: &[&str] = &[
    "rs", "py", "sh", "c", "cpp", "h", "toml", "yml", "yaml", "ps1",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel))
        .unwrap_or_else(|e| panic!("ADR 0012: read {rel}: {e}"))
}

fn tracked_files() -> Vec<String> {
    let out = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root())
        .output()
        .expect("ADR 0012: the size check needs git");
    assert!(out.status.success(), "ADR 0012: git ls-files failed");
    String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn baseline() -> BTreeMap<String, usize> {
    let v: serde_json::Value = serde_json::from_str(&read("docs/guardrails/size-baseline.json"))
        .expect("ADR 0012: size-baseline.json is JSON");
    v["files"]
        .as_object()
        .expect("ADR 0012: size-baseline.json has a `files` object")
        .iter()
        .map(|(k, n)| {
            (
                k.clone(),
                n.as_u64().expect("ADR 0012: a line count") as usize,
            )
        })
        .collect()
}

#[test]
fn adr_0012_code_files_fit_or_only_shrink() {
    let base = baseline();
    let mut problems = Vec::new();
    let mut seen = BTreeMap::new();
    for f in tracked_files() {
        let ext = f.rsplit('.').next().unwrap_or("");
        if !CODE_EXT.contains(&ext) {
            continue;
        }
        // Deleted in the work tree (not yet committed) or not UTF-8: skip.
        let Ok(text) = std::fs::read_to_string(root().join(&f)) else {
            continue;
        };
        if text.starts_with("// @generated") {
            continue;
        }
        let n = text.lines().count();
        seen.insert(f.clone(), n);
        match base.get(&f) {
            Some(&max) if n > max => {
                problems.push(format!("{f}: {n} lines, baseline {max} (may only shrink)"))
            }
            None if n > CODE_LIMIT => problems.push(format!("{f}: {n} lines (max {CODE_LIMIT})")),
            _ => {}
        }
    }
    for f in base.keys() {
        match seen.get(f) {
            None => problems.push(format!("{f}: in the baseline but gone; remove the entry")),
            Some(&n) if n <= CODE_LIMIT => problems.push(format!(
                "{f}: now {n} lines, fits; remove the baseline entry"
            )),
            _ => {}
        }
    }
    assert!(
        problems.is_empty(),
        "ADR 0012: size limits (docs/guardrails/size-baseline.json):\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn adr_0012_router_and_guardrail_docs_fit() {
    let mut problems = Vec::new();
    let agents = read("AGENTS.md").lines().count();
    if agents > AGENTS_LIMIT {
        problems.push(format!("AGENTS.md: {agents} lines (max {AGENTS_LIMIT})"));
    }
    let dir = root().join("docs/guardrails");
    for e in std::fs::read_dir(&dir)
        .expect("ADR 0012: docs/guardrails exists")
        .flatten()
    {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) == Some("md") {
            let n = std::fs::read_to_string(&p).unwrap().lines().count();
            if n > GUARDRAIL_LIMIT {
                problems.push(format!(
                    "{}: {n} lines (max {GUARDRAIL_LIMIT})",
                    p.display()
                ));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "ADR 0012: doc size limits:\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn adr_0012_the_toolchain_is_pinned_exactly() {
    let toolchain = read("rust-toolchain.toml");
    let channel = toolchain
        .lines()
        .find_map(|l| l.trim().strip_prefix("channel = "))
        .map(|v| v.trim_matches('"'))
        .unwrap_or("");
    let parts: Vec<&str> = channel.split('.').collect();
    assert!(
        parts.len() == 3
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())),
        "ADR 0012: rust-toolchain.toml must pin an exact X.Y.Z channel, found {channel:?}"
    );
    let mut problems = Vec::new();
    let dir = root().join(".github/workflows");
    for e in std::fs::read_dir(&dir)
        .expect("ADR 0012: .github/workflows")
        .flatten()
    {
        let name = e.file_name().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(e.path()).unwrap_or_default();
        for bad in [
            "dtolnay/rust-toolchain",
            "rustup toolchain install",
            "rustup default",
        ] {
            if text.contains(bad) {
                problems.push(format!("{name}: `{bad}` selects another toolchain"));
            }
        }
        // `cargo +nightly ...` (but not prose like "cargo + rustup").
        let plus_toolchain = text.match_indices("cargo +").any(|(i, m)| {
            text[i + m.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
        });
        if plus_toolchain {
            problems.push(format!(
                "{name}: `cargo +<toolchain>` selects another toolchain"
            ));
        }
        // The RustSec audit runs a prebuilt binary on `stable` (see that file).
        if text.contains("RUSTUP_TOOLCHAIN") && name != "ci-security.yml" {
            problems.push(format!("{name}: RUSTUP_TOOLCHAIN overrides the pin"));
        }
    }
    assert!(
        problems.is_empty(),
        "ADR 0012: the toolchain pin:\n  {}",
        problems.join("\n  ")
    );
}
