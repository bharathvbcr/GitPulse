// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Opens the detached diff and terminal windows.
//!
//! They are built here rather than with the page's `WebviewWindow` because on
//! Windows a webview must be given `main`'s browser arguments (see
//! [`super::popover::main_browser_args`]), which only the native side knows.

use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewUrl, WebviewWindowBuilder};

/// `capabilities/popout.json` grants its commands to windows named this way.
const LABEL_PREFIX: &str = "waylode-popout-";

/// Asks an open diff window to show the diff it was opened on again; the name
/// `src/lib/components/PopoutShell.svelte` listens for.
const SHOW_AGAIN_EVENT: &str = "popout-show-selection";

/// The diff a detached diff window opens on. Written into the page's query
/// here and read back by `readSelectionParams` in
/// `src/lib/windowing/popoutSelection.ts`, which drops an incomplete one.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PopoutSelection {
    kind: String,
    file_path: Option<String>,
    commit_id: Option<String>,
    parent_index: Option<u32>,
    compare_base: Option<String>,
    #[serde(default)]
    staged: bool,
}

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
fn popout_page(
    kind: &str,
    repo_path: Option<&str>,
    selection: Option<&PopoutSelection>,
) -> Result<String, String> {
    if !matches!(kind, "diff" | "terminal") {
        return Err(format!("Unknown popout kind: {kind:?}"));
    }
    let mut url =
        tauri::Url::parse("http://localhost/index.html").map_err(|error| error.to_string())?;
    url.query_pairs_mut().append_pair("popout", kind);
    if let Some(repo) = repo_path.map(str::trim).filter(|repo| !repo.is_empty()) {
        url.query_pairs_mut().append_pair("repo", repo);
    }
    if let Some(selection) = selection.filter(|_| kind == "diff") {
        if !matches!(
            selection.kind.as_str(),
            "file" | "commit" | "range" | "compare" | "stash"
        ) {
            return Err(format!("Unknown diff selection: {:?}", selection.kind));
        }
        let parent = selection.parent_index.map(|parent| parent.to_string());
        let mut query = url.query_pairs_mut();
        query.append_pair("select", &selection.kind);
        for (key, value) in [
            ("file", selection.file_path.as_deref()),
            ("commit", selection.commit_id.as_deref()),
            ("parent", parent.as_deref()),
            ("base", selection.compare_base.as_deref()),
            ("staged", selection.staged.then_some("1")),
        ] {
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                query.append_pair(key, value);
            }
        }
    }
    Ok(format!("index.html?{}", url.query().unwrap_or_default()))
}

fn open<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
    kind: &str,
    repo_path: Option<&str>,
    selection: Option<&PopoutSelection>,
    title: &str,
    (width, height): (f64, f64),
) -> Result<(), String> {
    if !valid_label(label) {
        return Err(format!("Invalid popout window label: {label:?}"));
    }
    if ![width, height].iter().all(|v| v.is_finite() && *v > 0.0) {
        return Err("Invalid popout window size".into());
    }
    let page = popout_page(kind, repo_path, selection)?;
    if let Some(window) = app.get_webview_window(label) {
        // A diff window's label names the diff it was opened on, so asking for
        // that diff again brings its window forward. The person may have moved
        // to another file in it, so it is also told to show that diff again.
        if kind != "diff" {
            return Err(format!("A window labelled {label:?} is already open"));
        }
        window.show().map_err(|error| error.to_string())?;
        window.unminimize().map_err(|error| error.to_string())?;
        window.set_focus().map_err(|error| error.to_string())?;
        return app
            .emit_to(label, SHOW_AGAIN_EVENT, ())
            .map_err(|error| error.to_string());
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

/// Opens a detached window, or brings the diff window already open under
/// `label` forward. `async` because creating a window from a
/// synchronous command deadlocks on Windows: it would hold the event loop that
/// WebView2 needs to finish creating the webview.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_open_popout_window(
    app: AppHandle,
    label: String,
    kind: String,
    repo_path: Option<String>,
    selection: Option<PopoutSelection>,
    title: String,
    width: f64,
    height: f64,
) -> Result<(), String> {
    open(
        &app,
        &label,
        &kind,
        repo_path.as_deref(),
        selection.as_ref(),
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
            popout_page("diff", Some("/work/my app&x"), None).unwrap(),
            "index.html?popout=diff&repo=%2Fwork%2Fmy+app%26x"
        );
        for repo in [None, Some("   ")] {
            assert_eq!(
                popout_page("terminal", repo, None).unwrap(),
                "index.html?popout=terminal"
            );
        }
        assert!(popout_page("settings", None, None).is_err());
    }

    /// The query `readSelectionParams` reads: the same keys as
    /// `writeSelectionParams` in `src/lib/windowing/popoutSelection.ts`.
    #[test]
    fn a_diff_page_carries_the_selection_and_a_terminal_page_does_not() {
        let selection: PopoutSelection = serde_json::from_value(serde_json::json!({
            "kind": "commit",
            "filePath": "src/a b&c.rs",
            "commitId": "abc123",
            "parentIndex": 2,
            "compareBase": null,
            "staged": false,
        }))
        .unwrap();
        assert_eq!(
            popout_page("diff", Some("/r"), Some(&selection)).unwrap(),
            "index.html?popout=diff&repo=%2Fr&select=commit&file=src%2Fa+b%26c.rs&commit=abc123&parent=2"
        );
        assert_eq!(
            popout_page("terminal", Some("/r"), Some(&selection)).unwrap(),
            "index.html?popout=terminal&repo=%2Fr"
        );

        let compare = PopoutSelection {
            kind: "compare".into(),
            file_path: None,
            commit_id: Some("feat".into()),
            parent_index: None,
            compare_base: Some("main".into()),
            staged: false,
        };
        assert_eq!(
            popout_page("diff", None, Some(&compare)).unwrap(),
            "index.html?popout=diff&select=compare&commit=feat&base=main"
        );
        let stash = PopoutSelection {
            kind: "stash".into(),
            compare_base: None,
            ..compare
        };
        assert_eq!(
            popout_page("diff", None, Some(&stash)).unwrap(),
            "index.html?popout=diff&select=stash&commit=feat"
        );
        let staged = PopoutSelection {
            kind: "file".into(),
            file_path: Some("a.rs".into()),
            commit_id: None,
            parent_index: None,
            compare_base: None,
            staged: true,
        };
        assert_eq!(
            popout_page("diff", None, Some(&staged)).unwrap(),
            "index.html?popout=diff&select=file&file=a.rs&staged=1"
        );
        let unknown = PopoutSelection {
            kind: "elsewhere".into(),
            ..staged
        };
        assert!(popout_page("diff", None, Some(&unknown)).is_err());
    }

    #[test]
    fn a_popout_window_opens_once_per_label() {
        let app = app();
        let label = "waylode-popout-terminal-1";
        let open_terminal = || {
            open(
                app.handle(),
                label,
                "terminal",
                Some("/work/app"),
                None,
                "Waylode Terminal",
                (960.0, 620.0),
            )
        };
        open_terminal().expect("the popout opens");
        assert!(app.get_webview_window(label).is_some());
        assert!(open_terminal().unwrap_err().contains("already open"));
    }

    #[test]
    fn a_diff_already_detached_is_brought_forward_and_shown_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tauri::Listener;

        let app = app();
        let label = "waylode-popout-diff-1";
        let open_diff = || {
            open(
                app.handle(),
                label,
                "diff",
                Some("/work/app"),
                None,
                "Waylode Diff",
                (1180.0, 820.0),
            )
        };
        open_diff().expect("the popout opens");
        let window = app.get_webview_window(label).expect("the window exists");
        let windows = app.webview_windows().len();
        let shown = Arc::new(AtomicUsize::new(0));
        let heard = shown.clone();
        window.listen(SHOW_AGAIN_EVENT, move |_| {
            heard.fetch_add(1, Ordering::SeqCst);
        });
        open_diff().expect("the open window is brought forward");
        assert_eq!(shown.load(Ordering::SeqCst), 1);
        assert_eq!(app.webview_windows().len(), windows);
    }

    #[test]
    fn a_popout_with_an_invalid_size_is_refused() {
        let app = app();
        let label = "waylode-popout-terminal-1";
        for size in [(0.0, 620.0), (960.0, f64::NAN), (f64::INFINITY, 620.0)] {
            assert!(open(app.handle(), label, "terminal", None, None, "Waylode", size).is_err());
        }
        assert!(app.get_webview_window(label).is_none());
    }
}
