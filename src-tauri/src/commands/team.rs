//! Team Space lifecycle, roster management, kill switch, and Git-native Space
//! backlog Tauri IPC commands (`cmd_team_*`).
//!
//! All Space mutations are gated behind the opt-in Team Space setting in
//! `tools.json`. Commands that touch disk or spawn Git run on Tauri's blocking
//! thread pool via [`super::off_thread`].

use super::off_thread;
use crate::ipc_error::IpcError;
use crate::team::service::TeamService;
use crate::team::types::{
    SpaceBacklogFieldResolution, SpaceBacklogListResult, SpaceBacklogLocalBinding,
    SpaceBacklogMergeResult, SpaceBacklogSyncResult, SpaceTaskHistoryEntry, SpaceTaskInput,
    SpaceTaskRecord, TeamAttachment, TeamSpace, TeamSpaceDeviceMember, TeamSpaceInvite,
    TeamSpaceInviteBundle, TeamSpaceJoinResult, TeamSpaceMember, TeamSpaceMemberRemoval,
    TeamSpaceRoster, TeamStatus, TeamSwitch,
};

/// Where Team Space and the kill switch stand on this machine; local state only,
/// never an error.
#[tauri::command]
pub async fn cmd_team_status() -> Result<TeamStatus, IpcError> {
    off_thread(|| {
        Ok(match TeamService::global() {
            Ok(service) => service.status(),
            Err(error) => TeamStatus {
                build: "present",
                problem: Some(error),
                ..TeamStatus::absent()
            },
        })
    })
    .await
}

/// Enables or disables the opt-in Team Space gate in `tools.json`.
#[tauri::command]
pub async fn cmd_team_set_enabled(enabled: bool) -> Result<TeamStatus, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.set_enabled(enabled))
            .map_err(Into::into)
    })
    .await
}

/// Lists the Team Spaces this machine belongs to.
#[tauri::command]
pub async fn cmd_team_list_spaces() -> Result<Vec<TeamSpace>, IpcError> {
    off_thread(|| {
        TeamService::global()
            .and_then(|s| s.list_spaces())
            .map_err(Into::into)
    })
    .await
}

/// Deduplicated members of a Space.
#[tauri::command]
pub async fn cmd_team_list_space_members(
    space_id: String,
) -> Result<Vec<TeamSpaceDeviceMember>, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.list_space_members(&space_id))
            .map_err(Into::into)
    })
    .await
}

/// Attaches a repository to a Team Space.
#[tauri::command]
pub async fn cmd_team_attach_repository(
    repo_path: String,
    space_id: String,
    break_glass_token: Option<String>,
) -> Result<TeamAttachment, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.attach_repository(&repo_path, &space_id, break_glass_token.as_deref()))
            .map_err(Into::into)
    })
    .await
}

/// Detaches a repository from its Team Space.
#[tauri::command]
pub async fn cmd_team_detach_repository(
    repo_path: String,
    break_glass_token: Option<String>,
) -> Result<(), IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.detach_repository(&repo_path, break_glass_token.as_deref()))
            .map_err(Into::into)
    })
    .await
}

/// Refreshes local Team Space status.
#[tauri::command]
pub async fn cmd_team_refresh() -> Result<TeamStatus, IpcError> {
    off_thread(|| {
        TeamService::global()
            .and_then(|s| s.refresh())
            .map_err(Into::into)
    })
    .await
}

/// Pauses a Space as an admin (activates the Space kill switch).
#[tauri::command]
pub async fn cmd_team_pause_space(
    space_id: String,
    reason: Option<String>,
) -> Result<TeamSwitch, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.pause_space(&space_id, reason.as_deref()))
            .map_err(Into::into)
    })
    .await
}

/// Resumes a paused Space as an admin.
#[tauri::command]
pub async fn cmd_team_resume_space(space_id: String) -> Result<TeamSwitch, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.resume_space(&space_id))
            .map_err(Into::into)
    })
    .await
}

/// Lists the members of a Space.
#[tauri::command]
pub async fn cmd_team_list_members(space_id: String) -> Result<Vec<TeamSpaceMember>, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.list_members(&space_id))
            .map_err(Into::into)
    })
    .await
}

/// Invites an account to a Space as an admin and re-signs the roster manifest.
#[tauri::command]
pub async fn cmd_team_invite_member(
    space_id: String,
    target: String,
    role: Option<String>,
) -> Result<TeamSpaceInvite, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.invite_member(&space_id, &target, role.as_deref()))
            .map_err(Into::into)
    })
    .await
}

/// Removes a member from a Space as an admin and re-signs the roster manifest.
#[tauri::command]
pub async fn cmd_team_remove_member(
    space_id: String,
    account: String,
) -> Result<TeamSpaceMemberRemoval, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.remove_member(&space_id, &account))
            .map_err(Into::into)
    })
    .await
}

/// Lists the combined member and device roster of a Space with signed manifest status.
#[tauri::command]
pub async fn cmd_team_list_space_roster(space_id: String) -> Result<TeamSpaceRoster, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.list_space_roster(&space_id))
            .map_err(Into::into)
    })
    .await
}

/// Promotes or demotes a Space member's role as an admin.
#[tauri::command]
pub async fn cmd_team_set_member_role(
    space_id: String,
    account: String,
    role: String,
) -> Result<TeamSpaceMember, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.set_member_role(&space_id, &account, &role))
            .map_err(Into::into)
    })
    .await
}

/// Creates a new Team Space with the local identity as owner.
#[tauri::command]
pub async fn cmd_team_create_space(
    name: String,
    require_grants: Option<bool>,
) -> Result<TeamSpace, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.create_space(&name, require_grants.unwrap_or(false)))
            .map_err(Into::into)
    })
    .await
}

/// Mints an invite code and trust-anchored `waylode://space/join` URI.
#[tauri::command]
pub async fn cmd_team_create_invite(
    space_id: String,
    ttl_seconds: Option<u64>,
) -> Result<TeamSpaceInviteBundle, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.create_invite(&space_id, ttl_seconds))
            .map_err(Into::into)
    })
    .await
}

/// Joins a Team Space using an invite code and optional pinned admin fingerprint.
#[tauri::command]
pub async fn cmd_team_join_space(
    code: String,
    admin_fp: Option<String>,
) -> Result<TeamSpaceJoinResult, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.join_space(&code, admin_fp.as_deref()))
            .map_err(Into::into)
    })
    .await
}

// ── Git-native Space Backlog Commands ────────────────────────────────────────

/// Indexes `refs/waylode/space/<space_id>/backlog` into the isolated Space
/// backlog cache and returns all tasks.
#[tauri::command]
pub async fn cmd_team_backlog_list(
    repo_path: String,
    space_id: String,
    include_tombstoned: Option<bool>,
) -> Result<SpaceBacklogListResult, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| {
                s.backlog_list(&repo_path, &space_id, include_tombstoned.unwrap_or(false))
            })
            .map_err(Into::into)
    })
    .await
}

/// Creates or updates a Space task on the isolated orphan Git ref.
#[tauri::command]
pub async fn cmd_team_backlog_upsert_task(
    repo_path: String,
    space_id: String,
    input: SpaceTaskInput,
) -> Result<SpaceTaskRecord, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.backlog_upsert_task(&repo_path, &space_id, input))
            .map_err(Into::into)
    })
    .await
}

/// Writes an explicit `"archived"` or `"deleted"` tombstone for a Space task.
#[tauri::command]
pub async fn cmd_team_backlog_tombstone_task(
    repo_path: String,
    space_id: String,
    task_uid: String,
    tombstone_state: String,
    reason: Option<String>,
) -> Result<SpaceTaskRecord, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| {
                s.backlog_tombstone_task(
                    &repo_path,
                    &space_id,
                    &task_uid,
                    &tombstone_state,
                    reason.as_deref(),
                )
            })
            .map_err(Into::into)
    })
    .await
}

/// Returns the Git commit log and field-level diffs for one Space task.
#[tauri::command]
pub async fn cmd_team_backlog_task_history(
    repo_path: String,
    space_id: String,
    task_uid: String,
    limit: Option<usize>,
) -> Result<Vec<SpaceTaskHistoryEntry>, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.backlog_task_history(&repo_path, &space_id, &task_uid, limit))
            .map_err(Into::into)
    })
    .await
}

/// Runs the field-level three-way merge driver against a divergent commit/ref.
#[tauri::command]
pub async fn cmd_team_backlog_merge_ref(
    repo_path: String,
    space_id: String,
    theirs_ref: String,
) -> Result<SpaceBacklogMergeResult, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.backlog_merge_ref(&repo_path, &space_id, &theirs_ref, None, None))
            .map_err(Into::into)
    })
    .await
}

/// Commits a three-way merge after the user selects per-field conflict choices.
#[tauri::command]
pub async fn cmd_team_backlog_resolve_merge(
    repo_path: String,
    space_id: String,
    theirs_ref: String,
    resolutions: Vec<SpaceBacklogFieldResolution>,
    expected_ours_oid: Option<String>,
) -> Result<SpaceBacklogMergeResult, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| {
                s.backlog_merge_ref(
                    &repo_path,
                    &space_id,
                    &theirs_ref,
                    Some(resolutions),
                    expected_ours_oid.as_deref(),
                )
            })
            .map_err(Into::into)
    })
    .await
}

/// Pushes the Space backlog orphan ref to a Git remote (fails closed if paused).
#[tauri::command]
pub async fn cmd_team_backlog_push(
    repo_path: String,
    space_id: String,
    remote: Option<String>,
) -> Result<SpaceBacklogSyncResult, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.backlog_push(&repo_path, &space_id, remote.as_deref()))
            .map_err(Into::into)
    })
    .await
}

/// Fetches the Space backlog orphan ref from a Git remote and merges it.
#[tauri::command]
pub async fn cmd_team_backlog_fetch(
    repo_path: String,
    space_id: String,
    remote: Option<String>,
) -> Result<SpaceBacklogSyncResult, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.backlog_fetch_and_merge(&repo_path, &space_id, remote.as_deref()))
            .map_err(Into::into)
    })
    .await
}

/// Explicitly binds a Space task to a local working branch ("Start local work").
#[tauri::command]
pub async fn cmd_team_backlog_bind_local_branch(
    space_id: String,
    task_uid: String,
    repo_path: String,
    branch_name: String,
) -> Result<SpaceBacklogLocalBinding, IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| {
                s.backlog_bind_local_branch(&space_id, &task_uid, &repo_path, &branch_name)
            })
            .map_err(Into::into)
    })
    .await
}

/// Unbinds a Space task from its local working branch.
#[tauri::command]
pub async fn cmd_team_backlog_unbind_local_branch(
    space_id: String,
    task_uid: String,
) -> Result<(), IpcError> {
    off_thread(move || {
        TeamService::global()
            .and_then(|s| s.backlog_unbind_local_branch(&space_id, &task_uid))
            .map_err(Into::into)
    })
    .await
}
