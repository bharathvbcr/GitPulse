import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const { repoState, openRepo, setActiveTab, setGlobalSurface } = await vi.hoisted(async () => {
  const { writable } = await import("svelte/store");
  return {
    repoState: writable<{ currentPath: string | null }>({ currentPath: "/repo/a" }),
    openRepo: vi.fn(async () => true),
    setActiveTab: vi.fn(),
    setGlobalSurface: vi.fn(),
  };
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
  clearPullRequestNavigation,
  consumePullRequestNavigation,
  openPullRequestInRemote,
  pendingPullRequestNavigation,
} = await import("./prNavigation");

beforeEach(() => {
  clearPullRequestNavigation();
  repoState.set({ currentPath: "/repo/a" });
  openRepo.mockReset();
  openRepo.mockResolvedValue(true);
  setActiveTab.mockReset();
  setGlobalSurface.mockReset();
});

describe("openPullRequestInRemote", () => {
  it("sets pending PR target and switches to work/remote without reopening the active repo", async () => {
    const ok = await openPullRequestInRemote("/repo/a", 77);
    expect(ok).toBe(true);
    expect(openRepo).not.toHaveBeenCalled();
    expect(setGlobalSurface).toHaveBeenCalledWith("repository");
    expect(setActiveTab).toHaveBeenCalledWith("work", "remote");
    expect(get(pendingPullRequestNavigation)).toEqual({ repoPath: "/repo/a", prNumber: 77 });
    expect(consumePullRequestNavigation("/repo/b")).toBeNull();
    expect(consumePullRequestNavigation("/repo/a")).toBe(77);
    expect(get(pendingPullRequestNavigation)).toBeNull();
  });

  it("opens another repository first when navigating from Fleet", async () => {
    const ok = await openPullRequestInRemote("/repo/other", 12);
    expect(ok).toBe(true);
    expect(openRepo).toHaveBeenCalledWith("/repo/other");
    expect(setGlobalSurface).toHaveBeenCalledWith("repository");
    expect(setActiveTab).toHaveBeenCalledWith("work", "remote");
    expect(consumePullRequestNavigation("/repo/other")).toBe(12);
  });

  it("clears pending navigation when opening the target repository fails", async () => {
    openRepo.mockResolvedValueOnce(false);
    const ok = await openPullRequestInRemote("/repo/missing", 5);
    expect(ok).toBe(false);
    expect(setActiveTab).not.toHaveBeenCalled();
    expect(get(pendingPullRequestNavigation)).toBeNull();
  });
});
