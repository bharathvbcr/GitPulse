//! The browser session commands. Each validates its input here, at the
//! boundary, then runs on the main thread, where the panes live
//! (`desktop::on_main_thread`, which also turns a panic there into an error
//! instead of a dead app). Elsewhere than macOS each answers
//! [`UNSUPPORTED`](super::UNSUPPORTED).

use super::{
    policy, sanitize_inspect_option, validate_id, validate_inspect_point, Bounds,
    BrowserElementPick, BrowserSnapshotPreview, InspectPointOptions, PaneWorktreeBinding,
    MAX_URL_CHARS,
};
use serde::Deserialize;
use tauri::AppHandle;

async fn resolve_binding(repo_path: String) -> Result<PaneWorktreeBinding, String> {
    crate::commands::off_thread(move || super::validate_trusted_worktree(&repo_path))
        .await
        .map_err(|e| e.message)
}

/// A history step for [`cmd_browser_go`].
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum BrowserGo {
    Back,
    Forward,
    Reload,
}

/// The URL as the pane may load it, or why not, worded for the address bar.
fn loadable(url: &str) -> Result<String, String> {
    policy::check_loopback(url.trim())
        .map(|url| url.to_string())
        .map_err(|why| format!("Browser sessions open local development servers only: {why}"))
}

/// Opens session `id`'s pane at `bounds` in the main window, showing `url`,
/// bound to the trusted registered worktree at `repo_path`.
#[tauri::command]
pub async fn cmd_browser_open(
    app: AppHandle,
    id: String,
    url: String,
    bounds: Bounds,
    repo_path: String,
) -> Result<(), String> {
    validate_id(&id)?;
    bounds.validate()?;
    let url = loadable(&url)?;
    let binding = resolve_binding(repo_path).await?;
    // wry reports no failed navigation, so whether anything answers there is
    // asked first, and said before the load (`browser::unreachable_event`).
    // A check that could not run says nothing.
    let unreachable = {
        let (id, url) = (id.clone(), url.clone());
        crate::commands::off_thread(move || {
            Ok::<_, crate::ipc_error::CommandError>(super::unreachable_event(&id, &url))
        })
        .await
        .ok()
        .flatten()
    };
    imp::open(app, id, url, bounds, binding, unreachable).await
}

/// Moves or resizes session `id`'s pane.
#[tauri::command]
pub async fn cmd_browser_set_bounds(
    app: AppHandle,
    id: String,
    bounds: Bounds,
) -> Result<(), String> {
    validate_id(&id)?;
    bounds.validate()?;
    imp::set_bounds(app, id, bounds).await
}

/// Shows or hides session `id`'s pane, keeping its page.
#[tauri::command]
pub async fn cmd_browser_set_visible(
    app: AppHandle,
    id: String,
    visible: bool,
) -> Result<(), String> {
    validate_id(&id)?;
    imp::set_visible(app, id, visible).await
}

/// Points session `id` at `url`. A URL the policy refuses is answered here,
/// since the pane's own navigation handler cancels without a word.
#[tauri::command]
pub async fn cmd_browser_navigate(
    app: AppHandle,
    id: String,
    url: String,
    repo_path: String,
) -> Result<(), String> {
    validate_id(&id)?;
    let url = loadable(&url)?;
    let binding = resolve_binding(repo_path).await?;
    // wry reports no failed navigation, so whether anything answers there is
    // asked first, and said before the load (`browser::unreachable_event`).
    // A check that could not run says nothing.
    let unreachable = {
        let (id, url) = (id.clone(), url.clone());
        crate::commands::off_thread(move || {
            Ok::<_, crate::ipc_error::CommandError>(super::unreachable_event(&id, &url))
        })
        .await
        .ok()
        .flatten()
    };
    imp::navigate(app, id, url, binding, unreachable).await
}

/// Back, forward or reload in session `id`.
#[tauri::command]
pub async fn cmd_browser_go(
    app: AppHandle,
    id: String,
    to: BrowserGo,
    repo_path: String,
) -> Result<(), String> {
    validate_id(&id)?;
    let binding = resolve_binding(repo_path).await?;
    imp::go(app, id, to, binding).await
}

/// Closes session `id`'s pane. Closing one that is not open is not an error:
/// the tab that owned it is going either way.
#[tauri::command]
pub async fn cmd_browser_close(app: AppHandle, id: String) -> Result<(), String> {
    validate_id(&id)?;
    imp::close(app, id).await
}

/// Captures a native PNG screenshot of session `id`'s viewport and writes it to
/// an owner-only `0600` worktree-scoped artifact file under Waylode's cache so
/// local coding agents can inspect `@path`.
#[tauri::command]
pub async fn cmd_browser_snapshot(
    app: AppHandle,
    id: String,
    repo_path: String,
) -> Result<String, String> {
    validate_id(&id)?;
    let binding = resolve_binding(repo_path).await?;
    imp::snapshot(app, id, binding).await
}

/// Captures a native PNG screenshot of session `id`'s viewport, writes an owner-only
/// `0600` worktree-scoped artifact file, and returns both the path and a
/// `data:image/png;base64,...` preview URL for the interactive element-picker overlay.
#[tauri::command]
pub async fn cmd_browser_snapshot_preview(
    app: AppHandle,
    id: String,
    repo_path: String,
) -> Result<BrowserSnapshotPreview, String> {
    validate_id(&id)?;
    let binding = resolve_binding(repo_path).await?;
    imp::snapshot_preview(app, id, binding).await
}

/// Evaluates a zero-IPC hit-test inside `WKContentWorld.defaultClientWorld` at `(x, y)`
/// within `viewport_width` x `viewport_height` (or resolves `selector`/`query` directly)
/// and returns bounded element metadata.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_browser_inspect_point(
    app: AppHandle,
    id: String,
    repo_path: String,
    x: f64,
    y: f64,
    viewport_width: f64,
    viewport_height: f64,
    stack_index: Option<u32>,
    ancestor_depth: Option<u32>,
    selector: Option<String>,
    query: Option<String>,
    frame_url: Option<String>,
    shadow_host: Option<String>,
) -> Result<BrowserElementPick, String> {
    validate_id(&id)?;
    let (norm_x, norm_y) = validate_inspect_point(x, y, viewport_width, viewport_height)?;
    let binding = resolve_binding(repo_path).await?;
    let options = InspectPointOptions {
        stack_index: stack_index.unwrap_or(0).min(32),
        ancestor_depth: ancestor_depth.unwrap_or(0).min(32),
        selector: sanitize_inspect_option(selector, 512),
        query: sanitize_inspect_option(query, 256),
        frame_url: sanitize_inspect_option(frame_url, MAX_URL_CHARS),
        shadow_host: sanitize_inspect_option(shadow_host, 256),
    };
    imp::inspect_point(app, id, binding, norm_x, norm_y, options).await
}

/// Discovers loopback local servers (`portless` + bounded `lsof`) and any
/// repository-local `gitpulse-run.sh` `# gitpulse-preview:` URL.
#[tauri::command(async)]
pub async fn cmd_browser_discover_local_servers(
    repo_path: Option<String>,
) -> Result<super::local_servers::LocalServerDiscovery, String> {
    crate::commands::off_thread(move || {
        let repo_dir = match repo_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(path) => {
                crate::repository_trust::require(std::path::Path::new(path))?;
                Some(crate::engine::git_cli::validate_repo(path)?)
            }
            None => None,
        };
        Ok::<_, crate::ipc_error::CommandError>(super::local_servers::discover_local_servers(
            repo_dir.as_deref(),
        ))
    })
    .await
    .map_err(|e| e.message)
}

#[cfg(target_os = "macos")]
mod imp {
    use super::super::{
        self as browser, Bounds, BrowserError, EventSink, PaneEvent, PaneWorktreeBinding, EVENT,
    };
    use super::BrowserGo;
    use crate::desktop::on_main_thread;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tauri::{AppHandle, Emitter, Manager};

    fn sink(app: &AppHandle) -> EventSink {
        let app = app.clone();
        Arc::new(move |event: PaneEvent| {
            if let Err(error) = app.emit(EVENT, event) {
                log::warn!(target: "browser", "a browser page event was not delivered: {error}");
            }
        })
    }

    fn text(error: BrowserError) -> String {
        error.to_string()
    }

    /// Says, before a load, that nothing answers where it goes
    /// (`browser::unreachable_event`, asked by the command).
    fn report(app: &AppHandle, unreachable: Option<PaneEvent>) {
        if let Some(event) = unreachable {
            sink(app)(event);
        }
    }

    async fn reverify_bound_trust(bound_root: PathBuf) -> Result<(), String> {
        crate::commands::off_thread(move || crate::repository_trust::require(&bound_root))
            .await
            .map_err(|e| e.message)
    }

    pub async fn open(
        app: AppHandle,
        id: String,
        url: String,
        bounds: Bounds,
        binding: PaneWorktreeBinding,
        unreachable: Option<PaneEvent>,
    ) -> Result<(), String> {
        report(&app, unreachable);
        on_main_thread(app, move |app| {
            let window = app
                .get_webview_window("main")
                .ok_or("the main window is not open")?;
            browser::open(&window, &id, &url, bounds, binding, Some(sink(app))).map_err(text)
        })
        .await
    }

    pub async fn set_bounds(app: AppHandle, id: String, bounds: Bounds) -> Result<(), String> {
        on_main_thread(app, move |_| browser::set_bounds(&id, bounds).map_err(text)).await
    }

    pub async fn set_visible(app: AppHandle, id: String, visible: bool) -> Result<(), String> {
        on_main_thread(app, move |_| {
            browser::set_visible(&id, visible).map_err(text)
        })
        .await
    }

    pub async fn navigate(
        app: AppHandle,
        id: String,
        url: String,
        binding: PaneWorktreeBinding,
        unreachable: Option<PaneEvent>,
    ) -> Result<(), String> {
        report(&app, unreachable);
        let bound_root = {
            let (id, binding) = (id.clone(), binding.clone());
            on_main_thread(app.clone(), move |_| {
                browser::verify_binding(&id, &binding).map_err(text)
            })
            .await?
        };
        reverify_bound_trust(bound_root).await?;
        on_main_thread(app, move |_| {
            browser::with_bound_webview(&id, &binding, |webview| webview.load_url(&url))
                .map_err(text)?
                .map_err(|e| format!("the page could not be loaded: {e}"))
        })
        .await
    }

    pub async fn go(
        app: AppHandle,
        id: String,
        to: BrowserGo,
        binding: PaneWorktreeBinding,
    ) -> Result<(), String> {
        let bound_root = {
            let (id, binding) = (id.clone(), binding.clone());
            on_main_thread(app.clone(), move |_| {
                browser::verify_binding(&id, &binding).map_err(text)
            })
            .await?
        };
        reverify_bound_trust(bound_root).await?;
        on_main_thread(app, move |_| {
            browser::with_bound_webview(&id, &binding, |webview| match to {
                BrowserGo::Back => webview.go_back(),
                BrowserGo::Forward => webview.go_forward(),
                BrowserGo::Reload => webview.reload(),
            })
            .map_err(text)?
            .map_err(|e| format!("the page could not do that: {e}"))
        })
        .await
    }

    pub async fn close(app: AppHandle, id: String) -> Result<(), String> {
        on_main_thread(app, move |_| match browser::close(&id) {
            Ok(()) | Err(BrowserError::NotOpen) => Ok(()),
            Err(error) => Err(text(error)),
        })
        .await
    }

    pub async fn snapshot(
        app: AppHandle,
        id: String,
        binding: PaneWorktreeBinding,
    ) -> Result<String, String> {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, String>>(1);
        let pane_id = id.clone();
        let bound_root = on_main_thread(app, move |_| {
            browser::snapshot_png(
                &pane_id,
                &binding,
                Box::new(move |outcome| {
                    let _ = sender.send(outcome);
                }),
            )
            .map_err(text)
        })
        .await?;

        crate::commands::off_thread(move || {
            let bytes = receiver
                .recv_timeout(std::time::Duration::from_secs(10))
                .map_err(|e| format!("browser snapshot timed out: {e}"))??;
            crate::repository_trust::require(&bound_root)?;
            let path = crate::terminal::scratch_media::write_worktree_artifact_png(
                &bound_root,
                "browser",
                &id,
                &bytes,
            )?;
            Ok(path.to_string_lossy().into_owned())
        })
        .await
        .map_err(|e| e.message)
    }

    pub async fn snapshot_preview(
        app: AppHandle,
        id: String,
        binding: PaneWorktreeBinding,
    ) -> Result<browser::BrowserSnapshotPreview, String> {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, String>>(1);
        let pane_id = id.clone();
        let bound_root = on_main_thread(app, move |_| {
            browser::snapshot_png(
                &pane_id,
                &binding,
                Box::new(move |outcome| {
                    let _ = sender.send(outcome);
                }),
            )
            .map_err(text)
        })
        .await?;

        crate::commands::off_thread(move || {
            use base64::Engine as _;
            let bytes = receiver
                .recv_timeout(std::time::Duration::from_secs(10))
                .map_err(|e| format!("browser snapshot timed out: {e}"))??;
            crate::repository_trust::require(&bound_root)?;
            let path = crate::terminal::scratch_media::write_worktree_artifact_png(
                &bound_root,
                "browser",
                &id,
                &bytes,
            )?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            Ok(browser::BrowserSnapshotPreview {
                path: path.to_string_lossy().into_owned(),
                data_url: format!("data:image/png;base64,{encoded}"),
            })
        })
        .await
        .map_err(|e| e.message)
    }

    pub async fn inspect_point(
        app: AppHandle,
        id: String,
        binding: PaneWorktreeBinding,
        norm_x: f64,
        norm_y: f64,
        options: browser::InspectPointOptions,
    ) -> Result<browser::BrowserElementPick, String> {
        let bound_root = {
            let (id, binding) = (id.clone(), binding.clone());
            on_main_thread(app.clone(), move |_| {
                browser::verify_binding(&id, &binding).map_err(text)
            })
            .await?
        };
        reverify_bound_trust(bound_root).await?;
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<String, String>>(1);
        on_main_thread(app, move |_| {
            browser::inspect_point(
                &id,
                &binding,
                norm_x,
                norm_y,
                &options,
                Box::new(move |outcome| {
                    let _ = sender.send(outcome);
                }),
            )
            .map_err(text)
        })
        .await?;

        crate::commands::off_thread(move || {
            let raw = receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .map_err(|e| format!("browser element inspection timed out: {e}"))??;
            Ok(browser::parse_evaluated_element_pick(&raw)?)
        })
        .await
        .map_err(|e| e.message)
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::super::{
        Bounds, BrowserElementPick, BrowserSnapshotPreview, InspectPointOptions, PaneEvent,
        PaneWorktreeBinding, UNSUPPORTED,
    };
    use super::BrowserGo;
    use tauri::AppHandle;

    pub async fn open(
        _: AppHandle,
        _: String,
        _: String,
        _: Bounds,
        _: PaneWorktreeBinding,
        _: Option<PaneEvent>,
    ) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn set_bounds(_: AppHandle, _: String, _: Bounds) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn set_visible(_: AppHandle, _: String, _: bool) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn navigate(
        _: AppHandle,
        _: String,
        _: String,
        _: PaneWorktreeBinding,
        _: Option<PaneEvent>,
    ) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn go(
        _: AppHandle,
        _: String,
        _: BrowserGo,
        _: PaneWorktreeBinding,
    ) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn close(_: AppHandle, _: String) -> Result<(), String> {
        Ok(())
    }
    pub async fn snapshot(
        _: AppHandle,
        _: String,
        _: PaneWorktreeBinding,
    ) -> Result<String, String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn snapshot_preview(
        _: AppHandle,
        _: String,
        _: PaneWorktreeBinding,
    ) -> Result<BrowserSnapshotPreview, String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn inspect_point(
        _: AppHandle,
        _: String,
        _: PaneWorktreeBinding,
        _: f64,
        _: f64,
        _: InspectPointOptions,
    ) -> Result<BrowserElementPick, String> {
        Err(UNSUPPORTED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The body of the function `signature` begins, from `from` on in this
    /// file, up to the end of its outermost block at `indent`.
    fn body_of(from: &str, signature: &str, indent: &str) -> &'static str {
        let source = include_str!("commands.rs");
        let scope = &source[source.find(from).unwrap_or_else(|| panic!("{from}"))..];
        let body = &scope[scope
            .find(signature)
            .unwrap_or_else(|| panic!("{signature}"))..];
        &body[..body
            .find(&format!("\n{indent}}}\n"))
            .expect("the end of the function")]
    }

    #[test]
    fn opening_and_navigating_say_when_nothing_answers_before_they_load() {
        for (command, call) in [
            (
                "cmd_browser_open",
                "imp::open(app, id, url, bounds, binding, unreachable)",
            ),
            (
                "cmd_browser_navigate",
                "imp::navigate(app, id, url, binding, unreachable)",
            ),
        ] {
            let body = body_of("", &format!("pub async fn {command}("), "");
            assert!(
                body.contains("super::unreachable_event(&id, &url)"),
                "{command} does not ask"
            );
            assert!(body.contains(call), "{command} does not hand its answer on");
        }
        for name in ["open", "navigate"] {
            let body = body_of("mod imp {", &format!("pub async fn {name}("), "    ");
            let report = body
                .find("report(&app, unreachable);")
                .unwrap_or_else(|| panic!("imp::{name} does not say the page is unreachable"));
            let load = body.find("on_main_thread(").expect("the load");
            assert!(report < load, "imp::{name} says it only after the load");
        }
    }

    #[test]
    fn discover_local_servers_rejects_untrusted_repo_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(tmp.path())
            .status()
            .expect("git init");
        assert!(status.success());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let err = rt
            .block_on(cmd_browser_discover_local_servers(Some(
                tmp.path().to_string_lossy().into_owned(),
            )))
            .unwrap_err();
        assert!(
            err.contains(crate::repository_trust::REQUIRED),
            "expected REPOSITORY_TRUST_REQUIRED, got: {err}"
        );
    }

    #[test]
    fn browser_commands_source_enforces_worktree_binding_and_cache_artifacts() {
        for command in [
            "cmd_browser_open",
            "cmd_browser_navigate",
            "cmd_browser_go",
            "cmd_browser_snapshot",
            "cmd_browser_snapshot_preview",
            "cmd_browser_inspect_point",
        ] {
            let body = body_of("", &format!("pub async fn {command}("), "");
            assert!(
                body.contains("resolve_binding(repo_path).await?"),
                "{command} must validate repo_path through resolve_binding"
            );
        }
        let prod_src = include_str!("commands.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("commands.rs has #[cfg(test)]");
        assert!(
            !prod_src.contains("write_scratch_png("),
            "browser snapshots must use write_worktree_artifact_png, never write_scratch_png"
        );
    }

    #[test]
    fn only_loopback_urls_are_loadable_and_the_refusal_says_why() {
        assert_eq!(
            loadable("  http://localhost:5173/  ").unwrap(),
            "http://localhost:5173/"
        );
        let refused = loadable("https://example.com/").unwrap_err();
        assert!(
            refused.contains("local development servers only"),
            "{refused}"
        );
        assert!(refused.contains("not a loopback address"), "{refused}");
    }

    #[test]
    fn history_steps_are_lowercase_on_the_wire() {
        let go: BrowserGo = serde_json::from_str("\"back\"").unwrap();
        assert_eq!(go, BrowserGo::Back);
        assert!(serde_json::from_str::<BrowserGo>("\"Back\"").is_err());
        assert!(serde_json::from_str::<BrowserGo>("\"home\"").is_err());
    }
}
