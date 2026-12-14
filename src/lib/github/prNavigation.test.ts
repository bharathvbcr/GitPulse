import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const { repoState, openRepo, setActiveTab, setGlobalSurface } = await vi.hoisted(async () => {
  const { writable } = await import("svelte/store");
  const repoState = writable<{ currentPath: string | null }>({ currentPath: "/repo/a" });
  const openRepo = vi.fn(async (path: string) => {
    repoState.set({ currentPath: path });
    return true;
  });
  const setActiveTab = vi.fn();
  const setGlobalSurface = vi.fn();
  return { repoState, openRepo, setActiveTab, setGlobalSurface };
});

vi.mock("../stores/repoStore", () => ({
  repoStore: {
    subscribe: repoState.subscribe,
    openRepo,
    setActiveTab,
  },
}));

vi.mock("../stores/interfaceStore", () => ({
  interfaceStore: {
    setGlobalSurface,
  },
}));

const {
  clearPendingPullRequestTarget,
  openPullRequestInRemote,
  pendingPullRequestTarget,
} = await import("./prNavigation");

beforeEach(() => {
  clearPendingPullRequestTarget();
  repoState.set({ currentPath: "/repo/a" });
  openRepo.mockClear();
  openRepo.mockImplementation(async (path: string) => {
    repoState.set({ currentPath: path });
    return true;
  });
  setActiveTab.mockClear();
  setGlobalSurface.mockClear();
});

describe("openPullRequestInRemote", () => {
  it("switches to Work > Remote and queues the PR without reopening the active repo", async () => {
    const ok = await openPullRequestInRemote("/repo/a", 42);
    expect(ok).toBe(true);
    expect(openRepo).not.toHaveBeenCalled();
    expect(setGlobalSurface).toHaveBeenCalledWith("repository");
    expect(setActiveTab).toHaveBeenCalledWith("work", "remote");
    expect(get(pendingPullRequestTarget)).toEqual({ repoPath: "/repo/a", prNumber: 42 });
  });

  it("opens a different repository before queuing the target and switching tabs", async () => {
    const ok = await openPullRequestInRemote("/repo/b", 99);
    expect(ok).toBe(true);
    expect(openRepo).toHaveBeenCalledWith("/repo/b");
    expect(setGlobalSurface).toHaveBeenCalledWith("repository");
    expect(setActiveTab).toHaveBeenCalledWith("work", "remote");
    expect(get(pendingPullRequestTarget)).toEqual({ repoPath: "/repo/b", prNumber: 99 });
  });

  it("aborts without mutating target or tabs when opening the target repository fails", async () => {
    openRepo.mockResolvedValueOnce(false);
    const ok = await openPullRequestInRemote("/repo/missing", 7);
    expect(ok).toBe(false);
    expect(setActiveTab).not.toHaveBeenCalled();
    expect(setGlobalSurface).not.toHaveBeenCalled();
    expect(get(pendingPullRequestTarget)).toBeNull();
  });

  it("opens the Remote tab without queuing a PR number when called from Fleet", async () => {
    await openPullRequestInRemote("/repo/a", 12);
    expect(get(pendingPullRequestTarget)).toEqual({ repoPath: "/repo/a", prNumber: 12 });

    const ok = await openPullRequestInRemote("/repo/b");
    expect(ok).toBe(true);
    expect(get(pendingPullRequestTarget)).toBeNull();
    expect(setActiveTab).toHaveBeenLastCalledWith("work", "remote");
  });

  it("rejects blank repository paths", async () => {
    expect(await openPullRequestInRemote("   ", 1)).toBe(false);
    expect(setActiveTab).not.toHaveBeenCalled();
  });
});
