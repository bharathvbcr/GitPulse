//! `turn_checkpoints.enabled`: off by default, off when unreadable, and kept
//! through a save of an unrelated setting.

use super::*;

fn dir_with(text: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    if let Some(text) = text {
        fs::write(dir.path().join("tools.json"), text).unwrap();
    }
    dir
}

#[test]
fn it_is_off_by_default_and_when_the_file_is_absent() {
    assert!(!TurnCheckpointSettings::default().enabled);
    assert!(!ToolConfig::default().turn_checkpoints.enabled);
    assert!(!turn_checkpoint_settings_in(dir_with(None).path()).enabled);
    assert!(!turn_checkpoint_settings_in(dir_with(Some(r#"{"version":1}"#)).path()).enabled);
}

#[test]
fn it_reads_the_documented_key() {
    let on = dir_with(Some(r#"{"version":1,"turn_checkpoints":{"enabled":true}}"#));
    assert!(turn_checkpoint_settings_in(on.path()).enabled);
    let off = dir_with(Some(
        r#"{"version":1,"turn_checkpoints":{"enabled":false}}"#,
    ));
    assert!(!turn_checkpoint_settings_in(off.path()).enabled);
}

#[test]
fn an_unreadable_block_or_file_is_off_and_costs_no_other_setting() {
    for text in [
        r#"{"version":1,"turn_checkpoints":{"enabled":true,"surprise":1}}"#,
        r#"{"version":1,"turn_checkpoints":{"enabled":"yes"}}"#,
        r#"{"version":1,"turn_checkpoints":7}"#,
    ] {
        let dir = dir_with(Some(text));
        assert!(!turn_checkpoint_settings_in(dir.path()).enabled, "{text}");
        let cfg = read_disk(&dir.path().join("tools.json")).expect("the rest still parses");
        assert!(!cfg.turn_checkpoints.enabled);
    }
    let broken = dir_with(Some("{ not json"));
    assert!(!turn_checkpoint_settings_in(broken.path()).enabled);
}

#[test]
fn the_default_is_not_written_and_an_enabled_value_round_trips() {
    let text = serde_json::to_string(&ToolConfig::default()).unwrap();
    assert!(!text.contains("turn_checkpoints"), "{text}");
    let mut cfg = ToolConfig::default();
    cfg.turn_checkpoints.enabled = true;
    let text = serde_json::to_string(&cfg).unwrap();
    assert!(
        !text.contains("\"repos\""),
        "empty repos map should be omitted: {text}"
    );
    let back: ToolConfig = serde_json::from_str(&text).unwrap();
    assert!(back.turn_checkpoints.enabled);
    assert!(back.turn_checkpoints.repos.is_empty());
}

#[test]
fn per_repo_overrides_resolve_independently_and_preserve_legacy_deserialization() {
    let legacy = dir_with(Some(r#"{"version":1,"turn_checkpoints":{"enabled":true}}"#));
    let legacy_settings = turn_checkpoint_settings_in(legacy.path());
    assert!(legacy_settings.enabled);
    assert!(legacy_settings.repos.is_empty());
    assert!(legacy_settings.is_enabled_for(Some("/repo-a/.git")));

    let scoped = dir_with(Some(
        r#"{"version":1,"turn_checkpoints":{"enabled":false,"repos":{"/repo-a/.git":true}}}"#,
    ));
    let scoped_settings = turn_checkpoint_settings_in(scoped.path());
    assert!(!scoped_settings.enabled);
    assert!(scoped_settings.is_enabled_for(Some("/repo-a/.git")));
    assert!(!scoped_settings.is_enabled_for(Some("/repo-b/.git")));
    assert!(!scoped_settings.is_enabled_for(None));
    assert!(turn_checkpoints_enabled_for_in(
        scoped.path(),
        Some("/repo-a/.git")
    ));
    assert!(!turn_checkpoints_enabled_for_in(
        scoped.path(),
        Some("/repo-b/.git")
    ));

    let view_a = TurnCheckpointSettingsView::from_settings(
        scoped_settings.clone(),
        Some("/repo-a/.git".into()),
    );
    assert!(!view_a.global_enabled);
    assert_eq!(view_a.repo_override, Some(true));
    assert!(view_a.effective_enabled);

    let view_b =
        TurnCheckpointSettingsView::from_settings(scoped_settings, Some("/repo-b/.git".into()));
    assert!(!view_b.global_enabled);
    assert_eq!(view_b.repo_override, None);
    assert!(!view_b.effective_enabled);

    // Global on with explicit per-repo opt-out.
    let opt_out = dir_with(Some(
        r#"{"version":1,"turn_checkpoints":{"enabled":true,"repos":{"/monorepo/.git":false}}}"#,
    ));
    let opt_out_settings = turn_checkpoint_settings_in(opt_out.path());
    assert!(!opt_out_settings.is_enabled_for(Some("/monorepo/.git")));
    assert!(opt_out_settings.is_enabled_for(Some("/other/.git")));
}

#[test]
fn resolve_turn_checkpoints_enabled_shares_common_dir_across_linked_worktrees() {
    let dir = tempfile::tempdir().unwrap();
    let repo_a = dir.path().join("repo-a");
    let repo_b = dir.path().join("repo-b");
    let wt_a = dir.path().join("repo-a-wt");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();

    for repo in [&repo_a, &repo_b] {
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        crate::test_support::git_in(repo, &["add", "README.md"]);
        crate::test_support::git_in(repo, &["commit", "-m", "init"]);
    }
    crate::test_support::git_in(
        &repo_a,
        &["worktree", "add", "-b", "feat/wt", wt_a.to_str().unwrap()],
    );

    let common_a = crate::harness::review::common_dir(&repo_a).unwrap();
    let mut settings = TurnCheckpointSettings::default();
    settings.repos.insert(common_a, true);

    assert!(
        crate::engine::turn_checkpoint::resolve_turn_checkpoints_enabled(&settings, &repo_a),
        "primary worktree of opted-in repo should be enabled"
    );
    assert!(
        crate::engine::turn_checkpoint::resolve_turn_checkpoints_enabled(&settings, &wt_a),
        "linked worktree shares canonical common git dir and should be enabled"
    );
    assert!(
        !crate::engine::turn_checkpoint::resolve_turn_checkpoints_enabled(&settings, &repo_b),
        "unrelated repo must stay off when global default is off"
    );
}
