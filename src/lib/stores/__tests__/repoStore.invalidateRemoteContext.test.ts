/**
 * Remote git operations (`fetch`, `pull`, `push`) immediately invalidate the
 * shared GitHub context cache for that repository so the Remote panel and Work
 * view never wait out the 15-second freshness TTL after a push/fetch/pull.
 * Failed remote operations do not invalidate the cache.
 */
import { beforeEach, describe, expect, it, vi } from "vitest";
import { writable } from "svelte/store";

const invalidateGitHubContextMock = vi.hoisted(() => vi.fn());
vi.mock("../../ipc/githubContext", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../ipc/githubContext")>()),
  invalidateGitHubContext: invalidateGitHubContextMock,
}));

import { createRepoStore, type InvokeFn } from "../repoStore";
import { memoryStorage } from "../../repos/persist";

function makeStore(invoke: InvokeFn) {
  return createRepoStore({
    invoke,
    storage: memoryStorage(),
    caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: {
      subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
      setSearch: () => {},
      selectBranch: () => {},
      clear: () => {},
    },
    terminals: { countFor: () => 0, hostedFor: () => 0 },
  });
}

function baseInvoke(overrides: Partial<Record<string, () => unknown>> = {}): InvokeFn {
  return async (cmd, args) => {
    if (overrides[cmd]) return overrides[cmd]!() as never;
    const path = String(args?.repoPath ?? "");
    switch (cmd) {
      case "cmd_resolve_repo":
        return {
          path,
          name: path.split("/").pop(),
          is_bare: false,
          common_dir: `${path}/.git`,
        } as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_get_status":
      case "cmd_list_branches":
        return [] as never;
      case "cmd_watch_repo":
        return path as never;
      case "cmd_fetch":
      case "cmd_pull":
      case "cmd_push":
        return { output: "ok" } as never;
      default:
        return undefined as never;
    }
  };
}

describe("repoStore remote sync cache invalidation", () => {
  beforeEach(() => {
    invalidateGitHubContextMock.mockReset();
  });

  it("invalidates GitHub context cache on successful fetch, pull, and push", async () => {
    const store = makeStore(baseInvoke());
    await store.openRepo("/r/waylode");
    invalidateGitHubContextMock.mockClear();

    const fetchRes = await store.fetch("origin");
    expect(fetchRes.ok).toBe(true);
    expect(invalidateGitHubContextMock).toHaveBeenCalledTimes(1);
    expect(invalidateGitHubContextMock).toHaveBeenLastCalledWith("/r/waylode");

    const pullRes = await store.pull("origin", "main", false);
    expect(pullRes.ok).toBe(true);
    expect(invalidateGitHubContextMock).toHaveBeenCalledTimes(2);
    expect(invalidateGitHubContextMock).toHaveBeenLastCalledWith("/r/waylode");

    const pushRes = await store.push("origin", "main", false);
    expect(pushRes.ok).toBe(true);
    expect(invalidateGitHubContextMock).toHaveBeenCalledTimes(3);
    expect(invalidateGitHubContextMock).toHaveBeenLastCalledWith("/r/waylode");
  });

  it("does not invalidate GitHub context cache when push fails", async () => {
    const store = makeStore(
      baseInvoke({
        cmd_push: () => {
          throw new Error("remote rejected");
        },
      }),
    );
    await store.openRepo("/r/waylode");
    invalidateGitHubContextMock.mockClear();

    const pushRes = await store.push("origin", "main", false);
    expect(pushRes.ok).toBe(false);
    expect(invalidateGitHubContextMock).not.toHaveBeenCalled();
  });
});
