//! Lock the crate directory / package name convention (ADR 0009) so the tooling
//! that maps between them cannot silently drift. A crate in `crates/<x>` is the
//! package `soul-audio-<x>`; the gate's file-to-crate scope classifier
//! (`xtask/src/gate.rs`), `panic_budget.rs`'s per-crate budgets, and fixture
//! path joins all assume it. Shortening the directories broke three such
//! mappings at once; this test is the guard so it cannot happen again.

use cargo_metadata::MetadataCommand;

/// Tooling whose directory name equals its (unprefixed) package name.
const BARE_NAMED: &[&str] = &["architecture-tests", "xtask"];

#[test]
fn crate_directory_matches_package_name() {
    let md = MetadataCommand::new()
        .exec()
        .expect("resolve workspace metadata");

    let mut problems: Vec<String> = Vec::new();
    for pkg in md.workspace_packages() {
        let name = pkg.name.as_str();
        let dir = pkg
            .manifest_path
            .parent()
            .and_then(|p| p.file_name())
            .unwrap_or_default();

        if BARE_NAMED.contains(&name) {
            if dir != name {
                problems.push(format!(
                    "`{name}` must live in `crates/{name}`, found `{dir}`"
                ));
            }
            continue;
        }

        let expected = format!("soul-audio-{dir}");
        if name != expected {
            problems.push(format!(
                "crates/{dir} is package `{name}`, expected `{expected}`"
            ));
        }
    }

    assert!(
        problems.is_empty(),
        "ADR 0009 (docs/adr/0009-crate-directories-mirror-package-names.md): a crate in \
         `crates/<x>` must be the package `soul-audio-<x>`, and `architecture-tests` / `xtask` \
         keep their bare names. Tooling maps directory to package by this rule, so drift breaks \
         it silently. Fix the directory or the package name:\n  {}",
        problems.join("\n  ")
    );
}
