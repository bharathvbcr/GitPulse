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
