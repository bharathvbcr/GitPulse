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

import { createRepoStore, type InvokeFn } from "../repoStore";
import { IpcError } from "../../ipc/invoke";
import { memoryStorage } from "../../repos/persist";

const invoke: InvokeFn = async (cmd, args) => {
  const path = String(args?.repoPath ?? "");
  switch (cmd) {
    case "cmd_resolve_repo": return { path, name: path.split("/").pop(), is_bare: false, common_dir: `${path}/.git` } as never;
    case "cmd_list_tags": return { tags: [], truncated: false } as never;
    case "cmd_stash_list": return { entries: [], truncated: false } as never;
    case "cmd_get_status": case "cmd_list_branches": return [] as never;
    case "cmd_watch_repo": return path as never;
    default: return undefined as never;
  }
};

function makeStore() {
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
  it("scopes invalidation to open trusted sessions and skips non-open, untrusted, and echo events", async () => {
    const store = makeStore();
    await store.openRepo("/r/open");
    invalidate.mockClear();

    // Open trusted repository: scoped invalidation with session.path.
    await store.handleRepoChanged("/r/open");
    expect(invalidate).toHaveBeenCalledTimes(1);
    expect(invalidate).toHaveBeenLastCalledWith("/r/open");

    // Non-open path: ignored before invalidation.
    await store.handleRepoChanged("/r/not-open");
    expect(invalidate).toHaveBeenCalledTimes(1);

    // Pathless event: global invalidation.
    await store.handleRepoChanged(null);
    expect(invalidate).toHaveBeenCalledTimes(2);
    expect(invalidate).toHaveBeenLastCalledWith();
  });

  it("does not invalidate reads for untrusted sessions or echoes of own writes", async () => {
    const trustInvoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      if (cmd === "cmd_resolve_repo" && path === "/r/untrusted") {
        throw new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED: trust required");
      }
      return invoke(cmd, args);
    };
    const store = createRepoStore({
      invoke: trustInvoke,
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

    await store.openRepo("/r/open");
    await store.openRepo("/r/untrusted", { deferTrust: true });
    invalidate.mockClear();

    // Untrusted session must not invalidate shared reads.
    await store.handleRepoChanged("/r/untrusted");
    expect(invalidate).not.toHaveBeenCalled();

    // Pathless event when active session is untrusted must not invalidate.
    await store.handleRepoChanged(null);
    expect(invalidate).not.toHaveBeenCalled();

    // Switch back to trusted repo and trigger an own write so echo suppression is active.
    await store.openRepo("/r/open");
    await store.stageFile("a.ts");
    invalidate.mockClear();

    await store.handleRepoChanged("/r/open");
    expect(invalidate).not.toHaveBeenCalled();
  });
});
