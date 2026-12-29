//! Integration tests for unified offline plugin installation in `agent_connect`
//! and the canonical OS-aware Rust setup prompt builder.

mod common;

use std::ffi::OsString;
use waylode_lib::agent_connect::{
    apply, build_plan, build_setup_prompt_for_os, AgentCommand, CliRun, CliRunner, CommandMode,
    ConnectActionKind, ConnectActionState, ConnectEnv, ConnectOptions, ConnectPlan, PromptOs,
};
use waylode_lib::devmap::IntegrationHost;

struct NoopRunner;
impl CliRunner for NoopRunner {
    fn run(&self, _program: &str, _args: &[String]) -> Result<CliRun, String> {
        Err("not expected".into())
    }
}

fn sample_plan(mcp: &str, hook: &str) -> ConnectPlan {
    ConnectPlan {
        available: true,
        reason: String::new(),
        mcp_path: mcp.into(),
        hook_path: hook.into(),
        agents_found: vec!["claude".into(), "cursor".into()],
        agent_commands: vec![
            AgentCommand {
                agent: "claude".into(),
                label: "Claude Code".into(),
                add: "claude mcp add --scope user waylode -- waylode-mcp".into(),
                verify: "claude mcp list".into(),
            },
            AgentCommand {
                agent: "codex".into(),
                label: "Codex".into(),
                add: "codex mcp add waylode -- waylode-mcp".into(),
                verify: "codex mcp list".into(),
            },
        ],
        actions: Vec::new(),
        command_mode: CommandMode::Portable,
        path_probe: None,
        setup_prompt: String::new(),
        host_guards: Vec::new(),
    }
}

#[test]
fn windows_setup_prompt_uses_powershell_and_offline_plugins() {
    common::unmetered_spawns();
    let plan = sample_plan(
        r"C:\Program Files\Waylode's App\waylode-mcp.exe",
        r"C:\Program Files\Waylode's App\waylode-hook.exe",
    );
    let prompt = build_setup_prompt_for_os(&plan, PromptOs::Windows);

    assert!(prompt.contains(r"%USERPROFILE%\.local\bin"), "{prompt}");
    assert!(
        prompt.contains("New-Item -ItemType Directory -Force"),
        "{prompt}"
    );
    assert!(prompt.contains("New-Item -ItemType HardLink"), "{prompt}");
    assert!(prompt.contains("Copy-Item"), "{prompt}");
    assert!(prompt.contains("$env:PATH"), "{prompt}");
    assert!(prompt.contains(r"%USERPROFILE%\.cargo\bin"), "{prompt}");
    assert!(
        prompt.contains(r"& 'C:\Program Files\Waylode''s App\waylode-hook.exe' plugin install"),
        "{prompt}"
    );
    assert!(
        prompt.contains("do not edit my PowerShell profile or registry yourself"),
        "{prompt}"
    );

    assert!(!prompt.contains("mkdir -p"), "{prompt}");
    assert!(!prompt.contains("ln -s"), "{prompt}");
    assert!(!prompt.contains("echo $PATH"), "{prompt}");

    let offline_idx = prompt.find("plugin install").unwrap();
    let online_idx = prompt
        .find("claude plugin marketplace add bharathvbcr/GitPulse")
        .unwrap();
    assert!(offline_idx < online_idx, "{prompt}");
}

#[test]
fn posix_setup_prompt_uses_shell_quote_and_offline_plugins_first() {
    common::unmetered_spawns();
    let plan = sample_plan("/My Apps/it's/waylode-mcp", "/My Apps/it's/waylode-hook");
    let prompt = build_setup_prompt_for_os(&plan, PromptOs::Posix);

    assert!(prompt.contains("mkdir -p ~/.local/bin"), "{prompt}");
    assert!(
        prompt.contains("ln -s '/My Apps/it'\\''s/waylode-mcp' ~/.local/bin/waylode-mcp"),
        "{prompt}"
    );
    assert!(
        prompt.contains("ln -s '/My Apps/it'\\''s/waylode-hook' ~/.local/bin/waylode-hook"),
        "{prompt}"
    );
    assert!(prompt.contains("echo $PATH"), "{prompt}");
    assert!(prompt.contains("~/.cargo/bin/waylode-hook"), "{prompt}");
    assert!(
        prompt.contains("do not edit my profile yourself"),
        "{prompt}"
    );
    assert!(
        prompt.contains("'/My Apps/it'\\''s/waylode-hook' plugin install"),
        "{prompt}"
    );

    let offline_idx = prompt
        .find("'/My Apps/it'\\''s/waylode-hook' plugin install")
        .unwrap();
    let online_idx = prompt
        .find("claude plugin marketplace add bharathvbcr/GitPulse")
        .unwrap();
    assert!(offline_idx < online_idx, "{prompt}");
}

#[test]
fn default_connect_options_keep_include_plugins_false() {
    common::unmetered_spawns();
    let opts = ConnectOptions::default();
    assert!(!opts.include_plugins);
    assert_eq!(opts.plugin_operation, None);
}

#[test]
fn include_plugins_plan_and_apply_installs_offline_cursor_bundle() {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let bundle = dir.path().join("Waylode.app/Contents/MacOS");
    let local_bin = home.join(".local/bin");
    std::fs::create_dir_all(&local_bin).unwrap();
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("waylode-mcp"), b"#!/bin/sh\n").unwrap();
    std::fs::write(bundle.join("waylode-hook"), b"#!/bin/sh\n").unwrap();

    let runner = NoopRunner;
    let none = |_: &str| None;
    let mut env = ConnectEnv {
        home: home.clone(),
        antigravity_home: None,
        cargo_bin: home.join(".cargo/bin"),
        mcp: Ok(bundle.join("waylode-mcp")),
        hook: Ok(bundle.join("waylode-hook")),
        find_tool: &none,
        runner: &runner,
        command_mode: CommandMode::Portable,
        path_env: Some(local_bin.clone().into_os_string()),
        allow_missing_path: false,
        agents_filter: Some(vec![IntegrationHost::Cursor]),
        claude_profiles: Vec::new(),
        include_plugins: false,
        plugin_operation: None,
        guards: Default::default(),
    };

    let without = build_plan(&env);
    assert!(!without
        .actions
        .iter()
        .any(|a| a.kind == ConnectActionKind::Plugin));
    assert!(!without.setup_prompt.is_empty());

    env.include_plugins = true;
    let plan = build_plan(&env);
    let cursor_plugin = plan
        .actions
        .iter()
        .find(|a| a.id == "plugin:cursor")
        .expect("plugin:cursor action");
    assert_eq!(cursor_plugin.kind, ConnectActionKind::Plugin);
    assert_eq!(cursor_plugin.state, ConnectActionState::Todo);

    let outcome = apply(&env);
    let plugin_res = outcome
        .results
        .iter()
        .find(|r| r.id == "plugin:cursor")
        .expect("plugin:cursor result");
    assert!(plugin_res.ok, "{}", plugin_res.message);
    assert!(home
        .join(".cursor/plugins/local/waylode/.waylode-managed")
        .is_file());

    let after_cursor = outcome
        .plan
        .actions
        .iter()
        .find(|a| a.id == "plugin:cursor")
        .expect("plugin:cursor after apply");
    assert_eq!(after_cursor.state, ConnectActionState::Done);
}

#[test]
fn include_plugins_fails_closed_when_path_missing_or_plugin_dir_unowned() {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let bundle = dir.path().join("Waylode.app/Contents/MacOS");
    let local_bin = home.join(".local/bin");
    std::fs::create_dir_all(&local_bin).unwrap();
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("waylode-mcp"), b"#!/bin/sh\n").unwrap();
    std::fs::write(bundle.join("waylode-hook"), b"#!/bin/sh\n").unwrap();

    let runner = NoopRunner;
    let none = |_: &str| None;

    let missing_path_env = ConnectEnv {
        home: home.clone(),
        antigravity_home: None,
        cargo_bin: home.join(".cargo/bin"),
        mcp: Ok(bundle.join("waylode-mcp")),
        hook: Ok(bundle.join("waylode-hook")),
        find_tool: &none,
        runner: &runner,
        command_mode: CommandMode::Portable,
        path_env: Some(OsString::from("/usr/bin")),
        allow_missing_path: false,
        agents_filter: Some(vec![IntegrationHost::Cursor]),
        claude_profiles: Vec::new(),
        include_plugins: true,
        plugin_operation: None,
        guards: Default::default(),
    };
    let blocked_plan = build_plan(&missing_path_env);
    let path_step = blocked_plan
        .actions
        .iter()
        .find(|a| a.id == "path:local-bin")
        .expect("path:local-bin step");
    assert_eq!(path_step.kind, ConnectActionKind::Plugin);
    assert_eq!(path_step.state, ConnectActionState::Blocked);
    assert!(!path_step.commands.is_empty());

    let cursor_blocked = blocked_plan
        .actions
        .iter()
        .find(|a| a.id == "plugin:cursor")
        .expect("plugin:cursor step");
    assert_eq!(cursor_blocked.state, ConnectActionState::Blocked);
    assert!(!cursor_blocked.commands.is_empty());

    let shadow_bin = dir.path().join("shadow-bin");
    std::fs::create_dir_all(&shadow_bin).unwrap();
    let shadow = format!("waylode-mcp{}", std::env::consts::EXE_SUFFIX);
    std::fs::write(shadow_bin.join(shadow), b"#!/bin/sh\n# stale").unwrap();
    let shadowed_path = std::env::join_paths([&shadow_bin, &local_bin]).unwrap();
    let shadowed_env = ConnectEnv {
        path_env: Some(shadowed_path),
        ..missing_path_env
    };
    let shadowed_plan = build_plan(&shadowed_env);
    let shadowed_path_step = shadowed_plan
        .actions
        .iter()
        .find(|a| a.id == "path:local-bin")
        .expect("path:local-bin shadowed step");
    assert_eq!(shadowed_path_step.state, ConnectActionState::Blocked);
    assert!(!shadowed_path_step.commands.is_empty());

    let unowned_dir = home.join(".cursor/plugins/local/waylode");
    std::fs::create_dir_all(&unowned_dir).unwrap();
    std::fs::write(unowned_dir.join("custom.txt"), "keep me").unwrap();

    let unowned_env = ConnectEnv {
        path_env: Some(local_bin.into_os_string()),
        ..shadowed_env
    };
    let unowned_plan = build_plan(&unowned_env);
    let cursor_unowned = unowned_plan
        .actions
        .iter()
        .find(|a| a.id == "plugin:cursor")
        .expect("plugin:cursor step");
    assert_eq!(cursor_unowned.state, ConnectActionState::Blocked);
    assert!(!cursor_unowned.commands.is_empty());

    let outcome = apply(&unowned_env);
    let res = outcome
        .results
        .iter()
        .find(|r| r.id == "plugin:cursor")
        .expect("plugin:cursor result");
    assert!(!res.ok);
    assert_eq!(
        std::fs::read_to_string(unowned_dir.join("custom.txt")).unwrap(),
        "keep me"
    );
}
