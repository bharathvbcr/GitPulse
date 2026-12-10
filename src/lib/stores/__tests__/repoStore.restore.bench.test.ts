/**
 * Benchmarks for active-first restore and overlapped IPC paths:
 * - Cold-start `restoreWorkspace` across 1, 12, and 24 saved tabs: verifies O(1)
 *   `cmd_resolve_repo` and `cmd_watch_repo` counts and wall-clock reduction vs
 *   the pre-fix serial restore baseline.
 * - `refresh` latency until both snapshot hydration and `cmd_get_commit_graph`
 *   (`graph.loadGraph`) complete.
 * - `openRepo` and `activateTab` latency with parallel watch setup + hydration.
 */
import { describe, expect, it } from "vitest";
import { writable } from "svelte/store";
import { createRepoStore, type InvokeFn } from "../repoStore";
import {
  memoryStorage,
  savePersistedWorkspace,
  WORKSPACE_VERSION,
  type PersistedTab,
} from "../../repos/persist";

const SIMULATED_IPC_MS = 12;

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function makeTimedBackend(ipcMs: number) {
  const counts = new Map<string, number>();
  const bump = (cmd: string) => counts.set(cmd, (counts.get(cmd) ?? 0) + 1);

  const invoke: InvokeFn = async (cmd, args) => {
    bump(cmd);
    const repoPath = String(args?.repoPath ?? "");
    switch (cmd) {
      case "cmd_resolve_repo":
        await delay(ipcMs);
        return {
          path: repoPath,
          name: repoPath.split("/").pop() ?? "repo",
          is_bare: false,
          common_dir: `${repoPath}/.git`,
        } as never;
      case "cmd_watch_repo":
        await delay(ipcMs);
        return repoPath as never;
      case "cmd_get_status":
        await delay(ipcMs);
        return [] as never;
      case "cmd_list_branches":
        await delay(ipcMs);
        return [
          {
            name: "main",
            is_current: true,
            is_default: true,
            is_remote: false,
            tip_commit_id: "abc",
          },
        ] as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_repo_operation":
        return null as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_last_fetch_at":
        return null as never;
      case "cmd_branch_stats":
        return {
          compared_to: "main",
          updates: [],
          computed: 0,
          cached: 0,
          capped: false,
          compute_failures: 0,
        } as never;
      default:
        return undefined as never;
    }
  };

  return { invoke, counts };
}

/**
 * Simulates the pre-fix serial baseline for cold-start restore of `tabCount`
 * tabs: serial `cmd_resolve_repo` for every tab, then serial `cmd_watch_repo`
 * followed by snapshot read for every tab up to 24.
 */
async function runSerialBaseline(tabCount: number, ipcMs: number) {
  const backend = makeTimedBackend(ipcMs);
  const paths = Array.from({ length: tabCount }, (_, i) => `/bench/r${i}`);
  const start = performance.now();
  for (const path of paths) {
    await backend.invoke("cmd_resolve_repo", { repoPath: path });
  }
  for (const path of paths) {
    await backend.invoke("cmd_watch_repo", { repoPath: path });
    await Promise.all([
      backend.invoke("cmd_get_status", { repoPath: path }),
      backend.invoke("cmd_list_branches", { repoPath: path }),
    ]);
  }
  const elapsedMs = performance.now() - start;
  return {
    elapsedMs,
    resolves: backend.counts.get("cmd_resolve_repo") ?? 0,
    watches: backend.counts.get("cmd_watch_repo") ?? 0,
  };
}

async function runActiveFirstRestore(tabCount: number, ipcMs: number) {
  const storage = memoryStorage();
  const tabs: PersistedTab[] = Array.from({ length: tabCount }, (_, i) => ({
    path: `/bench/r${i}`,
    pinned: false,
    viewTab: "work",
    searchQuery: "",
    selectedBranch: null,
  }));
  savePersistedWorkspace(storage, {
    version: WORKSPACE_VERSION,
    tabs,
    activePath: tabs[0].path,
    recents: [],
    lastClosed: [],
  });
  const backend = makeTimedBackend(ipcMs);
  const store = createRepoStore({
    invoke: backend.invoke,
    storage,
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
  const start = performance.now();
  await store.restoreWorkspace();
  const elapsedMs = performance.now() - start;
  return {
    elapsedMs,
    resolves: backend.counts.get("cmd_resolve_repo") ?? 0,
    watches: backend.counts.get("cmd_watch_repo") ?? 0,
  };
}

describe("active-first restore & IPC overlap benchmarks", () => {
  it("keeps cold-start IPC counts O(1) and reduces wall-clock latency across 1, 12, and 24 saved tabs", async () => {
    const sizes = [1, 12, 24] as const;
    const rows: string[] = [];
    for (const count of sizes) {
      const baseline = await runSerialBaseline(count, SIMULATED_IPC_MS);
      const actual = await runActiveFirstRestore(count, SIMULATED_IPC_MS);
      rows.push(
        `${count} tabs: baseline=${baseline.elapsedMs.toFixed(1)}ms (resolve=${baseline.resolves}, watch=${baseline.watches}) -> active-first=${actual.elapsedMs.toFixed(1)}ms (resolve=${actual.resolves}, watch=${actual.watches})`,
      );
      expect(actual.resolves).toBe(1);
      expect(actual.watches).toBe(1);
      if (count >= 12) {
        expect(actual.elapsedMs).toBeLessThan(baseline.elapsedMs * 0.25);
      }
    }
    process.stdout.write(`restoreWorkspace bench:\n  ${rows.join("\n  ")}\n`);
  });

  it("overlaps refresh hydration with cmd_get_commit_graph (graph.loadGraph)", async () => {
    const ipcMs = 25;
    const backend = makeTimedBackend(ipcMs);
    let graphDone: Promise<void> = Promise.resolve();
    const store = createRepoStore({
      invoke: backend.invoke,
      storage: memoryStorage(),
      caseInsensitive: false,
      graph: {
        showRepo: () => {},
        loadGraph: () => {
          graphDone = delay(ipcMs);
          return graphDone;
        },
        evict: () => {},
      },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
      terminals: { countFor: () => 0, hostedFor: () => 0 },
    });
    await store.openRepo("/bench/refresh");

    // Serial baseline: hydrate (~ipcMs) + graph (~ipcMs) = ~2 * ipcMs.
    const start = performance.now();
    await store.refresh(undefined, "all");
    await graphDone;
    const overlappedMs = performance.now() - start;

    process.stdout.write(
      `refresh bench (hydrate + graph, ipc=${ipcMs}ms): overlapped=${overlappedMs.toFixed(1)}ms vs serial~${(ipcMs * 2).toFixed(1)}ms\n`,
    );
    expect(overlappedMs).toBeLessThan(ipcMs * 1.75);
  });

  it("overlaps watch setup and hydration in openRepo and activateTab", async () => {
    const ipcMs = 25;
    const backend = makeTimedBackend(ipcMs);
    const store = createRepoStore({
      invoke: backend.invoke,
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

    // openRepo: resolve (~ipcMs) + max(watch, hydrate) (~ipcMs) = ~2 * ipcMs (vs ~3 * ipcMs serial).
    const openStart = performance.now();
    await store.openRepo("/bench/open-a");
    const openMs = performance.now() - openStart;

    // Seed a second tab via restore so activateTab hits an unresolved parked tab:
    // max(resolve, watch, hydrate) (~ipcMs) vs ~3 * ipcMs serial.
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      tabs: [
        { path: "/bench/open-a", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
        { path: "/bench/open-b", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
      ],
      activePath: "/bench/open-a",
      recents: [],
      lastClosed: [],
    });
    const store2 = createRepoStore({
      invoke: backend.invoke,
      storage,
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
    await store2.restoreWorkspace();

    const activateStart = performance.now();
    await store2.activateTab("/bench/open-b");
    const activateMs = performance.now() - activateStart;

    process.stdout.write(
      `openRepo/activateTab bench (ipc=${ipcMs}ms): openRepo=${openMs.toFixed(1)}ms (serial~${ipcMs * 3}ms), activateTab=${activateMs.toFixed(1)}ms (serial~${ipcMs * 3}ms)\n`,
    );
    expect(openMs).toBeLessThan(ipcMs * 2.75);
    expect(activateMs).toBeLessThan(ipcMs * 2.0);
  });
});
