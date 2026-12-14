import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";
import {
  clearPendingPullRequestFocus,
  openPullRequestInRemote,
  openRepoInRemote,
  pendingPullRequestFocus,
} from "./prNavigation";

describe("prNavigation", () => {
  beforeEach(() => {
    clearPendingPullRequestFocus();
    vi.restoreAllMocks();
  });

  it("sets pending PR focus and switches to Work -> Remote for the active repo", async () => {
    const openSpy = vi.spyOn(repoStore, "openRepo").mockResolvedValue(true);
    const tabSpy = vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    const surfaceSpy = vi.spyOn(interfaceStore, "setGlobalSurface").mockImplementation(() => {});

    const ok = await openPullRequestInRemote("/repo/waylode", 123);
    expect(ok).toBe(true);
    expect(openSpy).toHaveBeenCalledWith("/repo/waylode");
    expect(surfaceSpy).toHaveBeenCalledWith("repository");
    expect(tabSpy).toHaveBeenCalledWith("work", "remote");
    expect(get(pendingPullRequestFocus)).toEqual({ repoPath: "/repo/waylode", prNumber: 123 });

    clearPendingPullRequestFocus();
    expect(get(pendingPullRequestFocus)).toBeNull();
  });

  it("clears pending focus if opening the repository fails", async () => {
    vi.spyOn(repoStore, "openRepo").mockResolvedValue(false);
    const tabSpy = vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});

    const ok = await openPullRequestInRemote("/repo/missing", 99);
    expect(ok).toBe(false);
    expect(tabSpy).not.toHaveBeenCalled();
    expect(get(pendingPullRequestFocus)).toBeNull();
  });

  it("opens a repository directly to its Remote tab via openRepoInRemote", async () => {
    const openSpy = vi.spyOn(repoStore, "openRepo").mockResolvedValue(true);
    const tabSpy = vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    const surfaceSpy = vi.spyOn(interfaceStore, "setGlobalSurface").mockImplementation(() => {});

    const ok = await openRepoInRemote("/repo/recent");
    expect(ok).toBe(true);
    expect(openSpy).toHaveBeenCalledWith("/repo/recent");
    expect(surfaceSpy).toHaveBeenCalledWith("repository");
    expect(tabSpy).toHaveBeenCalledWith("work", "remote");
  });
});
