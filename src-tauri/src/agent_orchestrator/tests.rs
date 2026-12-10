//! Unit tests for the unified declarative `agent_orchestrator` module.

use super::*;
use crate::agent_connect::{CliRun, CliRunner, ConnectEnv};
use crate::devmap::{IntegrationEntry, IntegrationHost, IntegrationKind, IntegrationPlan};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

struct MockRunner {
    calls: RefCell<Vec<(String, Vec<String>)>>,
    claude_plugin_installed: RefCell<bool>,
    claude_bare_mcp_present: RefCell<bool>,
    codex_mcp_present: RefCell<bool>,
}

impl MockRunner {
    fn new(claude_plugin: bool, claude_bare_mcp: bool, codex_mcp: bool) -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            claude_plugin_installed: RefCell::new(claude_plugin),
            claude_bare_mcp_present: RefCell::new(claude_bare_mcp),
            codex_mcp_present: RefCell::new(codex_mcp),
        }
    }
}

impl CliRunner for MockRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<CliRun, String> {
        self.calls
            .borrow_mut()
            .push((program.to_string(), args.to_vec()));
        let joined = args.join(" ");
        if program.ends_with("claude") {
            if joined == "plugin list --json" {
                let json = if *self.claude_plugin_installed.borrow() {
                    r#"[{"id":"waylode@waylode","enabled":true,"mcpServers":{"waylode":{"command":"waylode-mcp"}}}]"#
                } else {
                    "[]"
                };
                return Ok(CliRun {
                    success: true,
                    output: json.into(),
                });
            }
            if joined == "mcp get waylode" {
                if *self.claude_bare_mcp_present.borrow() {
                    return Ok(CliRun {
                        success: true,
                        output: "Scope: User config\nCommand: /tmp/bin/waylode-mcp\n".into(),
                    });
                }
                return Ok(CliRun {
                    success: false,
                    output: "No MCP server found".into(),
                });
            }
            if joined == "mcp get gitpulse" || joined == "mcp get devmap" {
                return Ok(CliRun {
                    success: false,
                    output: "Not found".into(),
                });
            }
            if joined == "plugin marketplace add bharathvbcr/GitPulse" {
                return Ok(CliRun {
                    success: true,
                    output: "Added marketplace".into(),
                });
            }
            if joined == "plugin install waylode@waylode" {
                *self.claude_plugin_installed.borrow_mut() = true;
                return Ok(CliRun {
                    success: true,
                    output: "Installed waylode@waylode".into(),
                });
            }
            if joined.starts_with("mcp remove waylode") {
                *self.claude_bare_mcp_present.borrow_mut() = false;
                return Ok(CliRun {
                    success: true,
                    output: "Removed".into(),
                });
            }
        }
        if program.ends_with("codex") {
            if joined == "mcp get waylode --json" {
                if *self.codex_mcp_present.borrow() {
                    return Ok(CliRun {
                        success: true,
                        output: r#"{"command":"/tmp/bin/waylode-mcp"}"#.into(),
                    });
                }
                return Ok(CliRun {
                    success: false,
                    output: "Not found".into(),
                });
            }
            if joined.starts_with("mcp add waylode") {
                *self.codex_mcp_present.borrow_mut() = true;
                return Ok(CliRun {
                    success: true,
                    output: "Added".into(),
                });
            }
        }
        Ok(CliRun {
            success: false,
            output: "unsupported mock command".into(),
        })
    }
}

fn make_bin(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
    p
}

fn mock_repo_plan(repo: &str, host: IntegrationHost, changed: bool) -> IntegrationPlan {
    let entries = if changed {
        vec![
            IntegrationEntry {
                kind: IntegrationKind::Guide,
                path: format!("{repo}/AGENTS.md"),
                disposition: "updated".into(),
                note: None,
                changed: true,
                outside_repo: false,
            },
            IntegrationEntry {
                kind: IntegrationKind::ProjectMcp,
                path: format!("{repo}/.mcp.json"),
                disposition: "created".into(),
                note: None,
                changed: true,
                outside_repo: false,
            },
        ]
    } else {
        Vec::new()
    };
    IntegrationPlan {
        available: true,
        host: host.as_str().into(),
        repo: repo.into(),
        applied: false,
        reason: None,
        entries,
        notes: Vec::new(),
        repo_changes: if changed { 2 } else { 0 },
        outside_changes: 0,
        protected: Vec::new(),
    }
}

#[test]
fn scans_all_six_launchers_in_canonical_order_with_shell_path_probe() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let bins = tmp.path().join("bins");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bins).unwrap();
    let mcp = make_bin(&bins, "waylode-mcp");
    let hook = make_bin(&bins, "waylode-hook");

    let runner = MockRunner::new(false, true, false);
    let find_tool = |name: &str| match name {
        "claude" | "agy" | "cursor" | "codex" | "opencode" | "grok" | "devmap" => {
            Some(format!("/usr/local/bin/{name}"))
        }
        _ => None,
    };
    let probe = |h: &Path, c: &Path| shell_path::evaluate_shell_path(h, c, "zsh", "/usr/bin:/bin");
    let preview = |repo: &str, host: IntegrationHost| {
        mock_repo_plan(repo, host, host == IntegrationHost::Cursor)
    };
    let apply = |repo: &str, host: IntegrationHost| {
        let mut p = mock_repo_plan(repo, host, false);
        p.applied = true;
        p
    };
    let stdin_run = |_p: &str, _a: &[String], _s: &str| {
        Ok(CliRun {
            success: true,
            output: "ok".into(),
        })
    };
    let save_pref = |_enabled: bool| Ok(());

    let env = OrchestratorEnv {
        connect: ConnectEnv {
            home: home.clone(),
            antigravity_home: None,
            cargo_bin: home.join(".cargo/bin"),
            mcp: Ok(mcp),
            hook: Ok(hook),
            find_tool: &find_tool,
            runner: &runner,
        },
        repo_path: Some("/tmp/GitPulse".into()),
        prefs: AgentPreferences {
            antigravity_plugin_enabled: true,
        },
        shell_path_probe: &probe,
        repo_preview: &preview,
        repo_apply: &apply,
        stdin_runner: &stdin_run,
        save_antigravity_plugin_enabled: &save_pref,
    };

    let scan = scan_with_env(&env);
    assert_eq!(scan.schema_version, ORCHESTRATOR_SCHEMA_VERSION);
    assert_eq!(
        scan.agents.iter().map(|a| a.id).collect::<Vec<_>>(),
        AgentId::ALL.to_vec()
    );
    assert!(!scan.shell_path.ok);
    assert_eq!(
        scan.shell_path.export_command,
        r#"export PATH="$HOME/.local/bin:$PATH""#
    );

    // Claude Code has duplicate bare MCP while preferring plugin
    let claude = scan
        .agents
        .iter()
        .find(|a| a.id == AgentId::Claude)
        .unwrap();
    assert_eq!(claude.status, AgentRowStatus::Conflicted);
    assert_eq!(claude.mcp.label, "Remove duplicate");
    assert_eq!(claude.plugin.label, "Install waylode@waylode");
    assert!(scan.has_conflicts);

    // Cursor has separated repo changes
    let cursor = scan
        .agents
        .iter()
        .find(|a| a.id == AgentId::Cursor)
        .unwrap();
    assert_eq!(cursor.repo_changes.len(), 2);
    assert!(cursor
        .repo_changes
        .iter()
        .all(|c| c.scope == ChangeScope::Repo));
    assert!(cursor
        .global_changes
        .iter()
        .all(|c| c.scope == ChangeScope::Global));

    // Grok is CLI-only with Not applicable repo
    let grok = scan.agents.iter().find(|a| a.id == AgentId::Grok).unwrap();
    assert_eq!(grok.status, AgentRowStatus::CliOnly);
    assert_eq!(grok.mcp.label, "CLI only");
    assert_eq!(grok.hooks.label, "Session flag");
    assert_eq!(grok.repo.label, "Not applicable");
}

#[test]
fn resolves_claude_antigravity_and_cursor_duplicate_mcp_atomically_in_one_pass() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let bins = tmp.path().join("bins");
    std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
    std::fs::create_dir_all(home.join(".cursor/plugins/local/waylode/.cursor-plugin")).unwrap();
    std::fs::create_dir_all(&bins).unwrap();
    let mcp = make_bin(&bins, "waylode-mcp");
    let hook = make_bin(&bins, "waylode-hook");

    // Seed duplicate bare MCP entries in Antigravity and Cursor alongside Cursor local plugin
    std::fs::write(
        home.join(".gemini/config/mcp_config.json"),
        r#"{"mcpServers":{"waylode":{"command":"/old/waylode-mcp"}}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".cursor/plugins/local/waylode/.cursor-plugin/plugin.json"),
        r#"{"name":"waylode"}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".cursor/mcp.json"),
        r#"{"mcpServers":{"waylode":{"type":"stdio","command":"/old/waylode-mcp"}}}"#,
    )
    .unwrap();

    let runner = MockRunner::new(false, true, false);
    let find_tool = |name: &str| match name {
        "claude" | "agy" | "cursor" => Some(format!("/usr/local/bin/{name}")),
        _ => None,
    };
    let probe = |h: &Path, c: &Path| {
        shell_path::evaluate_shell_path(h, c, "zsh", &h.join(".local/bin").to_string_lossy())
    };
    let preview = |repo: &str, host: IntegrationHost| mock_repo_plan(repo, host, false);
    let apply = |repo: &str, host: IntegrationHost| mock_repo_plan(repo, host, false);
    let stdin_run = |_p: &str, _a: &[String], _s: &str| {
        Ok(CliRun {
            success: true,
            output: "ok".into(),
        })
    };
    let save_pref = |_enabled: bool| Ok(());

    let mut env = OrchestratorEnv {
        connect: ConnectEnv {
            home: home.clone(),
            antigravity_home: None,
            cargo_bin: home.join(".cargo/bin"),
            mcp: Ok(mcp),
            hook: Ok(hook),
            find_tool: &find_tool,
            runner: &runner,
        },
        repo_path: None,
        prefs: AgentPreferences {
            antigravity_plugin_enabled: true,
        },
        shell_path_probe: &probe,
        repo_preview: &preview,
        repo_apply: &apply,
        stdin_runner: &stdin_run,
        save_antigravity_plugin_enabled: &save_pref,
    };

    let before = scan_with_env(&env);
    assert!(before.has_conflicts);
    assert_eq!(
        before
            .agents
            .iter()
            .find(|a| a.id == AgentId::Claude)
            .unwrap()
            .status,
        AgentRowStatus::Conflicted
    );
    assert_eq!(
        before
            .agents
            .iter()
            .find(|a| a.id == AgentId::Antigravity)
            .unwrap()
            .status,
        AgentRowStatus::Conflicted
    );
    assert_eq!(
        before
            .agents
            .iter()
            .find(|a| a.id == AgentId::Cursor)
            .unwrap()
            .status,
        AgentRowStatus::Conflicted
    );

    let req = AgentHubReconcileRequest {
        schema_version: ORCHESTRATOR_SCHEMA_VERSION,
        repo_path: None,
        selections: vec![
            AgentReconcileSelection {
                agent: AgentId::Claude,
                layers: vec![
                    ReconciliationLayer::Binaries,
                    ReconciliationLayer::Plugin,
                    ReconciliationLayer::Mcp,
                ],
                plugin_enabled: None,
            },
            AgentReconcileSelection {
                agent: AgentId::Antigravity,
                layers: vec![
                    ReconciliationLayer::Binaries,
                    ReconciliationLayer::Plugin,
                    ReconciliationLayer::Mcp,
                ],
                plugin_enabled: Some(true),
            },
            AgentReconcileSelection {
                agent: AgentId::Cursor,
                layers: vec![
                    ReconciliationLayer::Binaries,
                    ReconciliationLayer::Plugin,
                    ReconciliationLayer::Mcp,
                ],
                plugin_enabled: None,
            },
        ],
    };

    let outcome = reconcile_with_env(&mut env, &req);
    assert!(
        outcome.results.iter().all(|r| r.ok),
        "{:?}",
        outcome.results
    );
    assert!(!outcome.scan.has_conflicts);
    assert_eq!(
        outcome
            .scan
            .agents
            .iter()
            .find(|a| a.id == AgentId::Claude)
            .unwrap()
            .status,
        AgentRowStatus::Ready
    );
    assert_eq!(
        outcome
            .scan
            .agents
            .iter()
            .find(|a| a.id == AgentId::Antigravity)
            .unwrap()
            .status,
        AgentRowStatus::Ready
    );
    assert_eq!(
        outcome
            .scan
            .agents
            .iter()
            .find(|a| a.id == AgentId::Cursor)
            .unwrap()
            .status,
        AgentRowStatus::Ready
    );

    // Verify ~/.gemini/config/plugins/waylode has producer marker and bare MCP was removed
    assert!(home
        .join(".gemini/config/plugins/waylode/.waylode-managed")
        .is_file());
    let agy_mcp: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".gemini/config/mcp_config.json")).unwrap(),
    )
    .unwrap();
    assert!(agy_mcp["mcpServers"].get("waylode").is_none());

    let cursor_mcp: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap())
            .unwrap();
    assert!(cursor_mcp["mcpServers"].get("waylode").is_none());
}

#[test]
fn protects_foreign_antigravity_plugin_directory_without_producer_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let bins = tmp.path().join("bins");
    let foreign = home.join(".gemini/config/plugins/waylode");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join("custom.txt"), "user authored").unwrap();
    std::fs::create_dir_all(&bins).unwrap();
    let mcp = make_bin(&bins, "waylode-mcp");
    let hook = make_bin(&bins, "waylode-hook");

    let runner = MockRunner::new(false, false, false);
    let find_tool = |name: &str| (name == "agy").then(|| "/usr/local/bin/agy".into());
    let probe = |h: &Path, c: &Path| {
        shell_path::evaluate_shell_path(h, c, "zsh", &h.join(".local/bin").to_string_lossy())
    };
    let preview = |repo: &str, host: IntegrationHost| mock_repo_plan(repo, host, false);
    let apply = |repo: &str, host: IntegrationHost| mock_repo_plan(repo, host, false);
    let stdin_run = |_p: &str, _a: &[String], _s: &str| {
        Ok(CliRun {
            success: true,
            output: "ok".into(),
        })
    };
    let save_pref = |_enabled: bool| Ok(());

    let mut env = OrchestratorEnv {
        connect: ConnectEnv {
            home: home.clone(),
            antigravity_home: None,
            cargo_bin: home.join(".cargo/bin"),
            mcp: Ok(mcp),
            hook: Ok(hook),
            find_tool: &find_tool,
            runner: &runner,
        },
        repo_path: None,
        prefs: AgentPreferences {
            antigravity_plugin_enabled: true,
        },
        shell_path_probe: &probe,
        repo_preview: &preview,
        repo_apply: &apply,
        stdin_runner: &stdin_run,
        save_antigravity_plugin_enabled: &save_pref,
    };

    let scan = scan_with_env(&env);
    let agy = scan
        .agents
        .iter()
        .find(|a| a.id == AgentId::Antigravity)
        .unwrap();
    assert_eq!(agy.plugin.status, LayerStatus::Blocked);
    assert_eq!(agy.plugin.label, "Protected");
    assert!(agy
        .global_changes
        .iter()
        .any(|c| c.blocked && c.id == "plugin:antigravity:protected"));

    // Reconcile must not overwrite or delete user-authored directory
    let _ = reconcile_with_env(
        &mut env,
        &AgentHubReconcileRequest {
            schema_version: ORCHESTRATOR_SCHEMA_VERSION,
            repo_path: None,
            selections: vec![AgentReconcileSelection {
                agent: AgentId::Antigravity,
                layers: vec![ReconciliationLayer::Plugin],
                plugin_enabled: Some(false),
            }],
        },
    );
    assert_eq!(
        std::fs::read_to_string(foreign.join("custom.txt")).unwrap(),
        "user authored"
    );
}
