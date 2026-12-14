use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use waylode_lib::agents_configure::mcp_servers::{
    apply_mcp_mutation_with_roots, list_mcp_inventory_with_roots, preview_mcp_mutation_with_roots,
    HostRoots, McpHost, McpServerMutation,
};
use waylode_lib::agents_configure::rules::{
    list_repo_rules, save_repo_rule, validate_rule_rel_path, RuleOwnership,
};
use waylode_lib::agents_configure::skills_prompts::{
    delete_custom_prompt, list_skills_and_prompts, reset_prompt_override, save_custom_prompt,
    save_prompt_override,
};
use waylode_lib::mcp::prompts::{
    self, CustomPromptArg, CustomPromptDef, PromptOverride, MCP_PROMPTS_CONFIG_ENV,
};
use waylode_lib::repository_trust;

#[test]
fn rules_discovery_ownership_and_untrusted_write_guard() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(repo.join("CLAUDE.md"), "# Hand written rules\n").unwrap();
    fs::write(
        repo.join("AGENTS.md"),
        "<!-- agent-navigation:start -->\nnav\n<!-- agent-navigation:end -->\nCustom notes\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join(".cursor/rules")).unwrap();
    fs::write(
        repo.join(".cursor/rules/devmap.mdc"),
        "---\ndescription: DevMap\n---\n",
    )
    .unwrap();

    let snap = list_repo_rules(repo.to_str().unwrap()).unwrap();
    assert!(!snap.trusted);

    let claude = snap
        .files
        .iter()
        .find(|f| f.rel_path == "CLAUDE.md")
        .unwrap();
    assert!(claude.exists);
    assert_eq!(claude.ownership, RuleOwnership::NotOurs);

    let agents = snap
        .files
        .iter()
        .find(|f| f.rel_path == "AGENTS.md")
        .unwrap();
    assert!(agents.exists);
    assert_eq!(agents.ownership, RuleOwnership::Mixed);

    let devmap = snap
        .files
        .iter()
        .find(|f| f.rel_path == ".cursor/rules/devmap.mdc")
        .unwrap();
    assert!(devmap.exists);
    assert_eq!(devmap.ownership, RuleOwnership::DevmapManaged);

    // Path traversal is rejected
    assert!(validate_rule_rel_path("../outside.md").is_err());

    // Untrusted repository write is refused
    let err = save_repo_rule(repo.to_str().unwrap(), "CLAUDE.md", "# Updated\n")
        .expect_err("untrusted repo write must fail");
    assert!(err.to_string().contains(repository_trust::REQUIRED));
}

#[test]
fn mcp_servers_preview_separates_repo_and_home_and_roundtrips_json_and_toml() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

    let roots = HostRoots {
        home: Some(home.clone()),
        agy_home: None,
    };

    // Repo write plan goes to repo_changes only, requires trust
    let repo_mut = McpServerMutation::Upsert {
        host: McpHost::Repo,
        name: "local-db".into(),
        command: "npx".into(),
        args: vec!["-y".into(), "mcp-db".into()],
        env: BTreeMap::new(),
        enabled: true,
        previous_name: None,
    };
    let plan =
        preview_mcp_mutation_with_roots(Some(repo.to_str().unwrap()), &repo_mut, &roots).unwrap();
    assert_eq!(plan.repo_changes.len(), 1);
    assert!(plan.home_changes.is_empty());
    assert!(plan.requires_trust);
    assert!(!plan.repo_trusted);

    let err = apply_mcp_mutation_with_roots(Some(repo.to_str().unwrap()), &repo_mut, &roots)
        .expect_err("untrusted .mcp.json write must be refused");
    assert!(err.to_string().contains(repository_trust::REQUIRED));

    // Home write plan (Cursor) goes to home_changes only
    let cursor_mut = McpServerMutation::Upsert {
        host: McpHost::Cursor,
        name: "docs".into(),
        command: "uvx".into(),
        args: vec!["mcp-docs".into()],
        env: BTreeMap::from([("MODE".into(), "offline".into())]),
        enabled: true,
        previous_name: None,
    };
    let home_plan = preview_mcp_mutation_with_roots(None, &cursor_mut, &roots).unwrap();
    assert!(home_plan.repo_changes.is_empty());
    assert_eq!(home_plan.home_changes.len(), 1);
    assert!(!home_plan.requires_trust);

    let inv = apply_mcp_mutation_with_roots(None, &cursor_mut, &roots).unwrap();
    assert!(inv
        .servers
        .iter()
        .any(|s| s.host == McpHost::Cursor && s.name == "docs" && s.enabled));

    // Disable server
    let inv2 = apply_mcp_mutation_with_roots(
        None,
        &McpServerMutation::SetEnabled {
            host: McpHost::Cursor,
            name: "docs".into(),
            enabled: false,
        },
        &roots,
    )
    .unwrap();
    assert!(inv2
        .servers
        .iter()
        .any(|s| s.host == McpHost::Cursor && s.name == "docs" && !s.enabled));

    // Codex TOML upsert preserves unrelated settings
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        "model = \"gpt-5\"\n\n[profiles.fast]\napproval_policy = \"on-request\"\n",
    )
    .unwrap();
    let codex_mut = McpServerMutation::Upsert {
        host: McpHost::Codex,
        name: "waylode_extra".into(),
        command: "/usr/local/bin/extra-mcp".into(),
        args: vec!["--stdio".into()],
        env: BTreeMap::new(),
        enabled: true,
        previous_name: None,
    };
    let inv3 = apply_mcp_mutation_with_roots(None, &codex_mut, &roots).unwrap();
    assert!(inv3
        .servers
        .iter()
        .any(|s| s.host == McpHost::Codex && s.name == "waylode_extra"));
    let toml_after = fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(toml_after.contains("model = \"gpt-5\""));
    assert!(toml_after.contains("[profiles.fast]"));

    let inv4 = apply_mcp_mutation_with_roots(
        None,
        &McpServerMutation::Remove {
            host: McpHost::Codex,
            name: "waylode_extra".into(),
        },
        &roots,
    )
    .unwrap();
    assert!(!inv4
        .servers
        .iter()
        .any(|s| s.host == McpHost::Codex && s.name == "waylode_extra"));

    // Read-only inventory returns everything cleanly
    let reread = list_mcp_inventory_with_roots(Some(repo.to_str().unwrap()), &roots);
    assert!(!reread.repo_trusted);
}

#[test]
fn bundled_skills_and_mcp_prompt_overrides_merge_and_notify() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("mcp-prompts.json");
    // Safe in integration test binary (single test touching this env var)
    unsafe {
        std::env::set_var(MCP_PROMPTS_CONFIG_ENV, cfg.to_str().unwrap());
    }

    assert_eq!(prompts::capability(), json!({ "listChanged": true }));

    let initial = list_skills_and_prompts();
    assert_eq!(initial.skills.len(), 12);
    assert!(initial
        .skills
        .iter()
        .any(|s| s.antigravity_slug == "waylode-insights"));
    assert_eq!(initial.builtin_prompts.len(), 4);

    let fp_before = prompts::catalog_fingerprint();

    save_prompt_override(
        "waylode_preflight",
        PromptOverride {
            title: Some("Team Preflight".into()),
            description: Some("Team conventions preflight.".into()),
            instructions: Some("Team check for {{repo_path}}.".into()),
            facets: None,
        },
    )
    .unwrap();

    let fp_after = prompts::catalog_fingerprint();
    assert_ne!(fp_before, fp_after);

    let listed = prompts::list();
    let preflight = listed
        .iter()
        .find(|p| p["name"] == "waylode_preflight")
        .unwrap();
    assert_eq!(preflight["title"], "Team Preflight");

    let resolved = prompts::get("waylode_preflight", &json!({ "repo_path": "/tmp/demo" })).unwrap();
    assert_eq!(
        resolved["messages"][0]["content"][0]["text"],
        "Team check for /tmp/demo."
    );

    save_custom_prompt(CustomPromptDef {
        name: "team_audit".into(),
        title: "Team Audit".into(),
        description: "Audit repository state".into(),
        instructions: "Audit {{repo_path}} thoroughly.".into(),
        arguments: vec![CustomPromptArg {
            name: "repo_path".into(),
            description: "Repo path".into(),
            required: true,
        }],
        facets: vec!["context".into()],
    })
    .unwrap();
    assert!(prompts::names().contains(&"team_audit".to_string()));

    reset_prompt_override("waylode_preflight").unwrap();
    delete_custom_prompt("team_audit").unwrap();
    assert!(!prompts::names().contains(&"team_audit".to_string()));
}
