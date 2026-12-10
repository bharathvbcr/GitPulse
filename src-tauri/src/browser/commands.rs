//! The browser session commands. Each validates its input here, at the
//! boundary, then runs on the main thread, where the panes live
//! (`desktop::on_main_thread`, which also turns a panic there into an error
//! instead of a dead app). Elsewhere than macOS each answers
//! [`UNSUPPORTED`](super::UNSUPPORTED).

use super::{
    policy, sanitize_inspect_option, validate_id, validate_inspect_point, Bounds,
    BrowserElementPick, BrowserSnapshotPreview, InspectPointOptions, MAX_URL_CHARS,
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

/// Opens session `id`'s pane at `bounds` in the main window, showing `url`.
#[tauri::command]
pub async fn cmd_browser_open(
    app: AppHandle,
    id: String,
    url: String,
    bounds: Bounds,
) -> Result<(), String> {
    validate_id(&id)?;
    bounds.validate()?;
    let url = loadable(&url)?;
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
    imp::open(app, id, url, bounds, unreachable).await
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
pub async fn cmd_browser_navigate(app: AppHandle, id: String, url: String) -> Result<(), String> {
    validate_id(&id)?;
    let url = loadable(&url)?;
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
    imp::navigate(app, id, url, unreachable).await
}

/// Back, forward or reload in session `id`.
#[tauri::command]
pub async fn cmd_browser_go(app: AppHandle, id: String, to: BrowserGo) -> Result<(), String> {
    validate_id(&id)?;
    imp::go(app, id, to).await
}

/// Closes session `id`'s pane. Closing one that is not open is not an error:
/// the tab that owned it is going either way.
#[tauri::command]
pub async fn cmd_browser_close(app: AppHandle, id: String) -> Result<(), String> {
    validate_id(&id)?;
    imp::close(app, id).await
}

/// Captures a native PNG screenshot of session `id`'s viewport and writes it to
/// an owner-only `0600` scratch file so local coding agents can inspect `@path`.
#[tauri::command]
pub async fn cmd_browser_snapshot(app: AppHandle, id: String) -> Result<String, String> {
    validate_id(&id)?;
    imp::snapshot(app, id).await
}

/// Captures a native PNG screenshot of session `id`'s viewport, writes an owner-only
/// `0600` scratch file, and returns both the path and a `data:image/png;base64,...`
/// preview URL for the interactive element-picker overlay.
#[tauri::command]
pub async fn cmd_browser_snapshot_preview(
    app: AppHandle,
    id: String,
) -> Result<BrowserSnapshotPreview, String> {
    validate_id(&id)?;
    imp::snapshot_preview(app, id).await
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
    stack_index: Option<u32>,
    ancestor_depth: Option<u32>,
    selector: Option<String>,
    query: Option<String>,
    frame_url: Option<String>,
    shadow_host: Option<String>,
) -> Result<BrowserElementPick, String> {
    validate_id(&id)?;
    let (norm_x, norm_y) = validate_inspect_point(x, y, viewport_width, viewport_height)?;
    let options = InspectPointOptions {
        stack_index: stack_index.unwrap_or(0).min(32),
        ancestor_depth: ancestor_depth.unwrap_or(0).min(32),
        selector: sanitize_inspect_option(selector, 512),
        query: sanitize_inspect_option(query, 256),
        frame_url: sanitize_inspect_option(frame_url, MAX_URL_CHARS),
        shadow_host: sanitize_inspect_option(shadow_host, 256),
    };
    imp::inspect_point(app, id, norm_x, norm_y, options).await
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
            Some(path) => Some(crate::engine::git_cli::validate_repo(path)?),
            None => None,
        };
        Ok::<_, crate::ipc_error::CommandError>(super::local_servers::discover_local_servers(
            repo_dir.as_deref(),
        ))
    })
    .await
    .map_err(|e| e.message)
}

/// Returns local Chromium / Chrome / Edge binary detection status and setup guidance.
#[tauri::command(async)]
pub async fn cmd_browser_studio_status() -> Result<super::chromium::ChromiumStatus, String> {
    crate::commands::off_thread(|| {
        Ok::<_, crate::ipc_error::CommandError>(super::chromium::detect_status())
    })
    .await
    .map_err(|e| e.message)
}

/// Forwards pointer, scroll, or keyboard input from the Svelte canvas to CDP `Input`.
#[tauri::command]
pub async fn cmd_browser_dispatch_input(
    id: String,
    input: super::session::BrowserInputEvent,
) -> Result<(), String> {
    validate_id(&id)?;
    imp::dispatch_input(id, input).await
}

/// Highlights the live DOM element at `(x, y)` via CDP `Overlay.highlightNode`,
/// or clears the overlay when `clear` is true.
#[tauri::command]
pub async fn cmd_browser_highlight(
    id: String,
    x: f64,
    y: f64,
    viewport_width: f64,
    viewport_height: f64,
    clear: bool,
) -> Result<(), String> {
    validate_id(&id)?;
    let (norm_x, norm_y) = if clear {
        (0.0, 0.0)
    } else {
        validate_inspect_point(x, y, viewport_width, viewport_height)?
    };
    imp::highlight(id, norm_x, norm_y, clear).await
}

/// Inspects a DOM element's attributes, inline styles, matched CSS rules, and
/// worktree-scoped source map locations via CDP `DOM` and `CSS`.
#[tauri::command]
pub async fn cmd_browser_inspect_styles(
    id: String,
    selector: String,
    repo_path: Option<String>,
) -> Result<super::session::ElementStyleInspection, String> {
    validate_id(&id)?;
    let selector = sanitize_inspect_option(Some(selector), 512)
        .ok_or_else(|| "a CSS selector is required".to_owned())?;
    let worktree = resolve_optional_worktree(repo_path).await?;
    imp::inspect_styles(id, selector, worktree).await
}

/// Applies a policy-checked live DOM/CSS mutation over CDP and records it in
/// the worktree-scoped mutation journal.
#[tauri::command]
pub async fn cmd_browser_mutate(
    id: String,
    repo_path: Option<String>,
    mutation: super::journal::DomMutation,
) -> Result<super::journal::MutationJournalState, String> {
    validate_id(&id)?;
    let worktree = resolve_optional_worktree(repo_path).await?;
    imp::mutate(id, worktree, mutation).await
}

/// Undoes the most recent Design Studio mutation in session `id`.
#[tauri::command]
pub async fn cmd_browser_undo(
    id: String,
    repo_path: Option<String>,
) -> Result<super::journal::MutationJournalState, String> {
    validate_id(&id)?;
    let worktree = resolve_optional_worktree(repo_path).await?;
    imp::undo(id, worktree).await
}

/// Redoes the most recently undone Design Studio mutation in session `id`.
#[tauri::command]
pub async fn cmd_browser_redo(
    id: String,
    repo_path: Option<String>,
) -> Result<super::journal::MutationJournalState, String> {
    validate_id(&id)?;
    let worktree = resolve_optional_worktree(repo_path).await?;
    imp::redo(id, worktree).await
}

/// Returns the current worktree-scoped mutation journal and live Source Diff preview.
#[tauri::command]
pub async fn cmd_browser_journal_state(
    id: String,
    repo_path: Option<String>,
) -> Result<super::journal::MutationJournalState, String> {
    validate_id(&id)?;
    let worktree = resolve_optional_worktree(repo_path).await?;
    Ok(super::journal::with_journal(&id, worktree.clone(), |j| {
        j.state(worktree.as_deref())
    }))
}

/// Writes pending Design Studio source diffs into the authorized worktree.
/// Requires explicit `confirmed: true` and repository trust.
#[tauri::command]
pub async fn cmd_browser_apply_source_diff(
    id: String,
    repo_path: String,
    confirmed: bool,
) -> Result<Vec<String>, String> {
    validate_id(&id)?;
    if !confirmed {
        return Err(
            "Applying Design Studio diffs to source files requires explicit user confirmation"
                .into(),
        );
    }
    let worktree = resolve_optional_worktree(Some(repo_path))
        .await?
        .ok_or_else(|| "a valid repository worktree path is required".to_owned())?;
    let entries = super::journal::with_journal(&id, Some(worktree.clone()), |j| {
        j.entries().to_vec()
    });
    crate::commands::off_thread(move || {
        super::sourcemap::apply_source_diffs(&worktree, &entries, confirmed)
            .map_err(crate::ipc_error::CommandError::from)
    })
    .await
    .map_err(|e| e.message)
}

async fn resolve_optional_worktree(
    repo_path: Option<String>,
) -> Result<Option<std::path::PathBuf>, String> {
    let trimmed = repo_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let Some(path) = trimmed else {
        return Ok(None);
    };
    crate::commands::off_thread(move || {
        let dir = crate::engine::git_cli::validate_repo(&path)?;
        Ok::<_, crate::ipc_error::CommandError>(Some(dir))
    })
    .await
    .map_err(|e| e.message)
}

mod imp {
    use super::super::{
        journal::{DomMutation, MutationActor, MutationJournalState},
        session::{
            self, BrowserFrameEvent, BrowserInputEvent, ElementStyleInspection, FrameEventSink,
            PageEventSink,
        },
        Bounds, BrowserElementPick, BrowserError, BrowserSnapshotPreview, InspectPointOptions,
        PaneEvent, EVENT, FRAME_EVENT,
    };
    use super::BrowserGo;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tauri::{AppHandle, Emitter};

    fn page_sink(app: &AppHandle) -> PageEventSink {
        let app = app.clone();
        Arc::new(move |event: PaneEvent| {
            if let Err(error) = app.emit(EVENT, event) {
                log::warn!(target: "browser", "a browser page event was not delivered: {error}");
            }
        })
    }

    fn frame_sink(app: &AppHandle) -> FrameEventSink {
        let app = app.clone();
        Arc::new(move |frame: BrowserFrameEvent| {
            if let Err(error) = app.emit(FRAME_EVENT, frame) {
                log::debug!(target: "browser", "a browser frame event was not delivered: {error}");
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
            page_sink(app)(event);
        }
    }

    pub async fn open(
        app: AppHandle,
        id: String,
        url: String,
        bounds: Bounds,
        unreachable: Option<PaneEvent>,
    ) -> Result<(), String> {
        report(&app, unreachable);
        session::open_session(
            id,
            url,
            bounds,
            Some(page_sink(&app)),
            Some(frame_sink(&app)),
        )
        .await
        .map_err(text)
    }

    pub async fn set_bounds(_app: AppHandle, id: String, bounds: Bounds) -> Result<(), String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        sess.set_bounds(bounds).await.map_err(text)
    }

    pub async fn set_visible(_app: AppHandle, id: String, visible: bool) -> Result<(), String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        sess.set_visible(visible).await.map_err(text)
    }

    pub async fn navigate(
        app: AppHandle,
        id: String,
        url: String,
        unreachable: Option<PaneEvent>,
    ) -> Result<(), String> {
        report(&app, unreachable);
        let sess = session::get_session(&id).await.map_err(text)?;
        sess.navigate(&url).await.map_err(text)
    }

    pub async fn go(_app: AppHandle, id: String, to: BrowserGo) -> Result<(), String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        match to {
            BrowserGo::Back => sess.go_back().await.map_err(text),
            BrowserGo::Forward => sess.go_forward().await.map_err(text),
            BrowserGo::Reload => sess.reload().await.map_err(text),
        }
    }

    pub async fn close(_app: AppHandle, id: String) -> Result<(), String> {
        session::close_session(&id).await.map_err(text)
    }

    pub async fn snapshot(_app: AppHandle, id: String) -> Result<String, String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        let bytes = sess.snapshot_png().await.map_err(text)?;
        crate::commands::off_thread(move || {
            let path = crate::terminal::scratch_media::write_scratch_png("browser", &id, &bytes)?;
            Ok(path.to_string_lossy().into_owned())
        })
        .await
        .map_err(|e| e.message)
    }

    pub async fn snapshot_preview(
        _app: AppHandle,
        id: String,
    ) -> Result<BrowserSnapshotPreview, String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        let bytes = sess.snapshot_png().await.map_err(text)?;
        crate::commands::off_thread(move || {
            use base64::Engine as _;
            let path = crate::terminal::scratch_media::write_scratch_png("browser", &id, &bytes)?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            Ok(BrowserSnapshotPreview {
                path: path.to_string_lossy().into_owned(),
                data_url: format!("data:image/png;base64,{encoded}"),
            })
        })
        .await
        .map_err(|e| e.message)
    }

    pub async fn inspect_point(
        _app: AppHandle,
        id: String,
        norm_x: f64,
        norm_y: f64,
        options: InspectPointOptions,
    ) -> Result<BrowserElementPick, String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        sess.inspect_point(norm_x, norm_y, &options)
            .await
            .map_err(text)
    }

    pub async fn dispatch_input(id: String, input: BrowserInputEvent) -> Result<(), String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        sess.dispatch_input(input).await.map_err(text)
    }

    pub async fn highlight(
        id: String,
        norm_x: f64,
        norm_y: f64,
        clear: bool,
    ) -> Result<(), String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        sess.highlight_point(norm_x, norm_y, clear)
            .await
            .map_err(text)
    }

    pub async fn inspect_styles(
        id: String,
        selector: String,
        worktree: Option<PathBuf>,
    ) -> Result<ElementStyleInspection, String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        sess.inspect_styles(&selector, worktree.as_deref())
            .await
            .map_err(text)
    }

    pub async fn mutate(
        id: String,
        worktree: Option<PathBuf>,
        mutation: DomMutation,
    ) -> Result<MutationJournalState, String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        sess.apply_mutation(MutationActor::User, worktree, mutation)
            .await
            .map_err(text)
    }

    pub async fn undo(
        id: String,
        worktree: Option<PathBuf>,
    ) -> Result<MutationJournalState, String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        sess.undo(worktree).await.map_err(text)
    }

    pub async fn redo(
        id: String,
        worktree: Option<PathBuf>,
    ) -> Result<MutationJournalState, String> {
        let sess = session::get_session(&id).await.map_err(text)?;
        sess.redo(worktree).await.map_err(text)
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
                "imp::open(app, id, url, bounds, unreachable)",
            ),
            (
                "cmd_browser_navigate",
                "imp::navigate(app, id, url, unreachable)",
            ),
        ] {
            let body = body_of("", &format!("pub async fn {command}("), "");
            assert!(
                body.contains("super::unreachable_event(&id, &url)"),
                "{command} does not ask"
            );
            assert!(body.contains(call), "{command} does not hand its answer on");
        }
        for (name, load_call) in [
            ("open", "session::open_session("),
            ("navigate", "session::get_session("),
        ] {
            let body = body_of("mod imp {", &format!("pub async fn {name}("), "    ");
            let report = body
                .find("report(&app, unreachable);")
                .unwrap_or_else(|| panic!("imp::{name} does not say the page is unreachable"));
            let load = body.find(load_call).expect("the load");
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
}
