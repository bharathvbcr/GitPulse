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
    let back: ToolConfig = serde_json::from_str(&text).unwrap();
    assert!(back.turn_checkpoints.enabled);
}

#[test]
fn per_repository_overrides_take_precedence_over_global_default() {
    let mut settings = TurnCheckpointSettings::default();
    assert!(!settings.effective_for(Some("/repo-a/.git")));
    assert!(!settings.effective_for(Some("/repo-b/.git")));

    // Enable only repo-a; repo-b stays off.
    settings.repositories.insert("/repo-a/.git".into(), true);
    assert!(settings.effective_for(Some("/repo-a/.git")));
    assert!(!settings.effective_for(Some("/repo-b/.git")));
    assert_eq!(settings.repo_override("/repo-a/.git"), Some(true));
    assert_eq!(settings.repo_override("/repo-b/.git"), None);

    // Enable global default and explicitly disable repo-b.
    settings.enabled = true;
    settings.repositories.insert("/repo-b/.git".into(), false);
    assert!(settings.effective_for(Some("/repo-a/.git")));
    assert!(!settings.effective_for(Some("/repo-b/.git")));
    assert!(settings.effective_for(Some("/repo-c/.git")));

    // Round-trip serialization preserves both global default and per-repo overrides.
    let mut cfg = ToolConfig::default();
    cfg.turn_checkpoints = settings.clone();
    let raw = serde_json::to_string(&cfg).unwrap();
    let parsed: ToolConfig = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed.turn_checkpoints, settings);

    // Legacy tools.json with only `{ "turn_checkpoints": { "enabled": true } }` still parses.
    let legacy = dir_with(Some(r#"{"version":1,"turn_checkpoints":{"enabled":true}}"#));
    let loaded = turn_checkpoint_settings_in(legacy.path());
    assert!(loaded.enabled);
    assert!(loaded.repositories.is_empty());
    assert!(loaded.effective_for(Some("/any-repo/.git")));
}
