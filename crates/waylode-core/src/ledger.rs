pub use crate::ids;
pub use crate::redact;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorKind {
    Human,
    Agent,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Ok,
    Failed,
    Denied,
    Skipped,
}

#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub repo_path: String,
    pub worktree_path: Option<String>,
    pub actor_kind: Option<ActorKind>,
    pub actor_id: Option<String>,
    pub session_id: Option<String>,
    pub task_id: Option<String>,
    pub action: String,
    pub object: Option<String>,
    pub argv_json: Option<String>,
    pub outcome: Option<Outcome>,
    pub verdict_json: Option<String>,
    pub before_ref: Option<String>,
    pub after_ref: Option<String>,
    pub duration_ms: Option<i64>,
    pub detail_json: Option<String>,
}

pub mod bindings {
    #[derive(Debug, Clone, Default)]
    pub struct BindingAddress {
        pub anchor: String,
        pub worktree: String,
    }

    pub fn repository_address(repo_path: &str) -> Result<BindingAddress, String> {
        if let Some(h) = crate::host::ledger_hooks() {
            return (h.repository_address)(repo_path);
        }
        Ok(BindingAddress {
            anchor: repo_path.to_string(),
            worktree: repo_path.to_string(),
        })
    }
}

pub mod attribution {
    use super::*;

    #[derive(Debug, Clone, Default)]
    pub struct CommitLink {
        pub session_id: Option<String>,
        pub basis: String,
        pub ambiguous: bool,
        pub command_at_ms: Option<u64>,
        pub command: Option<String>,
        pub window_ms: u64,
    }

    pub fn link_commits(repo_path: &str, commits: &[String]) -> HashMap<String, CommitLink> {
        crate::host::ledger_hooks()
            .map(|h| (h.link_commits)(repo_path, commits))
            .unwrap_or_default()
    }
}

pub mod land_identity {
    use super::*;
    use crate::ipc_error::CommandError;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LandIdentityMatch {
        pub target_ref: String,
        pub source_oid: String,
        pub landed_oid: String,
        pub reverted_by: Option<String>,
        pub recorded_at: String,
    }

    pub fn check_already_landed(
        repo: &Path,
        target_ref: &str,
        source_oid: &str,
        tip: &str,
    ) -> Result<Option<LandIdentityMatch>, CommandError> {
        if let Some(h) = crate::host::ledger_hooks() {
            return (h.check_already_landed)(repo, target_ref, source_oid, tip);
        }
        Ok(None)
    }

    pub fn record_land_identity(
        repo: &Path,
        target_ref: &str,
        source_oid: &str,
        landed_oid: &str,
    ) -> Result<(), String> {
        if let Some(h) = crate::host::ledger_hooks() {
            return (h.record_land_identity)(repo, target_ref, source_oid, landed_oid);
        }
        Ok(())
    }

    pub fn record_land_intent(
        repo: &Path,
        target_ref: &str,
        source_oid: &str,
        landed_oid: &str,
        invocation_id: &str,
    ) -> Result<(), String> {
        if let Some(h) = crate::host::ledger_hooks() {
            return (h.record_land_intent)(repo, target_ref, source_oid, landed_oid, invocation_id);
        }
        Ok(())
    }

    pub fn confirm_land_intent(repo: &Path, invocation_id: &str) -> Result<(), String> {
        if let Some(h) = crate::host::ledger_hooks() {
            return (h.confirm_land_intent)(repo, invocation_id);
        }
        Ok(())
    }

    pub fn abort_land_intent(repo: &Path, invocation_id: &str) -> Result<(), String> {
        if let Some(h) = crate::host::ledger_hooks() {
            return (h.abort_land_intent)(repo, invocation_id);
        }
        Ok(())
    }
}

pub fn action_for_argv(argv: &[&str]) -> String {
    argv.iter().take(2).copied().collect::<Vec<_>>().join(" ")
}

pub fn record(draft: Draft) {
    if let Some(h) = crate::host::ledger_hooks() {
        (h.record)(draft);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn record_land_would_refuse(
    repo_path: &str,
    target_branch: &str,
    branch: &str,
    source_oid: &str,
    landed_oid: &str,
    code: &str,
    reason: &str,
    now_ms: u64,
) -> Option<i64> {
    crate::host::ledger_hooks().and_then(|h| {
        (h.record_land_would_refuse)(
            repo_path,
            target_branch,
            branch,
            source_oid,
            landed_oid,
            code,
            reason,
            now_ms,
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub fn record_op_snapshot_event(
    repo_path: &str,
    command: &str,
    session_id: Option<&str>,
    task_id: Option<&str>,
    before_ref: Option<&str>,
    op_ref: &str,
    seq: u64,
    stash_oid: Option<&str>,
    ref_count: usize,
    prune_error: Option<&str>,
    request_id: Option<&str>,
    now_ms: u64,
) -> Option<i64> {
    crate::host::ledger_hooks().and_then(|h| {
        (h.record_op_snapshot_event)(
            repo_path,
            command,
            session_id,
            task_id,
            before_ref,
            op_ref,
            seq,
            stash_oid,
            ref_count,
            prune_error,
            request_id,
            now_ms,
        )
    })
}

pub fn record_op_undo_event(
    repo_path: &str,
    seq: u64,
    op_ref: &str,
    before_ref: Option<&str>,
    after_ref: Option<&str>,
    restored_count: usize,
    now_ms: u64,
) -> Option<i64> {
    crate::host::ledger_hooks().and_then(|h| {
        (h.record_op_undo_event)(
            repo_path,
            seq,
            op_ref,
            before_ref,
            after_ref,
            restored_count,
            now_ms,
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub fn record_turn_checkpoint_event(
    repo_path: &str,
    session_id: Option<&str>,
    event: &str,
    checkpoint: &str,
    reason: Option<&str>,
    ref_name: Option<&str>,
    head: Option<&str>,
    omissions: &serde_json::Value,
    now_ms: u64,
) -> Option<i64> {
    crate::host::ledger_hooks().and_then(|h| {
        (h.record_turn_checkpoint_event)(
            repo_path,
            session_id,
            event,
            checkpoint,
            reason,
            ref_name,
            head,
            omissions,
            now_ms,
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub fn record_unsnapshotted_git_op(
    repo_path: &str,
    command: &str,
    session_id: Option<&str>,
    task_id: Option<&str>,
    before_ref: Option<&str>,
    error: &str,
    request_id: Option<&str>,
    now_ms: u64,
) -> Option<i64> {
    crate::host::ledger_hooks().and_then(|h| {
        (h.record_unsnapshotted_git_op)(
            repo_path,
            command,
            session_id,
            task_id,
            before_ref,
            error,
            request_id,
            now_ms,
        )
    })
}
