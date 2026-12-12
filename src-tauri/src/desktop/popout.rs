//! Native opener for detached DiffViewer and TerminalDock popout windows.
//!
//! Spawning `waylode-popout-*` windows from Rust instead of the frontend
//! `WebviewWindow` API solves two problems at once:
//! 1. On Windows, WebView2 refuses to create a second webview in the same user
//!    data folder unless it receives the same `additionalBrowserArgs` as
//!    `"main"` (`HRESULT_FROM_WIN32(ERROR_INVALID_STATE)`). Copying
//!    [`super::popover::main_browser_args`] keeps every popout aligned with
//!    `tauri.windows.conf.json`.
//! 2. Capability enforcement stays least-privilege: only `"main"` is granted
//!    `allow-cmd-open-popout-window`, and popout windows need no raw window-
//!    creation permissions.

use std::path::PathBuf;

use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindowBuilder};

const POPOUT_LABEL_PREFIX: &str = "waylode-popout-";

fn validate_label(label: &str) -> Result<(), String> {
    if !label.starts_with(POPOUT_LABEL_PREFIX) || label.len() <= POPOUT_LABEL_PREFIX.len() {
        return Err(format!(
            "popout window label must start with {POPOUT_LABEL_PREFIX:?}"
        ));
    }
    if !label
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("popout window label contains invalid characters".to_string());
    }
    Ok(())
}

fn validate_kind(kind: &str) -> Result<&str, String> {
    match kind {
        "diff" | "terminal" => Ok(kind),
        _ => Err(format!("unsupported popout kind: {kind:?}")),
    }
}

fn validate_dimension(name: &str, value: f64) -> Result<f64, String> {
    if !value.is_finite() || value <= 0.0 {
        return Err(format!("invalid popout {name}: {value}"));
    }
    Ok(value)
}

/// Builds the app-relative URL (`index.html?popout=...`) for a detached window.
pub(crate) fn popout_app_path(kind: &str, repo_path: Option<&str>) -> Result<PathBuf, String> {
    let kind = validate_kind(kind)?;
    let mut url = tauri::Url::parse("http://localhost/index.html")
        .map_err(|e| format!("failed to construct popout URL: {e}"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("popout", kind);
        if let Some(repo) = repo_path.map(str::trim).filter(|s| !s.is_empty()) {
            pairs.append_pair("repo", repo);
        }
    }
    let query = url.query().unwrap_or_default();
    Ok(PathBuf::from(format!("index.html?{query}")))
}

/// Opens a detached diff or terminal popout window inheriting `"main"`'s
/// `additionalBrowserArgs` on Windows.
pub fn open_popout_window<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
    kind: &str,
    repo_path: Option<&str>,
    title: &str,
    width: f64,
    height: f64,
) -> Result<(), String> {
    validate_label(label)?;
    let width = validate_dimension("width", width)?;
    let height = validate_dimension("height", height)?;
    let app_path = popout_app_path(kind, repo_path)?;

    if app.get_webview_window(label).is_some() {
        return Err("a window with that label already exists".to_string());
    }

    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(app_path))
        .title(title)
        .inner_size(width, height);
    let builder = match super::popover::main_browser_args(app) {
        Some(args) => builder.additional_browser_args(&args),
        None => builder,
    };

    builder.build().map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub fn cmd_open_popout_window<R: Runtime>(
    app: AppHandle<R>,
    label: String,
    kind: String,
    repo_path: Option<String>,
    title: String,
    width: f64,
    height: f64,
) -> Result<(), String> {
    open_popout_window(
        &app,
        &label,
        &kind,
        repo_path.as_deref(),
        &title,
        width,
        height,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_popout_labels() {
        assert!(validate_label("waylode-popout-diff-1").is_ok());
        assert!(validate_label("waylode-popout-terminal-42").is_ok());
        assert!(validate_label("main").is_err());
        assert!(validate_label("waylode-popout-").is_err());
        assert!(validate_label("waylode-popout-diff/1").is_err());
    }

    #[test]
    fn builds_app_relative_popout_url() {
        assert_eq!(
            popout_app_path("diff", Some("/work/my app")).unwrap(),
            PathBuf::from("index.html?popout=diff&repo=%2Fwork%2Fmy+app")
        );
        assert_eq!(
            popout_app_path("terminal", Some("   ")).unwrap(),
            PathBuf::from("index.html?popout=terminal")
        );
        assert_eq!(
            popout_app_path("terminal", None).unwrap(),
            PathBuf::from("index.html?popout=terminal")
        );
        assert!(popout_app_path("settings", None).is_err());
    }

    #[test]
    fn opens_popout_window_and_inherits_main_browser_args() {
        const ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI --enable-gpu-rasterization";
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context
            .config_mut()
            .app
            .windows
            .push(tauri::utils::config::WindowConfig {
                label: "main".into(),
                additional_browser_args: Some(ARGS.into()),
                ..Default::default()
            });
        let app = tauri::test::mock_builder()
            .build(context)
            .expect("mock app");

        assert_eq!(
            super::super::popover::main_browser_args(app.handle()).as_deref(),
            Some(ARGS)
        );

        open_popout_window(
            app.handle(),
            "waylode-popout-diff-1",
            "diff",
            Some("/work/app"),
            "Waylode Diff — app",
            1180.0,
            820.0,
        )
        .expect("popout window should be created");

        assert!(app.get_webview_window("waylode-popout-diff-1").is_some());

        // Duplicate label is rejected cleanly.
        let dup = open_popout_window(
            app.handle(),
            "waylode-popout-diff-1",
            "diff",
            None,
            "Waylode Diff",
            1180.0,
            820.0,
        );
        assert!(dup.is_err());
    }

    #[test]
    fn rejects_invalid_dimensions() {
        let context = tauri::test::mock_context(tauri::test::noop_assets());
        let app = tauri::test::mock_builder()
            .build(context)
            .expect("mock app");

        assert!(open_popout_window(
            app.handle(),
            "waylode-popout-terminal-1",
            "terminal",
            None,
            "Waylode Terminal",
            0.0,
            620.0,
        )
        .is_err());
        assert!(open_popout_window(
            app.handle(),
            "waylode-popout-terminal-2",
            "terminal",
            None,
            "Waylode Terminal",
            960.0,
            f64::NAN,
        )
        .is_err());
    }
}
