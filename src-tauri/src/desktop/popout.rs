//! Detached diff and terminal popout window opener.
//!
//! Opening popout windows from Rust instead of `@tauri-apps/api/webviewWindow`
//! lets us inherit the `main` window's `additionalBrowserArgs` via
//! [`super::popover::main_browser_args`]. On Windows, WebView2 shares one
//! browser process per user data folder and fails with
//! `HRESULT_FROM_WIN32(ERROR_INVALID_STATE)` if a second webview omits those
//! arguments.

use std::path::PathBuf;

use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindowBuilder};

const POPOUT_LABEL_PREFIX: &str = "waylode-popout-";
const MIN_POPOUT_DIMENSION: f64 = 200.0;

/// Validates that `label` is a well-formed popout window label so callers
/// cannot target `"main"`, `"status-popover"`, or arbitrary window names.
fn validate_label(label: &str) -> Result<(), String> {
    let Some(suffix) = label.strip_prefix(POPOUT_LABEL_PREFIX) else {
        return Err(format!(
            "popout window label must start with '{POPOUT_LABEL_PREFIX}'"
        ));
    };
    if suffix.is_empty()
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!("invalid popout window label: '{label}'"));
    }
    Ok(())
}

/// Validates that `url` stays on the app's own origin and targets a supported
/// popout kind (`diff` or `terminal`), returning an app-relative `WebviewUrl`
/// (`index.html?<query>`) that loads the bundled frontend with the same query.
fn resolve_popout_url(url: &str) -> Result<WebviewUrl, String> {
    let parsed = tauri::Url::parse(url).map_err(|e| format!("invalid popout url: {e}"))?;
    if !super::navigation_allowed(&parsed) {
        return Err(format!(
            "popout url origin is not allowed: {}://{}",
            parsed.scheme(),
            parsed.host_str().unwrap_or("")
        ));
    }
    let kind = parsed
        .query_pairs()
        .find_map(|(k, v)| (k == "popout").then(|| v.into_owned()));
    if !matches!(kind.as_deref(), Some("diff" | "terminal")) {
        return Err("popout url must specify ?popout=diff or ?popout=terminal".to_string());
    }
    let query = parsed
        .query()
        .filter(|q| !q.is_empty())
        .ok_or_else(|| "popout url is missing query parameters".to_string())?;
    Ok(WebviewUrl::App(PathBuf::from(format!(
        "index.html?{query}"
    ))))
}

fn validate_dimensions(width: f64, height: f64) -> Result<(), String> {
    if !width.is_finite()
        || !height.is_finite()
        || width < MIN_POPOUT_DIMENSION
        || height < MIN_POPOUT_DIMENSION
    {
        return Err(format!(
            "popout dimensions must be finite and at least {MIN_POPOUT_DIMENSION}px"
        ));
    }
    Ok(())
}

/// Builds a detached popout window using `main`'s configured
/// `additionalBrowserArgs` for Windows WebView2 compatibility.
pub fn open_popout_window<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
    url: &str,
    title: &str,
    width: f64,
    height: f64,
) -> Result<(), String> {
    validate_label(label)?;
    validate_dimensions(width, height)?;
    let webview_url = resolve_popout_url(url)?;

    if app.get_webview_window(label).is_some() {
        return Err(format!("a window with label '{label}' already exists"));
    }

    let builder = WebviewWindowBuilder::new(app, label, webview_url)
        .title(title)
        .inner_size(width, height)
        .resizable(true);
    let builder = match super::popover::main_browser_args(app) {
        Some(args) => builder.additional_browser_args(&args),
        None => builder,
    };

    let window = builder.build().map_err(|e| e.to_string())?;
    super::webview_perf::unlock_window_high_refresh_rate(&window);
    Ok(())
}

/// Opens a detached diff or terminal popout window from the frontend.
///
/// Marked `async` so Tauri dispatches window creation off the synchronous IPC
/// handler path, avoiding WebView2 creation deadlocks on Windows.
#[tauri::command]
pub async fn cmd_open_popout_window<R: Runtime>(
    app: AppHandle<R>,
    label: String,
    url: String,
    title: String,
    width: f64,
    height: f64,
) -> Result<(), String> {
    open_popout_window(&app, &label, &url, &title, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::test::{mock_builder, MockRuntime};

    fn mock_app_with_browser_args(args: Option<&str>) -> tauri::App<MockRuntime> {
        let mut context = crate::context::<MockRuntime>();
        let windows = &mut context.config_mut().app.windows;
        if let Some(main) = windows.iter_mut().find(|w| w.label == "main") {
            main.additional_browser_args = args.map(str::to_string);
        }
        mock_builder().build(context).expect("mock app builds")
    }

    #[test]
    fn opens_valid_diff_and_terminal_popouts_with_main_browser_args() {
        const ARGS: &str = "--disable-features=msWebOOUI --enable-zero-copy";
        let app = mock_app_with_browser_args(Some(ARGS));
        assert_eq!(
            super::super::popover::main_browser_args(app.handle()).as_deref(),
            Some(ARGS)
        );

        open_popout_window(
            app.handle(),
            "waylode-popout-diff-1",
            "tauri://localhost/?popout=diff&repo=%2Fwork%2Fapp",
            "Waylode Diff — app",
            1180.0,
            820.0,
        )
        .expect("diff popout opens");
        assert!(app.get_webview_window("waylode-popout-diff-1").is_some());

        open_popout_window(
            app.handle(),
            "waylode-popout-terminal-2",
            "http://tauri.localhost/?popout=terminal",
            "Waylode Terminal",
            960.0,
            620.0,
        )
        .expect("terminal popout opens");
        assert!(app
            .get_webview_window("waylode-popout-terminal-2")
            .is_some());
    }

    #[test]
    fn rejects_duplicate_label() {
        let app = mock_app_with_browser_args(None);
        open_popout_window(
            app.handle(),
            "waylode-popout-diff-1",
            "tauri://localhost/?popout=diff",
            "Waylode Diff",
            1180.0,
            820.0,
        )
        .expect("first open succeeds");

        let err = open_popout_window(
            app.handle(),
            "waylode-popout-diff-1",
            "tauri://localhost/?popout=diff",
            "Waylode Diff",
            1180.0,
            820.0,
        )
        .unwrap_err();
        assert!(err.contains("already exists"), "{err}");
    }

    #[test]
    fn rejects_invalid_labels_urls_and_dimensions() {
        let app = mock_app_with_browser_args(None);

        assert!(open_popout_window(
            app.handle(),
            "main",
            "tauri://localhost/?popout=diff",
            "Main",
            1180.0,
            820.0,
        )
        .is_err());

        assert!(open_popout_window(
            app.handle(),
            "waylode-popout-diff-1",
            "https://evil.example/?popout=diff",
            "Evil",
            1180.0,
            820.0,
        )
        .is_err());

        assert!(open_popout_window(
            app.handle(),
            "waylode-popout-diff-1",
            "tauri://localhost/?popout=unknown",
            "Unknown",
            1180.0,
            820.0,
        )
        .is_err());

        assert!(open_popout_window(
            app.handle(),
            "waylode-popout-diff-1",
            "tauri://localhost/?popout=diff",
            "Tiny",
            50.0,
            820.0,
        )
        .is_err());
    }
}
