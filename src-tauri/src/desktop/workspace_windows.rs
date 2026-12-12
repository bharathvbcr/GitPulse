//! Shared classification and queries for workspace windows (`"main"` and
//! detached `"waylode-popout-*"` windows).
//!
//! Auxiliary chrome such as `"status-popover"` is intentionally excluded so
//! closing, hiding, hibernating, Dock policy, external polling, and session
//! alert attendance all agree on what counts as an active workspace window.

use tauri::{AppHandle, Manager, Runtime, WebviewWindow};

use super::popover;

/// Label of the primary workspace window.
pub const MAIN_LABEL: &str = "main";

/// Prefix used by `openPopoutWindow` (`src/lib/windowing/popout.ts`) for
/// detached diff and terminal windows.
pub const POPOUT_LABEL_PREFIX: &str = "waylode-popout-";

/// Returns `true` if `label` names a detached popout workspace window.
pub fn is_popout_label(label: &str) -> bool {
    label.starts_with(POPOUT_LABEL_PREFIX)
}

/// Returns `true` if `label` names a workspace window (`"main"` or a
/// `"waylode-popout-*"` window), explicitly excluding `"status-popover"`.
pub fn is_workspace_window_label(label: &str) -> bool {
    label != popover::LABEL && (label == MAIN_LABEL || is_popout_label(label))
}

/// Returns `true` when `window` is currently visible and not minimized.
pub fn is_window_on_screen<R: Runtime>(window: &WebviewWindow<R>) -> bool {
    window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true)
}

/// Returns `true` when `"main"` exists, is visible, and is not minimized.
pub fn main_is_visible<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.get_webview_window(MAIN_LABEL)
        .is_some_and(|window| is_window_on_screen(&window))
}

/// Returns `true` when at least one `"waylode-popout-*"` window is open.
pub fn any_open_popout_window<R: Runtime>(app: &AppHandle<R>) -> bool {
    any_open_popout_window_excluding(app, None)
}

/// Returns `true` when at least one `"waylode-popout-*"` window other than
/// `exclude` is open.
pub fn any_open_popout_window_excluding<R: Runtime>(
    app: &AppHandle<R>,
    exclude: Option<&str>,
) -> bool {
    app.webview_windows()
        .keys()
        .any(|label| is_popout_label(label) && exclude != Some(label.as_str()))
}

/// Returns `true` when any workspace window (`"main"` or `"waylode-popout-*"`)
/// is currently visible and not minimized.
pub fn any_visible_workspace_window<R: Runtime>(app: &AppHandle<R>) -> bool {
    any_visible_workspace_window_excluding(app, None)
}

/// Returns `true` when any workspace window other than `exclude` is currently
/// visible and not minimized.
pub fn any_visible_workspace_window_excluding<R: Runtime>(
    app: &AppHandle<R>,
    exclude: Option<&str>,
) -> bool {
    app.webview_windows().iter().any(|(label, window)| {
        is_workspace_window_label(label)
            && exclude != Some(label.as_str())
            && is_window_on_screen(window)
    })
}

/// Returns the label of the currently focused workspace window, if any.
/// Non-workspace windows such as `"status-popover"` are ignored.
pub fn focused_workspace_window_label<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    app.webview_windows()
        .into_iter()
        .find_map(|(label, window)| {
            (is_workspace_window_label(&label) && window.is_focused().unwrap_or(false))
                .then_some(label)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    #[test]
    fn label_classification_includes_main_and_popouts_and_excludes_popover() {
        assert!(is_workspace_window_label("main"));
        assert!(!is_popout_label("main"));

        assert!(is_workspace_window_label("waylode-popout-terminal-1"));
        assert!(is_popout_label("waylode-popout-terminal-1"));
        assert!(is_workspace_window_label("waylode-popout-diff-2"));
        assert!(is_popout_label("waylode-popout-diff-2"));

        assert!(!is_workspace_window_label(popover::LABEL));
        assert!(!is_popout_label(popover::LABEL));
        assert!(!is_workspace_window_label("other-window"));
        assert!(!is_popout_label("other-window"));
    }

    #[test]
    fn visibility_and_popout_queries_ignore_status_popover() {
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let handle = app.handle();

        assert!(!any_open_popout_window(handle));
        assert!(!any_visible_workspace_window(handle));
        assert_eq!(focused_workspace_window_label(handle), None);

        // Status popover alone never counts as a workspace window or popout.
        let _popover = WebviewWindowBuilder::new(&app, popover::LABEL, WebviewUrl::default())
            .visible(true)
            .build()
            .unwrap();
        assert!(!any_open_popout_window(handle));
        assert!(!any_visible_workspace_window(handle));

        // Without main or any popout, workspace queries are false even with popover open.
        assert!(!main_is_visible(handle));
        assert!(!any_visible_workspace_window(handle));

        // Adding a popout makes workspace visibility and popout queries true.
        let _popout =
            WebviewWindowBuilder::new(&app, "waylode-popout-terminal-1", WebviewUrl::default())
                .visible(true)
                .build()
                .unwrap();
        assert!(any_open_popout_window(handle));
        assert!(!any_open_popout_window_excluding(
            handle,
            Some("waylode-popout-terminal-1")
        ));
        assert!(any_visible_workspace_window(handle));
        assert!(any_visible_workspace_window_excluding(
            handle,
            Some(MAIN_LABEL)
        ));
        assert!(!any_visible_workspace_window_excluding(
            handle,
            Some("waylode-popout-terminal-1")
        ));

        // Adding main makes main_is_visible true as well.
        let _main = WebviewWindowBuilder::new(&app, MAIN_LABEL, WebviewUrl::default())
            .visible(true)
            .build()
            .unwrap();
        assert!(main_is_visible(handle));
        assert!(any_visible_workspace_window_excluding(
            handle,
            Some("waylode-popout-terminal-1")
        ));
        assert!(any_visible_workspace_window_excluding(
            handle,
            Some(MAIN_LABEL)
        ));
    }
}
