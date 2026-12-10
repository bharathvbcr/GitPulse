import { describe, expect, it } from "vitest";
import type { WorktreeInfo } from "../branches/types";
import type { ThreadRecord } from "./threads";
import type { MaviSummary } from "./types";
import { planWorktree } from "./worktreeStart";
import {
  buildAddWorktreeRequest,
  checkoutOccupancy,
  filterSelectableWorktrees,
  isCheckoutOccupiedByMavi,
  resolveMutationTarget,
} from "./targetSelection";

function threadRecord(key: string, root: string): ThreadRecord {
  return {
    key,
    sessionId: `mavi-${key}`,
    title: key,
    target: { kind: "local", root },
    mode: "ask",
    model: null,
    conversationId: null,
    createdAt: 1,
    lastActivityAt: 1,
    seenAt: 1,
    movedToTerminalAt: null,
  };
}

function summary(id: string, phase: MaviSummary["phase"]): MaviSummary {
  return {
    id,
    backend: "claude",
    target: { kind: "local", root: "/repo" },
    mode: "ask",
    model: null,
    phase,
    conversation_id: null,
    pending: 0,
    turns: 0,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 1,
    last_activity_ms: 1,
    exit: null,
    exit_ok: true,
    last_turn: null,
  } as MaviSummary;
}

function worktree(overrides: Partial<WorktreeInfo> & Pick<WorktreeInfo, "path" | "name">): WorktreeInfo {
  return {
    head: "abc1234",
    branch: "main",
    is_bare: false,
    is_detached: false,
    is_main: false,
    is_locked: false,
    is_prunable: false,
    dirty_files: null,
    diff_stat: null,
    divergence: null,
    route: null,
    ...overrides,
  } as WorktreeInfo;
}

describe("Mavi target selection helpers", () => {
  it("detects live Mavi threads and running terminal agents per checkout", () => {
    const records = [
      threadRecord("live", "/work/app.wt-a"),
      threadRecord("ended", "/work/app.wt-b"),
    ];
    const summaries: Record<string, MaviSummary> = {
      "mavi-live": summary("mavi-live", "working"),
      "mavi-ended": summary("mavi-ended", "ended"),
    };
    const agents = [
      {
        repoPath: "/work/app",
        checkout: "/work/app.wt-c",
      },
    ];
    const summaryOf = (r: ThreadRecord) => (r.sessionId ? summaries[r.sessionId] : undefined);

    expect(isCheckoutOccupiedByMavi("/work/app.wt-a/", records, summaryOf)).toBe(true);
    expect(isCheckoutOccupiedByMavi("/work/app.wt-b", records, summaryOf)).toBe(false);

    expect(checkoutOccupancy("/work/app.wt-a", records, summaryOf, agents)).toEqual({
      maviBusy: true,
      terminalAgents: 0,
      occupied: true,
    });
    expect(checkoutOccupancy("/work/app.wt-c", records, summaryOf, agents)).toEqual({
      maviBusy: false,
      terminalAgents: 1,
      occupied: true,
    });
    expect(checkoutOccupancy("/work/app.wt-b", records, summaryOf, agents)).toEqual({
      maviBusy: false,
      terminalAgents: 0,
      occupied: false,
    });
  });

  it("filters out bare, prunable, and current-repo worktrees", () => {
    const list = [
      worktree({ path: "/work/app", name: "app", is_main: true, branch: "main" }),
      worktree({ path: "/work/app.wt-idle", name: "app.wt-idle", branch: "feat/idle" }),
      worktree({ path: "/work/app.wt-bare", name: "app.wt-bare", is_bare: true }),
      worktree({ path: "/work/app.wt-gone", name: "app.wt-gone", is_prunable: true }),
    ];
    const filtered = filterSelectableWorktrees(list, "/work/app/");
    expect(filtered.map((wt) => wt.path)).toEqual(["/work/app.wt-idle"]);
  });

  it("resolves MutationTarget for any open repository tab", () => {
    const tabs = [
      { id: "tab-1", path: "/work/primary" },
      { id: "tab-2", path: "/work/secondary" },
    ];
    expect(resolveMutationTarget("/work/secondary/", tabs, { tabId: "tab-1", path: "/work/primary" })).toEqual({
      tabId: "tab-2",
      path: "/work/secondary",
    });
    expect(resolveMutationTarget("/work/other", tabs, { tabId: "tab-1", path: "/work/primary" })).toBeNull();
  });

  it("builds repoStore.addWorktree request with custom branch and startPoint", () => {
    const plan = planWorktree("/work/secondary", "fallback", "feat/custom-branch")!;
    expect(buildAddWorktreeRequest(plan, " origin/main ")).toEqual({
      targetPath: "/work/secondary.wt-feat-custom-branch",
      newBranch: "feat/custom-branch",
      startPoint: "origin/main",
      detach: false,
      cowCaches: true,
      runHooks: false,
      zeroCopyDevmap: false,
      seedDevmap: true,
      sparsePaths: null,
    });
    expect(buildAddWorktreeRequest(plan, "   ").startPoint).toBeNull();
  });
});
