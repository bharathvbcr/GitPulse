//! Detached popout window creation (`waylode-popout-*`) with main-window parity.
//!
//! Popout windows (detached DiffViewer and TerminalPanel) must inherit the
//! merged platform window configuration of `"main"` — `additionalBrowserArgs`
//! on Windows (WebView2 rejects a second window in the same user data folder
//! whose environment options differ from `"main"` with `ERROR_INVALID_STATE`)
//! and `Overlay` chrome, `hiddenTitle`, `trafficLightPosition`,
//! `acceptFirstMouse`, `transparent`, `backgroundColor`, and `windowEffects`
//! on macOS — and unlock 120 Hz rendering after construction.

use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use url::Url;

/// Required label prefix for detached popout windows, matching `capabilities/popout.json`.
pub const LABEL_PREFIX: &str = "waylode-popout-";
/// Minimum logical width for detached popout windows.
pub const MIN_POPOUT_WIDTH: f64 = 640.0;
/// Minimum logical height for detached popout windows.
pub const MIN_POPOUT_HEIGHT: f64 = 420.0;

/// Supported detached popout kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopoutKind {
    Diff,
    Terminal,
}

impl PopoutKind {
    /// Parses a wire popout kind string (`"diff"` or `"terminal"`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "diff" => Ok(Self::Diff),
            "terminal" => Ok(Self::Terminal),
            other => Err(format!(
                "invalid popout kind {other:?}: expected \"diff\" or \"terminal\""
            )),
        }
    }

    /// Canonical wire string for query parameters.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Diff => "diff",
            Self::Terminal => "terminal",
        }
    }

    fn default_title(self) -> &'static str {
        match self {
            Self::Diff => "Waylode Diff",
            Self::Terminal => "Waylode Terminal",
        }
    }
}

/// Validates that `label` targets a popout window and contains only safe label characters.
pub fn validate_popout_label(label: &str) -> Result<(), String> {
    let Some(suffix) = label.strip_prefix(LABEL_PREFIX) else {
        return Err(format!(
            "popout label {label:?} must start with {LABEL_PREFIX:?}"
        ));
    };
    if suffix.is_empty() {
        return Err(format!(
            "popout label {label:?} must include a non-empty suffix after {LABEL_PREFIX:?}"
        ));
    }
    if !suffix
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(format!(
            "popout label {label:?} contains unsupported characters"
        ));
    }
    Ok(())
}

/// Builds the app-relative `WebviewUrl::App` for a detached popout window.
pub fn build_popout_webview_url(kind: PopoutKind, repo_path: Option<&str>) -> WebviewUrl {
    let mut url = Url::parse("http://localhost/index.html").expect("static base url is valid");
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("popout", kind.as_str());
        if let Some(trimmed) = repo_path.map(str::trim).filter(|s| !s.is_empty()) {
            pairs.append_pair("repo", trimmed);
        }
    }
    let query = url.query().unwrap_or("");
    WebviewUrl::App(format!("index.html?{query}").into())
}

fn validate_dimensions(width: f64, height: f64) -> Result<(f64, f64), String> {
    if !width.is_finite() || width <= 0.0 || !height.is_finite() || height <= 0.0 {
        return Err(format!(
            "popout dimensions must be finite positive numbers (got {width}x{height})"
        ));
    }
    Ok((width.max(MIN_POPOUT_WIDTH), height.max(MIN_POPOUT_HEIGHT)))
}

/// Builds and shows a detached popout window on the main thread, cloning
/// `"main"`'s merged platform `WindowConfig` when present.
pub fn open_popout_window_on_main_thread<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
    kind: &str,
    repo_path: Option<&str>,
    title: &str,
    width: f64,
    height: f64,
) -> Result<WebviewWindow<R>, String> {
    validate_popout_label(label)?;
    let parsed_kind = PopoutKind::parse(kind)?;
    let (width, height) = validate_dimensions(width, height)?;

    if app.get_webview_window(label).is_some() {
        return Err(format!("a window with label {label:?} already exists"));
    }

    let url = build_popout_webview_url(parsed_kind, repo_path);
    let resolved_title = if title.trim().is_empty() {
        parsed_kind.default_title().to_string()
    } else {
        title.to_string()
    };

    let builder_result = if let Some(mut cfg) = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .cloned()
    {
        cfg.label = label.to_string();
        cfg.create = true;
        cfg.visible = true;
        cfg.title = resolved_title;
        cfg.url = url;
        cfg.width = width;
        cfg.height = height;
        cfg.min_width = Some(MIN_POPOUT_WIDTH);
        cfg.min_height = Some(MIN_POPOUT_HEIGHT);
        cfg.resizable = true;
        cfg.fullscreen = false;
        // MockRuntime's raw window handle is a dangling pointer, so clearing
        // window_effects outside Wry prevents window_vibrancy from dereferencing it.
        if std::any::TypeId::of::<R>() != std::any::TypeId::of::<tauri::Wry>() {
            cfg.window_effects = None;
        }
        WebviewWindowBuilder::from_config(app, &cfg)
    } else {
        let builder = WebviewWindowBuilder::new(app, label, url)
            .title(resolved_title)
            .visible(true)
            .inner_size(width, height)
            .min_inner_size(MIN_POPOUT_WIDTH, MIN_POPOUT_HEIGHT)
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
    Ok(window)
}

/// Opens a detached popout window (`waylode-popout-*`) with main-window platform parity.
#[tauri::command(async)]
pub async fn cmd_open_popout_window(
    app: AppHandle,
    label: String,
    kind: String,
    repo_path: Option<String>,
    title: String,
    width: f64,
    height: f64,
) -> Result<(), String> {
    super::on_main_thread(app, move |app| {
        open_popout_window_on_main_thread(
            app,
            &label,
            &kind,
            repo_path.as_deref(),
            &title,
            width,
            height,
        )?;
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn validate_popout_label_enforces_prefix_and_safe_characters() {
        assert!(validate_popout_label("waylode-popout-diff-1").is_ok());
        assert!(validate_popout_label("waylode-popout-terminal_2").is_ok());

        for bad in [
            "",
            "main",
            "status-popover",
            "waylode-popout-",
            "waylode-popout-diff/1",
            "waylode-popout-diff 1",
            "other-waylode-popout-diff-1",
        ] {
            assert!(
                validate_popout_label(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn popout_kind_and_url_encode_query_cleanly() {
        assert_eq!(PopoutKind::parse("diff").unwrap(), PopoutKind::Diff);
        assert_eq!(PopoutKind::parse("terminal").unwrap(), PopoutKind::Terminal);
        assert!(PopoutKind::parse("settings").is_err());
        assert!(PopoutKind::parse("").is_err());

        assert_eq!(
            build_popout_webview_url(PopoutKind::Diff, Some("/work/my app")),
            WebviewUrl::App(PathBuf::from(
                "index.html?popout=diff&repo=%2Fwork%2Fmy+app"
            ))
        );
        assert_eq!(
            build_popout_webview_url(PopoutKind::Terminal, None),
            WebviewUrl::App(PathBuf::from("index.html?popout=terminal"))
        );
        assert_eq!(
            build_popout_webview_url(PopoutKind::Terminal, Some("   ")),
            WebviewUrl::App(PathBuf::from("index.html?popout=terminal"))
        );
    }

    #[test]
    fn opens_popout_inheriting_main_config_under_mock_runtime() {
        let app = tauri::test::mock_builder()
            .build(crate::context())
            .expect("mock app builds");

        assert!(
            app.config().app.windows.iter().any(|w| w.label == "main"),
            "test context must include the main window config"
        );

        let window = open_popout_window_on_main_thread(
            app.handle(),
            "waylode-popout-diff-1",
            "diff",
            Some("/work/repo"),
            "Waylode Diff — repo",
            1180.0,
            820.0,
        )
        .expect("popout window builds");

        assert_eq!(window.label(), "waylode-popout-diff-1");
        assert!(app.get_webview_window("waylode-popout-diff-1").is_some());

        // Duplicate label fails cleanly with an error instead of panicking.
        let dup = open_popout_window_on_main_thread(
            app.handle(),
            "waylode-popout-diff-1",
            "diff",
            Some("/work/repo"),
            "Waylode Diff — repo",
            1180.0,
            820.0,
        );
        assert!(dup.is_err());
        assert!(
            dup.unwrap_err().contains("already exists"),
            "duplicate error should explain the conflict"
        );
    }

    #[test]
    fn rejects_invalid_inputs_before_building_window() {
        let app = tauri::test::mock_builder()
            .build(crate::context())
            .expect("mock app builds");

        assert!(open_popout_window_on_main_thread(
            app.handle(),
            "main",
            "diff",
            None,
            "Waylode Diff",
            1180.0,
            820.0,
        )
        .is_err());

        assert!(open_popout_window_on_main_thread(
            app.handle(),
            "waylode-popout-unknown-1",
            "unknown",
            None,
            "Waylode",
            960.0,
            620.0,
        )
        .is_err());

        assert!(open_popout_window_on_main_thread(
            app.handle(),
            "waylode-popout-terminal-1",
            "terminal",
            None,
            "Waylode Terminal",
            0.0,
            620.0,
        )
        .is_err());

        assert!(open_popout_window_on_main_thread(
            app.handle(),
            "waylode-popout-terminal-2",
            "terminal",
            None,
            "Waylode Terminal",
            f64::NAN,
            620.0,
        )
        .is_err());
    }

    #[test]
    fn falls_back_cleanly_when_main_window_config_is_absent() {
        let mut ctx = crate::context();
        ctx.config_mut().app.windows.clear();
        let app = tauri::test::mock_builder()
            .build(ctx)
            .expect("mock app without main config builds");

        let window = open_popout_window_on_main_thread(
            app.handle(),
            "waylode-popout-terminal-1",
            "terminal",
            None,
            "",
            500.0,
            300.0,
        )
        .expect("fallback popout window builds");

        assert_eq!(window.label(), "waylode-popout-terminal-1");
        assert!(app
            .get_webview_window("waylode-popout-terminal-1")
            .is_some());
    }
}
