/**
 * `handleRepoChanged` is the one place watcher events enter the store, and it
 * ends the join generation of identical in-flight reads before anything is
 * asked for: a refresh requested because the repository changed must not ride
 * a read that began before the change (ipc/invoke.ts).
 */
import { describe, expect, it, vi } from "vitest";
import { writable } from "svelte/store";

const invalidate = vi.hoisted(() => vi.fn());
vi.mock("../../ipc/invoke", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../ipc/invoke")>()),
  invalidateSharedReads: invalidate,
}));

import { IpcError } from "../../ipc/invoke";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { memoryStorage } from "../../repos/persist";

function makeStore(overrides?: { untrustedPath?: string }) {
  const invoke: InvokeFn = async (cmd, args) => {
    const path = String(args?.repoPath ?? "");
    if (overrides?.untrustedPath && path === overrides.untrustedPath && cmd !== "cmd_resolve_repo") {
      throw new IpcError("repository_trust_required", "trust required");
    }
    switch (cmd) {
      case "cmd_resolve_repo": return { path, name: path.split("/").pop(), is_bare: false, common_dir: `${path}/.git` } as never;
      case "cmd_list_tags": return { tags: [], truncated: false } as never;
      case "cmd_stash_list": return { entries: [], truncated: false } as never;
      case "cmd_get_status": case "cmd_list_branches": return [] as never;
      case "cmd_watch_repo": return path as never;
      case "cmd_stage_file": return null as never;
      default: return undefined as never;
    }
  };
  return createRepoStore({
    invoke,
    storage: memoryStorage(),
    caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: { subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe, setSearch: () => {}, selectBranch: () => {}, clear: () => {} },
    terminals: { countFor: () => 0, hostedFor: () => 0 },
  });
}

describe("watcher events end the join generation", () => {
  it("invalidates only affected domains for an open trusted repository, and globally for a trusted pathless event", async () => {
    const store = makeStore();
    await store.openRepo("/r/open");
    invalidate.mockClear();

    await store.handleRepoChanged("/r/open", {
      kinds: ["worktree"],
      paths: ["src/a.ts"],
      paths_truncated: false,
    });
    expect(invalidate).toHaveBeenNthCalledWith(1, "/r/open", ["status"]);

    await store.handleRepoChanged("/r/open", {
      kinds: ["refs"],
      paths: [],
      paths_truncated: false,
    });
    expect(invalidate).toHaveBeenNthCalledWith(2, "/r/open", ["branches", "graph"]);

    await store.handleRepoChanged("/r/open");
    expect(invalidate).toHaveBeenNthCalledWith(3, "/r/open", ["status", "branches", "metadata", "graph"]);

    await store.handleRepoChanged(null);
    expect(invalidate).toHaveBeenNthCalledWith(4);
    expect(invalidate).toHaveBeenCalledTimes(4);
  });

  it("does not invalidate for an unopened path, an untrusted repository, an own-write echo, or a pathless event with no trusted active session", async () => {
    const store = makeStore({ untrustedPath: "/r/untrusted" });
    invalidate.mockClear();

    // Pathless event with no active session at all.
    await store.handleRepoChanged(null);
    expect(invalidate).not.toHaveBeenCalled();

    // Open an untrusted repo: neither pathed nor pathless events should invalidate.
    await store.openRepo("/r/untrusted");
    invalidate.mockClear();
    await store.handleRepoChanged("/r/untrusted", {
      kinds: ["worktree"],
      paths: ["a.ts"],
      paths_truncated: false,
    });
    await store.handleRepoChanged(null);
    expect(invalidate).not.toHaveBeenCalled();

    // Open a trusted repo; unopened path must not invalidate.
    await store.openRepo("/r/open");
    invalidate.mockClear();
    await store.handleRepoChanged("/r/not-open", {
      kinds: ["worktree"],
      paths: ["a.ts"],
      paths_truncated: false,
    });
    expect(invalidate).not.toHaveBeenCalled();

    // Own-write echo suppression window must not invalidate.
    await store.stageFile("a.ts");
    invalidate.mockClear();
    await store.handleRepoChanged("/r/open", {
      kinds: ["index"],
      paths: [],
      paths_truncated: false,
    });
    expect(invalidate).not.toHaveBeenCalled();
  });
});
