import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { checkoutHolder } from "./taskHandoff";

const hostRequestMock = vi.hoisted(() => vi.fn());
const invokeMock = vi.hoisted(() => vi.fn());
const askChoiceMock = vi.hoisted(() => vi.fn());
const isTauriMock = vi.hoisted(() => vi.fn(() => true));
const targetForPathMock = vi.hoisted(() => vi.fn(async (p: string) => ({ path: p })));
const removeWorktreeMock = vi.hoisted(() => vi.fn(async () => ({ ok: true })));
const deleteBranchMock = vi.hoisted(() => vi.fn(async () => ({ ok: true })));

vi.mock("./hostRequest", () => ({
  hostRequest: (...args: unknown[]) => hostRequestMock(...args),
}));

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock("../platform", () => ({
  isTauri: () => isTauriMock(),
}));

vi.mock("../stores/modalStore", () => ({
  askChoice: (...args: unknown[]) => askChoiceMock(...args),
}));

vi.mock("../stores/repoStore", () => ({
  repoStore: {
    targetForPath: (...args: unknown[]) => targetForPathMock(...args),
    removeWorktree: (...args: unknown[]) => removeWorktreeMock(...args),
    deleteBranch: (...args: unknown[]) => deleteBranchMock(...args),
  },
}));

import {
  displayWorktreeBranch,
  dockCheckoutHolders,
  dockHoldersAsRuns,
  isDockAgentLauncher,
  isManagedDockWorktreePath,
  listDockSessions,
  prepareDockSession,
  reconcileOrphanedDockWorktrees,
  releaseDockSession,
  resetDockCheckoutHolders,
  resetReconciledRepos,
  shouldProvisionDockWorktree,
} from "./dockWorktree";
import { resetIsolationStore, setWorktreeIsolation } from "../stores/isolationStore";

describe("dockWorktree", () => {
  beforeEach(() => {
    hostRequestMock.mockReset();
    invokeMock.mockReset();
    askChoiceMock.mockReset();
    isTauriMock.mockReturnValue(true);
    targetForPathMock.mockClear();
    removeWorktreeMock.mockClear();
    deleteBranchMock.mockClear();
    resetDockCheckoutHolders();
    resetReconciledRepos();
    resetIsolationStore();
  });

  it("identifies Dock agent launchers and never provisions worktrees for plain shells", () => {
    expect(isDockAgentLauncher("claude")).toBe(true);
    expect(isDockAgentLauncher("codex")).toBe(true);
    expect(isDockAgentLauncher("grok")).toBe(true);
    expect(isDockAgentLauncher("agy")).toBe(true);
    expect(isDockAgentLauncher("manvi")).toBe(true);
    expect(isDockAgentLauncher("shell")).toBe(false);
    expect(isDockAgentLauncher("browser")).toBe(false);

    expect(
      shouldProvisionDockWorktree({
        launcher: "shell",
        policy: "always_isolate",
        floor: { min_posture: "contained", mandatory_deny_read: [], allowed_domains_cap: [], allow_break_glass_devcontainer: false },
        checkoutBusy: true,
        forceWorktree: true,
      }),
    ).toBe(false);
  });

  it("evaluates all three worktree isolation policies and enterprise floor clamping", () => {
    expect(
      shouldProvisionDockWorktree({
        launcher: "claude",
        policy: "always_isolate",
        floor: null,
        checkoutBusy: false,
      }),
    ).toBe(true);

    expect(
      shouldProvisionDockWorktree({
        launcher: "codex",
        policy: "isolate_when_busy",
        floor: null,
        checkoutBusy: false,
      }),
    ).toBe(false);

    expect(
      shouldProvisionDockWorktree({
        launcher: "codex",
        policy: "isolate_when_busy",
        floor: null,
        checkoutBusy: true,
      }),
    ).toBe(true);

    expect(
      shouldProvisionDockWorktree({
        launcher: "grok",
        policy: "main_checkout",
        floor: null,
        checkoutBusy: true,
      }),
    ).toBe(false);

    // Enterprise floor `contained` clamps main_checkout -> isolate_when_busy.
    expect(
      shouldProvisionDockWorktree({
        launcher: "claude",
        policy: "main_checkout",
        floor: {
          min_posture: "contained",
          mandatory_deny_read: [],
          allowed_domains_cap: [],
          allow_break_glass_devcontainer: false,
        },
        checkoutBusy: false,
      }),
    ).toBe(false);
    expect(
      shouldProvisionDockWorktree({
        launcher: "claude",
        policy: "main_checkout",
        floor: {
          min_posture: "contained",
          mandatory_deny_read: [],
          allowed_domains_cap: [],
          allow_break_glass_devcontainer: false,
        },
        checkoutBusy: true,
      }),
    ).toBe(true);
    // Enterprise floor `container` clamps main_checkout -> always_isolate.
    expect(
      shouldProvisionDockWorktree({
        launcher: "claude",
        policy: "main_checkout",
        floor: {
          min_posture: "container",
          mandatory_deny_read: [],
          allowed_domains_cap: [],
          allow_break_glass_devcontainer: false,
        },
        checkoutBusy: false,
      }),
    ).toBe(true);
  });

  it("recognizes managed Dock worktree paths and formats branch labels", () => {
    expect(isManagedDockWorktreePath("/work/repo/.gitpulse/worktrees/dock-claude-1234")).toBe(true);
    expect(isManagedDockWorktreePath("/work/repo/.gitpulse/worktrees/fix-e42-wt0attem")).toBe(false);
    expect(isManagedDockWorktreePath("/work/repo")).toBe(false);

    expect(displayWorktreeBranch("gitpulse/dock-claude-a1b2")).toBe("wt/claude-a1b2");
    expect(displayWorktreeBranch("wt/agent-fix")).toBe("wt/agent-fix");
    expect(displayWorktreeBranch(null)).toBe("detached");
  });

  it("prepares, lists, and releases Dock sessions via hostRequest and syncs checkout holders", async () => {
    setWorktreeIsolation("always_isolate");
    const prepared = {
      id: "dock-111",
      provider: "claude",
      cwd: "/work/repo/.gitpulse/worktrees/dock-claude-111",
      git_dir: "/work/repo/.git/worktrees/dock-claude-111",
      git_common_dir: "/work/repo/.git",
      branch: "gitpulse/dock-claude-111",
      base_branch: "main",
      managed_worktree: true,
      created_at: 1_800_000_000,
    };
    hostRequestMock.mockResolvedValueOnce({ item: prepared });

    const rec = await prepareDockSession({
      id: "dock-111",
      provider: "claude",
      repoPath: "/work/repo",
    });
    expect(rec).toEqual(prepared);
    expect(hostRequestMock).toHaveBeenCalledWith(
      "runs.prepare_dock_session",
      expect.objectContaining({
        id: "dock-111",
        provider: "claude",
        repo_path: "/work/repo",
        worktree: true,
        worktree_policy: "always_isolate",
      }),
    );
    expect(get(dockCheckoutHolders)).toEqual([prepared]);

    // Shared checkout-holder compatibility with TaskHandoffForm's checkoutHolder():
    const asRuns = dockHoldersAsRuns(get(dockCheckoutHolders), "repo-1");
    const holder = checkoutHolder(
      asRuns,
      null,
      {
        path: "/work/repo/.gitpulse/worktrees/dock-claude-111",
        git_dir: "/work/repo/.git/worktrees/dock-claude-111",
      },
      { caseInsensitive: false },
      1_800_000_000 * 1000,
    );
    expect(holder.kind).toBe("held");
    if (holder.kind === "held") {
      expect(holder.run.id).toBe("dock-111");
      expect(holder.run.provider).toBe("claude");
    }

    // Listing syncs the store:
    hostRequestMock.mockResolvedValueOnce({ items: [prepared] });
    expect(await listDockSessions()).toEqual([prepared]);

    // Releasing clears local store and notifies backend:
    hostRequestMock.mockResolvedValueOnce({ released: true });
    expect(await releaseDockSession({ id: "dock-111" })).toBe(true);
    expect(get(dockCheckoutHolders)).toEqual([]);
  });

  it("reconciles orphaned Dock worktrees on startup and discards only when user confirms", async () => {
    invokeMock.mockResolvedValueOnce([
      { path: "/work/repo", name: "repo", head: "a", branch: "main", is_bare: false, is_detached: false, is_main: true, is_locked: false, is_prunable: false, dirty_files: 0, diff_stat: null, main_divergence: null, active_routes: [] },
      { path: "/work/repo/.gitpulse/worktrees/dock-claude-live", name: "live", head: "b", branch: "gitpulse/dock-claude-live", is_bare: false, is_detached: false, is_main: false, is_locked: false, is_prunable: false, dirty_files: 1, diff_stat: null, main_divergence: null, active_routes: [] },
      { path: "/work/repo/.gitpulse/worktrees/dock-codex-orphan", name: "orphan", head: "c", branch: "gitpulse/dock-codex-orphan", is_bare: false, is_detached: false, is_main: false, is_locked: false, is_prunable: false, dirty_files: 2, diff_stat: null, main_divergence: null, active_routes: [] },
    ]);
    hostRequestMock.mockResolvedValueOnce({ items: [] });
    askChoiceMock.mockResolvedValueOnce("alternate");

    const res = await reconcileOrphanedDockWorktrees("/work/repo", [
      "/work/repo/.gitpulse/worktrees/dock-claude-live",
    ]);
    expect(res).toEqual({ orphansFound: 1, discarded: 1 });
    expect(askChoiceMock).toHaveBeenCalledTimes(1);
    expect(removeWorktreeMock).toHaveBeenCalledWith(
      "/work/repo/.gitpulse/worktrees/dock-codex-orphan",
      true,
      { path: "/work/repo" },
      true,
    );
    expect(deleteBranchMock).toHaveBeenCalledWith(
      "gitpulse/dock-codex-orphan",
      false,
      { path: "/work/repo" },
      true,
    );
  });

  it("keeps orphaned Dock worktrees untouched when user chooses Keep", async () => {
    invokeMock.mockResolvedValueOnce([
      { path: "/work/repo/.gitpulse/worktrees/dock-claude-orphan", name: "orphan", head: "c", branch: "gitpulse/dock-claude-orphan", is_bare: false, is_detached: false, is_main: false, is_locked: false, is_prunable: false, dirty_files: 0, diff_stat: null, main_divergence: null, active_routes: [] },
    ]);
    hostRequestMock.mockResolvedValueOnce({ items: [] });
    askChoiceMock.mockResolvedValueOnce("confirm");

    const res = await reconcileOrphanedDockWorktrees("/work/repo", []);
    expect(res).toEqual({ orphansFound: 1, discarded: 0 });
    expect(removeWorktreeMock).not.toHaveBeenCalled();
  });
});
