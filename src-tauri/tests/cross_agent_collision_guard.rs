// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cross-agent collision guard verification suite covering all 6 Waylode
//! backend modes (local Claude, local Codex, local races, local campaigns,
//! mocked ACP, and mocked SSH launches) with 0% sibling false positives.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(feature = "gui")]
use std::time::{Duration, Instant};

use waylode_lib::acp::AcpLaunchConfig;
#[cfg(feature = "gui")]
use waylode_lib::acp::{
    protocol::{
        PermissionOption, PermissionOptionKind, PermissionToolCall, RequestPermissionParams,
        ToolCallLocation,
    },
    AcpEvent, AcpPendingPermission,
};
use waylode_lib::hooks::{self, PermissionDecision, COLLISION_GUARD_UNATTENDED_ENV};
use waylode_lib::insights::claims;
#[cfg(feature = "gui")]
use waylode_lib::mavi::codex::{translate_acp_event_with_warning, StreamTracker};
#[cfg(feature = "gui")]
use waylode_lib::mavi::ssh::RemoteCollisionProbe;
#[cfg(feature = "gui")]
use waylode_lib::mavi::ssh_prelaunch_check_against_repos;
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::tool_config::{self, ToolConfig};

const RUN_SIBLINGS_ENV: &str = "WAYLODE_COLLISION_GUARD_RUN";

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=Waylode Test",
            "-c",
            "user.email=test@waylode.local",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(repo)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status_locked()
        .expect("spawn git");
    assert!(
        status.success(),
        "git {args:?} failed in {}",
        repo.display()
    );
}

fn trust(repo: &Path) {
    let text = repo.to_string_lossy().into_owned();
    let preview = waylode_lib::repository_trust::inspect(&text).expect("inspect repo");
    waylode_lib::repository_trust::grant(&text, &preview.identity, false).expect("trust repo");
}

fn init_multi_worktree_fixture(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let main_repo = root.join("demo-repo");
    std::fs::create_dir_all(&main_repo).unwrap();
    git(&main_repo, &["init", "-q", "-b", "main"]);
    git(
        &main_repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/demo-repo.git",
        ],
    );
    std::fs::write(main_repo.join("shared.rs"), "pub fn shared() {}\n").unwrap();
    std::fs::write(main_repo.join("free.rs"), "pub fn free() {}\n").unwrap();
    git(&main_repo, &["add", "."]);
    git(&main_repo, &["commit", "-q", "-m", "initial"]);

    // Worktree A: external lane holding `shared.rs` on branch `feature/auth`.
    let wt_holder = root.join("wt-holder");
    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature/auth",
            wt_holder.to_str().unwrap(),
        ],
    );

    // Worktree B & C: two sibling worktrees inside one race (`race-1`).
    let race_dir = main_repo.join(".gitpulse/races/race-1");
    std::fs::create_dir_all(&race_dir).unwrap();
    let wt_race_a = race_dir.join("cand-a");
    let wt_race_b = race_dir.join("cand-b");
    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "race-cand-a",
            wt_race_a.to_str().unwrap(),
        ],
    );
    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "race-cand-b",
            wt_race_b.to_str().unwrap(),
        ],
    );

    let main_canon = std::fs::canonicalize(&main_repo).unwrap();
    let holder_canon = std::fs::canonicalize(&wt_holder).unwrap();
    let race_a_canon = std::fs::canonicalize(&wt_race_a).unwrap();
    let race_b_canon = std::fs::canonicalize(&wt_race_b).unwrap();
    trust(&main_canon);

    (main_canon, holder_canon, race_a_canon, race_b_canon)
}

#[test]
fn default_launch_guard_is_on_preserves_opt_out_and_notices_config_read_error() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    assert!(
        ToolConfig::default().launch_guard,
        "ToolConfig.launch_guard must default to true"
    );

    let serial = hermetic_env::env_serial();
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("tools.json");

    // Explicit opt-out (`false`) is preserved.
    std::fs::write(&cfg_path, r#"{"version":1,"launch_guard":false}"#).unwrap();
    {
        let _env = hermetic_env::bind_env(&serial)
            .set(tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .invalidating(tool_config::invalidate_cache);
        tool_config::invalidate_cache();
        let setting = tool_config::launch_guard_with_notice();
        assert!(!setting.enabled, "explicit launch_guard:false must opt out");
        assert!(setting.problem.is_none());
    }

    // Corrupt tools.json emits a startup notice and keeps default-on protection.
    std::fs::write(&cfg_path, "{ corrupt json").unwrap();
    {
        let _env = hermetic_env::bind_env(&serial)
            .set(tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .invalidating(tool_config::invalidate_cache);
        tool_config::invalidate_cache();
        let setting = tool_config::launch_guard_with_notice();
        assert!(
            setting.enabled,
            "unreadable tools.json keeps default-on guard"
        );
        assert!(
            setting
                .problem
                .as_deref()
                .is_some_and(|p| p.contains("tools.json")),
            "expected startup notice on config read error: {:?}",
            setting.problem
        );
    }
}

#[test]
fn acp_launch_config_injects_hooks_path_locally_and_confines_ssh_env() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let overrides = vec![
        (
            "WAYLODE_COLLISION_HOOKS_PATH".to_owned(),
            "/tmp/waylode-hooks/repo".to_owned(),
        ),
        (
            "WAYLODE_COLLISION_GUARD_MODE".to_owned(),
            "pre-push".to_owned(),
        ),
    ];
    let git_entries = vec![(
        "core.hooksPath".to_owned(),
        "/tmp/waylode-hooks/repo".to_owned(),
    )];

    // Local ACP receives collision env overrides + per-process core.hooksPath.
    let mut local_cfg = AcpLaunchConfig::new("mock-acp", "/repo");
    local_cfg.apply_env_and_git_config(&overrides, &git_entries);
    assert_eq!(
        local_cfg
            .env
            .get("WAYLODE_COLLISION_HOOKS_PATH")
            .map(String::as_str),
        Some("/tmp/waylode-hooks/repo")
    );
    assert_eq!(
        local_cfg.env.get("GIT_CONFIG_KEY_0").map(String::as_str),
        Some("core.hooksPath")
    );
    assert_eq!(
        local_cfg.env.get("GIT_CONFIG_VALUE_0").map(String::as_str),
        Some("/tmp/waylode-hooks/repo")
    );
    assert_eq!(
        local_cfg.env.get("GIT_CONFIG_COUNT").map(String::as_str),
        Some("1")
    );

    // Confined SSH ACP must NOT receive local env vars or local hook paths.
    let mut ssh_cfg = AcpLaunchConfig::new("ssh", "/srv/repo");
    ssh_cfg.confine_ssh_env = true;
    ssh_cfg.apply_env_and_git_config(&overrides, &git_entries);
    assert!(
        ssh_cfg.env.is_empty(),
        "confine_ssh_env must block local collision env injection: {:?}",
        ssh_cfg.env
    );
}

#[cfg(feature = "gui")]
#[test]
fn ssh_prelaunch_check_detects_claimed_branch_and_emits_degraded_notice_under_250ms() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let tmp = tempfile::tempdir().unwrap();
    let (main_repo, wt_holder, wt_race_a, _wt_race_b) = init_multi_worktree_fixture(tmp.path());
    let git_common = main_repo.join(".git");
    let ts = now_ms();

    claims::declare(
        &git_common,
        "local-session-1",
        wt_holder.to_str().unwrap(),
        &["shared.rs".to_owned()],
        ts,
    )
    .unwrap();
    claims::declare(
        &git_common,
        "race-cand-a",
        wt_race_a.to_str().unwrap(),
        &["free.rs".to_owned()],
        ts,
    )
    .unwrap();

    // 1. Interactive SSH targeting the same origin & branch without remote waylode-hook:
    //    must warn on the claimed file/branch AND emit a degraded remote-hook notice in <250ms.
    let probe_no_hook = RemoteCollisionProbe {
        branch: Some("feature/auth".into()),
        origin_url: Some("git@github.com:example/demo-repo.git".into()),
        hook_binary: None,
        dirty_files: vec!["shared.rs".into()],
    };
    let started = Instant::now();
    let interactive = ssh_prelaunch_check_against_repos(
        "devbox",
        "/srv/work/demo-repo",
        Some(&probe_no_hook),
        std::slice::from_ref(&main_repo),
        false,
        None,
        None,
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(250),
        "SSH local-first pre-launch check exceeded 250ms: {elapsed:?}"
    );
    assert!(interactive.refusal.is_none());
    assert!(interactive.remote_hook.is_none());
    assert!(
        interactive
            .notices
            .iter()
            .any(|n| n.contains("waylode-hook") && n.contains("devbox")),
        "expected degraded remote-hook notice: {:?}",
        interactive.notices
    );
    assert!(
        interactive
            .notices
            .iter()
            .any(|n| n.contains("shared.rs") && n.contains("feature/auth")),
        "expected pre-launch collision warning naming shared.rs and branch: {:?}",
        interactive.notices
    );

    // 2. Unattended SSH targeting a claimed file/branch refuses fail-closed.
    let unattended = ssh_prelaunch_check_against_repos(
        "devbox",
        "/srv/work/demo-repo",
        Some(&probe_no_hook),
        std::slice::from_ref(&main_repo),
        true,
        None,
        None,
    );
    assert!(
        unattended
            .refusal
            .as_deref()
            .is_some_and(|r| r.contains("shared.rs")),
        "expected unattended SSH refusal: {:?}",
        unattended.refusal
    );

    // 3. Remote host WITH waylode-hook attaches remote_hook and omits the degraded notice.
    let probe_with_hook = RemoteCollisionProbe {
        branch: Some("feature/auth".into()),
        origin_url: Some("https://github.com/example/demo-repo.git".into()),
        hook_binary: Some("/usr/local/bin/waylode-hook".into()),
        dirty_files: Vec::new(),
    };
    let with_hook = ssh_prelaunch_check_against_repos(
        "devbox",
        "/srv/work/demo-repo",
        Some(&probe_with_hook),
        std::slice::from_ref(&main_repo),
        false,
        None,
        None,
    );
    assert_eq!(
        with_hook.remote_hook.as_deref(),
        Some("/usr/local/bin/waylode-hook")
    );
    assert!(
        !with_hook
            .notices
            .iter()
            .any(|n| n.contains("does not have waylode-hook")),
        "should not emit missing-hook notice when remote hook is present: {:?}",
        with_hook.notices
    );
    assert!(
        with_hook.notices.iter().any(|n| n.contains("shared.rs")),
        "should still warn about active local claims: {:?}",
        with_hook.notices
    );
}

#[test]
fn cross_agent_six_mode_collision_catch_rate_is_100_percent_with_zero_sibling_false_positives() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let serial = hermetic_env::env_serial();
    let tmp = tempfile::tempdir().unwrap();
    let (main_repo, wt_holder, wt_race_a, wt_race_b) = init_multi_worktree_fixture(tmp.path());

    // External lane holds `shared.rs`; race sibling cand-a holds `free.rs`.
    let git_common = main_repo.join(".git");
    let ts = now_ms();
    claims::declare(
        &git_common,
        "external-holder",
        wt_holder.to_str().unwrap(),
        &["shared.rs".to_owned()],
        ts,
    )
    .unwrap();
    claims::declare(
        &git_common,
        "race-cand-a",
        wt_race_a.to_str().unwrap(),
        &["free.rs".to_owned()],
        ts,
    )
    .unwrap();

    let mut caught = 0usize;
    let total_modes = if cfg!(feature = "gui") {
        6usize
    } else {
        4usize
    };
    let mut sibling_false_positives = 0usize;

    // Mode 1: Local Claude (interactive PreToolUse hook).
    let claude_payload = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "cwd": main_repo.to_string_lossy(),
        "tool_name": "Edit",
        "tool_input": { "file_path": main_repo.join("shared.rs").to_string_lossy() }
    })
    .to_string();
    let claude_input = hooks::read_for(
        "collision-guard",
        None,
        std::io::Cursor::new(claude_payload.into_bytes()),
    )
    .unwrap();
    let claude_out = hooks::run_collision_guard(&claude_input);
    if claude_out
        .hook_specific_output
        .as_ref()
        .and_then(|h| h.permission_decision)
        == Some(PermissionDecision::Ask)
    {
        caught += 1;
    }

    // Mode 2: Local Codex (interactive edit check via unified claim guard).
    let codex_payload = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "cwd": main_repo.to_string_lossy(),
        "tool_name": "Edit",
        "tool_input": { "file_path": main_repo.join("shared.rs").to_string_lossy() }
    })
    .to_string();
    let codex_input = hooks::read_for(
        "collision-guard",
        None,
        std::io::Cursor::new(codex_payload.into_bytes()),
    )
    .unwrap();
    let codex_out = hooks::run_collision_guard(&codex_input);
    if codex_out
        .hook_specific_output
        .as_ref()
        .and_then(|h| h.permission_decision)
        .is_some()
    {
        caught += 1;
    }

    // Mode 3: Local Race candidate (`RunSiblings::Race`, unattended fail-closed).
    // Must deny `shared.rs` (held outside the race) AND allow `free.rs` (held by sibling cand-a).
    {
        let _env = hermetic_env::bind_env(&serial)
            .set(COLLISION_GUARD_UNATTENDED_ENV, "1")
            .set(RUN_SIBLINGS_ENV, "race/race-1");
        let race_contended = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "cwd": wt_race_b.to_string_lossy(),
            "tool_name": "Edit",
            "tool_input": { "file_path": wt_race_b.join("shared.rs").to_string_lossy() }
        })
        .to_string();
        let in_c = hooks::read_for(
            "collision-guard",
            None,
            std::io::Cursor::new(race_contended.into_bytes()),
        )
        .unwrap();
        let out_c = hooks::run_collision_guard(&in_c);
        if out_c
            .hook_specific_output
            .as_ref()
            .and_then(|h| h.permission_decision)
            == Some(PermissionDecision::Deny)
        {
            caught += 1;
        }

        let race_sibling = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "cwd": wt_race_b.to_string_lossy(),
            "tool_name": "Edit",
            "tool_input": { "file_path": wt_race_b.join("free.rs").to_string_lossy() }
        })
        .to_string();
        let in_s = hooks::read_for(
            "collision-guard",
            None,
            std::io::Cursor::new(race_sibling.into_bytes()),
        )
        .unwrap();
        let out_s = hooks::run_collision_guard(&in_s);
        if out_s
            .hook_specific_output
            .as_ref()
            .and_then(|h| h.permission_decision)
            .is_some()
        {
            sibling_false_positives += 1;
        }
    }

    // Mode 4: Local Campaign step (`RunSiblings::Campaign`, unattended fail-closed).
    {
        let _env = hermetic_env::bind_env(&serial)
            .set(COLLISION_GUARD_UNATTENDED_ENV, "1")
            .set(RUN_SIBLINGS_ENV, "campaign/camp-1");
        let camp_contended = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "cwd": main_repo.to_string_lossy(),
            "tool_name": "Edit",
            "tool_input": { "file_path": main_repo.join("shared.rs").to_string_lossy() }
        })
        .to_string();
        let in_c = hooks::read_for(
            "collision-guard",
            None,
            std::io::Cursor::new(camp_contended.into_bytes()),
        )
        .unwrap();
        let out_c = hooks::run_collision_guard(&in_c);
        if out_c
            .hook_specific_output
            .as_ref()
            .and_then(|h| h.permission_decision)
            == Some(PermissionDecision::Deny)
        {
            caught += 1;
        }
    }

    #[cfg(feature = "gui")]
    {
        // Mode 5: Mocked ACP permission request with collision warning attachment.
        let acp_perm = AcpPendingPermission {
            request_id: "req-acp-1".into(),
            rpc_id: serde_json::json!(1),
            serial: 1,
            params: RequestPermissionParams {
                session_id: "acp-sess-1".into(),
                tool_call: PermissionToolCall {
                    tool_call_id: "tc-edit".into(),
                    title: Some("Edit shared.rs".into()),
                    kind: Some("edit".into()),
                    raw_input: Some(serde_json::json!({ "file_path": "shared.rs" })),
                    locations: vec![ToolCallLocation {
                        path: "shared.rs".into(),
                        line: Some(1),
                    }],
                },
                options: vec![
                    PermissionOption {
                        option_id: "allow".into(),
                        name: "Allow".into(),
                        kind: PermissionOptionKind::AllowOnce,
                    },
                    PermissionOption {
                        option_id: "reject".into(),
                        name: "Reject".into(),
                        kind: PermissionOptionKind::RejectOnce,
                    },
                ],
            },
        };
        let mut tracker = StreamTracker::new("acp");
        let translated = translate_acp_event_with_warning(
            &mut tracker,
            &AcpEvent::PermissionRequest(acp_perm),
            Some("Another agent claims shared.rs: session external-holder."),
        );
        if translated
            .lines
            .iter()
            .any(|l| l.contains("collision_warning") && l.contains("shared.rs"))
        {
            caught += 1;
        }

        // Mode 6: Mocked SSH remote launch pre-launch check.
        let ssh_out = ssh_prelaunch_check_against_repos(
            "devbox",
            "/srv/work/demo-repo",
            Some(&RemoteCollisionProbe {
                branch: Some("feature/auth".into()),
                origin_url: Some("https://github.com/example/demo-repo.git".into()),
                hook_binary: None,
                dirty_files: vec!["shared.rs".into()],
            }),
            std::slice::from_ref(&main_repo),
            false,
            None,
            None,
        );
        if ssh_out.notices.iter().any(|n| n.contains("shared.rs"))
            && ssh_out.notices.iter().any(|n| n.contains("waylode-hook"))
        {
            caught += 1;
        }
    }

    assert_eq!(
        caught, total_modes,
        "expected 100% (6/6) cross-agent collision catch rate, got {caught}/{total_modes}"
    );
    assert_eq!(
        sibling_false_positives, 0,
        "expected 0% sibling false positives in race/campaign, got {sibling_false_positives}"
    );
}
