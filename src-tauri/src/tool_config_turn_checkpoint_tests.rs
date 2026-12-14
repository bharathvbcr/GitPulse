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
fn it_defaults_to_metadata_mode_with_full_snapshots_off_when_absent() {
    assert!(!TurnCheckpointSettings::default().enabled);
    assert_eq!(
        TurnCheckpointSettings::default().effective_mode(),
        TurnCheckpointMode::Metadata
    );
    assert!(!ToolConfig::default().turn_checkpoints.enabled);
    let absent = turn_checkpoint_settings_in(dir_with(None).path());
    assert!(!absent.enabled);
    assert_eq!(absent.effective_mode(), TurnCheckpointMode::Metadata);
    let omitted = turn_checkpoint_settings_in(dir_with(Some(r#"{"version":1}"#)).path());
    assert!(!omitted.enabled);
    assert_eq!(omitted.effective_mode(), TurnCheckpointMode::Metadata);
}

#[test]
fn it_reads_the_documented_keys_and_modes() {
    let on = dir_with(Some(r#"{"version":1,"turn_checkpoints":{"enabled":true}}"#));
    let on_cfg = turn_checkpoint_settings_in(on.path());
    assert!(on_cfg.enabled);
    assert_eq!(on_cfg.effective_mode(), TurnCheckpointMode::Full);

    let off = dir_with(Some(
        r#"{"version":1,"turn_checkpoints":{"enabled":false}}"#,
    ));
    let off_cfg = turn_checkpoint_settings_in(off.path());
    assert!(!off_cfg.enabled);
    assert_eq!(off_cfg.effective_mode(), TurnCheckpointMode::Off);

    let mode_off = dir_with(Some(r#"{"version":1,"turn_checkpoints":{"mode":"off"}}"#));
    assert_eq!(
        turn_checkpoint_settings_in(mode_off.path()).effective_mode(),
        TurnCheckpointMode::Off
    );

    let mode_meta = dir_with(Some(
        r#"{"version":1,"turn_checkpoints":{"mode":"metadata"}}"#,
    ));
    let meta_cfg = turn_checkpoint_settings_in(mode_meta.path());
    assert!(!meta_cfg.enabled);
    assert_eq!(meta_cfg.effective_mode(), TurnCheckpointMode::Metadata);

    let mode_full = dir_with(Some(r#"{"version":1,"turn_checkpoints":{"mode":"full"}}"#));
    let full_cfg = turn_checkpoint_settings_in(mode_full.path());
    assert!(full_cfg.enabled);
    assert_eq!(full_cfg.effective_mode(), TurnCheckpointMode::Full);
}

#[test]
fn an_unreadable_block_or_file_is_off_and_costs_no_other_setting() {
    for text in [
        r#"{"version":1,"turn_checkpoints":{"enabled":true,"surprise":1}}"#,
        r#"{"version":1,"turn_checkpoints":{"enabled":"yes"}}"#,
        r#"{"version":1,"turn_checkpoints":{"mode":"invalid"}}"#,
        r#"{"version":1,"turn_checkpoints":7}"#,
    ] {
        let dir = dir_with(Some(text));
        let s = turn_checkpoint_settings_in(dir.path());
        assert!(!s.enabled, "{text}");
        assert_eq!(s.effective_mode(), TurnCheckpointMode::Off, "{text}");
        let cfg = read_disk(&dir.path().join("tools.json")).expect("the rest still parses");
        assert!(!cfg.turn_checkpoints.enabled);
        assert_eq!(
            cfg.turn_checkpoints.effective_mode(),
            TurnCheckpointMode::Off
        );
    }
    let broken = dir_with(Some("{ not json"));
    let broken_cfg = turn_checkpoint_settings_in(broken.path());
    assert!(!broken_cfg.enabled);
    assert_eq!(broken_cfg.effective_mode(), TurnCheckpointMode::Off);
}

#[test]
fn the_default_is_not_written_and_an_enabled_value_round_trips() {
    let text = serde_json::to_string(&ToolConfig::default()).unwrap();
    assert!(!text.contains("turn_checkpoints"), "{text}");
    let mut cfg = ToolConfig::default();
    cfg.turn_checkpoints.enabled = true;
    cfg.turn_checkpoints.mode = TurnCheckpointMode::Full;
    let text = serde_json::to_string(&cfg).unwrap();
    let back: ToolConfig = serde_json::from_str(&text).unwrap();
    assert!(back.turn_checkpoints.enabled);
    assert_eq!(
        back.turn_checkpoints.effective_mode(),
        TurnCheckpointMode::Full
    );
}
