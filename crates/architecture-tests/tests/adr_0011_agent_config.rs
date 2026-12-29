//! ADR 0011: agent config lives in the repo (see docs/guardrails/agent-config.md).

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel))
        .unwrap_or_else(|e| panic!("ADR 0011: read {rel}: {e}"))
}

#[test]
fn adr_0011_claude_md_routes_to_agents_md() {
    assert_eq!(
        read("CLAUDE.md").trim(),
        "@AGENTS.md",
        "ADR 0011: CLAUDE.md must be exactly `@AGENTS.md`"
    );
    let agents = read("AGENTS.md");
    assert!(
        agents.contains("docs/guardrails/") && agents.contains("docs/adr/"),
        "ADR 0011: AGENTS.md must route to docs/guardrails/ and docs/adr/"
    );
}

#[test]
fn adr_0011_settings_enable_only_lsp_plugins() {
    let settings: serde_json::Value = serde_json::from_str(&read(".claude/settings.json"))
        .expect("ADR 0011: settings.json is JSON");
    let obj = settings
        .as_object()
        .expect("ADR 0011: settings.json is an object");
    let extra: Vec<&String> = obj
        .keys()
        .filter(|k| !["hooks", "enabledPlugins", "env"].contains(&k.as_str()))
        .collect();
    assert!(
        extra.is_empty(),
        "ADR 0011: settings.json may hold only hooks, enabledPlugins, env; found {extra:?}"
    );
    let plugins = obj["enabledPlugins"]
        .as_object()
        .expect("ADR 0011: enabledPlugins is set");
    let bad: Vec<&String> = plugins
        .keys()
        .filter(|k| !k.ends_with("-lsp@claude-plugins-official"))
        .collect();
    assert!(
        bad.is_empty(),
        "ADR 0011: only *-lsp@claude-plugins-official plugins, found {bad:?}"
    );
    assert_eq!(
        plugins.get("rust-analyzer-lsp@claude-plugins-official"),
        Some(&serde_json::Value::Bool(true)),
        "ADR 0011: rust-analyzer-lsp must be enabled"
    );
    let gitignore = read(".gitignore");
    let lines: Vec<&str> = gitignore.lines().map(str::trim).collect();
    assert!(
        lines.contains(&".claude/settings.local.json")
            && !lines
                .iter()
                .any(|l| matches!(*l, "/.claude/" | ".claude/" | "/.claude")),
        "ADR 0011: .gitignore must ignore .claude/settings.local.json, not the whole .claude/"
    );
}

#[test]
fn adr_0011_the_vendored_checker_runs_in_hooks_and_ci() {
    let checker = "scripts/guardrails/agent-config-check.py";
    assert!(
        root().join(checker).is_file(),
        "ADR 0011: {checker} is missing"
    );
    assert!(
        root().join(".claude/requires.yaml").is_file(),
        "ADR 0011: .claude/requires.yaml is missing"
    );
    for f in ["lefthook.yml", ".github/workflows/ci-guardrails.yml"] {
        assert!(
            read(f).contains(checker),
            "ADR 0011: {f} must run {checker}"
        );
    }
}
