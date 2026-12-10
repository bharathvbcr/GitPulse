import { describe, expect, it } from "vitest";
import { get, writable } from "svelte/store";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { memoryStorage } from "../../repos/persist";
import type { StashEntry } from "../../repos/stash";
import type { RemoteInfo } from "../../repos/remotes";
import type { SubmoduleInfo } from "../../repos/submodules";

function stashEntry(index: number, oid = `${(index + 1).toString(16).padStart(8, "0")}`): StashEntry {
  return {
    index,
    selector: `stash@{${index}}`,
    oid,
    subject: `On main: work ${index}`,
    message: `work ${index}`,
    branch: "main",
    timestamp: 1_700_000_000 - index,
  };
}

function remoteInfo(name: string): RemoteInfo {
  return {
    name,
    fetch_url: `https://example.com/team/${name}.git`,
    push_url: null,
    has_credentials: false,
    is_default: name === "origin",
    tracking_branches: 0,
  };
}

function submoduleInfo(path: string): SubmoduleInfo {
  return {
    path,
    name: path,
    url: `https://example.com/${path}.git`,
    oid: "a".repeat(40),
    described: null,
    state: "UpToDate",
    orphaned: false,
  };
}

function makeHarness(
  overrides: Partial<Record<string, (args?: Record<string, unknown>) => unknown>> = {},
) {
  const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
  const invoke: InvokeFn = async (cmd, args) => {
    calls.push({ cmd, args });
    if (overrides[cmd]) {
      return overrides[cmd]!(args) as never;
    }
    const path = String(args?.repoPath ?? "");
    switch (cmd) {
      case "cmd_resolve_repo":
        return { path, name: path.split("/").pop(), is_bare: false, common_dir: `${path}/.git` } as never;
      case "cmd_watch_repo":
        return path as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_stash_list":
        return { entries: [], total_count: 0, truncated: false } as never;
      case "cmd_branch_stats":
        return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false } as never;
      case "cmd_get_status":
      case "cmd_list_branches":
        return [] as never;
      default:
        return undefined as never;
    }
  };

  const store = createRepoStore({
    invoke,
    storage: memoryStorage(),
    caseInsensitive: false,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: {
      subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
      setSearch: () => {},
      selectBranch: () => {},
      clear: () => {},
    },
    terminals: { countFor: () => 0, hostedFor: () => 0 },
  });

  return { store, calls };
}

describe("repoStore metadata list totals and pagination", () => {
  it("forwards offset/limit for listRemotes and listSubmodules and returns total_count", async () => {
    const { store, calls } = makeHarness({
      cmd_list_remotes: (args) => ({
        remotes: [remoteInfo(`r-${args?.offset ?? 0}`)],
        total_count: 250,
        truncated: Number(args?.offset ?? 0) + 1 < 250,
      }),
      cmd_list_submodules: (args) => ({
        submodules: [submoduleInfo(`libs/sub-${args?.offset ?? 0}`)],
        total_count: 610,
        truncated: Number(args?.offset ?? 0) + 1 < 610,
      }),
    });

    await store.openRepo("/r/meta");

    const remotes = await store.listRemotes({ offset: 200, limit: 50 });
    expect(remotes.total_count).toBe(250);
    expect(remotes.truncated).toBe(true);
    expect(remotes.remotes[0].name).toBe("r-200");
    expect(calls.find((c) => c.cmd === "cmd_list_remotes")?.args).toEqual({
      repoPath: "/r/meta",
      offset: 200,
      limit: 50,
    });

    const submodules = await store.listSubmodules({ offset: 500, limit: 100 });
    expect(submodules.total_count).toBe(610);
    expect(submodules.truncated).toBe(true);
    expect(submodules.submodules[0].path).toBe("libs/sub-500");
    expect(calls.find((c) => c.cmd === "cmd_list_submodules")?.args).toEqual({
      repoPath: "/r/meta",
      offset: 500,
      limit: 100,
    });
  });

  it("loads additional stash pages via loadMoreStashes, deduplicates, and updates stashTotalCount", async () => {
    const { store, calls } = makeHarness({
      cmd_stash_list: (args) => {
        const offset = Number(args?.offset ?? 0);
        if (offset === 0) {
          return {
            entries: [stashEntry(0), stashEntry(1)],
            total_count: 4,
            truncated: true,
          };
        }
        // Include a duplicate entry (index 1, same oid) plus two new entries.
        return {
          entries: [stashEntry(1), stashEntry(2), stashEntry(3)],
          total_count: 4,
          truncated: false,
        };
      },
    });

    await store.openRepo("/r/stashes");
    expect(get(store).stashEntries).toHaveLength(2);
    expect(get(store).stashTotalCount).toBe(4);
    expect(get(store).stashTruncated).toBe(true);

    const outcome = await store.loadMoreStashes();
    expect(outcome.ok).toBe(true);

    const state = get(store);
    expect(state.stashEntries.map((e) => e.index)).toEqual([0, 1, 2, 3]);
    expect(state.stashTotalCount).toBe(4);
    expect(state.stashTruncated).toBe(false);

    const stashCalls = calls.filter((c) => c.cmd === "cmd_stash_list");
    expect(stashCalls.at(-1)?.args).toEqual({ repoPath: "/r/stashes", offset: 2 });
  });

  it("reloads stash list from offset 0 when loadMoreStashes encounters StaleStash", async () => {
    let staleTriggered = false;
    const { store, calls } = makeHarness({
      cmd_stash_list: (args) => {
        const offset = Number(args?.offset ?? 0);
        if (offset === 0 && !staleTriggered) {
          return {
            entries: [stashEntry(0, "aaaa0000"), stashEntry(1, "aaaa0001")],
            total_count: 3,
            truncated: true,
          };
        }
        if (offset > 0) {
          staleTriggered = true;
          throw { kind: "stale_stash", message: "The stash stack changed while paginating." };
        }
        return {
          entries: [stashEntry(0, "bbbb0000")],
          total_count: 1,
          truncated: false,
        };
      },
    });

    await store.openRepo("/r/stale-stash");
    expect(get(store).stashEntries.map((e) => e.oid)).toEqual(["aaaa0000", "aaaa0001"]);
    expect(get(store).stashTotalCount).toBe(3);

    const outcome = await store.loadMoreStashes();
    expect(outcome.ok).toBe(false);
    expect(outcome.error).toContain("stash stack changed");

    const state = get(store);
    expect(state.stashEntries.map((e) => e.oid)).toEqual(["bbbb0000"]);
    expect(state.stashTotalCount).toBe(1);
    expect(state.stashTruncated).toBe(false);

    const stashCalls = calls.filter((c) => c.cmd === "cmd_stash_list");
    expect(stashCalls.map((c) => c.args)).toEqual([
      { repoPath: "/r/stale-stash" },
      { repoPath: "/r/stale-stash", offset: 2 },
      { repoPath: "/r/stale-stash" },
    ]);
  });
});
