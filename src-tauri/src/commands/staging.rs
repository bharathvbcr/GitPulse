//! Index and commit commands: staging, selective patches, committing, discarding changes.

use super::*;
use crate::engine::git_writer::SecretPolicy;
use crate::ipc_error::CommandError;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

const MAX_DISCARD_UNDO_ENTRIES: usize = 64;

#[derive(Debug, Clone)]
struct DiscardUndoEntry {
    repo_canonical: PathBuf,
    blob_oid: String,
    file_path: String,
}

#[derive(Default)]
struct DiscardUndoRegistry {
    entries: HashMap<String, DiscardUndoEntry>,
    order: VecDeque<String>,
}

impl DiscardUndoRegistry {
    fn insert(&mut self, token: String, entry: DiscardUndoEntry) {
        self.entries.insert(token.clone(), entry);
        self.order.push_back(token);
        while self.order.len() > MAX_DISCARD_UNDO_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    fn peek(&self, token: &str) -> Option<DiscardUndoEntry> {
        self.entries.get(token).cloned()
    }

    fn take(&mut self, token: &str) -> Option<DiscardUndoEntry> {
        let removed = self.entries.remove(token);
        if removed.is_some() {
            self.order.retain(|t| t != token);
        }
        removed
    }
}

fn discard_undo_registry() -> &'static Mutex<DiscardUndoRegistry> {
    static REGISTRY: OnceLock<Mutex<DiscardUndoRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(DiscardUndoRegistry::default()))
}

fn next_discard_undo_token(blob_oid: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{blob_oid}:{seq}")
}

fn patch_target_path(file_patch: &FilePatch) -> &str {
    if file_patch.new_path != "/dev/null" {
        &file_patch.new_path
    } else {
        &file_patch.old_path
    }
}

#[tauri::command(async)]
pub async fn cmd_stage_file(repo_path: String, file_path: String) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let (verdicts, _) =
            GitWriter::change_index_with(&repo_path, &[file_path], IndexAction::Stage, |argv| {
                guard(&repo_path, argv).map_err(CommandError::from)
            })?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No index commands were evaluated")?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_unstage_file(
    repo_path: String,
    file_path: String,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let (verdicts, _) =
            GitWriter::change_index_with(&repo_path, &[file_path], IndexAction::Unstage, |argv| {
                guard(&repo_path, argv).map_err(CommandError::from)
            })?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No index commands were evaluated")?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// Batch stage/unstage uses the same literal-path executor as single-file actions.
#[tauri::command(async)]
pub async fn cmd_change_index(
    repo_path: String,
    file_paths: Vec<String>,
    action: IndexAction,
) -> Result<Guarded<usize>, IpcError> {
    off_thread(move || {
        let (verdicts, output) =
            GitWriter::change_index_with(&repo_path, &file_paths, action, |argv| {
                guard(&repo_path, argv).map_err(CommandError::from)
            })?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No index commands were evaluated")?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_stage_selective_patch(
    repo_path: String,
    file_patch: FilePatch,
) -> Result<(), IpcError> {
    off_thread(move || {
        // Paths and line contents are interpolated verbatim into the patch
        // text; validate before anything reaches `git apply`.
        PatchBuilder::validate_file_patch(&file_patch)?;
        let patch = PatchBuilder::build_selective_patch(&file_patch, true);
        // This is a mutating git action (index rewrite via `git apply
        // --cached`), so it goes through the same command gate as every
        // other mutation. The argv is the one
        // GitWriter::apply_patch_to_index runs: both come from
        // apply_patch_to_index_argv. The verdict is not returned:
        // this command's IPC shape predates Guarded<()>, and changing it
        // would break the frontend contract — an allow proceeds silently, a
        // refusal surfaces as Err either way.
        guard(&repo_path, &GitWriter::apply_patch_to_index_argv())?;
        GitWriter::apply_patch_to_index(&repo_path, &patch)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_unstage_selective_patch(
    repo_path: String,
    file_patch: FilePatch,
) -> Result<(), IpcError> {
    off_thread(move || {
        PatchBuilder::validate_file_patch(&file_patch)?;
        let patch = PatchBuilder::build_selective_patch(&file_patch, false);
        guard(&repo_path, &GitWriter::apply_patch_to_index_argv())?;
        GitWriter::apply_patch_to_index(&repo_path, &patch)
    })
    .await
}

/// Discards selected hunks or lines from the working tree while storing the
/// forward patch as an ephemeral loose Git blob so the user can undo the
/// discard cleanly before conflicting edits occur.
#[tauri::command(async)]
pub async fn cmd_discard_selective_patch(
    repo_path: String,
    file_patch: FilePatch,
) -> Result<Guarded<DiscardReceipt>, IpcError> {
    off_thread(move || {
        PatchBuilder::validate_file_patch(&file_patch)?;
        let repo = validate_repo(&repo_path)?;
        let target_path = patch_target_path(&file_patch).to_string();
        let file_policy = guard_file(&repo_path, &target_path, "modify")?;
        let cmd_policy = guard(&repo_path, &GitWriter::apply_patch_to_worktree_argv())?;
        let policy = strictest_verdict(file_policy, cmd_policy);

        let forward_patch = PatchBuilder::build_selective_patch(&file_patch, true);
        let reverse_patch = PatchBuilder::build_selective_patch(&file_patch, false);
        let blob_oid = GitWriter::store_discard_undo_patch(&repo_path, &forward_patch)?;
        GitWriter::apply_patch_to_worktree(&repo_path, &reverse_patch)?;

        let undo_token = next_discard_undo_token(&blob_oid);
        {
            let mut reg = discard_undo_registry()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.insert(
                undo_token.clone(),
                DiscardUndoEntry {
                    repo_canonical: repo,
                    blob_oid,
                    file_path: target_path,
                },
            );
        }

        Ok(Guarded {
            policy,
            output: DiscardReceipt { undo_token },
        })
    })
    .await
}

/// Restores a previously discarded selective patch if its repository-scoped
/// undo token is still active and the forward patch applies cleanly.
#[tauri::command(async)]
pub async fn cmd_undo_selective_discard(
    repo_path: String,
    undo_token: String,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        let entry = {
            let reg = discard_undo_registry()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.peek(&undo_token)
        }
        .ok_or_else(|| CommandError::from("Undo token expired or not found"))?;

        if entry.repo_canonical != repo {
            return Err("Undo token does not belong to this repository".into());
        }

        let file_policy = guard_file(&repo_path, &entry.file_path, "modify")?;
        let cmd_policy = guard(&repo_path, &GitWriter::apply_patch_to_worktree_argv())?;
        let policy = strictest_verdict(file_policy, cmd_policy);

        // Consume the token before applying so a failed clean match expires it
        // immediately and stale patches can never corrupt newer edits.
        let taken = {
            let mut reg = discard_undo_registry()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.take(&undo_token)
        };
        let Some(entry) = taken else {
            return Err("Undo token expired or already used".into());
        };

        let forward_patch = GitWriter::read_discard_undo_patch(&repo_path, &entry.blob_oid)?;
        GitWriter::apply_patch_to_worktree(&repo_path, &forward_patch).map_err(|err| {
            CommandError::from(format!(
                "Could not restore discarded changes because the file changed; undo expired: {err}"
            ))
        })?;

        Ok(Guarded { policy, output: () })
    })
    .await
}

/// The secret gate's policy for a commit or push the webview asked for.
/// `allow_secrets` is sent only by the commit view's "Commit anyway" button
/// and the "Push anyway" / "Publish anyway" actions on a push refusal, which
/// a person sees after the scan refused; it is no MCP tool's argument, so an
/// agent cannot set it.
pub(super) fn secret_policy(allow_secrets: Option<bool>) -> SecretPolicy {
    if allow_secrets == Some(true) {
        SecretPolicy::HumanOverride
    } else {
        SecretPolicy::Enforce
    }
}

/// Commits the index, after the harness's command gate has judged the exact
/// command line this would run and the secret scan has read what it adds.
#[tauri::command(async)]
pub async fn cmd_commit(
    repo_path: String,
    message: String,
    amend: bool,
    allow_secrets: Option<bool>,
    target_mode: Option<CommitTargetMode>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // Mirror GitWriter::commit_argv exactly so the judged command line is
        // always the exact command line GitWriter executes.
        let owned_argv = GitWriter::commit_argv(&message, amend, target_mode.as_ref())?;
        let argv: Vec<&str> = owned_argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &argv)?;
        let output = GitWriter::commit_with_policy_and_target(
            &repo_path,
            &message,
            amend,
            target_mode.as_ref(),
            secret_policy(allow_secrets),
        )?;
        // After the commit landed, and unable to fail it: a local caller
        // record of the type the user actually committed, when that setting
        // is on and a low-confidence draft for this repository is pending.
        crate::lappi::record_commit_outcome(&repo_path, &message);
        Ok(Guarded { policy, output })
    })
    .await
}

/// Stages every tracked change and untracked non-ignored file, then commits,
/// after the harness has judged both command lines this would run.
///
/// Interactive "quick commit" (commit-all) is one mutation, not `stageAll`
/// followed by `cmd_commit`: two lock acquisitions can absorb a concurrent
/// writer's index.
#[tauri::command(async)]
pub async fn cmd_quick_commit(
    repo_path: String,
    message: String,
    allow_secrets: Option<bool>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let add_argv: Vec<&str> = std::iter::once("git")
            .chain(GitWriter::QUICK_COMMIT_ADD_ARGV.iter().copied())
            .collect();
        let add_policy = guard(&repo_path, &add_argv)?;
        let commit_owned = commit_amend_argv(&message, false);
        let commit_argv: Vec<&str> = commit_owned.iter().map(String::as_str).collect();
        let commit_policy = guard(&repo_path, &commit_argv)?;
        let policy = strictest_verdict(add_policy, commit_policy);
        let output = GitWriter::quick_commit_with_policy(
            &repo_path,
            &message,
            secret_policy(allow_secrets),
        )?;
        crate::lappi::record_commit_outcome(&repo_path, &message);
        Ok(Guarded { policy, output })
    })
    .await
}

/// Throws away a file's working-tree changes, after the write gate has judged
/// the path. Discarding is a write to the file, and the hard rules that protect
/// credential and restricted paths apply to it exactly as they do to an edit.
#[tauri::command(async)]
pub async fn cmd_discard_changes(
    repo_path: String,
    file_path: String,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let op = discard_file_op(&repo_path, &file_path);
        let policy = guard_file(&repo_path, &file_path, op)?;
        GitWriter::discard_changes(&repo_path, &file_path)?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// The file operation `GitWriter::discard_changes` will actually perform.
///
/// It runs `git restore` and `git clean -f` against the same path, so the act
/// depends on whether the path is in the index: a tracked file is restored, an
/// untracked one is *removed* by the clean. Declaring "modify" for both sent
/// the policy sidecar — which receives `op` in `policy.check.file` — and the
/// ledger, which records it as `file.modify`, a weaker operation than the one
/// that ran, for exactly the case where the file is destroyed.
///
/// An unreadable index fails closed to the destructive reading: a probe that
/// could not run must not produce the gentler claim.
///
/// The probe is git and runs before the gate does, so it promotes the click
/// first: shed as a deferrable read under memory pressure it would fail closed
/// to "delete" for a file that is only being restored.
pub(super) fn discard_file_op(repo_path: &str, file_path: &str) -> &'static str {
    crate::engine::process::mark_user_action(repo_path);
    match GitReader::is_tracked(repo_path, file_path) {
        Ok(true) => "modify",
        Ok(false) | Err(_) => "delete",
    }
}

/// The amend argv [`crate::engine::git_writer::GitWriter::commit_inner`] runs
/// for `(message, amend)`. Kept in lockstep with that private fn by test
/// (`commit_amend_argv_mirrors_commit_inner`); if the writer ever changes flag
/// shape or order, both must move together.
pub(super) fn commit_amend_argv(message: &str, amend: bool) -> Vec<String> {
    let mut args = vec!["git".to_string(), "commit".to_string()];
    if amend && message.is_empty() {
        args.push("--amend".into());
        args.push("--no-edit".into());
    } else {
        args.push("-m".into());
        args.push(message.to_string());
        if amend {
            args.push("--amend".into());
        }
    }
    args
}
