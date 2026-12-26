// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Opens the detached diff and terminal windows.
//!
//! They are built here rather than with the page's `WebviewWindow` because on
//! Windows a webview must be given `main`'s browser arguments (see
//! [`super::popover::main_browser_args`]), which only the native side knows.

use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindowBuilder};

/// `capabilities/popout.json` grants its commands to windows named this way.
const LABEL_PREFIX: &str = "waylode-popout-";

fn valid_label(label: &str) -> bool {
    label.strip_prefix(LABEL_PREFIX).is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

/// The app page a popout loads, read back by `parsePopoutQuery` in
/// `src/lib/windowing/popout.ts`.
fn popout_page(kind: &str, repo_path: Option<&str>) -> Result<String, String> {
    if !matches!(kind, "diff" | "terminal") {
        return Err(format!("Unknown popout kind: {kind:?}"));
    }
    let mut url =
        tauri::Url::parse("http://localhost/index.html").map_err(|error| error.to_string())?;
    url.query_pairs_mut().append_pair("popout", kind);
    if let Some(repo) = repo_path.map(str::trim).filter(|repo| !repo.is_empty()) {
        url.query_pairs_mut().append_pair("repo", repo);
    }
    Ok(format!("index.html?{}", url.query().unwrap_or_default()))
}

fn open<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
    kind: &str,
    repo_path: Option<&str>,
    title: &str,
    (width, height): (f64, f64),
) -> Result<(), String> {
    if !valid_label(label) {
        return Err(format!("Invalid popout window label: {label:?}"));
    }
    if ![width, height].iter().all(|v| v.is_finite() && *v > 0.0) {
        return Err("Invalid popout window size".into());
    }
    let page = popout_page(kind, repo_path)?;
    if app.get_webview_window(label).is_some() {
        return Err(format!("A window labelled {label:?} is already open"));
    }
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .title(title)
        .inner_size(width, height);
    let builder = match super::popover::main_browser_args(app) {
        Some(args) => builder.additional_browser_args(&args),
        None => builder,
    };
    builder.build().map_err(|error| error.to_string())?;
    Ok(())
}

/// Opens a detached window. `async` because creating a window from a
/// synchronous command deadlocks on Windows: it would hold the event loop that
/// WebView2 needs to finish creating the webview.
#[tauri::command]
pub async fn cmd_open_popout_window(
    app: AppHandle,
    label: String,
    kind: String,
    repo_path: Option<String>,
    title: String,
    width: f64,
    height: f64,
) -> Result<(), String> {
    open(
        &app,
        &label,
        &kind,
        repo_path.as_deref(),
        &title,
        (width, height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::test::{mock_builder, MockRuntime};

    fn app() -> tauri::App<MockRuntime> {
        mock_builder().build(crate::context()).unwrap()
    }

    #[test]
    fn only_popout_labels_are_accepted() {
        assert!(valid_label("waylode-popout-diff-1"));
        for label in ["main", "waylode-popout-", "waylode-popout-diff/1", ""] {
            assert!(!valid_label(label), "{label:?}");
        }
    }

    #[test]
    fn the_page_carries_the_kind_and_the_encoded_repository() {
        assert_eq!(
            popout_page("diff", Some("/work/my app&x")).unwrap(),
            "index.html?popout=diff&repo=%2Fwork%2Fmy+app%26x"
        );
        for repo in [None, Some("   ")] {
            assert_eq!(
                popout_page("terminal", repo).unwrap(),
                "index.html?popout=terminal"
            );
        }
        assert!(popout_page("settings", None).is_err());
    }

    #[test]
    fn a_popout_window_opens_once_per_label() {
        let app = app();
        let label = "waylode-popout-diff-1";
        let open_diff = || {
            open(
                app.handle(),
                label,
                "diff",
                Some("/work/app"),
                "Waylode Diff",
                (1180.0, 820.0),
            )
        };
        open_diff().expect("the popout opens");
        assert!(app.get_webview_window(label).is_some());
        assert!(open_diff().unwrap_err().contains("already open"));
    }

    #[test]
    fn a_popout_with_an_invalid_size_is_refused() {
        let app = app();
        let label = "waylode-popout-terminal-1";
        for size in [(0.0, 620.0), (960.0, f64::NAN), (f64::INFINITY, 620.0)] {
            assert!(open(app.handle(), label, "terminal", None, "Waylode", size).is_err());
        }
        assert!(app.get_webview_window(label).is_none());
    }
}
