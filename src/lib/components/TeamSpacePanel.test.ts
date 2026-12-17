import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { render } from "svelte/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

import TeamSpacePanel from "./TeamSpacePanel.svelte";
import {
  teamAttachRepository,
  teamBacklogBindLocalBranch,
  teamBacklogFetch,
  teamBacklogList,
  teamBacklogMergeRef,
  teamBacklogPush,
  teamBacklogResolveMerge,
  teamBacklogTaskHistory,
  teamBacklogTombstoneTask,
  teamBacklogUnbindLocalBranch,
  teamBacklogUpsertTask,
  teamCreateInvite,
  teamCreateSpace,
  teamDetachRepository,
  teamInviteMember,
  teamJoinSpace,
  teamListMembers,
  teamListSpaceMembers,
  teamListSpaceRoster,
  teamListSpaces,
  teamPauseSpace,
  teamRefresh,
  teamRemoveMember,
  teamResumeSpace,
  teamSetEnabled,
  teamSetMemberRole,
  teamStatus,
} from "../team/team";

const HERE = dirname(fileURLToPath(import.meta.url));
const PANEL_SOURCE = readFileSync(join(HERE, "TeamSpacePanel.svelte"), "utf8");
const AGENTS_VIEW_SOURCE = readFileSync(join(HERE, "AgentsView.svelte"), "utf8");

describe("TeamSpacePanel", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("renders the opt-in disabled single-user state by default during SSR", () => {
    const { body } = render(TeamSpacePanel, { props: { repoPath: "/tmp/demo-repo" } });
    expect(body).toContain("Team Space");
    expect(body).toContain("Off by default");
    expect(body).toContain("Enable Team Space");
    expect(body).toContain("Single-user mode active");
    expect(body).toContain("team-space-disabled-state");
  });

  it("hosts TeamSpacePanel inside AgentsView as a dedicated Team Space tab", () => {
    expect(AGENTS_VIEW_SOURCE).toContain('import TeamSpacePanel from "./TeamSpacePanel.svelte"');
    expect(AGENTS_VIEW_SOURCE).toContain('data-testid="agents-view-mode-team"');
    expect(AGENTS_VIEW_SOURCE).toContain("<TeamSpacePanel repoPath={activeRepoPath} />");
  });

  it("exposes Backlog, Roster, conflict resolution, and explicit local branch binding controls", () => {
    expect(PANEL_SOURCE).toContain('data-testid="team-tab-backlog"');
    expect(PANEL_SOURCE).toContain('data-testid="team-tab-roster"');
    expect(PANEL_SOURCE).toContain('data-testid="team-backlog-conflicts"');
    expect(PANEL_SOURCE).toContain('data-testid="team-backlog-resolve-btn"');
    expect(PANEL_SOURCE).toContain("Start local work");
    expect(PANEL_SOURCE).toContain("Unbound from local branches");
    expect(PANEL_SOURCE).toContain("Signed Space Roster Manifest");
    expect(PANEL_SOURCE).toContain("Task Git history");
  });

  it("wires every Team Space and Git-native backlog IPC wrapper to its exact Rust command", async () => {
    invokeMock.mockResolvedValue(null);

    await teamStatus();
    await teamSetEnabled(true);
    await teamRefresh();
    await teamCreateSpace("Core", false);
    await teamListSpaces();
    await teamCreateInvite("sp_1", 3600);
    await teamJoinSpace("CODE-123", "a".repeat(64));
    await teamAttachRepository("/tmp/repo", "sp_1", null);
    await teamDetachRepository("/tmp/repo", null);
    await teamPauseSpace("sp_1", "incident");
    await teamResumeSpace("sp_1");
    await teamListMembers("sp_1");
    await teamInviteMember("sp_1", "alice", "developer");
    await teamRemoveMember("sp_1", "alice");
    await teamSetMemberRole("sp_1", "alice", "approver");
    await teamListSpaceMembers("sp_1");
    await teamListSpaceRoster("sp_1");
    await teamBacklogList("/tmp/repo", "sp_1", true);
    await teamBacklogUpsertTask("/tmp/repo", "sp_1", { title: "Ship orphan ref" });
    await teamBacklogTombstoneTask("/tmp/repo", "sp_1", "tsk_1", "archived", "done");
    await teamBacklogTaskHistory("/tmp/repo", "sp_1", "tsk_1", 10);
    await teamBacklogMergeRef("/tmp/repo", "sp_1", "deadbeef");
    await teamBacklogResolveMerge("/tmp/repo", "sp_1", "deadbeef", [
      { task_uid: "tsk_1", field: "status", choice: "ours", custom_json: null },
    ]);
    await teamBacklogPush("/tmp/repo", "sp_1", "origin");
    await teamBacklogFetch("/tmp/repo", "sp_1", "origin");
    await teamBacklogBindLocalBranch("sp_1", "tsk_1", "/tmp/repo", "feat/tsk-1");
    await teamBacklogUnbindLocalBranch("sp_1", "tsk_1");

    const calledCommands = invokeMock.mock.calls.map(([cmd]) => cmd);
    expect(calledCommands).toEqual([
      "cmd_team_status",
      "cmd_team_set_enabled",
      "cmd_team_refresh",
      "cmd_team_create_space",
      "cmd_team_list_spaces",
      "cmd_team_create_invite",
      "cmd_team_join_space",
      "cmd_team_attach_repository",
      "cmd_team_detach_repository",
      "cmd_team_pause_space",
      "cmd_team_resume_space",
      "cmd_team_list_members",
      "cmd_team_invite_member",
      "cmd_team_remove_member",
      "cmd_team_set_member_role",
      "cmd_team_list_space_members",
      "cmd_team_list_space_roster",
      "cmd_team_backlog_list",
      "cmd_team_backlog_upsert_task",
      "cmd_team_backlog_tombstone_task",
      "cmd_team_backlog_task_history",
      "cmd_team_backlog_merge_ref",
      "cmd_team_backlog_resolve_merge",
      "cmd_team_backlog_push",
      "cmd_team_backlog_fetch",
      "cmd_team_backlog_bind_local_branch",
      "cmd_team_backlog_unbind_local_branch",
    ]);
  });
});
