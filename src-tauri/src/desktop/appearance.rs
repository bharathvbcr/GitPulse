//! Single Rust-backed appearance authority across every desktop window.
//!
//! Main window, detached `PopoutShell` windows, and the menu-bar `StatusApp`
//! popover may run in separate webview instances that do not share
//! `localStorage`. This coordinator holds the authoritative theme polarity and
//! appearance preferences, keeps `MenuState`'s `theme-system` / `theme-light` /
//! `theme-dark` checked items in lockstep, persists state across restarts, and
//! broadcasts one [`APPEARANCE_CHANGED_EVENT`] (`waylode:appearance-changed`)
//! to every window on every change.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime};

use super::actions;
use super::menu;
use super::popover;
use super::DesktopState;

/// Broadcast to all Tauri windows whenever theme polarity or appearance tokens change.
pub const APPEARANCE_CHANGED_EVENT: &str = "waylode:appearance-changed";

/// Bounded size of serialized appearance preferences JSON accepted over IPC.
pub const MAX_APPEARANCE_JSON_BYTES: usize = 256 * 1024;

const APPEARANCE_STATE_FILE: &str = "appearance_state.json";

/// Monotonic sequence counter for [`AppearanceSnapshot::seq`].
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

fn next_seq() -> u64 {
    SEQUENCE.fetch_add(1, Ordering::SeqCst)
}

/// Authoritative appearance snapshot broadcast to every window and returned by
/// [`cmd_get_appearance`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceSnapshot {
    /// `"system"`, `"light"`, or `"dark"`.
    pub theme_preference: String,
    /// `"light"` or `"dark"`.
    pub resolved_theme: String,
    /// Serialized `AppearancePrefs` JSON (accent, custom theme, density,
    /// backdrop, fonts, etc.), or `None` before the frontend publishes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance_json: Option<String>,
    /// Monotonically increasing sequence number so stale IPC replies never
    /// overwrite newer broadcast events.
    pub seq: u64,
}

impl Default for AppearanceSnapshot {
    fn default() -> Self {
        Self {
            theme_preference: "system".to_string(),
            resolved_theme: "dark".to_string(),
            appearance_json: None,
            seq: 0,
        }
    }
}

/// Partial or full update submitted by a window via [`cmd_set_appearance`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_preference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_theme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance_json: Option<String>,
}

/// Persisted on-disk representation (omits transient `seq`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedAppearance {
    theme_preference: String,
    resolved_theme: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    appearance_json: Option<String>,
}

/// Validates and normalizes a theme preference string.
pub fn normalize_preference(raw: &str) -> Result<&'static str, String> {
    match raw {
        "system" => Ok("system"),
        "light" => Ok("light"),
        "dark" => Ok("dark"),
        other => Err(format!("Unsupported theme preference: {other}")),
    }
}

/// Validates and normalizes a resolved theme polarity string.
pub fn normalize_resolved(raw: &str) -> Result<&'static str, String> {
    match raw {
        "light" => Ok("light"),
        "dark" => Ok("dark"),
        other => Err(format!("Unsupported resolved theme: {other}")),
    }
}

/// Maps a theme preference to its corresponding native menu item id.
pub fn menu_item_for_preference(preference: &str) -> &'static str {
    match preference {
        "light" => actions::THEME_LIGHT,
        "dark" => actions::THEME_DARK,
        _ => actions::THEME_SYSTEM,
    }
}

/// Extracts the active theme preference from `MenuState::checked`, if present.
pub fn preference_from_menu_checked(checked: &[String]) -> Option<&'static str> {
    if checked.iter().any(|id| id == actions::THEME_LIGHT) {
        Some("light")
    } else if checked.iter().any(|id| id == actions::THEME_DARK) {
        Some("dark")
    } else if checked.iter().any(|id| id == actions::THEME_SYSTEM) {
        Some("system")
    } else {
        None
    }
}

/// Keeps `MenuState::checked` consistent with the coordinator's theme preference
/// by ensuring exactly one of `theme-system`, `theme-light`, `theme-dark` is checked.
pub fn sync_menu_checked(checked: &mut Vec<String>, preference: &str) -> bool {
    let target = menu_item_for_preference(preference);
    let already_exact = checked.iter().filter(|id| is_theme_check_id(id)).count() == 1
        && checked.iter().any(|id| id == target);
    if already_exact {
        return false;
    }
    checked.retain(|id| !is_theme_check_id(id));
    checked.push(target.to_string());
    true
}

fn is_theme_check_id(id: &str) -> bool {
    matches!(
        id,
        actions::THEME_SYSTEM | actions::THEME_LIGHT | actions::THEME_DARK
    )
}

fn default_state_path() -> Option<PathBuf> {
    crate::tool_config::default_config_dir().map(|dir| dir.join(APPEARANCE_STATE_FILE))
}

fn load_persisted(path: &Path) -> Option<PersistedAppearance> {
    let raw = fs::read_to_string(path).ok()?;
    let parsed: PersistedAppearance = serde_json::from_str(&raw).ok()?;
    let pref = normalize_preference(&parsed.theme_preference).ok()?;
    let resolved = normalize_resolved(&parsed.resolved_theme).ok()?;
    let appearance_json = parsed
        .appearance_json
        .filter(|json| json.len() <= MAX_APPEARANCE_JSON_BYTES);
    Some(PersistedAppearance {
        theme_preference: pref.to_string(),
        resolved_theme: resolved.to_string(),
        appearance_json,
    })
}

fn save_persisted(path: &Path, snapshot: &AppearanceSnapshot) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let payload = PersistedAppearance {
        theme_preference: snapshot.theme_preference.clone(),
        resolved_theme: snapshot.resolved_theme.clone(),
        appearance_json: snapshot.appearance_json.clone(),
    };
    if let Ok(serialized) = serde_json::to_string(&payload) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, serialized).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}

/// Process-wide appearance state held inside [`DesktopState`].
pub struct AppearanceCoordinator {
    state: Mutex<AppearanceSnapshot>,
    persist_path: Option<PathBuf>,
}

impl Default for AppearanceCoordinator {
    fn default() -> Self {
        Self::new(default_state_path())
    }
}

impl AppearanceCoordinator {
    pub fn new(persist_path: Option<PathBuf>) -> Self {
        let initial = persist_path
            .as_deref()
            .and_then(load_persisted)
            .map(|persisted| AppearanceSnapshot {
                theme_preference: persisted.theme_preference,
                resolved_theme: persisted.resolved_theme,
                appearance_json: persisted.appearance_json,
                seq: next_seq(),
            })
            .unwrap_or_else(|| AppearanceSnapshot {
                seq: next_seq(),
                ..AppearanceSnapshot::default()
            });
        Self {
            state: Mutex::new(initial),
            persist_path,
        }
    }

    /// Returns a clone of the current authoritative snapshot.
    pub fn snapshot(&self) -> AppearanceSnapshot {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Applies an update, returning `(snapshot, changed)`.
    pub fn apply_update(
        &self,
        update: AppearanceUpdate,
    ) -> Result<(AppearanceSnapshot, bool), String> {
        if let Some(ref json) = update.appearance_json {
            if json.len() > MAX_APPEARANCE_JSON_BYTES {
                return Err(format!(
                    "Appearance payload exceeds {MAX_APPEARANCE_JSON_BYTES} byte limit"
                ));
            }
            // Validate that appearance_json is syntactically valid JSON object.
            let parsed: serde_json::Value = serde_json::from_str(json)
                .map_err(|err| format!("Invalid appearance JSON: {err}"))?;
            if !parsed.is_object() {
                return Err("Appearance JSON must be a JSON object".to_string());
            }
        }
        let next_pref = match update.theme_preference.as_deref() {
            Some(raw) => Some(normalize_preference(raw)?),
            None => None,
        };
        let next_resolved = match update.resolved_theme.as_deref() {
            Some(raw) => Some(normalize_resolved(raw)?),
            None => None,
        };

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut changed = false;

        if let Some(pref) = next_pref {
            if guard.theme_preference != pref {
                guard.theme_preference = pref.to_string();
                changed = true;
            }
            if next_resolved.is_none()
                && (pref == "light" || pref == "dark")
                && guard.resolved_theme != pref
            {
                guard.resolved_theme = pref.to_string();
                changed = true;
            }
        }
        if let Some(resolved) = next_resolved {
            if guard.resolved_theme != resolved {
                guard.resolved_theme = resolved.to_string();
                changed = true;
            }
        }
        if let Some(json) = update.appearance_json {
            if guard.appearance_json.as_deref() != Some(json.as_str()) {
                guard.appearance_json = Some(json);
                changed = true;
            }
        }

        if changed {
            guard.seq = next_seq();
            let snapshot = guard.clone();
            drop(guard);
            if let Some(path) = self.persist_path.as_deref() {
                save_persisted(path, &snapshot);
            }
            Ok((snapshot, true))
        } else {
            Ok((guard.clone(), false))
        }
    }

    /// Toggles between light and dark polarity based on the current resolved theme.
    pub fn toggle_theme(&self) -> AppearanceSnapshot {
        let current = self.snapshot();
        let next = if current.resolved_theme == "dark" {
            "light"
        } else {
            "dark"
        };
        let (snapshot, _) = self
            .apply_update(AppearanceUpdate {
                theme_preference: Some(next.to_string()),
                resolved_theme: Some(next.to_string()),
                appearance_json: None,
            })
            .expect("normalized theme toggle cannot fail");
        snapshot
    }
}

/// Broadcasts `snapshot` to all windows and reconciles `MenuState.checked`.
pub fn publish_and_sync_menu<R: Runtime>(
    app: &AppHandle<R>,
    snapshot: &AppearanceSnapshot,
    sync_menu: bool,
) {
    if sync_menu {
        if let Some(desktop) = app.try_state::<DesktopState>() {
            let updated_menu = {
                let mut guard = desktop
                    .menu_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if sync_menu_checked(&mut guard.checked, &snapshot.theme_preference) {
                    Some(guard.clone())
                } else {
                    None
                }
            };
            if let Some(menu_state) = updated_menu {
                if let Some(native_menu) = app.menu() {
                    if let Err(err) = menu::apply_presentation(&native_menu, &menu_state) {
                        log::warn!(target: "desktop", "appearance menu presentation sync failed: {err}");
                    }
                }
                if let Err(err) = popover::publish(app, &menu_state) {
                    log::warn!(target: "desktop", "appearance popover state sync failed: {err}");
                }
            }
        }
    }
    if let Err(err) = app.emit(APPEARANCE_CHANGED_EVENT, snapshot) {
        log::warn!(target: "desktop", "could not emit {APPEARANCE_CHANGED_EVENT}: {err}");
    }
}

/// Reconciles the appearance coordinator when `set_menu_state` carries a theme
/// check item, keeping `MenuState` and the coordinator in lockstep.
pub fn reconcile_from_menu_state<R: Runtime>(app: &AppHandle<R>, checked: &[String]) {
    let Some(pref) = preference_from_menu_checked(checked) else {
        return;
    };
    let Some(desktop) = app.try_state::<DesktopState>() else {
        return;
    };
    let update = AppearanceUpdate {
        theme_preference: Some(pref.to_string()),
        resolved_theme: if pref == "light" || pref == "dark" {
            Some(pref.to_string())
        } else {
            None
        },
        appearance_json: None,
    };
    if let Ok((snapshot, changed)) = desktop.appearance.apply_update(update) {
        if changed {
            publish_and_sync_menu(app, &snapshot, false);
        }
    }
}

/// Handles a native menu theme action directly in Rust so every window updates
/// immediately even if the main window is hibernated.
pub fn handle_theme_menu_action<R: Runtime>(app: &AppHandle<R>, action: &actions::NativeAction) {
    let Some(desktop) = app.try_state::<DesktopState>() else {
        return;
    };
    let snapshot = match action {
        actions::NativeAction::ToggleTheme => Some(desktop.appearance.toggle_theme()),
        actions::NativeAction::ThemeSystem => desktop
            .appearance
            .apply_update(AppearanceUpdate {
                theme_preference: Some("system".to_string()),
                resolved_theme: None,
                appearance_json: None,
            })
            .ok()
            .map(|(snap, _)| snap),
        actions::NativeAction::ThemeLight => desktop
            .appearance
            .apply_update(AppearanceUpdate {
                theme_preference: Some("light".to_string()),
                resolved_theme: Some("light".to_string()),
                appearance_json: None,
            })
            .ok()
            .map(|(snap, _)| snap),
        actions::NativeAction::ThemeDark => desktop
            .appearance
            .apply_update(AppearanceUpdate {
                theme_preference: Some("dark".to_string()),
                resolved_theme: Some("dark".to_string()),
                appearance_json: None,
            })
            .ok()
            .map(|(snap, _)| snap),
        _ => None,
    };
    if let Some(snapshot) = snapshot {
        publish_and_sync_menu(app, &snapshot, true);
    }
}

#[tauri::command]
pub fn cmd_get_appearance(app: AppHandle) -> AppearanceSnapshot {
    app.state::<DesktopState>().appearance.snapshot()
}

#[tauri::command]
pub fn cmd_set_appearance(
    app: AppHandle,
    update: AppearanceUpdate,
) -> Result<AppearanceSnapshot, String> {
    let (snapshot, changed) = app
        .state::<DesktopState>()
        .appearance
        .apply_update(update)?;
    if changed {
        publish_and_sync_menu(&app, &snapshot, true);
    }
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tauri::Listener;

    #[test]
    fn sync_menu_checked_keeps_single_active_theme_item() {
        let mut checked = vec!["fleet".to_string(), actions::THEME_DARK.to_string()];
        assert!(sync_menu_checked(&mut checked, "light"));
        assert!(checked.contains(&"fleet".to_string()));
        assert!(checked.contains(&actions::THEME_LIGHT.to_string()));
        assert!(!checked.contains(&actions::THEME_DARK.to_string()));
        assert!(!checked.contains(&actions::THEME_SYSTEM.to_string()));
        // Calling again with same preference is a no-op.
        assert!(!sync_menu_checked(&mut checked, "light"));
    }

    #[test]
    fn coordinator_persists_and_increments_seq() {
        let dir =
            std::env::temp_dir().join(format!("waylode-appearance-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("appearance_state.json");

        let coord = AppearanceCoordinator::new(Some(path.clone()));
        let initial = coord.snapshot();
        assert_eq!(initial.theme_preference, "system");

        let (updated, changed) = coord
            .apply_update(AppearanceUpdate {
                theme_preference: Some("light".to_string()),
                resolved_theme: Some("light".to_string()),
                appearance_json: Some(r#"{"accent":"cobalt"}"#.to_string()),
            })
            .expect("valid update");
        assert!(changed);
        assert!(updated.seq > initial.seq);
        assert_eq!(updated.theme_preference, "light");
        assert_eq!(updated.resolved_theme, "light");
        assert_eq!(
            updated.appearance_json.as_deref(),
            Some(r#"{"accent":"cobalt"}"#)
        );

        // Reloading from disk restores the persisted state.
        let reloaded = AppearanceCoordinator::new(Some(path.clone())).snapshot();
        assert_eq!(reloaded.theme_preference, "light");
        assert_eq!(reloaded.resolved_theme, "light");
        assert_eq!(
            reloaded.appearance_json.as_deref(),
            Some(r#"{"accent":"cobalt"}"#)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn coordinator_rejects_invalid_theme_and_non_object_json() {
        let coord = AppearanceCoordinator::new(None);
        assert!(coord
            .apply_update(AppearanceUpdate {
                theme_preference: Some("neon".to_string()),
                ..Default::default()
            })
            .is_err());
        assert!(coord
            .apply_update(AppearanceUpdate {
                appearance_json: Some("[1, 2, 3]".to_string()),
                ..Default::default()
            })
            .is_err());
    }

    #[test]
    fn publish_broadcasts_appearance_changed_and_syncs_menu_state() {
        let app = tauri::test::mock_builder()
            .manage(DesktopState::default())
            .build(crate::context())
            .expect("mock app");

        let seen: Arc<Mutex<Vec<AppearanceSnapshot>>> = Arc::default();
        {
            let seen = Arc::clone(&seen);
            app.handle()
                .listen_any(APPEARANCE_CHANGED_EVENT, move |event| {
                    if let Ok(snap) = serde_json::from_str::<AppearanceSnapshot>(event.payload()) {
                        seen.lock().unwrap().push(snap);
                    }
                });
        }

        let (snapshot, changed) = app
            .state::<DesktopState>()
            .appearance
            .apply_update(AppearanceUpdate {
                theme_preference: Some("light".to_string()),
                resolved_theme: Some("light".to_string()),
                appearance_json: Some(r#"{"backdrop":"neural"}"#.to_string()),
            })
            .expect("update");
        assert!(changed);
        publish_and_sync_menu(app.handle(), &snapshot, true);

        let menu = super::super::menu_state(app.handle());
        assert!(menu.checked.contains(&actions::THEME_LIGHT.to_string()));
        assert!(!menu.checked.contains(&actions::THEME_DARK.to_string()));
        assert!(!menu.checked.contains(&actions::THEME_SYSTEM.to_string()));

        let received = seen.lock().unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].theme_preference, "light");
        assert_eq!(received[0].resolved_theme, "light");
        assert_eq!(
            received[0].appearance_json.as_deref(),
            Some(r#"{"backdrop":"neural"}"#)
        );
    }
}
