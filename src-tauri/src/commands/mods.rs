use super::{off_thread, CommandError, IpcError};
use crate::mods::package::install_mod_from_source;
use crate::mods::registry::{ModsDeltaEvent, ModsSnapshot};
use crate::mods::watcher::EVENT_MODS_CHANGED;
use crate::mods::ModsState;
use crate::tool_config::{self, ToolConfig};
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};

#[tauri::command(async)]
pub async fn cmd_mods_list(
    state: State<'_, ModsState>,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsSnapshot, IpcError> {
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    off_thread(move || {
        let mut reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(reg.refresh_snapshot(&disabled))
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_mods_install(
    app: AppHandle,
    state: State<'_, ModsState>,
    source: String,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsDeltaEvent, IpcError> {
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    let delta = off_thread(move || {
        let root = {
            let reg = registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.root_dir.clone()
        };
        let manifest = install_mod_from_source(&source, &root).map_err(CommandError::from)?;
        let mut reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let delta = reg
            .sync_mod_ids(&[manifest.id], Some(&disabled))
            .unwrap_or_else(|| reg.noop_delta());
        Ok(delta)
    })
    .await?;
    let _ = app.emit(EVENT_MODS_CHANGED, &delta);
    Ok(delta)
}

#[tauri::command(async)]
pub async fn cmd_mods_set_enabled(
    app: AppHandle,
    state: State<'_, ModsState>,
    mod_id: String,
    enabled: bool,
    expected_sha256: Option<String>,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsDeltaEvent, IpcError> {
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    let delta = off_thread(move || {
        let mut reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reg.set_enabled_delta(&mod_id, enabled, expected_sha256.as_deref(), &disabled)
            .map_err(CommandError::from)
    })
    .await?;
    let _ = app.emit(EVENT_MODS_CHANGED, &delta);
    Ok(delta)
}

#[tauri::command(async)]
pub async fn cmd_mods_uninstall(
    app: AppHandle,
    state: State<'_, ModsState>,
    mod_id: String,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsDeltaEvent, IpcError> {
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    let delta = off_thread(move || {
        let mut reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reg.remove_mod_delta(&mod_id, &disabled)
            .map_err(CommandError::from)
    })
    .await?;
    let _ = app.emit(EVENT_MODS_CHANGED, &delta);
    Ok(delta)
}

#[tauri::command(async)]
pub async fn cmd_mods_approve_consent(
    app: AppHandle,
    state: State<'_, ModsState>,
    mod_id: String,
    sha256: String,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsDeltaEvent, IpcError> {
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    let delta = off_thread(move || {
        let mut reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reg.approve_consent_delta(&mod_id, &sha256, &disabled)
            .map_err(CommandError::from)
    })
    .await?;
    let _ = app.emit(EVENT_MODS_CHANGED, &delta);
    Ok(delta)
}

#[tauri::command(async)]
pub async fn cmd_mods_safe_mode(
    app: AppHandle,
    state: State<'_, ModsState>,
    enabled: Option<bool>,
    reason: Option<String>,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsDeltaEvent, IpcError> {
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    let (delta, changed) = off_thread(move || {
        let mut reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(reg.apply_safe_mode_delta(enabled, reason, &disabled))
    })
    .await?;
    if changed {
        let _ = app.emit(EVENT_MODS_CHANGED, &delta);
    }
    Ok(delta)
}

/// Preferences a person may carry to another machine. Protection modes (the
/// shared-checkout guard, host-load and idle-memory modes, the MCP tool
/// families) are deliberately absent: a file must never be able to switch one
/// of them, so they are neither exported nor imported.
const CONFIG_EXPORT_SCHEMA: &str = "waylode-tools-export/1";

#[tauri::command(async)]
pub async fn cmd_config_export() -> Result<Value, IpcError> {
    off_thread(|| {
        let cfg = tool_config::load().map_err(CommandError::from)?;
        Ok(json!({
            "schema": CONFIG_EXPORT_SCHEMA,
            "session_alerts": cfg.session_alerts,
            "desktop_chrome": cfg.desktop_chrome,
            "notifications": cfg.notifications
        }))
    })
    .await
}

/// What a config import carries, parsed and validated before anything is written.
#[derive(Debug, Default)]
struct ConfigImport {
    session_alerts: Option<tool_config::SessionAlertSettings>,
    desktop_chrome: Option<tool_config::DesktopChromeSettings>,
    notifications: Option<tool_config::NotificationPreferences>,
}

/// Reads `key` of an import payload when it is present. A value that does not
/// fit is refused, not skipped, so a half-applied import cannot look like a
/// complete one.
fn import_field<T: serde::de::DeserializeOwned>(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<T>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(value) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|error| format!("Config import: invalid \"{key}\": {error}")),
    }
}

/// Parses an import payload. Each block goes through the validation its normal
/// save uses, so an import cannot store what Settings would refuse.
fn parse_config_import(payload: &Value) -> Result<ConfigImport, String> {
    let obj = payload
        .as_object()
        .ok_or("Config import payload must be a JSON object")?;
    if obj.get("schema").and_then(|v| v.as_str()) != Some(CONFIG_EXPORT_SCHEMA) {
        return Err(format!(
            "Unsupported schema; expected '{CONFIG_EXPORT_SCHEMA}'"
        ));
    }
    let import = ConfigImport {
        session_alerts: import_field(obj, "session_alerts")?,
        desktop_chrome: import_field(obj, "desktop_chrome")?,
        notifications: import_field(obj, "notifications")?,
    };
    if let Some(alerts) = &import.session_alerts {
        alerts
            .validate()
            .map_err(|error| format!("Config import: invalid \"session_alerts\": {error}"))?;
    }
    Ok(import)
}

#[tauri::command(async)]
pub async fn cmd_config_import(payload: Value) -> Result<ToolConfig, IpcError> {
    off_thread(move || {
        let import = parse_config_import(&payload).map_err(CommandError::from)?;
        tool_config::update(|cfg| {
            if let Some(next) = import.session_alerts {
                cfg.session_alerts = next;
            }
            if let Some(next) = import.desktop_chrome {
                cfg.desktop_chrome = next;
            }
            if let Some(next) = import.notifications {
                cfg.notifications = next;
            }
            Ok(cfg.clone())
        })
        .map_err(CommandError::from)
    })
    .await
}

#[cfg(test)]
mod config_import_tests {
    use super::*;

    fn payload(session_alerts: Value) -> Value {
        json!({ "schema": CONFIG_EXPORT_SCHEMA, "session_alerts": session_alerts })
    }

    fn alerts(quiet_start: Value, quiet_end: Value) -> Value {
        json!({
            "enabled": true, "sound": false, "shell_bell": false,
            "configure_agents": true, "hook_bridge": true,
            "quiet_start": quiet_start, "quiet_end": quiet_end
        })
    }

    #[test]
    fn an_import_cannot_store_session_alerts_the_normal_save_refuses() {
        for bad in [
            alerts(json!(2000), json!(10)),
            alerts(json!(60), Value::Null),
            alerts(json!(60), json!(60)),
        ] {
            let error = parse_config_import(&payload(bad.clone())).unwrap_err();
            assert!(error.contains("session_alerts"), "{bad}: {error}");
        }
        let ok = parse_config_import(&payload(alerts(json!(60), json!(120)))).unwrap();
        assert_eq!(ok.session_alerts.unwrap().quiet_start, Some(60));
    }

    #[test]
    fn an_import_refuses_what_it_cannot_read_and_never_carries_protection_modes() {
        assert!(parse_config_import(&json!([])).is_err());
        assert!(parse_config_import(&json!({ "schema": "other/1" })).is_err());
        assert!(parse_config_import(&payload(json!("nope"))).is_err());
        let carried = json!({
            "schema": CONFIG_EXPORT_SCHEMA,
            "shared_checkout_guard": "off",
            "mcp": { "devmap": false }
        });
        let import = parse_config_import(&carried).unwrap();
        assert!(import.session_alerts.is_none());
        assert!(import.desktop_chrome.is_none() && import.notifications.is_none());
    }
}

#[cfg(test)]
mod delta_ipc_tests {
    use super::*;
    use crate::mods::registry::ModRegistry;
    use crate::mods::schema::MOD_SCHEMA_ID;
    use std::fs;
    use tauri::Listener;

    #[test]
    fn mod_mutations_and_watcher_sync_emit_monotonic_typed_delta_payloads() {
        let tmp = tempfile::tempdir().unwrap();
        let write_mod = |id: &str, css: &str| {
            let dir = tmp.path().join(id);
            fs::create_dir_all(&dir).unwrap();
            let manifest = json!({
                "schema": MOD_SCHEMA_ID,
                "id": id,
                "name": id,
                "version": "1.0.0",
                "css_file": "theme.css"
            });
            fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(dir.join("theme.css"), css).unwrap();
        };
        write_mod("alpha", ".a { color: red }");
        write_mod("beta", ".b { color: blue }");

        let app = tauri::test::mock_builder()
            .build(crate::context())
            .expect("mock app builds");
        let received: Arc<std::sync::Mutex<Vec<ModsDeltaEvent>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let recv_clone = Arc::clone(&received);
        app.listen(EVENT_MODS_CHANGED, move |event| {
            let payload: ModsDeltaEvent =
                serde_json::from_str(event.payload()).expect("valid ModsDeltaEvent JSON");
            recv_clone.lock().unwrap().push(payload);
        });

        let mut reg = ModRegistry::load(tmp.path());
        let snap = reg.refresh_snapshot(&[]);
        assert_eq!(snap.sequence, 0);
        let alpha_sha = snap.mods[0].content_sha256.clone();

        // 1. Toggle alpha enabled -> emits sequence 1 with only alpha in `updated`.
        let delta1 = reg
            .set_enabled_delta("alpha", true, Some(&alpha_sha), &[])
            .unwrap();
        app.emit(EVENT_MODS_CHANGED, &delta1).unwrap();

        // 2. Watcher sync after editing beta -> emits sequence 2 with only beta in `updated`.
        fs::write(tmp.path().join("beta/theme.css"), ".b { color: green }").unwrap();
        let delta2 = reg
            .sync_mod_ids(&["beta".to_string()], None)
            .expect("watcher sync delta");
        app.emit(EVENT_MODS_CHANGED, &delta2).unwrap();

        // 3. Uninstall beta -> emits sequence 3 with "beta" in `removed`.
        let delta3 = reg.remove_mod_delta("beta", &[]).unwrap();
        app.emit(EVENT_MODS_CHANGED, &delta3).unwrap();

        let events = received.lock().unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].sequence, 1);
        assert_eq!(events[0].updated.len(), 1);
        assert_eq!(events[0].updated[0].manifest.id, "alpha");
        assert!(events[0].updated[0].active);

        assert_eq!(events[1].sequence, 2);
        assert_eq!(events[1].updated.len(), 1);
        assert_eq!(events[1].updated[0].manifest.id, "beta");

        assert_eq!(events[2].sequence, 3);
        assert_eq!(events[2].removed, vec!["beta".to_string()]);
        assert!(events[2].updated.is_empty());
    }
}
