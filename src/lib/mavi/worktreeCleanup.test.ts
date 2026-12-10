import { describe, expect, it, vi } from "vitest";
import { canRemoveThreadWorktree, removeOwnedThreadWorktree, type WorktreeCleanupDeps } from "./worktreeCleanup";
import type { ThreadWorktree } from "./threads";

const owned: ThreadWorktree = {
  parentRepo: "/code/app",
  worktreePath: "/code/app.wt-fix-bug",
  branch: "mavi/fix-bug",
  ownedByMavi: true,
};

function makeDeps(overrides: Partial<WorktreeCleanupDeps> = {}): WorktreeCleanupDeps {
  return {
    targetForPath: vi.fn(async (path: string) => ({ tabId: "tab-1", path })),
    removeWorktree: vi.fn(async () => ({ ok: true })),
    closeStrandedTab: vi.fn(async () => {}),
    ...overrides,
  };
}

describe("canRemoveThreadWorktree", () => {
  it("returns true only for records with ownedByMavi: true and non-empty paths", () => {
    expect(canRemoveThreadWorktree({ worktree: owned })).toBe(true);
    expect(canRemoveThreadWorktree({ worktree: { ...owned, ownedByMavi: false } })).toBe(false);
    expect(canRemoveThreadWorktree({ worktree: { ...owned, parentRepo: "  " } })).toBe(false);
    expect(canRemoveThreadWorktree({ worktree: { ...owned, worktreePath: "" } })).toBe(false);
    expect(canRemoveThreadWorktree({})).toBe(false);
    expect(canRemoveThreadWorktree(null)).toBe(false);
  });
});

describe("removeOwnedThreadWorktree", () => {
  it("never removes a worktree lacking ownedByMavi: true", async () => {
    const deps = makeDeps();
    const res = await removeOwnedThreadWorktree({ ...owned, ownedByMavi: false }, deps);
    expect(res.ok).toBe(false);
    expect(deps.targetForPath).not.toHaveBeenCalled();
    expect(deps.removeWorktree).not.toHaveBeenCalled();
  });

  it("calls removeWorktree with force=false and handled=true and closes stranded tab on clean removal", async () => {
    const deps = makeDeps();
    const res = await removeOwnedThreadWorktree(owned, deps);
    expect(res).toEqual({ ok: true });
    expect(deps.targetForPath).toHaveBeenCalledWith("/code/app");
    expect(deps.removeWorktree).toHaveBeenCalledWith(
      "/code/app.wt-fix-bug",
      false,
      { tabId: "tab-1", path: "/code/app" },
      true,
    );
    expect(deps.closeStrandedTab).toHaveBeenCalledWith("/code/app.wt-fix-bug");
  });

  it("refuses cleanly on dirty worktree error and does not close tabs", async () => {
    const outcome = { ok: false as const, error: "worktree contains modified or untracked files" };
    const deps = makeDeps({
      removeWorktree: vi.fn(async () => outcome),
    });
    const res = await removeOwnedThreadWorktree(owned, deps);
    expect(res.ok).toBe(false);
    if (!res.ok) {
      expect(res.error).toContain("modified or untracked");
      expect(res.outcome).toBe(outcome);
    }
    expect(deps.closeStrandedTab).not.toHaveBeenCalled();
  });

  it("fails cleanly when parent repository target cannot be resolved", async () => {
    const deps = makeDeps({
      targetForPath: vi.fn(async () => null),
    });
    const res = await removeOwnedThreadWorktree(owned, deps);
    expect(res.ok).toBe(false);
    expect(deps.removeWorktree).not.toHaveBeenCalled();
  });
});
