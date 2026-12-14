import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const repoState = { currentPath: "/repo/alpha" as string | null };
const setAmending = vi.fn();
const setView = vi.fn();

vi.mock("./repoStore", () => ({
  repoStore: {
    subscribe: (run: (value: typeof repoState) => void) => {
      run(repoState);
      return () => {};
    },
    setAmending: (...args: unknown[]) => setAmending(...args),
  },
}));

vi.mock("../sidebar/layoutStore", () => ({
  sidebarNavStore: {
    setView: (...args: unknown[]) => setView(...args),
  },
}));

const { commitTargetStore, handoffCommitTarget } = await import("./commitTargetStore");

beforeEach(() => {
  repoState.currentPath = "/repo/alpha";
  commitTargetStore.clear();
  setAmending.mockClear();
  setView.mockClear();
});

describe("commitTargetStore", () => {
  it("hands off a fixup target, disables amend, switches sidebar to git, and bumps focusNonce", () => {
    const oid = "a84c21f".padEnd(40, "0");
    expect(handoffCommitTarget("fixup", oid, "feat: guard selective patch apply")).toBe(true);
    expect(setAmending).toHaveBeenCalledWith(false);
    expect(setView).toHaveBeenCalledWith("git");
    const first = get(commitTargetStore);
    expect(first).toMatchObject({
      repoPath: "/repo/alpha",
      mode: "fixup",
      oid,
      shortOid: "a84c21f",
      summary: "feat: guard selective patch apply",
    });

    expect(handoffCommitTarget("squash", oid, "feat: guard selective patch apply")).toBe(true);
    const second = get(commitTargetStore);
    expect(second?.mode).toBe("squash");
    expect(second!.focusNonce).toBeGreaterThan(first!.focusNonce);
  });

  it("clears target when switching to a different repository", () => {
    handoffCommitTarget("fixup", "b".repeat(40), "fix: something");
    commitTargetStore.clearIfOtherRepo("/repo/alpha");
    expect(get(commitTargetStore)).not.toBeNull();

    commitTargetStore.clearIfOtherRepo("/repo/beta");
    expect(get(commitTargetStore)).toBeNull();
  });

  it("refuses handoff when no repository is open", () => {
    repoState.currentPath = null;
    expect(handoffCommitTarget("fixup", "c".repeat(40), "chore: noop")).toBe(false);
    expect(get(commitTargetStore)).toBeNull();
  });
});
