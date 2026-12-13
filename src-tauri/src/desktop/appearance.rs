//! Backend-owned appearance authority with Tauri event fan-out.
//!
//! Stores the resolved theme preference, bounded appearance tokens, native
//! glass preference, reduce-transparency flag, and lightweight wallpaper
//! revision counter so every desktop window (`main`, `waylode-popout-*`, and
//! `status-popover`) renders identical appearance state without webview
//! storage drift or shipping large IndexedDB wallpaper blobs over IPC.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime, State, WebviewUrl, WebviewWindowBuilder};

use super::DesktopState;

/// Global Tauri event broadcast whenever authoritative appearance state changes.
pub const APPEARANCE_CHANGED_EVENT: &str = "waylode:appearance-changed";

/// Maximum serialized byte size allowed for a single custom theme JSON payload.
const MAX_CUSTOM_THEME_BYTES: usize = 16 * 1024;
const MAX_SHORT_STRING_LEN: usize = 64;
const MAX_FONT_STRING_LEN: usize = 128;
const MAX_TITLE_LEN: usize = 200;
const MAX_LABEL_LEN: usize = 96;
const MIN_POPOUT_WIDTH: f64 = 320.0;
const MAX_POPOUT_WIDTH: f64 = 3840.0;
const MIN_POPOUT_HEIGHT: f64 = 240.0;
const MAX_POPOUT_HEIGHT: f64 = 2160.0;

/// User-selected theme preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

/// Concrete light or dark appearance currently resolved for the desktop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResolvedTheme {
    #[default]
    Dark,
    Light,
}

/// Strictly typed, bounded appearance tokens mirrored across all webviews.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppearanceTokens {
    pub accent: String,
    pub custom_accent: String,
    pub font_ui: String,
    pub font_mono: String,
    pub density: String,
    pub radius_scale: f64,
    pub material_intensity_light: f64,
    pub material_intensity_dark: f64,
    pub float_blur: u32,
    pub field_level: String,
    pub field_hue: f64,
    pub backdrop: String,
    pub wallpaper_intensity: f64,
    pub wallpaper_motion: bool,
    pub logo_style: String,
    pub logo_palette: String,
    pub custom_theme: Option<serde_json::Value>,
    pub custom_theme_dark: Option<serde_json::Value>,
    pub custom_theme_light: Option<serde_json::Value>,
}

impl Default for AppearanceTokens {
    fn default() -> Self {
        Self {
            accent: "blue".to_string(),
            custom_accent: String::new(),
            font_ui: String::new(),
            font_mono: String::new(),
            density: "comfortable".to_string(),
            radius_scale: 1.0,
            material_intensity_light: 0.0,
            material_intensity_dark: 0.0,
            float_blur: 34,
            field_level: "vivid".to_string(),
            field_hue: 0.0,
            backdrop: "none".to_string(),
            wallpaper_intensity: 1.0,
            wallpaper_motion: false,
            logo_style: "way-arc".to_string(),
            logo_palette: "cobalt".to_string(),
            custom_theme: None,
            custom_theme_dark: None,
            custom_theme_light: None,
        }
    }
}

fn bound_string(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(max_chars)
        .collect()
}

fn finite_clamped(value: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

fn bound_custom_theme(value: Option<serde_json::Value>) -> Option<serde_json::Value> {
    let val = value?;
    if !val.is_object() {
        return None;
    }
    let bytes = serde_json::to_vec(&val).ok()?;
    if bytes.len() > MAX_CUSTOM_THEME_BYTES {
        return None;
    }
    Some(val)
}

impl AppearanceTokens {
    /// Clamps and sanitizes every field so malformed payloads cannot reject
    /// updates or freeze secondary windows.
    pub fn sanitized(self) -> Self {
        let defaults = Self::default();
        let accent = {
            let s = bound_string(&self.accent, 32);
            if s.is_empty() {
                defaults.accent
            } else {
                s
            }
        };
        let custom_accent = bound_string(&self.custom_accent, 16);
        let font_ui = bound_string(&self.font_ui, MAX_FONT_STRING_LEN);
        let font_mono = bound_string(&self.font_mono, MAX_FONT_STRING_LEN);
        let density = match self.density.as_str() {
            "compact" | "comfortable" | "spacious" => self.density,
            _ => defaults.density,
        };
        let field_level = match self.field_level.as_str() {
            "off" | "subtle" | "vivid" => self.field_level,
            _ => defaults.field_level,
        };
        let backdrop = {
            let s = bound_string(&self.backdrop, MAX_SHORT_STRING_LEN);
            if s.is_empty() {
                defaults.backdrop
            } else {
                s
            }
        };
        let logo_style = {
            let s = bound_string(&self.logo_style, 32);
            if s.is_empty() {
                defaults.logo_style
            } else {
                s
            }
        };
        let logo_palette = {
            let s = bound_string(&self.logo_palette, 32);
            if s.is_empty() {
                defaults.logo_palette
            } else {
                s
            }
        };
        Self {
            accent,
            custom_accent,
            font_ui,
            font_mono,
            density,
            radius_scale: finite_clamped(self.radius_scale, 0.5, 2.0, defaults.radius_scale),
            material_intensity_light: finite_clamped(
                self.material_intensity_light,
                0.0,
                1.0,
                defaults.material_intensity_light,
            ),
            material_intensity_dark: finite_clamped(
                self.material_intensity_dark,
                0.0,
                1.0,
                defaults.material_intensity_dark,
            ),
            float_blur: self.float_blur.min(40),
            field_level,
            field_hue: finite_clamped(self.field_hue, -360.0, 360.0, defaults.field_hue),
            backdrop,
            wallpaper_intensity: finite_clamped(
                self.wallpaper_intensity,
                0.1,
                1.0,
                defaults.wallpaper_intensity,
            ),
            wallpaper_motion: self.wallpaper_motion,
            logo_style,
            logo_palette,
            custom_theme: bound_custom_theme(self.custom_theme),
            custom_theme_dark: bound_custom_theme(self.custom_theme_dark),
            custom_theme_light: bound_custom_theme(self.custom_theme_light),
        }
    }
}

/// Complete authoritative appearance snapshot returned by
/// [`cmd_get_appearance_state`] and broadcast on [`APPEARANCE_CHANGED_EVENT`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceSnapshot {
    /// Monotonically increasing sequence number assigned by Rust on every
    /// accepted update. Webviews ignore events with `seq <= last_applied_seq`
    /// to prevent circular event loops.
    pub seq: u64,
    pub theme_preference: ThemePreference,
    pub resolved_theme: ResolvedTheme,
    pub tokens: AppearanceTokens,
    pub native_glass: bool,
    pub reduce_transparency: bool,
    /// Lightweight monotonic counter bumped whenever a custom wallpaper is
    /// saved or cleared in IndexedDB; binary blobs never cross IPC.
    pub wallpaper_revision: u64,
}

/// Partial or full appearance update sent to [`cmd_set_appearance_state`].
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppearanceStatePatch {
    pub theme_preference: Option<ThemePreference>,
    pub resolved_theme: Option<ResolvedTheme>,
    pub tokens: Option<AppearanceTokens>,
    pub native_glass: Option<bool>,
    pub reduce_transparency: Option<bool>,
    pub bump_wallpaper_revision: Option<bool>,
}

/// Thread-safe Rust authority for desktop appearance state.
#[derive(Default)]
pub struct AppearanceState {
    inner: Mutex<AppearanceSnapshot>,
}

impl AppearanceState {
    /// Returns a clone of the current authoritative appearance snapshot.
    pub fn snapshot(&self) -> AppearanceSnapshot {
        crate::supervisor::lock_or_recover(&self.inner).clone()
    }

    /// Merges `patch` into the authoritative state, increments `seq`, and
    /// returns `(new_snapshot, native_glass_changed)`.
    pub fn apply_patch(&self, patch: AppearanceStatePatch) -> (AppearanceSnapshot, bool) {
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        let prev_glass = guard.native_glass;

        if let Some(pref) = patch.theme_preference {
            guard.theme_preference = pref;
        }
        if let Some(resolved) = patch.resolved_theme {
            guard.resolved_theme = resolved;
        }
        if let Some(tokens) = patch.tokens {
            guard.tokens = tokens.sanitized();
        }
        if let Some(native_glass) = patch.native_glass {
            guard.native_glass = native_glass;
        }
        if let Some(reduce_transparency) = patch.reduce_transparency {
            guard.reduce_transparency = reduce_transparency;
        }
        if patch.bump_wallpaper_revision == Some(true) {
            guard.wallpaper_revision = guard.wallpaper_revision.saturating_add(1);
        }

        guard.seq = guard.seq.saturating_add(1);
        let glass_changed = guard.native_glass != prev_glass;
        (guard.clone(), glass_changed)
    }
}

/// Returns the current authoritative appearance snapshot.
#[tauri::command]
pub fn cmd_get_appearance_state(state: State<'_, DesktopState>) -> AppearanceSnapshot {
    state.appearance.snapshot()
}

/// Updates the authoritative appearance state, reapplies native window glass
/// across `main` and open `waylode-popout-*` windows when `nativeGlass`
/// changes, and broadcasts [`APPEARANCE_CHANGED_EVENT`] to every webview.
#[tauri::command]
pub fn cmd_set_appearance_state<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, DesktopState>,
    patch: AppearanceStatePatch,
) -> Result<AppearanceSnapshot, String> {
    let (snapshot, glass_changed) = state.appearance.apply_patch(patch);

    #[cfg(target_os = "macos")]
    if glass_changed {
        let liquid_glass = snapshot.native_glass;
        let handle = app.clone();
        if let Err(error) = app.run_on_main_thread(move || {
            let _ = crate::native_rendering::apply_glass_to_windows(&handle, None, liquid_glass);
        }) {
            log::warn!(
                target: "desktop",
                "Could not reapply native glass across windows: {error}"
            );
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = glass_changed;

    if let Err(error) = app.emit(APPEARANCE_CHANGED_EVENT, &snapshot) {
        log::warn!(
            target: "desktop",
            "Could not broadcast appearance change event: {error}"
        );
    }

    Ok(snapshot)
}

/// Validates a popout window label so only `waylode-popout-*` windows with
/// safe ASCII characters can be constructed.
pub(crate) fn validate_popout_label(label: &str) -> Result<&str, String> {
    let trimmed = label.trim();
    if !trimmed.starts_with(crate::native_rendering::POPOUT_WINDOW_PREFIX) {
        return Err("Popout window label must start with waylode-popout-".to_string());
    }
    if trimmed.len() <= crate::native_rendering::POPOUT_WINDOW_PREFIX.len()
        || trimmed.len() > MAX_LABEL_LEN
    {
        return Err("Popout window label length is out of bounds".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("Popout window label contains invalid characters".to_string());
    }
    Ok(trimmed)
}

/// Extracts an internal app URL (`index.html?<query>`) from a popout URL so
/// popout windows can never navigate to arbitrary external origins.
pub(crate) fn popout_app_path(url: &str) -> Result<PathBuf, String> {
    let trimmed = url.trim();
    let query = match trimmed.split_once('?') {
        Some((_, q)) => {
            let q = q.split('#').next().unwrap_or(q);
            if !q.contains("popout=") {
                return Err("Popout URL must include a popout query parameter".to_string());
            }
            q
        }
        None => return Err("Popout URL must include a popout query parameter".to_string()),
    };
    Ok(PathBuf::from(format!("index.html?{query}")))
}

/// Opens a detached `waylode-popout-*` window from Rust with native macOS
/// transparency, clear under-page background color, and `material_effects`
/// matching the current `AppearanceState.native_glass` setting.
#[tauri::command]
pub async fn cmd_open_popout_window<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, DesktopState>,
    label: String,
    url: String,
    title: String,
    width: f64,
    height: f64,
) -> Result<(), String> {
    let label = validate_popout_label(&label)?.to_string();
    let app_path = popout_app_path(&url)?;
    let safe_title = {
        let cleaned = bound_string(&title, MAX_TITLE_LEN);
        if cleaned.is_empty() {
            "Waylode".to_string()
        } else {
            cleaned
        }
    };
    let safe_width = finite_clamped(width, MIN_POPOUT_WIDTH, MAX_POPOUT_WIDTH, 960.0);
    let safe_height = finite_clamped(height, MIN_POPOUT_HEIGHT, MAX_POPOUT_HEIGHT, 620.0);
    let native_glass = state.appearance.snapshot().native_glass;

    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.set_focus();
        return Ok(());
    }

    let builder = WebviewWindowBuilder::new(&app, &label, WebviewUrl::App(app_path))
        .title(&safe_title)
        .inner_size(safe_width, safe_height)
        .transparent(true);

    let builder = match super::popover::main_browser_args(&app) {
        Some(args) => builder.additional_browser_args(&args),
        None => builder,
    };

    #[cfg(all(target_os = "macos", not(test)))]
    let builder = {
        use tauri::window::Color;
        builder
            .background_color(Color(0, 0, 0, 0))
            .effects(crate::native_rendering::material_effects(native_glass))
    };
    #[cfg(not(all(target_os = "macos", not(test))))]
    let _ = native_glass;

    builder.build().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_serializes_with_camel_case_fields() {
        let snapshot = AppearanceSnapshot {
            seq: 3,
            theme_preference: ThemePreference::Light,
            resolved_theme: ResolvedTheme::Light,
            tokens: AppearanceTokens {
                accent: "violet".to_string(),
                font_ui: "Inter".to_string(),
                radius_scale: 1.25,
                ..AppearanceTokens::default()
            },
            native_glass: true,
            reduce_transparency: true,
            wallpaper_revision: 7,
        };
        let json = serde_json::to_value(&snapshot).expect("serialize snapshot");
        assert_eq!(json["seq"], 3);
        assert_eq!(json["themePreference"], "light");
        assert_eq!(json["resolvedTheme"], "light");
        assert_eq!(json["nativeGlass"], true);
        assert_eq!(json["reduceTransparency"], true);
        assert_eq!(json["wallpaperRevision"], 7);
        assert_eq!(json["tokens"]["accent"], "violet");
        assert_eq!(json["tokens"]["fontUi"], "Inter");
        assert_eq!(json["tokens"]["radiusScale"], 1.25);

        let roundtrip: AppearanceSnapshot =
            serde_json::from_value(json).expect("deserialize snapshot");
        assert_eq!(roundtrip, snapshot);
    }

    #[test]
    fn sequence_numbers_increase_monotonically_and_track_glass_changes() {
        let state = AppearanceState::default();
        assert_eq!(state.snapshot().seq, 0);
        assert_eq!(state.snapshot().wallpaper_revision, 0);

        let (s1, glass1) = state.apply_patch(AppearanceStatePatch {
            theme_preference: Some(ThemePreference::Dark),
            resolved_theme: Some(ResolvedTheme::Dark),
            ..Default::default()
        });
        assert_eq!(s1.seq, 1);
        assert!(!glass1);
        assert_eq!(s1.theme_preference, ThemePreference::Dark);

        let (s2, glass2) = state.apply_patch(AppearanceStatePatch {
            native_glass: Some(true),
            ..Default::default()
        });
        assert_eq!(s2.seq, 2);
        assert!(glass2);
        assert!(s2.native_glass);
        // Earlier fields are preserved across partial patches.
        assert_eq!(s2.theme_preference, ThemePreference::Dark);

        let (s3, glass3) = state.apply_patch(AppearanceStatePatch {
            bump_wallpaper_revision: Some(true),
            ..Default::default()
        });
        assert_eq!(s3.seq, 3);
        assert!(!glass3);
        assert_eq!(s3.wallpaper_revision, 1);
    }

    #[test]
    fn malformed_tokens_are_clamped_and_oversized_themes_are_dropped() {
        let huge = serde_json::json!({
            "name": "oversized",
            "blob": "x".repeat(MAX_CUSTOM_THEME_BYTES + 1024),
        });
        let raw = AppearanceTokens {
            accent: "   ".to_string(),
            font_ui: format!("Inter\n\x00{}", "a".repeat(200)),
            density: "bogus".to_string(),
            radius_scale: f64::NAN,
            material_intensity_light: 5.0,
            material_intensity_dark: -2.0,
            float_blur: 999,
            field_level: "extreme".to_string(),
            field_hue: f64::INFINITY,
            wallpaper_intensity: 0.01,
            custom_theme: Some(huge),
            custom_theme_dark: Some(serde_json::json!("not-an-object")),
            custom_theme_light: Some(serde_json::json!({ "name": "ok" })),
            ..AppearanceTokens::default()
        };

        let clean = raw.sanitized();
        assert_eq!(clean.accent, "blue");
        assert_eq!(clean.font_ui.chars().count(), MAX_FONT_STRING_LEN);
        assert!(!clean.font_ui.contains('\n'));
        assert!(!clean.font_ui.contains('\0'));
        assert_eq!(clean.density, "comfortable");
        assert_eq!(clean.radius_scale, 1.0);
        assert_eq!(clean.material_intensity_light, 1.0);
        assert_eq!(clean.material_intensity_dark, 0.0);
        assert_eq!(clean.float_blur, 40);
        assert_eq!(clean.field_level, "vivid");
        assert_eq!(clean.field_hue, 0.0);
        assert_eq!(clean.wallpaper_intensity, 0.1);
        assert!(clean.custom_theme.is_none());
        assert!(clean.custom_theme_dark.is_none());
        assert!(clean.custom_theme_light.is_some());
    }

    #[test]
    fn popout_label_and_url_validation_rejects_unsafe_inputs() {
        assert!(validate_popout_label("waylode-popout-diff-1").is_ok());
        assert!(validate_popout_label("main").is_err());
        assert!(validate_popout_label("waylode-popout-").is_err());
        assert!(validate_popout_label("waylode-popout-../bad").is_err());

        let path = popout_app_path("http://localhost:1420/?popout=diff&repo=%2Ftmp%2Fapp")
            .expect("valid popout url");
        assert_eq!(
            path,
            PathBuf::from("index.html?popout=diff&repo=%2Ftmp%2Fapp")
        );
        assert!(popout_app_path("https://evil.example.com/").is_err());
    }
}
