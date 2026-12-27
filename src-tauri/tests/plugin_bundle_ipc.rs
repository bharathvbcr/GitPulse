// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use waylode_lib::agent_connect::{CliRun, CliRunner, ConnectActionState};
use waylode_lib::plugin_bundle::{
    execute, probe_path_status, read_only_plan_options, PluginEnv, PluginOperation, PluginOptions,
    PluginPathProbeStatus, PluginTarget,
};

struct PanicRunner;

impl CliRunner for PanicRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<CliRun, String> {
        panic!("unexpected CLI call: {program} {args:?}");
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[String],
        _envs: &[(&str, &OsStr)],
    ) -> Result<CliRun, String> {
        panic!("unexpected CLI call: {program} {args:?}");
    }
}

fn make_fake_bins(root: &Path) -> (PathBuf, PathBuf) {
    let bin_dir = root.join("app-bins");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let mcp = bin_dir.join("waylode-mcp");
    let hook = bin_dir.join("waylode-hook");
    std::fs::write(&mcp, b"#!/bin/sh\n").unwrap();
    std::fs::write(&hook, b"#!/bin/sh\n").unwrap();
    (mcp, hook)
}

#[test]
fn plugin_options_deserialization_strict_defaults_and_rejections() {
    common::unmetered_spawns();
    let defaults: PluginOptions = serde_json::from_str("{}").unwrap();
    assert_eq!(defaults, PluginOptions::default());
    assert_eq!(defaults.operation, PluginOperation::Status);
    assert_eq!(defaults.agents, PluginTarget::ALL.to_vec());

    let parsed: PluginOptions = serde_json::from_str(
        r#"{"operation":"install","agents":["claude","cursor"],"all_claude_profiles":true}"#,
    )
    .unwrap();
    assert_eq!(parsed.operation, PluginOperation::Install);
    assert_eq!(
        parsed.agents,
        vec![PluginTarget::Claude, PluginTarget::Cursor]
    );
    assert!(parsed.all_claude_profiles);

    assert!(serde_json::from_str::<PluginOptions>(r#"{"agents":["bogus"]}"#).is_err());
    assert!(serde_json::from_str::<PluginOptions>(r#"{"operation":"delete"}"#).is_err());
    assert!(serde_json::from_str::<PluginOptions>(r#"{"unknown_field":1}"#).is_err());
}

#[test]
fn read_only_plan_enforcement_and_fail_closed_blocked_states() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let local_bin = home.join(".local/bin");
    std::fs::create_dir_all(&local_bin).unwrap();
    let (mcp, hook) = make_fake_bins(tmp.path());
    let find = |_name: &str| None;

    // 1. Read-only plan forces dry_run = true even when caller passes Install with dry_run = false.
    let preview_opts = read_only_plan_options(Some(PluginOptions {
        operation: PluginOperation::Install,
        agents: vec![PluginTarget::Cursor],
        dry_run: false,
        ..Default::default()
    }));
    assert!(preview_opts.dry_run);

    let ok_env = PluginEnv {
        home: home.clone(),
        path_env: Some(local_bin.as_os_str().to_os_string()),
        antigravity_home: None,
        claude_config_dir_env: None,
        claude_extra_dirs_env: None,
        xdg_config_home: None,
        mcp_bin: Ok(mcp.clone()),
        hook_bin: Ok(hook.clone()),
        find_tool: &find,
        runner: &PanicRunner,
        cursor_command_gate: false,
    };
    let preview = execute(&ok_env, &preview_opts);
    assert!(preview.results.is_empty());
    assert!(!home.join(".cursor/plugins/local/waylode").exists());

    // 2. Missing PATH fails closed as Blocked with remediation commands.
    let missing_path_env = PluginEnv {
        home: home.clone(),
        path_env: Some(OsString::from("/usr/bin")),
        antigravity_home: None,
        claude_config_dir_env: None,
        claude_extra_dirs_env: None,
        xdg_config_home: None,
        mcp_bin: Ok(mcp.clone()),
        hook_bin: Ok(hook.clone()),
        find_tool: &find,
        runner: &PanicRunner,
        cursor_command_gate: false,
    };
    let install_cursor = PluginOptions {
        operation: PluginOperation::Install,
        agents: vec![PluginTarget::Cursor],
        ..Default::default()
    };
    let blocked_path = execute(&missing_path_env, &install_cursor);
    assert!(blocked_path.plan.has_blocked());
    assert!(!blocked_path.all_ok());
    assert!(matches!(
        probe_path_status(&local_bin, Some(OsStr::new("/usr/bin"))),
        PluginPathProbeStatus::MissingFromPath { .. }
    ));
    assert!(blocked_path
        .plan
        .steps
        .iter()
        .any(|s| s.state == ConnectActionState::Blocked && !s.commands.is_empty()));

    // 3. Unowned target directory fails closed as Blocked and preserves user files.
    let unowned = home.join(".cursor/plugins/local/waylode");
    std::fs::create_dir_all(&unowned).unwrap();
    std::fs::write(unowned.join("keep.txt"), b"untouched").unwrap();
    let blocked_unowned = execute(&ok_env, &install_cursor);
    let cursor_step = blocked_unowned
        .plan
        .steps
        .iter()
        .find(|s| s.id == "plugin:cursor")
        .unwrap();
    assert_eq!(cursor_step.state, ConnectActionState::Blocked);
    assert_eq!(
        std::fs::read_to_string(unowned.join("keep.txt")).unwrap(),
        "untouched"
    );
}
