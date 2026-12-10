import { writable } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import { evictClosedRepoWorkspaces } from "./workspaceTreeClient";

describe("evictClosedRepoWorkspaces", () => {
  it("evicts Rust workspace tree and document sessions when a repo tab closes", () => {
    const tabs = writable<{ openTabs: { path: string }[] }>({
      openTabs: [{ path: "/repo-a" }, { path: "/repo-b" }],
    });
    const evicted: string[] = [];
    const unsubscribe = evictClosedRepoWorkspaces(tabs, (repoPath) => {
      evicted.push(repoPath);
    });

    // Opening another tab does not evict existing ones.
    tabs.set({ openTabs: [{ path: "/repo-a" }, { path: "/repo-b" }, { path: "/repo-c" }] });
    expect(evicted).toEqual([]);

    // Closing /repo-b evicts only /repo-b.
    tabs.set({ openTabs: [{ path: "/repo-a" }, { path: "/repo-c" }] });
    expect(evicted).toEqual(["/repo-b"]);

    // Closing remaining tabs evicts both.
    tabs.set({ openTabs: [] });
    expect(evicted.sort()).toEqual(["/repo-a", "/repo-b", "/repo-c"]);

    unsubscribe();
  });

  it("ignores duplicate publishes with the same openTabs array reference", () => {
    const shared = [{ path: "/repo-a" }];
    const tabs = writable<{ openTabs: { path: string }[] }>({ openTabs: shared });
    const evict = vi.fn();
    const unsubscribe = evictClosedRepoWorkspaces(tabs, evict);

    tabs.set({ openTabs: shared });
    expect(evict).not.toHaveBeenCalled();

    unsubscribe();
  });
});
