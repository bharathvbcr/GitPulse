//! The browser session commands. Each validates its input here, at the
//! boundary, then runs on the main thread, where the panes live
//! (`desktop::on_main_thread`, which also turns a panic there into an error
//! instead of a dead app). Elsewhere than macOS each answers
//! [`UNSUPPORTED`](super::UNSUPPORTED).

use super::{
    policy, sanitize_inspect_option, validate_edit_batch, validate_id, validate_inspect_point,
    write_worktree_edit_manifest, Bounds, BrowserDomEdit, BrowserEditBatchResult,
    BrowserEditManifest, BrowserElementPick, BrowserSnapshotPreview, InspectPointOptions,
    MAX_URL_CHARS,
};
use serde::Deserialize;
use tauri::AppHandle;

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

/// Authorizes `repo_path` off the async runtime via `repository_trust::require`
/// and `resolve_registered_worktree`.
async fn authorize_worktree(
    repo_path: String,
) -> Result<crate::repository_trust::AuthorizedWorktree, String> {
    crate::commands::off_thread(move || {
        crate::repository_trust::authorize_registered_worktree(&repo_path)
    })
    .await
    .map_err(|e| e.message)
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
    let auth = authorize_worktree(repo_path).await?;
    let scope = super::PaneScope::from(&auth);
    // The canonical owning worktree, recorded so MCP read tools can filter
    // panes by worktree ownership (`browser::list_panes_for_repo`).
    let canonical_repo = super::canonical_repo_root(&auth.worktree_root);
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
    imp::open(app, id, url, bounds, scope, canonical_repo, unreachable).await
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
    let auth = authorize_worktree(repo_path).await?;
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
    imp::navigate(app, id, url, auth, unreachable).await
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
    let auth = authorize_worktree(repo_path).await?;
    imp::go(app, id, to, auth).await
}

/// Closes session `id`'s pane. Closing one that is not open is not an error:
/// the tab that owned it is going either way.
#[tauri::command]
pub async fn cmd_browser_close(app: AppHandle, id: String) -> Result<(), String> {
    validate_id(&id)?;
    imp::close(app, id).await
}

/// Captures a native PNG screenshot of session `id`'s viewport and writes it to
/// an owner-only `0600` file inside `<worktree_git_dir>/waylode/studio-artifacts/`
/// so local coding agents can inspect `@path`.
#[tauri::command]
pub async fn cmd_browser_snapshot(
    app: AppHandle,
    id: String,
    repo_path: String,
) -> Result<String, String> {
    validate_id(&id)?;
    let auth = authorize_worktree(repo_path).await?;
    imp::snapshot(app, id, auth).await
}

/// Captures a native PNG screenshot of session `id`'s viewport, writes an owner-only
/// `0600` file inside `<worktree_git_dir>/waylode/studio-artifacts/`, and returns
/// both the path and a `data:image/png;base64,...` preview URL for the interactive
/// element-picker overlay.
#[tauri::command]
pub async fn cmd_browser_snapshot_preview(
    app: AppHandle,
    id: String,
    repo_path: String,
) -> Result<BrowserSnapshotPreview, String> {
    validate_id(&id)?;
    let auth = authorize_worktree(repo_path).await?;
    imp::snapshot_preview(app, id, auth).await
}

/// Evaluates a zero-IPC hit-test inside `WKContentWorld.defaultClientWorld` at `(x, y)`
/// within `viewport_width` x `viewport_height` (or resolves `selector`/`query` directly)
/// and returns bounded element metadata.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_browser_inspect_point(
    app: AppHandle,
    id: String,
    x: f64,
    y: f64,
    viewport_width: f64,
    viewport_height: f64,
    repo_path: String,
    stack_index: Option<u32>,
    ancestor_depth: Option<u32>,
    selector: Option<String>,
    query: Option<String>,
    frame_url: Option<String>,
    shadow_host: Option<String>,
) -> Result<BrowserElementPick, String> {
    validate_id(&id)?;
    let (norm_x, norm_y) = validate_inspect_point(x, y, viewport_width, viewport_height)?;
    let auth = authorize_worktree(repo_path).await?;
    let options = InspectPointOptions {
        stack_index: stack_index.unwrap_or(0).min(32),
        ancestor_depth: ancestor_depth.unwrap_or(0).min(32),
        selector: sanitize_inspect_option(selector, 512),
        query: sanitize_inspect_option(query, 256),
        frame_url: sanitize_inspect_option(frame_url, MAX_URL_CHARS),
        shadow_host: sanitize_inspect_option(shadow_host, 256),
    };
    imp::inspect_point(app, id, auth, norm_x, norm_y, options).await
}

/// Applies a bounded batch of staged DOM edits inside `WKContentWorld.defaultClientWorld`
/// on macOS panes and returns a refreshed viewport snapshot PNG.
#[tauri::command]
pub async fn cmd_browser_apply_edit_batch(
    app: AppHandle,
    id: String,
    edits: Vec<BrowserDomEdit>,
    repo_path: String,
) -> Result<BrowserEditBatchResult, String> {
    validate_id(&id)?;
    let (valid_edits, static_rejected) = validate_edit_batch(&edits)?;
    let auth = authorize_worktree(repo_path).await?;
    imp::apply_edit_batch(app, id, valid_edits, static_rejected, auth).await
}

/// Restores all staged DOM edits inside `WKContentWorld.defaultClientWorld` on
/// macOS panes back to their original baselines and returns a refreshed snapshot PNG.
#[tauri::command]
pub async fn cmd_browser_reset_edits(
    app: AppHandle,
    id: String,
    repo_path: String,
) -> Result<BrowserSnapshotPreview, String> {
    validate_id(&id)?;
    let auth = authorize_worktree(repo_path).await?;
    imp::reset_edits(app, id, auth).await
}

/// Persists a worktree-scoped JSON edit manifest under `<repo>/.gitpulse/browser-edits/`
/// so a local coding agent can apply the exact staged visual edits to source files.
#[tauri::command(async)]
pub async fn cmd_browser_save_edit_manifest(
    repo_path: String,
    id: String,
    manifest: BrowserEditManifest,
) -> Result<String, String> {
    validate_id(&id)?;
    crate::commands::off_thread(move || {
        let repo_dir = crate::engine::git_cli::validate_repo(repo_path.trim())?;
        let path = write_worktree_edit_manifest(&repo_dir, &id, &manifest)
            .map_err(crate::ipc_error::CommandError::plain)?;
        Ok::<_, crate::ipc_error::CommandError>(path.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.message)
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
                let auth = crate::repository_trust::authorize_registered_worktree(path)?;
                Some(auth.worktree_root)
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

/// Serves a synchronous read-only [`crate::desktop::instance::Request::BrowserRead`]
/// over the single-instance mailbox on behalf of `waylode-mcp`.
///
/// Re-checks repository trust and canonical worktree ownership before touching
/// any native `WKWebView`, delegating directly to `browser::list_panes_for_repo`,
/// `browser::inspect_point`, and `browser::snapshot_png`.
#[cfg(target_os = "macos")]
pub fn serve_browser_read(
    app: &AppHandle,
    request: &crate::desktop::instance::Request,
) -> Result<serde_json::Value, String> {
    imp::serve_browser_read(app, request)
}

#[cfg(target_os = "macos")]
mod imp {
    use super::super::{
        self as browser, Bounds, BrowserError, EventSink, PaneEvent, PaneScope, EVENT,
    };
    use super::BrowserGo;
    use crate::desktop::on_main_thread;
    use crate::repository_trust::AuthorizedWorktree;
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

    pub async fn open(
        app: AppHandle,
        id: String,
        url: String,
        bounds: Bounds,
        scope: PaneScope,
        repo_path: Option<String>,
        unreachable: Option<PaneEvent>,
    ) -> Result<(), String> {
        report(&app, unreachable);
        on_main_thread(app, move |app| {
            let window = app
                .get_webview_window("main")
                .ok_or("the main window is not open")?;
            browser::open_for_repo(
                &window,
                &id,
                &url,
                bounds,
                scope,
                repo_path,
                Some(sink(app)),
            )
            .map_err(text)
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
        auth: AuthorizedWorktree,
        unreachable: Option<PaneEvent>,
    ) -> Result<(), String> {
        report(&app, unreachable);
        on_main_thread(app, move |_| {
            browser::with_scoped_webview(&id, &auth.worktree_key, |webview| webview.load_url(&url))
                .map_err(text)?
                .map_err(|e| format!("the page could not be loaded: {e}"))?;
            browser::update_url(&id, &url);
            Ok(())
        })
        .await
    }

    pub async fn go(
        app: AppHandle,
        id: String,
        to: BrowserGo,
        auth: AuthorizedWorktree,
    ) -> Result<(), String> {
        on_main_thread(app, move |_| {
            browser::with_scoped_webview(&id, &auth.worktree_key, |webview| match to {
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
        auth: AuthorizedWorktree,
    ) -> Result<String, String> {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, String>>(1);
        let pane_id = id.clone();
        let worktree_key = auth.worktree_key.clone();
        on_main_thread(app, move |_| {
            browser::snapshot_png(
                &pane_id,
                &worktree_key,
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
            crate::repository_trust::require(&auth.worktree_root)?;
            let path = crate::terminal::scratch_media::write_worktree_artifact_png_in_git_dir(
                &auth.git_dir,
                "browser",
                &id,
                &bytes,
            )?;
            Ok(path.to_string_lossy().into_owned())
        })
        .await
        .map_err(|e| e.message)
    }

    pub async fn snapshot_preview_in(
        app: AppHandle,
        id: String,
        auth: AuthorizedWorktree,
    ) -> Result<browser::BrowserSnapshotPreview, String> {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, String>>(1);
        let (rev_sender, rev_receiver) = std::sync::mpsc::sync_channel::<Result<String, String>>(1);
        let pane_id = id.clone();
        let worktree_key = auth.worktree_key.clone();
        on_main_thread(app, move |_| {
            let _ = browser::read_dom_revision(
                &pane_id,
                &worktree_key,
                Box::new(move |outcome| {
                    let _ = rev_sender.send(outcome);
                }),
            );
            browser::snapshot_png(
                &pane_id,
                &worktree_key,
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
            let dom_revision = rev_receiver
                .recv_timeout(std::time::Duration::from_secs(1))
                .ok()
                .and_then(Result::ok)
                .map(|raw| browser::parse_dom_revision(&raw))
                .unwrap_or(0);
            crate::repository_trust::require(&auth.worktree_root)?;
            let path = crate::terminal::scratch_media::write_worktree_artifact_png_in_git_dir(
                &auth.git_dir,
                "browser",
                &id,
                &bytes,
            )?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            Ok(browser::BrowserSnapshotPreview {
                path: path.to_string_lossy().into_owned(),
                data_url: format!("data:image/png;base64,{encoded}"),
                dom_revision,
            })
        })
        .await
        .map_err(|e| e.message)
    }

    pub async fn snapshot_preview(
        app: AppHandle,
        id: String,
        auth: AuthorizedWorktree,
    ) -> Result<browser::BrowserSnapshotPreview, String> {
        snapshot_preview_in(app, id, auth).await
    }

    pub async fn apply_edit_batch(
        app: AppHandle,
        id: String,
        edits: Vec<browser::BrowserDomEdit>,
        mut rejected: Vec<browser::BrowserEditRejection>,
        auth: AuthorizedWorktree,
    ) -> Result<browser::BrowserEditBatchResult, String> {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<String, String>>(1);
        let pane_id = id.clone();
        let worktree_key = auth.worktree_key.clone();
        on_main_thread(app.clone(), move |_| {
            browser::apply_edit_batch(
                &pane_id,
                &worktree_key,
                &edits,
                Box::new(move |outcome| {
                    let _ = sender.send(outcome);
                }),
            )
            .map_err(text)
        })
        .await?;

        let (applied_count, runtime_rejected) = crate::commands::off_thread(move || {
            let raw = receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .map_err(|e| format!("browser edit batch timed out: {e}"))??;
            Ok(browser::parse_edit_batch_eval_result(&raw)?)
        })
        .await
        .map_err(|e| e.message)?;

        rejected.extend(runtime_rejected);
        let snapshot = snapshot_preview_in(app, id, auth).await?;
        Ok(browser::BrowserEditBatchResult {
            applied_count,
            rejected,
            snapshot,
        })
    }

    pub async fn reset_edits(
        app: AppHandle,
        id: String,
        auth: AuthorizedWorktree,
    ) -> Result<browser::BrowserSnapshotPreview, String> {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<String, String>>(1);
        let pane_id = id.clone();
        let worktree_key = auth.worktree_key.clone();
        on_main_thread(app.clone(), move |_| {
            browser::reset_edits(
                &pane_id,
                &worktree_key,
                Box::new(move |outcome| {
                    let _ = sender.send(outcome);
                }),
            )
            .map_err(text)
        })
        .await?;

        crate::commands::off_thread(move || {
            let _ = receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .map_err(|e| format!("browser edit reset timed out: {e}"))??;
            Ok::<_, crate::ipc_error::CommandError>(())
        })
        .await
        .map_err(|e| e.message)?;

        snapshot_preview_in(app, id, auth).await
    }

    pub async fn inspect_point(
        app: AppHandle,
        id: String,
        auth: AuthorizedWorktree,
        norm_x: f64,
        norm_y: f64,
        options: browser::InspectPointOptions,
    ) -> Result<browser::BrowserElementPick, String> {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<String, String>>(1);
        on_main_thread(app, move |_| {
            browser::inspect_point(
                &id,
                &auth.worktree_key,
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

    fn run_on_main_sync<T: Send + 'static>(
        app: &AppHandle,
        f: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        app.run_on_main_thread(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
                .unwrap_or_else(|_| Err("the main-thread browser read panicked".to_string()));
            let _ = tx.send(outcome);
        })
        .map_err(|error| format!("could not schedule browser read on main thread: {error}"))?;
        rx.recv_timeout(std::time::Duration::from_secs(4))
            .map_err(|error| format!("browser read on main thread timed out: {error}"))?
    }

    pub fn serve_browser_read(
        app: &AppHandle,
        request: &crate::desktop::instance::Request,
    ) -> Result<serde_json::Value, String> {
        use crate::desktop::instance::Request;
        let Request::BrowserRead {
            repo,
            action,
            pane_id,
            selector,
            query,
            x,
            y,
            viewport_width,
            viewport_height,
            stack_index,
            ancestor_depth,
            frame_url,
            shadow_host,
            ..
        } = request
        else {
            return Err("not a browser read request".into());
        };
        crate::repository_trust::require(std::path::Path::new(repo))
            .map_err(crate::ipc_error::CommandError::into_message)?;
        let canonical_repo = browser::canonical_repo_root(std::path::Path::new(repo))
            .ok_or_else(|| format!("{repo} is not inside a git repository"))?;

        match action.as_str() {
            "list" => {
                let repo_filter = canonical_repo;
                let panes = run_on_main_sync(app, move || {
                    browser::list_panes_for_repo(&repo_filter).map_err(text)
                })?;
                serde_json::to_value(panes).map_err(|error| error.to_string())
            }
            "inspect" => {
                let pane_id = pane_id
                    .as_deref()
                    .ok_or("browser inspect requires pane_id")?
                    .to_owned();
                browser::validate_id(&pane_id)?;
                let (norm_x, norm_y) = match (x, y, viewport_width, viewport_height) {
                    (None, None, None, None) => (0.5, 0.5),
                    (Some(px), Some(py), Some(vw), Some(vh)) => browser::validate_inspect_point(
                        f64::from(*px),
                        f64::from(*py),
                        f64::from(*vw),
                        f64::from(*vh),
                    )?,
                    _ => {
                        return Err(
                            "inspect coordinates require x, y, viewport_width, and viewport_height together"
                                .into(),
                        );
                    }
                };
                let options = browser::InspectPointOptions {
                    stack_index: stack_index.unwrap_or(0).min(32),
                    ancestor_depth: ancestor_depth.unwrap_or(0).min(32),
                    selector: browser::sanitize_inspect_option(selector.clone(), 512),
                    query: browser::sanitize_inspect_option(query.clone(), 256),
                    frame_url: browser::sanitize_inspect_option(
                        frame_url.clone(),
                        browser::MAX_URL_CHARS,
                    ),
                    shadow_host: browser::sanitize_inspect_option(shadow_host.clone(), 256),
                };
                let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<String, String>>(1);
                let repo_filter = canonical_repo;
                run_on_main_sync(app, move || {
                    browser::pane_owned_by(&pane_id, &repo_filter).map_err(text)?;
                    let scope = browser::pane_scope(&pane_id).map_err(text)?;
                    browser::inspect_point(
                        &pane_id,
                        &scope.worktree_key,
                        norm_x,
                        norm_y,
                        &options,
                        Box::new(move |outcome| {
                            let _ = sender.send(outcome);
                        }),
                    )
                    .map_err(text)
                })?;
                let raw = receiver
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .map_err(|error| format!("browser element inspection timed out: {error}"))??;
                let pick = browser::parse_evaluated_element_pick(&raw)?;
                serde_json::to_value(pick).map_err(|error| error.to_string())
            }
            "snapshot" => {
                let pane_id = pane_id
                    .as_deref()
                    .ok_or("browser snapshot requires pane_id")?
                    .to_owned();
                browser::validate_id(&pane_id)?;
                let (sender, receiver) =
                    std::sync::mpsc::sync_channel::<Result<Vec<u8>, String>>(1);
                let repo_filter = canonical_repo;
                let pane_for_main = pane_id.clone();
                let scope = run_on_main_sync(app, move || {
                    browser::pane_owned_by(&pane_for_main, &repo_filter).map_err(text)?;
                    let scope = browser::pane_scope(&pane_for_main).map_err(text)?;
                    browser::snapshot_png(
                        &pane_for_main,
                        &scope.worktree_key,
                        Box::new(move |outcome| {
                            let _ = sender.send(outcome);
                        }),
                    )
                    .map_err(text)?;
                    Ok(scope)
                })?;
                let bytes = receiver
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .map_err(|error| format!("browser snapshot timed out: {error}"))??;
                // Capture artifacts live in the pane's own worktree git dir,
                // never the shared temp dir.
                crate::repository_trust::require(&scope.worktree_root)
                    .map_err(crate::ipc_error::CommandError::into_message)?;
                let path = crate::terminal::scratch_media::write_worktree_artifact_png_in_git_dir(
                    &scope.git_dir,
                    "browser",
                    &pane_id,
                    &bytes,
                )?;
                Ok(serde_json::json!({
                    "path": path.to_string_lossy().into_owned(),
                }))
            }
            other => Err(format!("unsupported browser read action: {other}")),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::super::{
        Bounds, BrowserDomEdit, BrowserEditBatchResult, BrowserEditRejection, BrowserElementPick,
        BrowserSnapshotPreview, InspectPointOptions, PaneEvent, PaneScope, UNSUPPORTED,
    };
    use super::BrowserGo;
    use crate::repository_trust::AuthorizedWorktree;
    use tauri::AppHandle;

    pub async fn open(
        _: AppHandle,
        _: String,
        _: String,
        _: Bounds,
        _: PaneScope,
        _: Option<String>,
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
        _: AuthorizedWorktree,
        _: Option<PaneEvent>,
    ) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn go(
        _: AppHandle,
        _: String,
        _: BrowserGo,
        _: AuthorizedWorktree,
    ) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn close(_: AppHandle, _: String) -> Result<(), String> {
        Ok(())
    }
    pub async fn snapshot(
        _: AppHandle,
        _: String,
        _: AuthorizedWorktree,
    ) -> Result<String, String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn snapshot_preview(
        _: AppHandle,
        _: String,
        _: AuthorizedWorktree,
    ) -> Result<BrowserSnapshotPreview, String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn inspect_point(
        _: AppHandle,
        _: String,
        _: AuthorizedWorktree,
        _: f64,
        _: f64,
        _: InspectPointOptions,
    ) -> Result<BrowserElementPick, String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn apply_edit_batch(
        _: AppHandle,
        _: String,
        _: Vec<BrowserDomEdit>,
        _: Vec<BrowserEditRejection>,
        _: AuthorizedWorktree,
    ) -> Result<BrowserEditBatchResult, String> {
        Err(UNSUPPORTED.into())
    }
    pub async fn reset_edits(
        _: AppHandle,
        _: String,
        _: AuthorizedWorktree,
    ) -> Result<BrowserSnapshotPreview, String> {
        Err(UNSUPPORTED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    /// The body of the function `signature` begins, from `from` on in this
    /// file, up to the end of its outermost block at `indent`.
    fn body_of(from: &str, signature: &str, indent: &str) -> &'static str {
        let source = include_str!("commands.rs");
        let scope = &source[source.find(from).unwrap_or_else(|| panic!("{from}"))..];
        let body = &scope[scope
            .find(signature)
            .unwrap_or_else(|| panic!("{signature}"))..];
        // The closing brace and the `mod imp` opener below are written as
        // escapes so every line of this module keeps its braces balanced: the
        // source scans in `tests/spawn_seam.rs` skip a test module by counting
        // them, and an odd one ends the skip early.
        &body[..body
            .find(&format!("\n{indent}{}\n", '\u{7d}'))
            .expect("the end of the function")]
    }

    #[test]
    fn opening_and_navigating_say_when_nothing_answers_before_they_load() {
        for (command, call) in [
            (
                "cmd_browser_open",
                "imp::open(app, id, url, bounds, scope, canonical_repo, unreachable)",
            ),
            (
                "cmd_browser_navigate",
                "imp::navigate(app, id, url, auth, unreachable)",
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
            let body = body_of("mod imp \u{7b}", &format!("pub async fn {name}("), "    ");
            let report = body
                .find("report(&app, unreachable);")
                .unwrap_or_else(|| panic!("imp::{name} does not say the page is unreachable"));
            let load = body.find("on_main_thread(").expect("the load");
            assert!(report < load, "imp::{name} says it only after the load");
        }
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

    #[test]
    fn discover_local_servers_and_authorize_worktree_enforce_repository_trust() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("untrusted-browser-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let status = std::process::Command::new("git")
            .current_dir(&repo)
            .args(["init", "-b", "main"])
            .status_locked()
            .unwrap();
        assert!(status.success());
        let repo_str = repo.to_string_lossy().into_owned();

        let rt = tokio::runtime::Runtime::new().unwrap();
        let auth_err = rt
            .block_on(authorize_worktree(repo_str.clone()))
            .unwrap_err();
        assert!(
            auth_err.contains(crate::repository_trust::REQUIRED),
            "expected REPOSITORY_TRUST_REQUIRED, got: {auth_err}"
        );

        let disc_err = rt
            .block_on(cmd_browser_discover_local_servers(Some(repo_str.clone())))
            .unwrap_err();
        assert!(
            disc_err.contains(crate::repository_trust::REQUIRED),
            "expected REPOSITORY_TRUST_REQUIRED on discover_local_servers, got: {disc_err}"
        );

        let preview = crate::repository_trust::inspect(&repo_str).unwrap();
        crate::repository_trust::grant(&repo_str, &preview.identity, false).unwrap();
        let auth = rt.block_on(authorize_worktree(repo_str.clone())).unwrap();
        assert_eq!(auth.worktree_root, repo.canonicalize().unwrap());
        let _ = crate::repository_trust::revoke(&repo_str);
    }
}
