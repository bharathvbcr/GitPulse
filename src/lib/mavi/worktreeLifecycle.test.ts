import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { render } from "svelte/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { MaviSummary } from "./types";

const host = vi.hoisted(() => ({
  status: null as null | ((summary: MaviSummary) => void),
  stop: vi.fn(async () => {}),
  start: vi.fn(async (req: { repoPath?: string; mode: string }) => ({
    id: "mavi-wt-1",
    backend: "claude",
    target: { kind: "local", root: req.repoPath ?? "/repo.wt-a" },
    mode: req.mode,
    model: null,
    phase: "idle",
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
    reconnecting: false,
  }) as MaviSummary),
}));

const repoMock = vi.hoisted(() => ({
  targetForPath: vi.fn(async (path: string) => ({ tabId: "tab-parent", path })),
  trustRepo: vi.fn(async (path: string) => path),
  removeWorktree: vi.fn(async () => ({ ok: true, output: { path: "/repo.wt-a", cleanup_error: null, sweep_problems: [] } })),
  deleteBranch: vi.fn(async () => ({ ok: true, output: {} })),
  closeTab: vi.fn(async () => {}),
  subscribe: (fn: (v: { openTabs: { id: string; path: string }[]; currentBranch: string }) => void) => {
    fn({ openTabs: [], currentBranch: "main" });
    return () => {};
  },
}));

vi.mock("./client", () => ({
  MAVI_MODES: [],
  MAVI_SSH_MODES: ["inspect", "ask", "edit"],
  onMaviEvents: async () => () => {},
  onMaviStatus: async (handler: (s: MaviSummary) => void) => {
    host.status = handler;
    return () => {};
  },
  maviClient: {
    list: vi.fn(async () => []),
    start: host.start,
    events: vi.fn(async () => ({ entries: [], summary: await host.start({ repoPath: "/repo.wt-a", mode: "ask" }) })),
    cachedEvents: vi.fn(async () => []),
    forgetCache: vi.fn(async () => {}),
    send: vi.fn(async () => 1),
    answer: vi.fn(async () => {}),
    setMode: vi.fn(async () => {}),
    interrupt: vi.fn(async () => {}),
    stop: host.stop,
  },
}));

vi.mock("./childTabs.svelte", () => ({
  childTabs: { forget: vi.fn() },
  closeThreadChildren: vi.fn(async () => ({ closed: 0, skippedProtected: 0 })),
}));

vi.mock("../stores/repoStore", async () => {
  const { writable } = await import("svelte/store");
  return {
    currentRepoPath: writable("/repo"),
    repoStore: repoMock,
  };
});

import MaviEndSessionDialog from "../components/mavi/MaviEndSessionDialog.svelte";
import MaviAgentsTable from "../components/mavi/MaviAgentsTable.svelte";
import { maviGitStatus } from "./gitStatus.svelte";

describe("MaviStore worktree lifecycle", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    repoMock.targetForPath.mockResolvedValue({ tabId: "tab-parent", path: "/repo" });
    repoMock.trustRepo.mockImplementation(async (p: string) => p);
    repoMock.removeWorktree.mockResolvedValue({ ok: true, output: { path: "/repo.wt-a", cleanup_error: null, sweep_problems: [] } });
    repoMock.deleteBranch.mockResolvedValue({ ok: true, output: {} });
    host.stop.mockImplementation(async () => {
      host.status?.({
        id: "mavi-wt-1",
        backend: "claude",
        target: { kind: "local", root: "/repo.wt-a" },
        mode: "ask",
        model: null,
        phase: "ended",
        conversation_id: null,
        pending: 0,
        turns: 0,
        cost_usd: 0,
        touched: [],
        background_tasks: 0,
        started_at_ms: 1,
        last_activity_ms: 2,
        exit: "0",
        exit_ok: true,
        last_turn: null,
        reconnecting: false,
      } as MaviSummary);
    });
  });

  it("persists worktree ownership metadata and cleanly removes owned worktree + mavi/* branch on forget", async () => {
    vi.resetModules();
    const { maviStore } = await import("./store.svelte");
    await maviStore.init();

    const key = await maviStore.create({
      target: { kind: "local", repoPath: "/repo.wt-a" },
      mode: "ask",
      firstMessage: "Fix hooks",
      worktree: {
        parentRepo: "/repo",
        worktreePath: "/repo.wt-a",
        branch: "mavi/fix-hooks-1234",
        ownedByMavi: true,
      },
    });

    const rec = maviStore.record(key);
    expect(rec?.parentRepo).toBe("/repo");
    expect(rec?.worktreePath).toBe("/repo.wt-a");
    expect(rec?.branch).toBe("mavi/fix-hooks-1234");
    expect(rec?.ownedByMavi).toBe(true);

    const result = await maviStore.forget(key, { removeWorktree: true, deleteBranch: true });
    expect(result).toMatchObject({
      ok: true,
      forgotten: true,
      worktreeRemoved: true,
      branchDeleted: true,
    });
    expect(host.stop).toHaveBeenCalledWith("mavi-wt-1");
    expect(repoMock.removeWorktree).toHaveBeenCalledWith("/repo.wt-a", false, { tabId: "tab-parent", path: "/repo" }, true);
    expect(repoMock.deleteBranch).toHaveBeenCalledWith("mavi/fix-hooks-1234", false, { tabId: "tab-parent", path: "/repo" }, true);
    expect(maviStore.record(key)).toBeUndefined();
  });

  it("preserves thread record when dirty files block non-force worktree removal, and allows explicit force retry", async () => {
    vi.resetModules();
    const { maviStore } = await import("./store.svelte");
    await maviStore.init();

    const key = await maviStore.create({
      target: { kind: "local", repoPath: "/repo.wt-a" },
      mode: "ask",
      firstMessage: "Dirty worktree",
      worktree: {
        parentRepo: "/repo",
        worktreePath: "/repo.wt-a",
        branch: "mavi/dirty-1234",
        ownedByMavi: true,
      },
    });

    repoMock.removeWorktree.mockResolvedValueOnce({
      ok: false,
      error: "fatal: '/repo.wt-a' contains modified or untracked files, use --force to delete it",
    } as never);

    const blocked = await maviStore.forget(key, { removeWorktree: true, deleteBranch: true });
    expect(blocked.ok).toBe(false);
    expect(blocked.forgotten).toBe(false);
    expect(blocked.dirtyBlocked).toBe(true);
    expect(maviStore.record(key)).toBeDefined();

    const forced = await maviStore.forget(key, { removeWorktree: true, deleteBranch: true, forceWorktree: true });
    expect(forced.ok).toBe(true);
    expect(forced.worktreeRemoved).toBe(true);
    expect(repoMock.removeWorktree).toHaveBeenLastCalledWith("/repo.wt-a", true, { tabId: "tab-parent", path: "/repo" }, true);
    expect(maviStore.record(key)).toBeUndefined();
  });

  it("never calls removeWorktree for threads not owned by Mavi", async () => {
    vi.resetModules();
    const { maviStore } = await import("./store.svelte");
    await maviStore.init();

    const key = await maviStore.create({
      target: { kind: "local", repoPath: "/repo" },
      mode: "ask",
      firstMessage: "Main checkout thread",
    });

    const res = await maviStore.forget(key, { removeWorktree: true, deleteBranch: true });
    expect(res.ok).toBe(true);
    expect(res.worktreeRemoved).toBe(false);
    expect(repoMock.removeWorktree).not.toHaveBeenCalled();
  });
});

describe("Mavi worktree UI & Git status rendering", () => {
  it("hides worktree cleanup controls in MaviEndSessionDialog when thread is not owned by Mavi", () => {
    const withoutOwned = render(MaviEndSessionDialog, {
      props: {
        open: true,
        title: "Main repo thread",
        working: false,
        hasActivity: true,
        ownedWorktree: null,
        onConfirm: () => {},
      },
    }).body;
    expect(withoutOwned).not.toContain('data-testid="mavi-end-worktree-cleanup"');

    const withOwned = render(MaviEndSessionDialog, {
      props: {
        open: true,
        title: "Worktree thread",
        working: false,
        hasActivity: true,
        ownedWorktree: {
          parentRepo: "/repo",
          worktreePath: "/repo.wt-fix",
          branch: "mavi/fix-1234",
        },
        onConfirm: () => {},
      },
    }).body;
    expect(withOwned).toContain('data-testid="mavi-end-worktree-cleanup"');
    expect(withOwned).toContain("/repo.wt-fix");
  });

  it("renders branch, PR number, CI outcome, and degraded state in MaviAgentsTable", () => {
    maviGitStatus.snapshots["/repo/trusted"] = {
      repoPath: "/repo/trusted",
      loading: false,
      prsChecked: true,
      runsChecked: true,
      degraded: null,
      updatedAt: 1000,
      prs: [
        {
          number: 99,
          title: "Add hooks",
          state: "OPEN",
          head_ref: "mavi/add-hooks-1234",
          base_ref: "main",
          url: "https://github.com/acme/app/pull/99",
          is_draft: false,
          ci_status: "SUCCESS",
          created_at: "",
          updated_at: "",
          review_decision: "",
          first_review_at: "",
        },
      ],
      runs: [
        {
          outcome: "passed",
          id: 500,
          name: "CI",
          title: "CI",
          status: "completed",
          conclusion: "success",
          head_branch: "mavi/add-hooks-1234",
          url: "https://github.com/acme/app/actions/runs/500",
          created_at: "",
          started_at: "",
          updated_at: "2026-12-10T01:00:00Z",
          head_sha: "a".repeat(40),
          event: "push",
        },
      ],
    };
    maviGitStatus.snapshots["/repo/untrusted"] = {
      repoPath: "/repo/untrusted",
      loading: false,
      prsChecked: false,
      runsChecked: false,
      prs: [],
      runs: [],
      degraded: { kind: "untrusted", label: "Untrusted repo", detail: "Repository is not trusted" },
      updatedAt: 1000,
    };

    const body = render(MaviAgentsTable, {
      props: {
        rows: [
          {
            key: "t1",
            title: "Trusted worktree",
            where: "app.wt-add-hooks",
            root: "/repo/trusted.wt-add-hooks",
            repoPath: "/repo/trusted",
            branch: "mavi/add-hooks-1234",
            ssh: false,
            live: true,
            presence: "Working",
            status: "working",
            attention: "",
            needsAction: false,
            edited: 2,
            costUsd: null,
            lastActivityAt: 1000,
          },
          {
            key: "t2",
            title: "Untrusted checkout",
            where: "untrusted",
            root: "/repo/untrusted",
            repoPath: "/repo/untrusted",
            branch: "main",
            ssh: false,
            live: false,
            presence: "Not running",
            status: "not_running",
            attention: "",
            needsAction: false,
            edited: null,
            costUsd: null,
            lastActivityAt: 500,
          },
        ],
        compact: false,
        columnVisible: () => true,
      },
    }).body;

    expect(body).toContain('data-testid="mavi-agents-branch"');
    expect(body).toContain("mavi/add-hooks-1234");
    expect(body).toContain('data-testid="mavi-agents-pr"');
    expect(body).toContain("#99");
    expect(body).toContain('data-testid="mavi-agents-ci"');
    expect(body).toContain('data-ci-outcome="passed"');
    expect(body).toContain('data-testid="mavi-agents-github-degraded"');
    expect(body).toContain('data-github-degraded="untrusted"');
  });

  it("wires cmd_preview_worktree_hooks and cmd_approve_worktree_hooks in MaviNewThread without hardcoding runHooks: false", () => {
    const here = dirname(fileURLToPath(import.meta.url));
    const source = readFileSync(join(here, "..", "components", "mavi", "MaviNewThread.svelte"), "utf8");
    expect(source).toContain("cmd_preview_worktree_hooks");
    expect(source).toContain("cmd_approve_worktree_hooks");
    expect(source).not.toContain("runHooks: false");
    expect(source).toContain("runHooks: runHooks && Boolean(hooksPreview?.approved)");
  });
});
