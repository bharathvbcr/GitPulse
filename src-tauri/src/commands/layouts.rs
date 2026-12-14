use super::{off_thread, CommandError, IpcError};
use crate::user_config::layouts::{
    approve_repo_layout_in, evaluate_repo_layout_apply, evaluate_user_layout_apply,
    load_user_layouts, preview_repo_layouts_in, read_repo_layouts_file, LayoutApplyResult,
    LayoutApplyVerdict, LayoutListResult, RepoLayoutPreview, UserLayoutEntry, EVENT_LAYOUT_CHANGED,
};
use crate::user_config::{approval_store_dir, default_config_dir};
use serde_json::json;
use tauri::{AppHandle, Emitter};

/// Lists discovered user layouts (`~/.config/waylode/layouts/*.json`) and, when
/// `repo_path` is provided, previews `<repo>/.gitpulse/layouts.json`.
#[tauri::command(async)]
pub async fn cmd_list_layouts(repo_path: Option<String>) -> Result<LayoutListResult, IpcError> {
    off_thread(move || {
        let config_dir = default_config_dir();
        let user_layouts = match config_dir.as_deref() {
            Some(dir) => load_user_layouts(dir)
                .map_err(CommandError::from)?
                .into_iter()
                .map(|(file, layout)| {
                    let has_executable = layout.has_executable_nodes();
                    UserLayoutEntry {
                        file,
                        layout,
                        has_executable,
                    }
                })
                .collect(),
            None => Vec::new(),
        };

        let repo_preview = match repo_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            Some(path) => {
                let store = approval_store_dir().ok_or_else(|| {
                    CommandError::from("cannot resolve layout approval directory")
                })?;
                let repo = crate::engine::git_cli::validate_repo(path)?;
                preview_repo_layouts_in(&store, &repo)?
            }
            None => None,
        };

        Ok(LayoutListResult {
            user_layouts,
            repo_preview,
        })
    })
    .await
}

/// Previews `<repo_path>/.gitpulse/layouts.json` with SHA-256 digest, raw content,
/// and current approval status for human consent review.
#[tauri::command(async)]
pub async fn cmd_preview_repo_layouts(
    repo_path: String,
) -> Result<Option<RepoLayoutPreview>, IpcError> {
    off_thread(move || {
        let store = approval_store_dir()
            .ok_or_else(|| CommandError::from("cannot resolve layout approval directory"))?;
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        preview_repo_layouts_in(&store, &repo)
    })
    .await
}

/// Records byte-for-byte human consent for `<repo_path>/.gitpulse/layouts.json`.
/// Refused if the file on disk changed after preview (TOCTOU protection).
#[tauri::command(async)]
pub async fn cmd_approve_repo_layout(
    app: AppHandle,
    repo_path: String,
    content: String,
) -> Result<String, IpcError> {
    let repo_for_event = repo_path.clone();
    let sha256 = off_thread(move || {
        let store = approval_store_dir()
            .ok_or_else(|| CommandError::from("cannot resolve layout approval directory"))?;
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        approve_repo_layout_in(&store, &repo, &content)
    })
    .await?;
    let _ = app.emit(
        EVENT_LAYOUT_CHANGED,
        json!({
            "kind": "approved",
            "repoPath": repo_for_event,
            "sha256": sha256,
        }),
    );
    Ok(sha256)
}

/// Evaluates and applies a declarative `waylode-layout/1` layout from either
/// `"user"` (`~/.config/waylode/layouts/*.json`) or `"repo"` (`<repo>/.gitpulse/layouts.json`).
#[tauri::command(async)]
pub async fn cmd_apply_layout(
    app: AppHandle,
    source: String,
    layout_name: String,
    repo_path: Option<String>,
) -> Result<LayoutApplyResult, IpcError> {
    let source_for_event = source.clone();
    let name_for_event = layout_name.clone();
    let repo_for_event = repo_path.clone();

    let result = off_thread(move || match source.as_str() {
        "repo" => {
            let path = repo_path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    CommandError::from("repo_path is required for repository layouts")
                })?;
            let store = approval_store_dir()
                .ok_or_else(|| CommandError::from("cannot resolve layout approval directory"))?;
            let repo = crate::engine::git_cli::validate_repo(path)?;
            let Some((raw, docs)) = read_repo_layouts_file(&repo).map_err(CommandError::from)?
            else {
                return Err(CommandError::from(
                    "repository has no .gitpulse/layouts.json",
                ));
            };
            let doc = docs
                .into_iter()
                .find(|d| d.name == layout_name)
                .ok_or_else(|| {
                    CommandError::from(format!(
                        "repository layout {layout_name:?} not found in .gitpulse/layouts.json"
                    ))
                })?;
            let verdict = evaluate_repo_layout_apply(&store, &repo, &raw, &doc)?;
            Ok(LayoutApplyResult {
                layout: doc,
                verdict,
            })
        }
        "user" => {
            let config_dir = default_config_dir()
                .ok_or_else(|| CommandError::from("cannot resolve user config directory"))?;
            let entries = load_user_layouts(&config_dir).map_err(CommandError::from)?;
            let (_, doc) = entries
                .into_iter()
                .find(|(file, d)| d.name == layout_name || file == &layout_name)
                .ok_or_else(|| {
                    CommandError::from(format!("user layout {layout_name:?} not found"))
                })?;
            let raw = serde_json::to_string(&doc).map_err(|e| CommandError::from(e.to_string()))?;
            let repo_str = repo_path.as_deref().unwrap_or(".");
            let verdict = evaluate_user_layout_apply(repo_str, &raw, &doc)?;
            Ok(LayoutApplyResult {
                layout: doc,
                verdict,
            })
        }
        other => Err(CommandError::from(format!(
            "unsupported layout source {other:?} (expected \"user\" or \"repo\")"
        ))),
    })
    .await?;

    if matches!(
        result.verdict,
        LayoutApplyVerdict::AllowedStructural | LayoutApplyVerdict::AllowedApproved { .. }
    ) {
        let _ = app.emit(
            EVENT_LAYOUT_CHANGED,
            json!({
                "kind": "applied",
                "source": source_for_event,
                "layoutName": name_for_event,
                "repoPath": repo_for_event,
            }),
        );
    }

    Ok(result)
}
