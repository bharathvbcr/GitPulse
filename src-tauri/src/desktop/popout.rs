//! Detached pop-out window builder.
//!
//! Creates `waylode-popout-*` windows in Rust by cloning the merged `"main"`
//! window config (`tauri.conf.json`, `tauri.macos.conf.json`,
//! `tauri.windows.conf.json`), preserving native macOS `Overlay` titlebar,
//! vibrancy (`windowEffects`), `hiddenTitle`, `trafficLightPosition`, and
//! Windows `additionalBrowserArgs` without requiring client-side
//! `core:window:allow-create` capabilities.

use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

/// Required prefix for every detached pop-out window label.
pub const POPOUT_LABEL_PREFIX: &str = "waylode-popout-";
const MAX_LABEL_LEN: usize = 96;
const MAX_TITLE_LEN: usize = 256;
const MAX_URL_LEN: usize = 4096;
const DEFAULT_MIN_WIDTH: f64 = 600.0;
const DEFAULT_MIN_HEIGHT: f64 = 420.0;
const MAX_WINDOW_DIM: f64 = 7680.0;

/// Validated specification for a detached pop-out window.
#[derive(Debug, Clone, PartialEq)]
pub struct PopoutWindowSpec {
    pub label: String,
    pub app_url: String,
    pub title: String,
    pub width: f64,
    pub height: f64,
    pub min_width: f64,
    pub min_height: f64,
}

/// Validates a detached pop-out window label.
pub fn validate_popout_label(label: &str) -> Result<String, String> {
    let trimmed = label.trim();
    if !trimmed.starts_with(POPOUT_LABEL_PREFIX) || trimmed.len() <= POPOUT_LABEL_PREFIX.len() {
        return Err(format!(
            "popout window label must start with '{POPOUT_LABEL_PREFIX}'"
        ));
    }
    if trimmed.len() > MAX_LABEL_LEN {
        return Err(format!(
            "popout window label exceeds maximum length of {MAX_LABEL_LEN} characters"
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("popout window label contains invalid characters".to_string());
    }
    Ok(trimmed.to_string())
}

/// Normalizes a pop-out URL into a safe relative `index.html?...` app path.
/// Rejects external schemes or arbitrary paths outside `index.html`.
pub fn normalize_popout_app_url(raw_url: &str) -> Result<String, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("popout URL cannot be empty".to_string());
    }
    if trimmed.len() > MAX_URL_LEN {
        return Err(format!(
            "popout URL exceeds maximum length of {MAX_URL_LEN} characters"
        ));
    }
    if trimmed.contains('\r') || trimmed.contains('\n') {
        return Err("popout URL contains invalid control characters".to_string());
    }

    // Extract the query string from either a relative `index.html?...`, `/?...`,
    // `?...`, or a full local origin URL such as `http://localhost:5173/?popout=...`.
    let query = if let Some(q) = trimmed.strip_prefix("index.html?") {
        q
    } else if let Some(q) = trimmed.strip_prefix("/?") {
        q
    } else if let Some(q) = trimmed.strip_prefix('?') {
        q
    } else if trimmed.starts_with("http://localhost")
        || trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("tauri://localhost")
        || trimmed.starts_with("http://tauri.localhost")
        || trimmed.starts_with("https://tauri.localhost")
    {
        let Some((_, q)) = trimmed.split_once('?') else {
            return Err("popout URL must include a '?popout=...' query".to_string());
        };
        q
    } else {
        return Err("popout URL must be a relative Waylode app path".to_string());
    };

    // Strip any fragment and verify the query declares a popout surface.
    let query_no_hash = query.split('#').next().unwrap_or("");
    let has_popout_param = query_no_hash
        .split('&')
        .any(|pair| pair.starts_with("popout=") && pair.len() > "popout=".len());
    if !has_popout_param {
        return Err("popout URL must include a non-empty 'popout' query parameter".to_string());
    }

    Ok(format!("index.html?{query_no_hash}"))
}

fn clamp_dimension(value: f64, fallback: f64, min: f64) -> f64 {
    if !value.is_finite() || value <= 0.0 {
        return fallback.clamp(min, MAX_WINDOW_DIM);
    }
    value.clamp(min, MAX_WINDOW_DIM)
}

/// Sanitizes raw command inputs into a [`PopoutWindowSpec`].
#[allow(clippy::too_many_arguments)]
pub fn resolve_popout_spec(
    label: &str,
    url: &str,
    title: &str,
    width: f64,
    height: f64,
    min_width: Option<f64>,
    min_height: Option<f64>,
) -> Result<PopoutWindowSpec, String> {
    let label = validate_popout_label(label)?;
    let app_url = normalize_popout_app_url(url)?;
    let clean_title: String = title
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE_LEN)
        .collect();
    let title = if clean_title.is_empty() {
        "Waylode".to_string()
    } else {
        clean_title
    };

    let min_w = clamp_dimension(
        min_width.unwrap_or(DEFAULT_MIN_WIDTH),
        DEFAULT_MIN_WIDTH,
        320.0,
    );
    let min_h = clamp_dimension(
        min_height.unwrap_or(DEFAULT_MIN_HEIGHT),
        DEFAULT_MIN_HEIGHT,
        240.0,
    );
    let w = clamp_dimension(width, 1100.0, min_w);
    let h = clamp_dimension(height, 760.0, min_h);

    Ok(PopoutWindowSpec {
        label,
        app_url,
        title,
        width: w,
        height: h,
        min_width: min_w,
        min_height: min_h,
    })
}

/// Builds (or focuses an existing) detached `waylode-popout-*` `WebviewWindow`
/// from the merged `"main"` Tauri window config.
pub fn build_popout_window<R: Runtime>(
    app: &AppHandle<R>,
    spec: &PopoutWindowSpec,
) -> Result<WebviewWindow<R>, String> {
    if let Some(existing) = app.get_webview_window(&spec.label) {
        if !super::kept_off_screen() {
            let _ = existing.unminimize();
            let _ = existing.show();
            let _ = existing.set_focus();
        }
        return Ok(existing);
    }

    let url = WebviewUrl::App(spec.app_url.clone().into());
    let builder_result = if let Some(mut cfg) = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .cloned()
    {
        cfg.label = spec.label.clone();
        cfg.create = true;
        cfg.visible = false;
        cfg.url = url;
        cfg.title = spec.title.clone();
        cfg.width = spec.width;
        cfg.height = spec.height;
        cfg.min_width = Some(spec.min_width);
        cfg.min_height = Some(spec.min_height);
        cfg.title_bar_style = tauri::TitleBarStyle::Overlay;
        cfg.hidden_title = true;
        // MockRuntime's raw window handle is a dangling pointer, so clearing
        // window_effects outside Wry prevents window_vibrancy from dereferencing it.
        if std::any::TypeId::of::<R>() != std::any::TypeId::of::<tauri::Wry>() {
            cfg.window_effects = None;
        }
        WebviewWindowBuilder::from_config(app, &cfg)
    } else {
        let builder = WebviewWindowBuilder::new(app, &spec.label, url)
            .title(&spec.title)
            .visible(false)
            .inner_size(spec.width, spec.height)
            .min_inner_size(spec.min_width, spec.min_height)
            .resizable(true)
            .accept_first_mouse(true);
        #[cfg(target_os = "macos")]
        let builder = builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(tauri::LogicalPosition::new(16.0, 14.0));
        Ok(builder)
    };

    let window = builder_result
        .and_then(|builder| builder.build())
        .map_err(|err| err.to_string())?;

    super::webview_perf::unlock_window_high_refresh_rate(&window);
    if !super::kept_off_screen() {
        if let Err(err) = window.show() {
            log::warn!(target: "desktop", "Could not show popout window '{}': {err}", spec.label);
        }
        let _ = window.set_focus();
    }

    Ok(window)
}

/// Opens a detached Waylode surface window with native overlay chrome,
/// vibrancy, and surface-appropriate minimum dimensions.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_open_popout_window(
    app: AppHandle,
    label: String,
    url: String,
    title: String,
    width: f64,
    height: f64,
    min_width: Option<f64>,
    min_height: Option<f64>,
) -> Result<(), String> {
    let spec = resolve_popout_spec(&label, &url, &title, width, height, min_width, min_height)?;
    super::on_main_thread(app, move |app| build_popout_window(app, &spec).map(|_| ())).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_popout_labels_strictly() {
        assert_eq!(
            validate_popout_label("waylode-popout-preview-1").unwrap(),
            "waylode-popout-preview-1"
        );
        assert!(validate_popout_label("main").is_err());
        assert!(validate_popout_label("waylode-popout-").is_err());
        assert!(validate_popout_label("waylode-popout-../evil").is_err());
        assert!(validate_popout_label("waylode-popout-a b").is_err());
    }

    #[test]
    fn normalizes_popout_urls_and_rejects_external_origins() {
        assert_eq!(
            normalize_popout_app_url("index.html?popout=preview&repo=%2Fwork").unwrap(),
            "index.html?popout=preview&repo=%2Fwork"
        );
        assert_eq!(
            normalize_popout_app_url("http://localhost:5173/?popout=explorer&repo=%2Fapp").unwrap(),
            "index.html?popout=explorer&repo=%2Fapp"
        );
        assert_eq!(
            normalize_popout_app_url("?popout=agents").unwrap(),
            "index.html?popout=agents"
        );
        assert!(normalize_popout_app_url("https://evil.example/?popout=diff").is_err());
        assert!(normalize_popout_app_url("index.html?repo=foo").is_err());
        assert!(normalize_popout_app_url("").is_err());
    }

    #[test]
    fn builds_popout_window_under_mock_runtime_without_crashing_on_effects() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("build mock app");
        let spec = resolve_popout_spec(
            "waylode-popout-preview-1",
            "index.html?popout=preview&repo=%2Fwork%2Fapp",
            "Waylode Preview — app",
            1100.0,
            780.0,
            Some(680.0),
            Some(500.0),
        )
        .expect("valid spec");

        let win = build_popout_window(app.handle(), &spec).expect("build popout window");
        assert_eq!(win.label(), "waylode-popout-preview-1");

        // Second call with the same label returns the existing window cleanly.
        let existing = build_popout_window(app.handle(), &spec).expect("reuse popout window");
        assert_eq!(existing.label(), "waylode-popout-preview-1");
    }
}
