use super::*;

#[test]
fn turn_checkpoint_settings_commands_default_off_and_persist() {
    let serial = crate::test_support::env::env_serial();
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("tools.json");
    let _env = crate::test_support::env::bind_env(&serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &path)
        .invalidating(crate::tool_config::invalidate_cache);

    let initial = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings())
        .expect("cmd_turn_checkpoint_settings initial");
    assert!(
        !initial.enabled,
        "turn checkpoints must stay opt-in by default"
    );
    assert_eq!(initial.capture_supported, cfg!(target_os = "macos"));

    let enabled = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings_save(
        crate::tool_config::TurnCheckpointSettings { enabled: true },
    ))
    .expect("cmd_turn_checkpoint_settings_save enable");
    assert!(enabled.enabled);
    assert_eq!(enabled.capture_supported, cfg!(target_os = "macos"));

    crate::tool_config::invalidate_cache();
    let reloaded = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings())
        .expect("cmd_turn_checkpoint_settings reload");
    assert!(reloaded.enabled);

    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read tools.json"))
            .expect("parse tools.json");
    assert_eq!(raw["turn_checkpoints"]["enabled"], true);

    let disabled = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings_save(
        crate::tool_config::TurnCheckpointSettings { enabled: false },
    ))
    .expect("cmd_turn_checkpoint_settings_save disable");
    assert!(!disabled.enabled);

    crate::tool_config::invalidate_cache();
    let reloaded_off = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings())
        .expect("cmd_turn_checkpoint_settings reload off");
    assert!(!reloaded_off.enabled);
}
