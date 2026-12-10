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
        "empty repos map omitted: {text}"
    );
    let back: ToolConfig = serde_json::from_str(&text).unwrap();
    assert!(back.turn_checkpoints.enabled);
    assert!(back.turn_checkpoints.repos.is_empty());
}

#[test]
fn per_repo_overrides_precedence_and_round_trip() {
    let json = r#"{
        "version": 1,
        "turn_checkpoints": {
            "enabled": false,
            "repos": {
                "/repos/service/.git": true,
                "/repos/monorepo/.git": false
            }
        }
    }"#;
    let dir = dir_with(Some(json));
    let settings = turn_checkpoint_settings_in(dir.path());
    assert!(!settings.enabled);
    assert!(settings.any_enabled());
    assert!(settings.effective_for(Some("/repos/service/.git")));
    assert!(!settings.effective_for(Some("/repos/monorepo/.git")));
    assert!(!settings.effective_for(Some("/repos/other/.git")));
    assert!(!settings.effective_for(None));

    // When global default is true, an explicit false override still disables that repo.
    let mut global_on = settings.clone();
    global_on.enabled = true;
    assert!(global_on.effective_for(Some("/repos/service/.git")));
    assert!(!global_on.effective_for(Some("/repos/monorepo/.git")));
    assert!(global_on.effective_for(Some("/repos/other/.git")));
    assert!(global_on.effective_for(None));

    // View helper reflects override and effective state accurately.
    let view = turn_checkpoint_policy_view_from(settings, Some("/repos/service/.git".into()));
    assert!(!view.default_enabled);
    assert_eq!(view.repo_override, Some(true));
    assert!(view.effective_enabled);
}

#[test]
fn legacy_block_deserializes_with_empty_repos_and_applies_everywhere() {
    // From #567: a legacy `{ "enabled": true }` block keeps working and the
    // global default applies to every repository.
    let legacy = dir_with(Some(r#"{"version":1,"turn_checkpoints":{"enabled":true}}"#));
    let legacy_settings = turn_checkpoint_settings_in(legacy.path());
    assert!(legacy_settings.enabled);
    assert!(legacy_settings.repos.is_empty());
    assert!(legacy_settings.effective_for(Some("/repo-a/.git")));

    let view_b = turn_checkpoint_policy_view_from(
        turn_checkpoint_settings_in(
            dir_with(Some(
                r#"{"version":1,"turn_checkpoints":{"enabled":false,"repos":{"/repo-a/.git":true}}}"#,
            ))
            .path(),
        ),
        Some("/repo-b/.git".into()),
    );
    assert!(!view_b.default_enabled);
    assert_eq!(view_b.repo_override, None);
    assert!(!view_b.effective_enabled);
}

#[test]
fn per_repo_override_shares_common_dir_across_linked_worktrees() {
    // From #567, adapted to the merged `turn_checkpoint_enabled_for_cwd` gate.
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

    let common_a = crate::engine::find_git_root(&repo_a)
        .and_then(|root| crate::engine::git_cli::resolve_git_common_dir(&root).ok())
        .and_then(|dir| dir.to_str().map(str::to_string))
        .expect("common dir of repo-a");
    let mut settings = TurnCheckpointSettings::default();
    settings.repos.insert(common_a, true);

    assert!(
        crate::engine::turn_checkpoint::turn_checkpoint_enabled_for_cwd(&repo_a, &settings),
        "primary worktree of opted-in repo should be enabled"
    );
    assert!(
        crate::engine::turn_checkpoint::turn_checkpoint_enabled_for_cwd(&wt_a, &settings),
        "linked worktree shares canonical common git dir and should be enabled"
    );
    assert!(
        !crate::engine::turn_checkpoint::turn_checkpoint_enabled_for_cwd(&repo_b, &settings),
        "unrelated repo must stay off when global default is off"
    );
}
