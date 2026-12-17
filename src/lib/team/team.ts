/**
 * Typed Tauri IPC client for Team Space lifecycle, roster management, kill
 * switch, and Git-native Space backlog commands (`cmd_team_*`).
 */

import { invoke } from "@tauri-apps/api/core";
import type {
  SpaceBacklogFieldResolution,
  SpaceBacklogListResult,
  SpaceBacklogLocalBinding,
  SpaceBacklogMergeResult,
  SpaceBacklogSyncResult,
  SpaceTaskHistoryEntry,
  SpaceTaskInput,
  SpaceTaskRecord,
  TeamAttachment,
  TeamSpace,
  TeamSpaceDeviceMember,
  TeamSpaceInvite,
  TeamSpaceInviteBundle,
  TeamSpaceJoinResult,
  TeamSpaceMember,
  TeamSpaceMemberRemoval,
  TeamSpaceRoster,
  TeamStatus,
  TeamSwitch,
} from "./types";

export async function teamStatus(): Promise<TeamStatus> {
  return invoke<TeamStatus>("cmd_team_status");
}

export async function teamSetEnabled(enabled: boolean): Promise<TeamStatus> {
  return invoke<TeamStatus>("cmd_team_set_enabled", { enabled });
}

export async function teamRefresh(): Promise<TeamStatus> {
  return invoke<TeamStatus>("cmd_team_refresh");
}

export async function teamCreateSpace(
  name: string,
  requireGrants?: boolean | null,
): Promise<TeamSpace> {
  return invoke<TeamSpace>("cmd_team_create_space", {
    name,
    requireGrants: requireGrants ?? null,
  });
}

export async function teamListSpaces(): Promise<TeamSpace[]> {
  return invoke<TeamSpace[]>("cmd_team_list_spaces");
}

export async function teamCreateInvite(
  spaceId: string,
  ttlSeconds?: number | null,
): Promise<TeamSpaceInviteBundle> {
  return invoke<TeamSpaceInviteBundle>("cmd_team_create_invite", {
    spaceId,
    ttlSeconds: ttlSeconds ?? null,
  });
}

export async function teamJoinSpace(
  code: string,
  adminFp?: string | null,
): Promise<TeamSpaceJoinResult> {
  return invoke<TeamSpaceJoinResult>("cmd_team_join_space", {
    code,
    adminFp: adminFp ?? null,
  });
}

export async function teamAttachRepository(
  repoPath: string,
  spaceId: string,
  breakGlassToken?: string | null,
): Promise<TeamAttachment> {
  return invoke<TeamAttachment>("cmd_team_attach_repository", {
    repoPath,
    spaceId,
    breakGlassToken: breakGlassToken ?? null,
  });
}

export async function teamDetachRepository(
  repoPath: string,
  breakGlassToken?: string | null,
): Promise<void> {
  return invoke<void>("cmd_team_detach_repository", {
    repoPath,
    breakGlassToken: breakGlassToken ?? null,
  });
}

export async function teamPauseSpace(spaceId: string, reason?: string | null): Promise<TeamSwitch> {
  return invoke<TeamSwitch>("cmd_team_pause_space", {
    spaceId,
    reason: reason ?? null,
  });
}

export async function teamResumeSpace(spaceId: string): Promise<TeamSwitch> {
  return invoke<TeamSwitch>("cmd_team_resume_space", { spaceId });
}

export async function teamListMembers(spaceId: string): Promise<TeamSpaceMember[]> {
  return invoke<TeamSpaceMember[]>("cmd_team_list_members", { spaceId });
}

export async function teamInviteMember(
  spaceId: string,
  target: string,
  role?: string | null,
): Promise<TeamSpaceInvite> {
  return invoke<TeamSpaceInvite>("cmd_team_invite_member", {
    spaceId,
    target,
    role: role ?? null,
  });
}

export async function teamRemoveMember(
  spaceId: string,
  account: string,
): Promise<TeamSpaceMemberRemoval> {
  return invoke<TeamSpaceMemberRemoval>("cmd_team_remove_member", {
    spaceId,
    account,
  });
}

export async function teamSetMemberRole(
  spaceId: string,
  account: string,
  role: string,
): Promise<TeamSpaceMember> {
  return invoke<TeamSpaceMember>("cmd_team_set_member_role", {
    spaceId,
    account,
    role,
  });
}

export async function teamListSpaceMembers(spaceId: string): Promise<TeamSpaceDeviceMember[]> {
  return invoke<TeamSpaceDeviceMember[]>("cmd_team_list_space_members", { spaceId });
}

export async function teamListSpaceRoster(spaceId: string): Promise<TeamSpaceRoster> {
  return invoke<TeamSpaceRoster>("cmd_team_list_space_roster", { spaceId });
}

export async function teamBacklogList(
  repoPath: string,
  spaceId: string,
  includeTombstoned = false,
): Promise<SpaceBacklogListResult> {
  return invoke<SpaceBacklogListResult>("cmd_team_backlog_list", {
    repoPath,
    spaceId,
    includeTombstoned,
  });
}

export async function teamBacklogUpsertTask(
  repoPath: string,
  spaceId: string,
  input: SpaceTaskInput,
): Promise<SpaceTaskRecord> {
  return invoke<SpaceTaskRecord>("cmd_team_backlog_upsert_task", {
    repoPath,
    spaceId,
    input,
  });
}

export async function teamBacklogTombstoneTask(
  repoPath: string,
  spaceId: string,
  taskUid: string,
  tombstoneState: "archived" | "deleted",
  reason?: string | null,
): Promise<SpaceTaskRecord> {
  return invoke<SpaceTaskRecord>("cmd_team_backlog_tombstone_task", {
    repoPath,
    spaceId,
    taskUid,
    tombstoneState,
    reason: reason ?? null,
  });
}

export async function teamBacklogTaskHistory(
  repoPath: string,
  spaceId: string,
  taskUid: string,
  limit?: number | null,
): Promise<SpaceTaskHistoryEntry[]> {
  return invoke<SpaceTaskHistoryEntry[]>("cmd_team_backlog_task_history", {
    repoPath,
    spaceId,
    taskUid,
    limit: limit ?? null,
  });
}

export async function teamBacklogMergeRef(
  repoPath: string,
  spaceId: string,
  theirsRef: string,
): Promise<SpaceBacklogMergeResult> {
  return invoke<SpaceBacklogMergeResult>("cmd_team_backlog_merge_ref", {
    repoPath,
    spaceId,
    theirsRef,
  });
}

export async function teamBacklogResolveMerge(
  repoPath: string,
  spaceId: string,
  theirsRef: string,
  resolutions: SpaceBacklogFieldResolution[],
  expectedOursOid?: string | null,
): Promise<SpaceBacklogMergeResult> {
  return invoke<SpaceBacklogMergeResult>("cmd_team_backlog_resolve_merge", {
    repoPath,
    spaceId,
    theirsRef,
    resolutions,
    expectedOursOid: expectedOursOid ?? null,
  });
}

export async function teamBacklogPush(
  repoPath: string,
  spaceId: string,
  remote?: string | null,
): Promise<SpaceBacklogSyncResult> {
  return invoke<SpaceBacklogSyncResult>("cmd_team_backlog_push", {
    repoPath,
    spaceId,
    remote: remote ?? null,
  });
}

export async function teamBacklogFetch(
  repoPath: string,
  spaceId: string,
  remote?: string | null,
): Promise<SpaceBacklogSyncResult> {
  return invoke<SpaceBacklogSyncResult>("cmd_team_backlog_fetch", {
    repoPath,
    spaceId,
    remote: remote ?? null,
  });
}

export async function teamBacklogBindLocalBranch(
  spaceId: string,
  taskUid: string,
  repoPath: string,
  branchName: string,
): Promise<SpaceBacklogLocalBinding> {
  return invoke<SpaceBacklogLocalBinding>("cmd_team_backlog_bind_local_branch", {
    spaceId,
    taskUid,
    repoPath,
    branchName,
  });
}

export async function teamBacklogUnbindLocalBranch(
  spaceId: string,
  taskUid: string,
): Promise<boolean> {
  return invoke<boolean>("cmd_team_backlog_unbind_local_branch", {
    spaceId,
    taskUid,
  });
}
