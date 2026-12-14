//! Unified, versioned user settings store persisted atomically to `<config_dir>/settings.json`.
//!
//! Absorbs all non-binary, non-secret user preferences previously split across
//! frontend `localStorage` keys (`gitpulse_interface_prefs`, `gitpulse_theme_preference`,
//! `waylode.keymap.v1`, `gitpulse_ai_model`, `waylode.notifications.routing.v1`,
//! `waylode.terminal.splitRecipes.v1`) and user-facing sections of `tools.json`.
//!
//! Machine-local runtime state (`repository-trust-v1/`, `hygiene/state.json`,
//! `update-check.json`), binary wallpaper blobs, OS Keychain secrets, and OS
//! Autostart login-item state remain in their dedicated stores.

#[cfg(feature = "gui")]
pub mod watcher;

use crate::tool_config::{self, ToolConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Current schema version written to `<config_dir>/settings.json`.
pub const SETTINGS_SCHEMA_VERSION: u32 = 1;

/// Tauri event emitted when `settings.json` changes via IPC or external file edit.
pub const EVENT_SETTINGS_CHANGED: &str = "settings-changed";

/// Filename inside the Waylode config directory.
pub const SETTINGS_FILENAME: &str = "settings.json";

static REVISION: AtomicU64 = AtomicU64::new(1);
static SETTINGS_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn lock_settings() -> std::sync::MutexGuard<'static, ()> {
    SETTINGS_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Theme preference persisted inside `settings.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThemeSettings {
    #[serde(default = "default_theme_mode")]
    pub mode: String,
}

fn default_theme_mode() -> String {
    "system".to_string()
}

impl Default for ThemeSettings {
    fn default() -> Self {
        Self {
            mode: default_theme_mode(),
        }
    }
}

/// Keymap configuration persisted inside `settings.json` (absorbs `waylode.keymap.v1`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KeymapSettings {
    #[serde(default = "default_keymap_preset")]
    pub preset: String,
    #[serde(default = "default_leader_key")]
    pub leader_key: String,
    #[serde(default)]
    pub keys: Value,
}

fn default_keymap_preset() -> String {
    "default".to_string()
}

fn default_leader_key() -> String {
    "Ctrl+Space".to_string()
}

impl Default for KeymapSettings {
    fn default() -> Self {
        Self {
            preset: default_keymap_preset(),
            leader_key: default_leader_key(),
            keys: Value::Null,
        }
    }
}

/// Notification routing preferences (absorbs `waylode.notifications.routing.v1`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRoutingSettings {
    #[serde(default)]
    pub focus_dnd: bool,
    #[serde(default)]
    pub allow_blocking_in_focus: bool,
    #[serde(default)]
    pub muted_repos: Vec<String>,
    #[serde(default)]
    pub muted_lanes: Vec<String>,
}

/// User-facing sections absorbed from `tools.json` while keeping backward-compatible
/// shims in `tool_config.rs` during the deprecation window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ToolsUserSettings {
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub features: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub session_alerts: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub desktop_chrome: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub notifications: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub agent_defaults: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub agent_launch: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub lappi: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub review_gate: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub verify_status: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub host_load: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub host_load_thresholds: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub host_load_hook_mode: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub host_load_profile: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub host_load_disk_guard: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub turn_checkpoints: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub host_load_leases: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub host_load_idle: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub host_load_sessions: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub host_load_supervisor: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_load_supervisor_terminate: Option<bool>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub manvi_steward: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub idle_memory_mode: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub shared_checkout_guard: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub mcp: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub awake: Value,
}

impl ToolsUserSettings {
    /// Extracts user-facing sections from a `ToolConfig` loaded from `tools.json`.
    pub fn from_tool_config(cfg: &ToolConfig) -> Self {
        let Ok(Value::Object(map)) = serde_json::to_value(cfg) else {
            return Self::default();
        };
        let pick = |k: &str| map.get(k).cloned().unwrap_or(Value::Null);
        Self {
            features: pick("features"),
            session_alerts: pick("session_alerts"),
            desktop_chrome: pick("desktop_chrome"),
            notifications: pick("notifications"),
            agent_defaults: pick("agent_defaults"),
            agent_launch: pick("agent_launch"),
            lappi: pick("lappi"),
            review_gate: pick("review_gate"),
            verify_status: pick("verify_status"),
            host_load: pick("host_load"),
            host_load_thresholds: pick("host_load_thresholds"),
            host_load_hook_mode: pick("host_load_hook_mode"),
            host_load_profile: pick("host_load_profile"),
            host_load_disk_guard: pick("host_load_disk_guard"),
            turn_checkpoints: pick("turn_checkpoints"),
            host_load_leases: pick("host_load_leases"),
            host_load_idle: pick("host_load_idle"),
            host_load_sessions: pick("host_load_sessions"),
            host_load_supervisor: pick("host_load_supervisor"),
            host_load_supervisor_terminate: map
                .get("host_load_supervisor_terminate")
                .and_then(Value::as_bool),
            manvi_steward: pick("manvi_steward"),
            idle_memory_mode: pick("idle_memory_mode"),
            shared_checkout_guard: pick("shared_checkout_guard"),
            mcp: pick("mcp"),
            awake: pick("awake"),
        }
    }
}

/// Canonical, versioned user settings document stored in `<config_dir>/settings.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UserSettings {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default)]
    pub migrated_from_legacy: bool,
    #[serde(default)]
    pub theme: ThemeSettings,
    #[serde(default)]
    pub interface: Map<String, Value>,
    #[serde(default)]
    pub keymap: KeymapSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_model: Option<Value>,
    #[serde(default)]
    pub notifications_routing: NotificationRoutingSettings,
    #[serde(default)]
    pub terminal_split_recipes: Vec<Value>,
    #[serde(default)]
    pub tools: ToolsUserSettings,
    /// Unknown top-level keys preserved across version downgrades.
    #[serde(flatten)]
    pub unknown: Map<String, Value>,
}

fn default_schema_version() -> u32 {
    SETTINGS_SCHEMA_VERSION
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_SCHEMA_VERSION,
            migrated_from_legacy: false,
            theme: ThemeSettings::default(),
            interface: Map::new(),
            keymap: KeymapSettings::default(),
            ai_model: None,
            notifications_routing: NotificationRoutingSettings::default(),
            terminal_split_recipes: Vec::new(),
            tools: ToolsUserSettings::default(),
            unknown: Map::new(),
        }
    }
}

/// Wire snapshot returned by `cmd_settings_get`, `cmd_settings_patch`, and `cmd_settings_reset`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserSettingsSnapshot {
    pub path: String,
    pub settings_json: String,
    pub revision: u64,
    pub migrated: bool,
}

/// Wire payload returned by `cmd_settings_export_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsExportPayload {
    pub path: String,
    pub json: String,
    pub modified_count: u32,
    pub revision: u64,
}

/// Resolves `<config_dir>/settings.json` using the same directory resolution as `tool_config`.
pub fn settings_path() -> Result<PathBuf, String> {
    let dir = tool_config::default_config_dir()
        .ok_or_else(|| "Unable to determine Waylode config directory".to_string())?;
    Ok(dir.join(SETTINGS_FILENAME))
}

/// Validates schema constraints before persisting `UserSettings`.
pub fn validate_settings(settings: &UserSettings) -> Result<(), String> {
    if settings.version == 0 {
        return Err("settings.version must be >= 1".to_string());
    }
    if !matches!(settings.theme.mode.as_str(), "system" | "light" | "dark") {
        return Err(format!(
            "Invalid theme.mode '{}'; expected 'system', 'light', or 'dark'",
            settings.theme.mode
        ));
    }
    if !matches!(settings.keymap.preset.as_str(), "default" | "vim-triage") {
        return Err(format!(
            "Invalid keymap.preset '{}'; expected 'default' or 'vim-triage'",
            settings.keymap.preset
        ));
    }
    if let Some(density) = settings.interface.get("density").and_then(Value::as_str) {
        if !matches!(density, "compact" | "comfortable" | "spacious") {
            return Err(format!(
                "Invalid layout.density '{density}'; expected 'compact', 'comfortable', or 'spacious'"
            ));
        }
    }
    if let Some(tab_width) = settings.interface.get("tabWidth").and_then(Value::as_u64) {
        if !matches!(tab_width, 2 | 4 | 8) {
            return Err(format!("Invalid tabWidth {tab_width}; expected 2, 4, or 8"));
        }
    }
    if let Some(scrollback) = settings
        .interface
        .get("terminalScrollback")
        .and_then(Value::as_u64)
    {
        if !(500..=100_000).contains(&scrollback) {
            return Err(format!(
                "Invalid terminalScrollback {scrollback}; expected 500..=100000"
            ));
        }
    }
    if let Some(agent_scrollback) = settings
        .interface
        .get("terminalAgentScrollback")
        .and_then(Value::as_u64)
    {
        if !(500..=100_000).contains(&agent_scrollback) {
            return Err(format!(
                "Invalid terminalAgentScrollback {agent_scrollback}; expected 500..=100000"
            ));
        }
    }
    Ok(())
}

/// Collapses legacy duplicate flags into their canonical keys.
///
/// - `showHarnessBadges`, `statusBarWidgets.manvi`, `hide:manvi` -> `statusBarWidgets.manvi` & `showHarnessBadges` kept in sync, `hide:manvi` removed.
/// - `showLanguageBar`, `statusBarWidgets.language` -> `statusBarWidgets.language` & `showLanguageBar` kept in sync.
/// - `statusBarWidgets.host_load`, `hide:host-load` -> `statusBarWidgets.host_load`, `hide:host-load` removed.
/// - `interface.keymapOverrides` -> merged into `keymap.keys.global` and cleared from `interface`.
pub fn collapse_duplicate_flags(settings: &mut UserSettings) {
    // 1. Check features.disabled for hide:manvi / hide:host-load
    let mut hide_manvi = false;
    let mut hide_host_load = false;
    if let Some(disabled) = settings
        .tools
        .features
        .as_object_mut()
        .and_then(|obj| obj.get_mut("disabled"))
        .and_then(Value::as_array_mut)
    {
        disabled.retain(|entry| match entry.as_str() {
            Some("hide:manvi") => {
                hide_manvi = true;
                false
            }
            Some("hide:host-load") => {
                hide_host_load = true;
                false
            }
            _ => true,
        });
    }

    // 2. Reconcile Manvi badge visibility
    let show_harness = settings
        .interface
        .get("showHarnessBadges")
        .and_then(Value::as_bool);
    let widget_manvi = settings
        .interface
        .get("statusBarWidgets")
        .and_then(Value::as_object)
        .and_then(|w| w.get("manvi"))
        .and_then(Value::as_bool);
    if hide_manvi || show_harness == Some(false) || widget_manvi == Some(false) {
        let canonical_manvi =
            !hide_manvi && show_harness.unwrap_or(true) && widget_manvi.unwrap_or(true);
        settings.interface.insert(
            "showHarnessBadges".to_string(),
            Value::Bool(canonical_manvi),
        );
        set_status_bar_widget(&mut settings.interface, "manvi", canonical_manvi);
    }

    // 3. Reconcile Language mix visibility
    let show_lang = settings
        .interface
        .get("showLanguageBar")
        .and_then(Value::as_bool);
    let widget_lang = settings
        .interface
        .get("statusBarWidgets")
        .and_then(Value::as_object)
        .and_then(|w| w.get("language"))
        .and_then(Value::as_bool);
    if show_lang == Some(false) || widget_lang == Some(false) {
        let canonical_lang = show_lang.unwrap_or(true) && widget_lang.unwrap_or(true);
        settings
            .interface
            .insert("showLanguageBar".to_string(), Value::Bool(canonical_lang));
        set_status_bar_widget(&mut settings.interface, "language", canonical_lang);
    }

    // 4. Reconcile Host load visibility
    if hide_host_load {
        set_status_bar_widget(&mut settings.interface, "host_load", false);
    }

    // 5. Collapse interface.keymapOverrides into keymap.keys.global
    if let Some(overrides) = settings
        .interface
        .remove("keymapOverrides")
        .and_then(|v| v.as_object().cloned())
    {
        if !overrides.is_empty() {
            let keys_obj = ensure_keymap_keys_object(&mut settings.keymap.keys);
            let global = keys_obj
                .entry("global".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(global_map) = global.as_object_mut() {
                for (action_id, chord) in overrides {
                    if let Some(chord_str) = chord.as_str() {
                        if !chord_str.trim().is_empty() {
                            global_map
                                .insert(chord_str.trim().to_string(), Value::String(action_id));
                        }
                    }
                }
            }
        }
    }
}

fn set_status_bar_widget(interface: &mut Map<String, Value>, widget: &str, visible: bool) {
    let entry = interface
        .entry("statusBarWidgets".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    if let Some(map) = entry.as_object_mut() {
        map.insert(widget.to_string(), Value::Bool(visible));
    }
}

fn ensure_keymap_keys_object(keys: &mut Value) -> &mut Map<String, Value> {
    if !keys.is_object() {
        *keys = json!({
            "version": 2,
            "global": {},
            "terminal": {},
            "tasks": {},
            "diff": {},
            "views": {},
            "leader": {}
        });
    }
    keys.as_object_mut().expect("keymap keys is an object")
}

/// Applies a dotted canonical key (e.g. `"theme.mode"`, `"layout.density"`, `"statusBar.languageMix"`)
/// directly to `UserSettings`.
fn apply_canonical_key(
    settings: &mut UserSettings,
    key: &str,
    value: Value,
) -> Result<bool, String> {
    match key {
        "theme.mode" => {
            let mode = value
                .as_str()
                .ok_or_else(|| "theme.mode must be a string".to_string())?;
            settings.theme.mode = mode.to_string();
            Ok(true)
        }
        "layout.density" => {
            settings.interface.insert("density".to_string(), value);
            Ok(true)
        }
        "statusBar.languageMix" => {
            let v = value
                .as_bool()
                .ok_or_else(|| "statusBar.languageMix must be a boolean".to_string())?;
            settings
                .interface
                .insert("showLanguageBar".to_string(), Value::Bool(v));
            set_status_bar_widget(&mut settings.interface, "language", v);
            Ok(true)
        }
        "statusBar.manvi" => {
            let v = value
                .as_bool()
                .ok_or_else(|| "statusBar.manvi must be a boolean".to_string())?;
            settings
                .interface
                .insert("showHarnessBadges".to_string(), Value::Bool(v));
            set_status_bar_widget(&mut settings.interface, "manvi", v);
            Ok(true)
        }
        "statusBar.hostLoad" => {
            let v = value
                .as_bool()
                .ok_or_else(|| "statusBar.hostLoad must be a boolean".to_string())?;
            set_status_bar_widget(&mut settings.interface, "host_load", v);
            Ok(true)
        }
        _ if key.starts_with("interface.") => {
            let field = &key["interface.".len()..];
            if field.is_empty() {
                return Err("Empty interface field key".to_string());
            }
            if value.is_null() {
                settings.interface.remove(field);
            } else {
                settings.interface.insert(field.to_string(), value);
            }
            Ok(true)
        }
        _ if key.starts_with("statusBar.") => {
            let widget = &key["statusBar.".len()..];
            let v = value
                .as_bool()
                .ok_or_else(|| format!("{key} must be a boolean"))?;
            set_status_bar_widget(&mut settings.interface, widget, v);
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Applies an idempotent first-launch legacy import payload from frontend `localStorage` keys.
/// If `settings.migrated_from_legacy` is already true, this is a no-op so user customizations
/// in `settings.json` are never overwritten.
pub fn apply_legacy_import(settings: &mut UserSettings, legacy: &Map<String, Value>) -> bool {
    if settings.migrated_from_legacy {
        return false;
    }

    if let Some(theme_mode) = legacy
        .get("gitpulse_theme_preference")
        .and_then(Value::as_str)
    {
        if matches!(theme_mode, "system" | "light" | "dark") && settings.theme.mode == "system" {
            settings.theme.mode = theme_mode.to_string();
        }
    }

    if let Some(iface) = legacy
        .get("gitpulse_interface_prefs")
        .and_then(Value::as_object)
    {
        for (k, v) in iface {
            settings
                .interface
                .entry(k.clone())
                .or_insert_with(|| v.clone());
        }
    }

    if let Some(keymap_raw) = legacy.get("waylode.keymap.v1").and_then(Value::as_object) {
        if let Some(preset) = keymap_raw.get("preset").and_then(Value::as_str) {
            if matches!(preset, "default" | "vim-triage") {
                settings.keymap.preset = preset.to_string();
            }
        }
        if let Some(leader) = keymap_raw.get("leaderKey").and_then(Value::as_str) {
            settings.keymap.leader_key = leader.trim().to_string();
        }
        if let Some(keys) = keymap_raw.get("keys") {
            if settings.keymap.keys.is_null() {
                settings.keymap.keys = keys.clone();
            }
        }
    }

    if let Some(ai_model) = legacy.get("gitpulse_ai_model") {
        if !ai_model.is_null() && settings.ai_model.is_none() {
            settings.ai_model = Some(ai_model.clone());
        }
    }

    if let Some(routing) = legacy.get("waylode.notifications.routing.v1") {
        if let Ok(parsed) = serde_json::from_value::<NotificationRoutingSettings>(routing.clone()) {
            settings.notifications_routing = parsed;
        }
    }

    if let Some(recipes) = legacy
        .get("waylode.terminal.splitRecipes.v1")
        .and_then(Value::as_array)
    {
        if settings.terminal_split_recipes.is_empty() {
            settings.terminal_split_recipes = recipes.clone();
        }
    }

    collapse_duplicate_flags(settings);
    settings.migrated_from_legacy = true;
    true
}

/// Applies a partial JSON patch to `UserSettings` and validates the result before returning.
pub fn apply_patch(settings: &mut UserSettings, patch: &Value) -> Result<(), String> {
    let obj = patch
        .as_object()
        .ok_or_else(|| "Settings patch must be a JSON object".to_string())?;

    let mut candidate = settings.clone();

    if let Some(legacy) = obj.get("legacyImport").and_then(Value::as_object) {
        apply_legacy_import(&mut candidate, legacy);
    }

    for (key, value) in obj {
        if key == "legacyImport" {
            continue;
        }
        if apply_canonical_key(&mut candidate, key, value.clone())? {
            continue;
        }
        match key.as_str() {
            "version" => {
                if let Some(v) = value.as_u64() {
                    candidate.version = v as u32;
                }
            }
            "theme" => {
                if let Some(theme_obj) = value.as_object() {
                    if let Some(mode) = theme_obj.get("mode").and_then(Value::as_str) {
                        candidate.theme.mode = mode.to_string();
                    }
                }
            }
            "interface" => {
                if let Some(iface_obj) = value.as_object() {
                    for (ik, iv) in iface_obj {
                        if iv.is_null() {
                            candidate.interface.remove(ik);
                        } else {
                            candidate.interface.insert(ik.clone(), iv.clone());
                        }
                    }
                    // Keep canonical duplicates synchronized when patched through interface.*
                    if let Some(v) = iface_obj.get("showHarnessBadges").and_then(Value::as_bool) {
                        set_status_bar_widget(&mut candidate.interface, "manvi", v);
                    }
                    if let Some(v) = iface_obj.get("showLanguageBar").and_then(Value::as_bool) {
                        set_status_bar_widget(&mut candidate.interface, "language", v);
                    }
                    if let Some(widgets) =
                        iface_obj.get("statusBarWidgets").and_then(Value::as_object)
                    {
                        if let Some(v) = widgets.get("manvi").and_then(Value::as_bool) {
                            candidate
                                .interface
                                .insert("showHarnessBadges".to_string(), Value::Bool(v));
                        }
                        if let Some(v) = widgets.get("language").and_then(Value::as_bool) {
                            candidate
                                .interface
                                .insert("showLanguageBar".to_string(), Value::Bool(v));
                        }
                    }
                }
            }
            "keymap" => {
                if let Some(km) = value.as_object() {
                    if let Some(preset) = km.get("preset").and_then(Value::as_str) {
                        candidate.keymap.preset = preset.to_string();
                    }
                    if let Some(leader) = km.get("leaderKey").and_then(Value::as_str) {
                        candidate.keymap.leader_key = leader.to_string();
                    }
                    if let Some(keys) = km.get("keys") {
                        candidate.keymap.keys = keys.clone();
                    }
                }
            }
            "aiModel" => {
                candidate.ai_model = if value.is_null() {
                    None
                } else {
                    Some(value.clone())
                };
            }
            "notificationsRouting" => {
                let parsed = serde_json::from_value::<NotificationRoutingSettings>(value.clone())
                    .map_err(|e| format!("Invalid notificationsRouting: {e}"))?;
                candidate.notifications_routing = parsed;
            }
            "terminalSplitRecipes" => {
                let arr = value
                    .as_array()
                    .ok_or_else(|| "terminalSplitRecipes must be an array".to_string())?;
                candidate.terminal_split_recipes = arr.clone();
            }
            "tools" => {
                let parsed = serde_json::from_value::<ToolsUserSettings>(value.clone())
                    .map_err(|e| format!("Invalid tools settings: {e}"))?;
                candidate.tools = parsed;
            }
            "migratedFromLegacy" => {
                if let Some(b) = value.as_bool() {
                    candidate.migrated_from_legacy = b;
                }
            }
            _ => {
                candidate.unknown.insert(key.clone(), value.clone());
            }
        }
    }

    validate_settings(&candidate)?;
    *settings = candidate;
    Ok(())
}

/// Resets either specific canonical keys or all settings to schema defaults.
pub fn reset_keys(settings: &mut UserSettings, keys: Option<&[String]>) {
    let Some(keys) = keys.filter(|k| !k.is_empty()) else {
        let migrated = settings.migrated_from_legacy;
        *settings = UserSettings {
            migrated_from_legacy: migrated,
            ..UserSettings::default()
        };
        return;
    };

    for key in keys {
        match key.as_str() {
            "theme.mode" | "theme" => settings.theme = ThemeSettings::default(),
            "layout.density" => {
                settings.interface.remove("density");
            }
            "statusBar.languageMix" => {
                settings.interface.remove("showLanguageBar");
                set_status_bar_widget(&mut settings.interface, "language", true);
            }
            "statusBar.manvi" => {
                settings.interface.remove("showHarnessBadges");
                set_status_bar_widget(&mut settings.interface, "manvi", true);
            }
            "statusBar.hostLoad" => {
                set_status_bar_widget(&mut settings.interface, "host_load", true);
            }
            "keymap" => settings.keymap = KeymapSettings::default(),
            "aiModel" => settings.ai_model = None,
            "notificationsRouting" => {
                settings.notifications_routing = NotificationRoutingSettings::default();
            }
            "terminalSplitRecipes" => settings.terminal_split_recipes.clear(),
            "tools" => settings.tools = ToolsUserSettings::default(),
            k if k.starts_with("interface.") => {
                let field = &k["interface.".len()..];
                settings.interface.remove(field);
            }
            k => {
                settings.interface.remove(k);
            }
        }
    }
}

/// Counts modified top-level / interface entries relative to defaults.
pub fn count_modified_entries(settings: &UserSettings) -> u32 {
    let mut count = 0u32;
    if settings.theme.mode != "system" {
        count += 1;
    }
    count += settings.interface.len() as u32;
    if settings.keymap != KeymapSettings::default() {
        count += 1;
    }
    if settings.ai_model.is_some() {
        count += 1;
    }
    if settings.notifications_routing != NotificationRoutingSettings::default() {
        count += 1;
    }
    if !settings.terminal_split_recipes.is_empty() {
        count += 1;
    }
    count
}

/// Loads `<dir>/settings.json`, or creates it atomically (importing `tools.json` if present).
pub fn load_from_dir(dir: &Path) -> Result<(PathBuf, UserSettings), String> {
    let path = dir.join(SETTINGS_FILENAME);
    if path.exists() {
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        let mut parsed: UserSettings = serde_json::from_str(&raw)
            .map_err(|e| format!("Failed to parse {}: {e}", path.display()))?;
        if parsed.version == 0 {
            parsed.version = SETTINGS_SCHEMA_VERSION;
        }
        return Ok((path, parsed));
    }

    let mut initial = UserSettings::default();
    let tools_path = dir.join("tools.json");
    if let Ok(raw_tools) = std::fs::read_to_string(&tools_path) {
        if let Ok(tool_cfg) = serde_json::from_str::<tool_config::ToolConfig>(&raw_tools) {
            initial.tools = ToolsUserSettings::from_tool_config(&tool_cfg);
            collapse_duplicate_flags(&mut initial);
        }
    }
    save_to_path(&path, &initial)?;
    Ok((path, initial))
}

/// Persists `UserSettings` atomically (temp sibling + fsync + rename) via `devmap_query::write_atomic`.
pub fn save_to_path(path: &Path, settings: &UserSettings) -> Result<(), String> {
    validate_settings(settings)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed to create settings directory {}: {e}",
                parent.display()
            )
        })?;
    }
    let body = serde_json::to_string_pretty(settings)
        .map_err(|e| format!("Failed to serialize settings.json: {e}"))?;
    devmap_query::write_atomic(path, format!("{body}\n").as_bytes())
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    Ok(())
}

/// Reads the current snapshot from `<config_dir>/settings.json`.
pub fn get_snapshot() -> Result<UserSettingsSnapshot, String> {
    let _guard = lock_settings();
    let path = settings_path()?;
    let dir = path
        .parent()
        .ok_or_else(|| "Invalid settings.json path".to_string())?;
    let (resolved, settings) = load_from_dir(dir)?;
    let settings_json = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
    Ok(UserSettingsSnapshot {
        path: resolved.display().to_string(),
        settings_json,
        revision: REVISION.load(Ordering::SeqCst),
        migrated: settings.migrated_from_legacy,
    })
}

/// Applies a partial JSON patch, validates, writes atomically, and returns the updated snapshot.
pub fn patch_snapshot(patch: &Value) -> Result<UserSettingsSnapshot, String> {
    let _guard = lock_settings();
    let path = settings_path()?;
    let dir = path
        .parent()
        .ok_or_else(|| "Invalid settings.json path".to_string())?;
    let (resolved, mut settings) = load_from_dir(dir)?;
    apply_patch(&mut settings, patch)?;
    save_to_path(&resolved, &settings)?;
    let rev = REVISION.fetch_add(1, Ordering::SeqCst) + 1;
    let settings_json = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
    Ok(UserSettingsSnapshot {
        path: resolved.display().to_string(),
        settings_json,
        revision: rev,
        migrated: settings.migrated_from_legacy,
    })
}

/// Resets specific keys (or all settings when `keys` is empty/None) and writes atomically.
pub fn reset_snapshot(keys: Option<Vec<String>>) -> Result<UserSettingsSnapshot, String> {
    let _guard = lock_settings();
    let path = settings_path()?;
    let dir = path
        .parent()
        .ok_or_else(|| "Invalid settings.json path".to_string())?;
    let (resolved, mut settings) = load_from_dir(dir)?;
    reset_keys(&mut settings, keys.as_deref());
    save_to_path(&resolved, &settings)?;
    let rev = REVISION.fetch_add(1, Ordering::SeqCst) + 1;
    let settings_json = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
    Ok(UserSettingsSnapshot {
        path: resolved.display().to_string(),
        settings_json,
        revision: rev,
        migrated: settings.migrated_from_legacy,
    })
}

/// Exports the canonical pretty-printed `settings.json` payload.
pub fn export_json_payload() -> Result<SettingsExportPayload, String> {
    let _guard = lock_settings();
    let path = settings_path()?;
    let dir = path
        .parent()
        .ok_or_else(|| "Invalid settings.json path".to_string())?;
    let (resolved, settings) = load_from_dir(dir)?;
    let json = serde_json::to_string_pretty(&settings)
        .map_err(|e| format!("Failed to serialize settings.json: {e}"))?;
    Ok(SettingsExportPayload {
        path: resolved.display().to_string(),
        json,
        modified_count: count_modified_entries(&settings),
        revision: REVISION.load(Ordering::SeqCst),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn round_trip_serialization_and_atomic_write() {
        let tmp = TempDir::new().expect("tempdir");
        let (path, mut settings) = load_from_dir(tmp.path()).expect("init");
        assert!(path.exists());
        assert_eq!(settings.version, SETTINGS_SCHEMA_VERSION);

        apply_patch(
            &mut settings,
            &json!({
                "theme.mode": "dark",
                "layout.density": "compact",
                "statusBar.languageMix": false,
                "interface.terminalGpu": false
            }),
        )
        .expect("patch");
        save_to_path(&path, &settings).expect("save");

        let (_, reloaded) = load_from_dir(tmp.path()).expect("reload");
        assert_eq!(reloaded.theme.mode, "dark");
        assert_eq!(reloaded.interface.get("density"), Some(&json!("compact")));
        assert_eq!(
            reloaded.interface.get("showLanguageBar"),
            Some(&json!(false))
        );
        assert_eq!(reloaded.interface.get("terminalGpu"), Some(&json!(false)));
    }

    #[test]
    fn validation_rejects_invalid_values() {
        let mut settings = UserSettings::default();
        let err = apply_patch(&mut settings, &json!({ "theme.mode": "sepia" }))
            .expect_err("invalid theme mode must fail");
        assert!(err.contains("Invalid theme.mode"));

        let err2 = apply_patch(&mut settings, &json!({ "interface.tabWidth": 3 }))
            .expect_err("invalid tabWidth must fail");
        assert!(err2.contains("Invalid tabWidth"));

        // Original settings remain untouched after failed validation
        assert_eq!(settings.theme.mode, "system");
    }

    #[test]
    fn legacy_migration_is_idempotent_and_collapses_duplicates() {
        let mut settings = UserSettings::default();
        settings.tools.features = json!({
            "disabled": ["hide:manvi", "hide:host-load", "view:insights"]
        });

        let legacy = json!({
            "gitpulse_theme_preference": "dark",
            "gitpulse_interface_prefs": {
                "density": "compact",
                "showHarnessBadges": true,
                "showLanguageBar": false,
                "statusBarWidgets": {
                    "language": true,
                    "manvi": true,
                    "host_load": true
                },
                "keymapOverrides": {
                    "palette.open": "CmdOrCtrl+P"
                }
            },
            "waylode.keymap.v1": {
                "preset": "vim-triage",
                "leaderKey": "Space",
                "keys": {
                    "version": 2,
                    "global": {}
                }
            },
            "gitpulse_ai_model": { "provider": "local", "model": "qwen2.5" },
            "waylode.notifications.routing.v1": {
                "focusDnd": true,
                "allowBlockingInFocus": true,
                "mutedRepos": ["/tmp/repo"],
                "mutedLanes": []
            },
            "waylode.terminal.splitRecipes.v1": [
                { "id": "r1", "name": "Dev" }
            ]
        });

        let applied = apply_legacy_import(&mut settings, legacy.as_object().expect("obj"));
        assert!(applied);
        assert!(settings.migrated_from_legacy);
        assert_eq!(settings.theme.mode, "dark");
        assert_eq!(settings.interface.get("density"), Some(&json!("compact")));
        // hide:manvi collapsed into showHarnessBadges=false & statusBarWidgets.manvi=false
        assert_eq!(
            settings.interface.get("showHarnessBadges"),
            Some(&json!(false))
        );
        assert_eq!(
            settings
                .interface
                .get("statusBarWidgets")
                .and_then(|v| v.get("manvi")),
            Some(&json!(false))
        );
        // hide:host-load collapsed into statusBarWidgets.host_load=false
        assert_eq!(
            settings
                .interface
                .get("statusBarWidgets")
                .and_then(|v| v.get("host_load")),
            Some(&json!(false))
        );
        // showLanguageBar=false collapsed into statusBarWidgets.language=false
        assert_eq!(
            settings
                .interface
                .get("statusBarWidgets")
                .and_then(|v| v.get("language")),
            Some(&json!(false))
        );
        // hide:manvi & hide:host-load removed from features.disabled while keeping view:insights
        assert_eq!(
            settings.tools.features.get("disabled"),
            Some(&json!(["view:insights"]))
        );
        // keymapOverrides merged into keymap.keys.global and cleared from interface
        assert!(!settings.interface.contains_key("keymapOverrides"));
        assert_eq!(
            settings
                .keymap
                .keys
                .get("global")
                .and_then(|g| g.get("CmdOrCtrl+P")),
            Some(&json!("palette.open"))
        );

        // Now user changes theme to light; re-running migration must be a no-op!
        settings.theme.mode = "light".to_string();
        let second = apply_legacy_import(&mut settings, legacy.as_object().expect("obj"));
        assert!(!second);
        assert_eq!(settings.theme.mode, "light");
    }

    #[test]
    fn reset_single_key_and_reset_all() {
        let mut settings = UserSettings::default();
        settings.migrated_from_legacy = true;
        apply_patch(
            &mut settings,
            &json!({
                "theme.mode": "dark",
                "layout.density": "compact",
                "statusBar.languageMix": false
            }),
        )
        .expect("patch");

        reset_keys(&mut settings, Some(&["theme.mode".to_string()]));
        assert_eq!(settings.theme.mode, "system");
        assert_eq!(settings.interface.get("density"), Some(&json!("compact")));

        reset_keys(&mut settings, None);
        assert_eq!(settings.theme.mode, "system");
        assert!(settings.interface.is_empty());
        // Resetting preferences keeps migrated_from_legacy=true so legacy localStorage won't resurrect
        assert!(settings.migrated_from_legacy);
    }
}
