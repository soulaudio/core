//! META: keep the ADRs and the architecture tests in lockstep.
//!
//! Every architecture test cites its decision record with an `ADR NNNN` token in its failure
//! message, and every record under `docs/adr` names (in its `Enforced by` line) the test that
//! enforces it. This meta-test fails the build if that wiring drifts: a cited `ADR NNNN` with no
//! file, an Accepted ADR whose named test does not exist, or an Accepted ADR that no test cites
//! back. It is the "every ADR is properly tested" guard. See `docs/adr/README.md`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The workspace root: this crate lives at `crates/architecture-tests`.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/architecture-tests has a workspace root two levels up")
        .to_path_buf()
}

/// Append every `.rs` file under `dir` (recursively) to `out`.
fn collect_rs(dir: &Path, out: &mut String) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            if let Ok(text) = std::fs::read_to_string(&path) {
                out.push('\n');
                out.push_str(&text);
            }
        }
    }
}

/// The substrings between backticks on `line`, in order.
fn backtick_tokens(line: &str) -> Vec<String> {
    line.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// Whether `t` reads as a plain snake_case function name (not a path or short word).
fn looks_like_fn_name(t: &str) -> bool {
    t.contains('_')
        && t.starts_with(|c: char| c.is_ascii_lowercase())
        && t.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Every `ADR NNNN` (exactly four digits) id referenced in `corpus`.
fn cited_adr_numbers(corpus: &str) -> BTreeSet<u32> {
    let bytes = corpus.as_bytes();
    let needle = b"ADR ";
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i + needle.len() + 4 <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let digits = &bytes[i + needle.len()..i + needle.len() + 4];
            let next = bytes.get(i + needle.len() + 4);
            if digits.iter().all(u8::is_ascii_digit) && !next.is_some_and(u8::is_ascii_digit) {
                out.insert(std::str::from_utf8(digits).unwrap().parse().unwrap());
            }
        }
        i += 1;
    }
    out
}

#[test]
fn every_adr_is_backed_and_every_citation_resolves() {
    let root = workspace_root();
    let adr_dir = root.join("docs").join("adr");
    assert!(
        adr_dir.is_dir(),
        "docs/adr is missing: the ADR corpus must live there (see docs/adr/README.md)"
    );

    struct Adr {
        num: u32,
        status: String,
        enforced_by: String,
    }
    let mut adrs: Vec<Adr> = Vec::new();
    let mut file_numbers = BTreeSet::new();
    for entry in std::fs::read_dir(&adr_dir)
        .expect("read docs/adr")
        .flatten()
    {
        let path = entry.path();
        let is_md = path.extension().and_then(|e| e.to_str()) == Some("md");
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        // Only `NNNN-*.md` files are ADRs; README.md and anything else is skipped.
        let num_str: String = stem.chars().take_while(char::is_ascii_digit).collect();
        if !is_md || num_str.len() != 4 {
            continue;
        }
        let num: u32 = num_str.parse().unwrap();
        assert!(file_numbers.insert(num), "duplicate ADR number {num:04}");
        let text = std::fs::read_to_string(&path).expect("read an ADR file");
        let field = |label: &str| -> String {
            text.lines()
                .find(|l| l.contains(label))
                .and_then(|l| l.split(label).nth(1))
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        adrs.push(Adr {
            num,
            status: field("**Status:**"),
            enforced_by: field("**Enforced by:**"),
        });
    }
    assert!(!adrs.is_empty(), "no `NNNN-*.md` ADRs found under docs/adr");

    // The architecture-test source corpus: every `.rs` under the workspace's crates (so an ADR
    // enforced by a test in any crate is found by name and its `ADR NNNN` citation is seen).
    let mut corpus = String::new();
    collect_rs(&root.join("crates"), &mut corpus);
    let cited = cited_adr_numbers(&corpus);

    let mut problems: Vec<String> = Vec::new();

    // (a) No dangling citation: a cited ADR must have a file.
    for n in &cited {
        if !file_numbers.contains(n) {
            problems.push(format!(
                "a test cites `ADR {n:04}` but docs/adr has no {n:04}-*.md file"
            ));
        }
    }

    for adr in &adrs {
        let accepted = adr.status.to_lowercase().starts_with("accepted");
        let review_only = adr.enforced_by.to_lowercase().contains("review only");
        let named: Vec<String> = backtick_tokens(&adr.enforced_by)
            .into_iter()
            .filter(|t| looks_like_fn_name(t))
            .collect();

        // (b) A named enforcing test must actually exist.
        for f in &named {
            if !corpus.contains(&format!("fn {f}")) {
                problems.push(format!(
                    "ADR {:04} names enforcing test `{f}` but no `fn {f}` exists in the suite",
                    adr.num
                ));
            }
        }

        if accepted && !review_only {
            // (c) An Accepted, enforced ADR must name at least one existing test.
            if !named.iter().any(|f| corpus.contains(&format!("fn {f}"))) {
                problems.push(format!(
                    "ADR {:04} is Accepted but names no existing enforcing test; name it in \
                     `Enforced by`, or mark the ADR `review only`",
                    adr.num
                ));
            }
            // (d) ...and some test must cite it back, so a failure points at the decision.
            if !cited.contains(&adr.num) {
                problems.push(format!(
                    "ADR {0:04} is Accepted but no architecture test cites `ADR {0:04}` in its \
                     failure message",
                    adr.num
                ));
            }
        }
    }

    assert!(
        problems.is_empty(),
        "ADR and architecture-test wiring is out of sync (see docs/adr/README.md):\n  {}",
        problems.join("\n  ")
    );
}

/// Every `NNNN-*.md` file under `docs/adr`, as (file name, text), sorted.
fn adr_files() -> Vec<(String, String)> {
    let dir = workspace_root().join("docs").join("adr");
    let mut out: Vec<(String, String)> = std::fs::read_dir(&dir)
        .expect("read docs/adr")
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let numbered = name.len() > 5 && name[..4].bytes().all(|b| b.is_ascii_digit());
            (numbered && name.ends_with(".md") && &name[4..5] == "-").then(|| {
                let text = std::fs::read_to_string(e.path()).expect("read an ADR file");
                (name, text)
            })
        })
        .collect();
    out.sort();
    out
}

#[test]
fn every_adr_has_a_valid_status_on_line_3() {
    let mut problems = Vec::new();
    for (name, text) in adr_files() {
        let line = text.lines().nth(2).unwrap_or("").trim_end();
        let status = line.strip_prefix("- **Status:** ").unwrap_or("");
        let superseded = status
            .strip_prefix("Superseded by ADR ")
            .is_some_and(|n| n.len() == 4 && n.bytes().all(|b| b.is_ascii_digit()));
        if !(["Proposed", "Accepted", "Deprecated"].contains(&status) || superseded) {
            problems.push(format!("{name}: line 3 is {line:?}"));
        }
    }
    assert!(
        problems.is_empty(),
        "line 3 of an ADR must be `- **Status:** Proposed|Accepted|Deprecated|Superseded by ADR \
         NNNN` (docs/adr/README.md):\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn the_adr_index_lists_every_adr() {
    let readme = std::fs::read_to_string(workspace_root().join("docs/adr/README.md"))
        .expect("docs/adr/README.md is the ADR index");
    let files: BTreeSet<String> = adr_files().into_iter().map(|(n, _)| n).collect();
    let mut problems: Vec<String> = files
        .iter()
        .filter(|f| !readme.contains(&format!("]({f})")))
        .map(|f| format!("{f} is not linked from the index"))
        .collect();
    for link in readme.split("](").skip(1) {
        let target = link.split(')').next().unwrap_or("");
        let numbered = target.len() > 5 && target[..4].bytes().all(|b| b.is_ascii_digit());
        if numbered && target.ends_with(".md") && !files.contains(target) {
            problems.push(format!("the index links {target}, which does not exist"));
        }
    }
    assert!(
        problems.is_empty(),
        "docs/adr/README.md must index every ADR:\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn no_architecture_test_is_empty_or_ignored() {
    let dir = workspace_root().join("crates/architecture-tests/tests");
    let ignore_attr = concat!("#[", "ignore");
    let mut problems = Vec::new();
    for entry in std::fs::read_dir(&dir)
        .expect("read the tests dir")
        .flatten()
    {
        let path = entry.path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if text.contains(ignore_attr) {
            problems.push(format!("{name}: has an ignored test"));
        }
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        for (i, l) in lines.iter().enumerate() {
            if *l == "#[test]" {
                let sig = lines.get(i + 1).copied().unwrap_or("");
                let next = lines.get(i + 2).copied().unwrap_or("");
                if sig.ends_with("{}") || (sig.ends_with('{') && next == "}") {
                    problems.push(format!("{name}: empty test `{sig}`"));
                }
            }
        }
    }
    assert!(
        problems.is_empty(),
        "architecture tests must not be empty or ignored (docs/adr/README.md):\n  {}",
        problems.join("\n  ")
    );
}
