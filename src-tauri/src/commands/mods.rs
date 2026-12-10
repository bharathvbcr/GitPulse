use super::{off_thread, CommandError, IpcError};
use crate::mods::package::install_mod_from_source;
use crate::mods::registry::ModsSnapshot;
use crate::mods::watcher::{ModsChangedPayload, EVENT_MODS_CHANGED};
use crate::mods::{set_safe_mode, ModsState};

fn mods_changed_payload(snap: &ModsSnapshot) -> ModsChangedPayload {
    ModsChangedPayload {
        revision: snap.revision,
    }
}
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
        let reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(reg.snapshot(&disabled))
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_mods_install(
    app: AppHandle,
    state: State<'_, ModsState>,
    source: String,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsSnapshot, IpcError> {
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    let snap = off_thread(move || {
        let root = {
            let reg = registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.root_dir.clone()
        };
        install_mod_from_source(&source, &root).map_err(CommandError::from)?;
        let reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(reg.snapshot(&disabled))
    })
    .await?;
    let _ = app.emit(EVENT_MODS_CHANGED, mods_changed_payload(&snap));
    Ok(snap)
}

#[tauri::command(async)]
pub async fn cmd_mods_set_enabled(
    app: AppHandle,
    state: State<'_, ModsState>,
    mod_id: String,
    enabled: bool,
    expected_sha256: Option<String>,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsSnapshot, IpcError> {
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    let snap = off_thread(move || {
        let mut reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reg.set_enabled(&mod_id, enabled, expected_sha256.as_deref())
            .map_err(CommandError::from)?;
        Ok(reg.snapshot(&disabled))
    })
    .await?;
    let _ = app.emit(EVENT_MODS_CHANGED, mods_changed_payload(&snap));
    Ok(snap)
}

#[tauri::command(async)]
pub async fn cmd_mods_uninstall(
    app: AppHandle,
    state: State<'_, ModsState>,
    mod_id: String,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsSnapshot, IpcError> {
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    let snap = off_thread(move || {
        let mut reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reg.remove_mod(&mod_id).map_err(CommandError::from)?;
        Ok(reg.snapshot(&disabled))
    })
    .await?;
    let _ = app.emit(EVENT_MODS_CHANGED, mods_changed_payload(&snap));
    Ok(snap)
}

#[tauri::command(async)]
pub async fn cmd_mods_approve_consent(
    app: AppHandle,
    state: State<'_, ModsState>,
    mod_id: String,
    sha256: String,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsSnapshot, IpcError> {
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    let snap = off_thread(move || {
        let mut reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reg.approve_consent(&mod_id, &sha256)
            .map_err(CommandError::from)?;
        Ok(reg.snapshot(&disabled))
    })
    .await?;
    let _ = app.emit(EVENT_MODS_CHANGED, mods_changed_payload(&snap));
    Ok(snap)
}

#[tauri::command(async)]
pub async fn cmd_mods_safe_mode(
    app: AppHandle,
    state: State<'_, ModsState>,
    enabled: Option<bool>,
    reason: Option<String>,
    disabled_features: Option<Vec<String>>,
) -> Result<ModsSnapshot, IpcError> {
    let changed = if let Some(on) = enabled {
        set_safe_mode(on, reason);
        true
    } else {
        false
    };
    let registry = Arc::clone(&state.registry);
    let disabled = disabled_features.unwrap_or_default();
    let snap = off_thread(move || {
        let reg = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(reg.snapshot(&disabled))
    })
    .await?;
    if changed {
        let _ = app.emit(EVENT_MODS_CHANGED, mods_changed_payload(&snap));
    }
    Ok(snap)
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

    #[test]
    fn mods_changed_payload_carries_monotonic_snapshot_revision() {
        let tmp = tempfile::tempdir().unwrap();
        let mod_dir = tmp.path().join("theme-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("manifest.json"),
            serde_json::json!({
                "schema": crate::mods::schema::MOD_SCHEMA_ID,
                "id": "theme-mod",
                "name": "Theme Mod",
                "version": "1.0.0",
                "css_file": "theme.css"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(mod_dir.join("theme.css"), ".gp-card { color: red }").unwrap();

        let mut reg = crate::mods::registry::ModRegistry::load(tmp.path());
        let initial = reg.snapshot(&[]);
        let hash = initial.mods[0].content_sha256.clone();

        reg.set_enabled("theme-mod", true, Some(&hash)).unwrap();
        let after_toggle = reg.snapshot(&[]);
        assert!(after_toggle.revision > initial.revision);
        let payload = mods_changed_payload(&after_toggle);
        assert_eq!(payload.revision, after_toggle.revision);
    }
}
