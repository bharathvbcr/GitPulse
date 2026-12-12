//! Detached diff popout window creation.
//!
//! Popout windows are restricted to `DiffViewer` (`waylode-popout-diff-*`) and
//! created from Rust rather than the frontend `WebviewWindow` constructor so
//! they inherit the `main` window's `additionalBrowserArgs` on Windows
//! WebView2. Without matching browser arguments, WebView2 rejects a second
//! webview on the same user data folder with `ERROR_INVALID_STATE`.

use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use url::form_urlencoded;

/// Required label prefix for every detached diff window; matched by
/// `src-tauri/capabilities/popout.json`.
pub const DIFF_POPOUT_LABEL_PREFIX: &str = "waylode-popout-diff-";

const DEFAULT_TITLE: &str = "Waylode Diff";
const DEFAULT_WIDTH: f64 = 1180.0;
const DEFAULT_HEIGHT: f64 = 820.0;
const MIN_WIDTH: f64 = 600.0;
const MIN_HEIGHT: f64 = 400.0;
const MAX_DIMENSION: f64 = 10_000.0;

fn validate_diff_popout_label(label: &str) -> Result<(), String> {
    let Some(suffix) = label.strip_prefix(DIFF_POPOUT_LABEL_PREFIX) else {
        return Err(format!(
            "Detached diff window label must start with {DIFF_POPOUT_LABEL_PREFIX:?}"
        ));
    };
    if suffix.is_empty()
        || suffix.len() > 64
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err("Detached diff window label suffix is invalid".into());
    }
    Ok(())
}

/// Builds the app-relative entry path for a detached diff window.
///
/// The URL is constructed exclusively in Rust from the fixed `index.html`
/// entry point and percent-encoded query parameters so a caller cannot direct
/// a popout window to an external origin or non-diff popout mode.
pub(crate) fn build_diff_popout_app_path(repo_path: Option<&str>) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("popout", "diff");
    if let Some(trimmed) = repo_path.map(str::trim).filter(|value| !value.is_empty()) {
        serializer.append_pair("repo", trimmed);
    }
    format!("index.html?{}", serializer.finish())
}

fn sanitize_dimension(value: Option<f64>, default: f64, min: f64) -> f64 {
    match value {
        Some(v) if v.is_finite() && v > 0.0 => v.clamp(min, MAX_DIMENSION),
        _ => default,
    }
}

fn resolved_title(title: Option<&str>) -> &str {
    title
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_TITLE)
}

/// Spawns a detached diff window inheriting `main`'s WebView2 browser arguments.
pub fn open_diff_popout_window<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
    repo_path: Option<&str>,
    title: Option<&str>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<WebviewWindow<R>, String> {
    validate_diff_popout_label(label)?;
    if app.get_webview_window(label).is_some() {
        return Err(format!("A window with label {label:?} already exists"));
    }

    let app_path = build_diff_popout_app_path(repo_path);
    let inner_width = sanitize_dimension(width, DEFAULT_WIDTH, MIN_WIDTH);
    let inner_height = sanitize_dimension(height, DEFAULT_HEIGHT, MIN_HEIGHT);

    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(app_path.into()))
        .title(resolved_title(title))
        .inner_size(inner_width, inner_height)
        .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
        .resizable(true);
    let builder = match super::popover::main_browser_args(app) {
        Some(args) => builder.additional_browser_args(&args),
        None => builder,
    };

    builder.build().map_err(|error| error.to_string())
}

/// Opens a detached `DiffViewer` window (`waylode-popout-diff-*`) from the main
/// workspace window, forwarding `main`'s `additionalBrowserArgs` so secondary
/// windows open reliably on Windows WebView2.
#[tauri::command]
pub async fn cmd_open_diff_popout(
    app: AppHandle,
    window: WebviewWindow,
    label: String,
    repo_path: Option<String>,
    title: Option<String>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Only the main window may open detached diff windows".into());
    }
    super::on_main_thread(app, move |app| {
        open_diff_popout_window(
            app,
            &label,
            repo_path.as_deref(),
            title.as_deref(),
            width,
            height,
        )
        .map(|_| ())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::test::{mock_builder, MockRuntime};

    #[test]
    fn validates_diff_popout_labels() {
        assert!(validate_diff_popout_label("waylode-popout-diff-1").is_ok());
        assert!(validate_diff_popout_label("waylode-popout-diff-42-a").is_ok());
        assert!(validate_diff_popout_label("waylode-popout-terminal-1").is_err());
        assert!(validate_diff_popout_label("waylode-popout-diff-").is_err());
        assert!(validate_diff_popout_label("waylode-popout-diff-bad/label").is_err());
        assert!(validate_diff_popout_label("main").is_err());
    }

    #[test]
    fn encodes_diff_popout_app_path() {
        assert_eq!(build_diff_popout_app_path(None), "index.html?popout=diff");
        assert_eq!(
            build_diff_popout_app_path(Some("   ")),
            "index.html?popout=diff"
        );
        assert_eq!(
            build_diff_popout_app_path(Some("/work/my app&repo")),
            "index.html?popout=diff&repo=%2Fwork%2Fmy+app%26repo"
        );
    }

    #[test]
    fn spawns_diff_popout_window_with_main_browser_args() {
        const ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI --enable-zero-copy";
        let mut context = crate::context::<MockRuntime>();
        let main = context
            .config_mut()
            .app
            .windows
            .iter_mut()
            .find(|window| window.label == "main")
            .expect("the bundled config declares a main window");
        main.additional_browser_args = Some(ARGS.into());

        let app = mock_builder()
            .manage(super::super::DesktopState::default())
            .build(context)
            .unwrap();
        assert_eq!(
            super::super::popover::main_browser_args(app.handle()).as_deref(),
            Some(ARGS)
        );

        let win = open_diff_popout_window(
            app.handle(),
            "waylode-popout-diff-1",
            Some("/work/repo"),
            Some("Waylode Diff — repo"),
            Some(1180.0),
            Some(820.0),
        )
        .expect("diff popout window should be created");
        assert_eq!(win.label(), "waylode-popout-diff-1");

        // Duplicate label is rejected cleanly.
        let duplicate = open_diff_popout_window(
            app.handle(),
            "waylode-popout-diff-1",
            Some("/work/repo"),
            None,
            None,
            None,
        );
        assert!(duplicate.is_err());
    }
}
