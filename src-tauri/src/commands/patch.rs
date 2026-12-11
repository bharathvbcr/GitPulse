//! Direct patch export (`git format-patch`, `git diff`) and external patch /
//! mailbox application (`git apply`, `git am --3way`).
//!
//! Security boundary: the webview never names an arbitrary filesystem path to
//! read or write. Exports generate the patch in Rust, enforce
//! [`MAX_EXPORT_BYTES`] before opening the native save dialog, and write in the
//! same command. Imports open a native file picker in Rust, read and dry-run
//! the chosen file under the same cap, and return an opaque session token for
//! the confirm step.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::State;

use super::export::{plan_export, write_export, ExportKind, MAX_EXPORT_BYTES};
use super::{guard, off_thread, off_thread_for, Guarded};
use crate::engine::git_cli::{git_bytes_capped, git_captured, validate_repo};
use crate::engine::git_writer::{
    validate_oid_or_revision, GitWriter, PatchApplyMode, PatchApplyOutcome, PatchDryRunReport,
};
use crate::ipc_error::{CommandError, IpcError};

const MAX_CACHED_PATCH_SESSIONS: usize = 16;
const PATCH_SESSION_TTL: Duration = Duration::from_secs(15 * 60);

/// Which local diff to export as a `.patch` file.
///
/// Mirrored by `DiffExportScope` in `src/lib/patches/patchActions.ts`
/// (pinned by `scripts/enum-variant-contract.test.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffExportScope {
    Unstaged,
    Staged,
    Head,
}

/// Bounded dry-run summary returned after picking a `.patch`, `.diff`, or
/// `.mbox` file. Carries only the bare file name and an opaque session token —
/// never the chosen file's full filesystem path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PatchPickSummary {
    pub session_token: String,
    pub file_name: String,
    pub byte_size: usize,
    pub files_changed: usize,
    pub additions: usize,
    pub deletions: usize,
    pub clean: bool,
    pub warnings: Vec<String>,
    pub default_mode: PatchApplyMode,
}

struct CachedPatchSession {
    repo_root: PathBuf,
    bytes: Vec<u8>,
    created_at: Instant,
}

/// Process-local cache of picked patch files keyed by opaque session tokens so
/// the confirm step can apply the file without the webview ever holding a path.
#[derive(Default)]
pub struct PatchSessionStore {
    inner: Mutex<HashMap<String, CachedPatchSession>>,
}

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

impl PatchSessionStore {
    fn next_token(repo_root: &Path, byte_len: usize) -> String {
        let seq = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
        let now_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut hasher = Sha256::new();
        hasher.update(seq.to_le_bytes());
        hasher.update(now_nanos.to_le_bytes());
        hasher.update(byte_len.to_le_bytes());
        hasher.update(repo_root.to_string_lossy().as_bytes());
        let digest = hasher.finalize();
        format!(
            "patch-{:016x}",
            u64::from_le_bytes(digest[..8].try_into().expect("8 bytes"))
        )
    }

    pub(crate) fn insert(&self, repo_root: PathBuf, bytes: Vec<u8>) -> String {
        let token = Self::next_token(&repo_root, bytes.len());
        let now = Instant::now();
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, entry| now.duration_since(entry.created_at) < PATCH_SESSION_TTL);
        while map.len() >= MAX_CACHED_PATCH_SESSIONS {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, entry)| entry.created_at)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            } else {
                break;
            }
        }
        map.insert(
            token.clone(),
            CachedPatchSession {
                repo_root,
                bytes,
                created_at: now,
            },
        );
        token
    }

    pub(crate) fn get_bytes(&self, token: &str, repo_root: &Path) -> Result<Vec<u8>, CommandError> {
        let now = Instant::now();
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, entry| now.duration_since(entry.created_at) < PATCH_SESSION_TTL);
        let Some(entry) = map.get(token) else {
            return Err("This patch preview expired. Pick the patch file again.".into());
        };
        if entry.repo_root != repo_root {
            return Err(
                "This patch preview belongs to another repository. Pick the patch file again."
                    .into(),
            );
        }
        Ok(entry.bytes.clone())
    }

    pub(crate) fn remove(&self, token: &str) {
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.remove(token);
    }
}

fn generate_commit_patch_bytes(repo_path: &str, commit_id: &str) -> Result<Vec<u8>, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid_or_revision(commit_id)?;
    let (bytes, incomplete) = git_bytes_capped(
        &repo,
        &["format-patch", "--stdout", "-1", commit_id],
        MAX_EXPORT_BYTES + 1,
    )?;
    if incomplete.is_some() || bytes.len() > MAX_EXPORT_BYTES {
        return Err(format!(
            "The export is larger than {} MiB, which is more than Waylode writes to one file.",
            MAX_EXPORT_BYTES / (1024 * 1024)
        )
        .into());
    }
    if bytes.is_empty() {
        return Err("This commit has no patch content to export.".into());
    }
    Ok(bytes)
}

fn generate_diff_patch_bytes(
    repo_path: &str,
    scope: DiffExportScope,
    file_path: Option<&str>,
) -> Result<Vec<u8>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let mut args: Vec<&str> = match scope {
        DiffExportScope::Unstaged => vec!["diff"],
        DiffExportScope::Staged => vec!["diff", "--cached"],
        DiffExportScope::Head => {
            // On an unborn branch (`HEAD` does not exist yet), diff the index instead.
            let has_head = git_captured(&repo, &["rev-parse", "--verify", "HEAD"])
                .map(|r| r.success)
                .unwrap_or(false);
            if has_head {
                vec!["diff", "HEAD"]
            } else {
                vec!["diff", "--cached"]
            }
        }
    };
    if let Some(path) = file_path.filter(|p| !p.is_empty()) {
        if path.starts_with('-') {
            return Err("Invalid file path for diff export.".into());
        }
        args.push("--");
        args.push(path);
    }
    let (bytes, incomplete) = git_bytes_capped(&repo, &args, MAX_EXPORT_BYTES + 1)?;
    if incomplete.is_some() || bytes.len() > MAX_EXPORT_BYTES {
        return Err(format!(
            "The export is larger than {} MiB, which is more than Waylode writes to one file.",
            MAX_EXPORT_BYTES / (1024 * 1024)
        )
        .into());
    }
    if bytes.is_empty() {
        return Err("There are no local diff changes to export.".into());
    }
    Ok(bytes)
}

fn read_bounded_patch_file(path: &Path) -> Result<Vec<u8>, CommandError> {
    let meta = std::fs::metadata(path)
        .map_err(|e| CommandError::from(format!("Could not read the selected patch file: {e}")))?;
    if meta.len() == 0 {
        return Err("The selected patch file is empty.".into());
    }
    if meta.len() > MAX_EXPORT_BYTES as u64 {
        return Err(format!(
            "The selected patch file is larger than {} MiB.",
            MAX_EXPORT_BYTES / (1024 * 1024)
        )
        .into());
    }
    let bytes = std::fs::read(path)
        .map_err(|e| CommandError::from(format!("Could not read the selected patch file: {e}")))?;
    if bytes.is_empty() {
        return Err("The selected patch file is empty.".into());
    }
    if bytes.len() > MAX_EXPORT_BYTES {
        return Err(format!(
            "The selected patch file is larger than {} MiB.",
            MAX_EXPORT_BYTES / (1024 * 1024)
        )
        .into());
    }
    Ok(bytes)
}

/// Runs `git format-patch --stdout -1 <commit_id>`, enforces [`MAX_EXPORT_BYTES`]
/// before opening the native save dialog, and writes the `.patch` file in one
/// command. Returns `Ok(None)` when the user cancels the save panel.
#[tauri::command(async)]
pub async fn cmd_export_commit_patch(
    repo_path: String,
    commit_id: String,
    suggested_name: Option<String>,
) -> Result<Option<String>, IpcError> {
    let fallback_stem: String = commit_id.chars().take(12).collect();
    let suggested = suggested_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_stem);
    let bytes = off_thread(move || generate_commit_patch_bytes(&repo_path, &commit_id)).await?;
    let plan = plan_export(ExportKind::Patch, &suggested, bytes.len()).map_err(IpcError::from)?;
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title(plan.format.title)
        .set_file_name(&plan.file_name)
        .add_filter(plan.format.filter, &[plan.format.extension])
        .save_file()
        .await
    else {
        return Ok(None);
    };
    let path = handle.path().to_path_buf();
    let saved_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| plan.file_name.clone());
    off_thread(move || write_export(&path, &bytes).map_err(CommandError::from)).await?;
    Ok(Some(saved_name))
}

/// Runs `git diff` (unstaged, staged, or against `HEAD`), enforces
/// [`MAX_EXPORT_BYTES`] before opening the native save dialog, and writes the
/// `.patch` file in one command. Returns `Ok(None)` when cancelled.
#[tauri::command(async)]
pub async fn cmd_export_diff_patch(
    repo_path: String,
    scope: DiffExportScope,
    file_path: Option<String>,
    suggested_name: Option<String>,
) -> Result<Option<String>, IpcError> {
    let default_stem = match scope {
        DiffExportScope::Unstaged => "working-tree-diff",
        DiffExportScope::Staged => "staged-diff",
        DiffExportScope::Head => "local-changes",
    };
    let suggested = suggested_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_stem.to_string());
    let bytes =
        off_thread(move || generate_diff_patch_bytes(&repo_path, scope, file_path.as_deref()))
            .await?;
    let plan = plan_export(ExportKind::Patch, &suggested, bytes.len()).map_err(IpcError::from)?;
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title(plan.format.title)
        .set_file_name(&plan.file_name)
        .add_filter(plan.format.filter, &[plan.format.extension])
        .save_file()
        .await
    else {
        return Ok(None);
    };
    let path = handle.path().to_path_buf();
    let saved_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| plan.file_name.clone());
    off_thread(move || write_export(&path, &bytes).map_err(CommandError::from)).await?;
    Ok(Some(saved_name))
}

/// Opens the native file picker for `.patch`, `.diff`, or `.mbox` files, reads
/// the chosen file inside Rust, runs a non-mutating dry-run check, and caches
/// the bytes under an opaque session token for [`cmd_apply_patch_session`].
#[tauri::command(async)]
pub async fn cmd_pick_patch_file(
    repo_path: String,
    default_mode: PatchApplyMode,
    sessions: State<'_, PatchSessionStore>,
) -> Result<Option<PatchPickSummary>, IpcError> {
    let title = match default_mode {
        PatchApplyMode::Mailbox => "Apply mailbox series (git am)",
        PatchApplyMode::WorkingTree | PatchApplyMode::Index => "Apply patch file",
    };
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title(title)
        .add_filter("Patch or mailbox", &["patch", "diff", "mbox"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };
    let path = handle.path().to_path_buf();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "changes.patch".to_string());
    let (repo_root, bytes, report) = off_thread(move || {
        let repo_root = validate_repo(&repo_path)?;
        let bytes = read_bounded_patch_file(&path)?;
        let report = GitWriter::check_patch(&repo_path, &bytes, default_mode)?;
        Ok((repo_root, bytes, report))
    })
    .await?;
    let byte_size = bytes.len();
    let session_token = sessions.insert(repo_root, bytes);
    Ok(Some(PatchPickSummary {
        session_token,
        file_name,
        byte_size,
        files_changed: report.files_changed,
        additions: report.additions,
        deletions: report.deletions,
        clean: report.clean,
        warnings: report.warnings,
        default_mode,
    }))
}

/// Re-runs the non-mutating dry-run check for an already picked patch session
/// when the user changes target mode in the confirmation dialog.
#[tauri::command(async)]
pub async fn cmd_check_patch_session(
    repo_path: String,
    session_token: String,
    mode: PatchApplyMode,
    sessions: State<'_, PatchSessionStore>,
) -> Result<PatchDryRunReport, IpcError> {
    let repo_root = validate_repo(&repo_path).map_err(|e| IpcError::from(e.into_message()))?;
    let bytes = sessions
        .get_bytes(&session_token, &repo_root)
        .map_err(|e| IpcError::from(e.into_message()))?;
    off_thread(move || GitWriter::check_patch(&repo_path, &bytes, mode)).await
}

pub(crate) async fn apply_patch_session_with_gate<F>(
    repo_path: String,
    session_token: String,
    mode: PatchApplyMode,
    three_way: bool,
    sessions: &PatchSessionStore,
    judge: F,
) -> Result<Guarded<PatchApplyOutcome>, IpcError>
where
    F: FnOnce(&str, &[&str]) -> Result<crate::harness::PolicyVerdict, String> + Send + 'static,
{
    let repo_root = validate_repo(&repo_path).map_err(|e| IpcError::from(e.into_message()))?;
    let bytes = sessions
        .get_bytes(&session_token, &repo_root)
        .map_err(|e| IpcError::from(e.into_message()))?;
    let result = off_thread_for("cmd_apply_patch_session", move || {
        let argv = GitWriter::apply_external_patch_argv(mode, three_way);
        let policy = judge(&repo_path, &argv)?;
        let output = GitWriter::apply_external_patch(&repo_path, &bytes, mode, three_way)?;
        Ok(Guarded { policy, output })
    })
    .await;
    if result.is_ok() {
        sessions.remove(&session_token);
    }
    result
}

#[cfg(test)]
pub(crate) async fn apply_patch_session_inner(
    repo_path: String,
    session_token: String,
    mode: PatchApplyMode,
    three_way: bool,
    sessions: &PatchSessionStore,
) -> Result<Guarded<PatchApplyOutcome>, IpcError> {
    apply_patch_session_with_gate(repo_path, session_token, mode, three_way, sessions, guard).await
}

/// Applies a cached patch session after routing the exact git command line
/// through the harness command gate (`guard`) and acquiring the repository
/// mutation lock.
#[tauri::command(async)]
pub async fn cmd_apply_patch_session(
    repo_path: String,
    session_token: String,
    mode: PatchApplyMode,
    three_way: bool,
    sessions: State<'_, PatchSessionStore>,
) -> Result<Guarded<PatchApplyOutcome>, IpcError> {
    apply_patch_session_with_gate(
        repo_path,
        session_token,
        mode,
        three_way,
        sessions.inner(),
        |repo, argv| guard(repo, argv),
    )
    .await
}

/// Discards a cached patch session when the user cancels the confirmation
/// modal.
#[tauri::command(async)]
pub async fn cmd_discard_patch_session(
    session_token: String,
    sessions: State<'_, PatchSessionStore>,
) -> Result<(), IpcError> {
    sessions.remove(&session_token);
    Ok(())
}

#[cfg(test)]
mod patch_command_tests {
    use super::*;

    #[test]
    fn patch_session_store_scopes_tokens_to_their_repository() {
        let store = PatchSessionStore::default();
        let repo_a = PathBuf::from("/tmp/repo-a");
        let repo_b = PathBuf::from("/tmp/repo-b");
        let token = store.insert(repo_a.clone(), b"diff --git a/x b/x\n".to_vec());

        assert_eq!(
            store.get_bytes(&token, &repo_a).expect("same repo"),
            b"diff --git a/x b/x\n"
        );
        let err = store
            .get_bytes(&token, &repo_b)
            .expect_err("different repo must be rejected");
        assert!(err.message().contains("another repository"), "{err:?}");

        store.remove(&token);
        assert!(store.get_bytes(&token, &repo_a).is_err());
    }

    #[test]
    fn patch_session_store_evicts_past_capacity() {
        let store = PatchSessionStore::default();
        let repo = PathBuf::from("/tmp/repo-cap");
        let mut tokens = Vec::new();
        for i in 0..(MAX_CACHED_PATCH_SESSIONS + 2) {
            tokens.push(store.insert(repo.clone(), format!("patch-{i}").into_bytes()));
        }
        assert!(store.get_bytes(&tokens[0], &repo).is_err());
        assert!(store.get_bytes(tokens.last().unwrap(), &repo).is_ok());
    }
}
