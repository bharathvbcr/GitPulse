import { describe, expect, it, vi } from "vitest";
import { computeCheckoutOccupancy, createDispatchController } from "./dispatchController.svelte";
import type { BranchInfo, WorktreeInfo } from "../branches/types";
import type { TaskRun } from "../workbench/client";
import type { ThreadRecord } from "./types";
import type { TerminalSessionRecord } from "../terminal/sessionRegistry";

function branch(name: string, extra: Partial<BranchInfo> = {}): BranchInfo {
  return {
    name,
    is_current: false,
    is_remote: false,
    tip_commit_id: "abc123",
    ahead_count: 0,
    behind_count: 0,
    is_default: false,
    is_gone: false,
    last_commit_timestamp: 1000,
    last_author: "dev",
    last_summary: "commit",
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    additions: 0,
    deletions: 0,
    files_changed: 0,
    ...extra,
  };
}

function worktree(path: string, name: string, wtBranch: string | null = "feat/wt"): WorktreeInfo {
  return {
    path,
    name,
    head: "abc123",
    branch: wtBranch,
    is_bare: false,
    is_detached: false,
    is_main: false,
    is_locked: false,
    is_prunable: false,
    dirty_files: null,
    diff_stat: null,
    main_divergence: null,
    active_routes: [],
  };
}

function workbenchRun(overrides: Partial<TaskRun> = {}): TaskRun {
  return {
    id: "run-1",
    revision: 1,
    updated_at: 1000,
    kind: "mavi",
    task_id: "task-1",
    source_revision: 1,
    task_title: "Fix login",
    repository_id: "repo-1",
    provider: "claude",
    permission_mode: "ask",
    state: "running",
    cwd: "/repos/app",
    created_at: 900,
    expires_at: 2000,
    session_id: null,
    exit_code: null,
    reason: "",
    outcome_uncertain: false,
    ...overrides,
  };
}

function maviRecord(root: string, key = "local:t1"): ThreadRecord {
  return {
    key,
    target: { kind: "local", root },
    title: "Thread",
    createdAt: 1000,
    updatedAt: 1000,
  } as unknown as ThreadRecord;
}

function terminalSession(repoPath: string): TerminalSessionRecord {
  return {
    key: `term:${repoPath}`,
    sessionId: `sess:${repoPath}`,
    repoPath,
    checkout: repoPath,
    launcher: "claude",
  } as unknown as TerminalSessionRecord;
}

describe("computeCheckoutOccupancy", () => {
  it("combines live Mavi threads, running terminal agents, and active workbench runs", () => {
    const occ = computeCheckoutOccupancy("/repos/app", {
      maviRecords: [maviRecord("/repos/app", "t-live"), maviRecord("/repos/app", "t-ended")],
      getMaviPhase: (r) => (r.key === "t-live" ? "streaming" : "ended"),
      terminalSessions: [terminalSession("/repos/app", "running"), terminalSession("/repos/other", "running")],
      workbenchRuns: [
        workbenchRun({ id: "r1", cwd: "/repos/app", state: "running" }),
        workbenchRun({ id: "r2", cwd: "/repos/app", state: "prepared", expires_at: 500 }),
        workbenchRun({ id: "r3", cwd: "/repos/app", state: "exited" }),
      ],
      nowSeconds: 1000,
      caseInsensitive: false,
    });

    expect(occ.busy).toBe(true);
    expect(occ.maviThreads).toBe(1);
    expect(occ.terminalAgents).toBe(1);
    expect(occ.workbenchRuns).toBe(1);
    expect(occ.reason).toContain("live Mavi thread");
    expect(occ.reason).toContain("running terminal agent");
    expect(occ.reason).toContain("active task run");
  });

  it("reports idle when no active occupants match", () => {
    const occ = computeCheckoutOccupancy("/repos/clean", {
      maviRecords: [maviRecord("/repos/other")],
      getMaviPhase: () => "streaming",
      terminalSessions: [],
      workbenchRuns: [workbenchRun({ cwd: "/repos/clean", state: "exited" })],
      nowSeconds: 1000,
      caseInsensitive: false,
    });

    expect(occ.busy).toBe(false);
    expect(occ.reason).toBeNull();
  });
});

describe("createDispatchController", () => {
  it("loads branches and worktrees, filters idle worktrees, and provisions with startPoint and custom branch", async () => {
    const addWorktree = vi.fn().mockResolvedValue({
      ok: true,
      output: { path: "/repos/app.wt-fix-login" },
    });

    const controller = createDispatchController({
      initialRepoPath: "/repos/app",
      deps: {
        getOpenTabs: () => [
          { id: "tab-1", path: "/repos/app", name: "app", branch: "main" },
          { id: "tab-2", path: "/repos/docs", name: "docs", branch: "main" },
        ],
        getCurrentRepoPath: () => "/repos/app",
        getMaviRecords: () => [maviRecord("/repos/app.wt-busy")],
        getMaviPhase: () => "streaming",
        getTerminalSessions: () => [],
        listBranches: async () => [
          branch("main", { is_default: true }),
          branch("release/2.4"),
          branch("origin/main", { is_remote: true }),
        ],
        listWorktrees: async () => [
          worktree("/repos/app", "app", "main"),
          worktree("/repos/app.wt-busy", "app.wt-busy", "mavi/busy"),
          worktree("/repos/app.wt-idle", "app.wt-idle", "mavi/idle"),
        ],
        listLiveRuns: async () => [],
        addWorktree,
        nowSeconds: () => 1000,
        caseInsensitive: () => false,
      },
    });

    await controller.refresh();

    expect(controller.localBranches.map((b) => b.name)).toEqual(["main", "release/2.4"]);
    expect(controller.existingWorktrees).toHaveLength(2);
    expect(controller.idleWorktrees.map((w) => w.info.path)).toEqual(["/repos/app.wt-idle"]);

    controller.setMode("existing");
    expect(controller.selectedWorktreePath).toBe("/repos/app.wt-idle");
    expect(controller.blockReason).toBeNull();

    controller.setMode("new");
    controller.setStartPoint("release/2.4");
    controller.setCustomBranch("feat/fix-login");
    expect(controller.worktreePlan?.branch).toBe("feat/fix-login");

    const provisioned = await controller.provisionNewWorktree("Fix login");
    expect(provisioned.ok).toBe(true);
    if (provisioned.ok) {
      expect(provisioned.path).toBe("/repos/app.wt-fix-login");
      expect(provisioned.branch).toBe("feat/fix-login");
      expect(provisioned.startPoint).toBe("release/2.4");
    }
    expect(addWorktree).toHaveBeenCalledWith(
      expect.objectContaining({
        newBranch: "feat/fix-login",
        startPoint: "release/2.4",
      }),
      { tabId: "tab-1", path: "/repos/app" },
    );

    controller.destroy();
  });

  it("blocks current checkout mode when occupied by a persisted workbench run", async () => {
    const controller = createDispatchController({
      initialRepoPath: "/repos/app",
      deps: {
        getOpenTabs: () => [{ id: "tab-1", path: "/repos/app", name: "app", branch: "main" }],
        getCurrentRepoPath: () => "/repos/app",
        getMaviRecords: () => [],
        getMaviPhase: () => undefined,
        getTerminalSessions: () => [],
        listBranches: async () => [],
        listWorktrees: async () => [],
        listLiveRuns: async () => [workbenchRun({ cwd: "/repos/app", state: "running" })],
        addWorktree: vi.fn(),
        nowSeconds: () => 1000,
        caseInsensitive: () => false,
      },
    });

    await controller.refresh();
    expect(controller.currentOccupancy.busy).toBe(true);
    expect(controller.blockReason).toContain("active task run");
    controller.destroy();
  });
});
