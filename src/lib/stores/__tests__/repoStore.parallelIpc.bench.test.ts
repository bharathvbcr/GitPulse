/**
 * Wall-clock benchmark comparing baseline serial frontend IPC orchestration
 * against the bounded-parallel, active-first orchestration in repoStore.
 *
 * Uses a deterministic simulated IPC delay (DELAY_MS) per blocking backend
 * command (`cmd_resolve_repo`, `cmd_watch_repo`, `cmd_get_status`,
 * `cmd_get_commit_graph`) so the speedup reflects the concurrency structure
 * rather than host CPU speed.
 */
import { describe, expect, it, vi } from "vitest";
import { writable } from "svelte/store";
import {
  memoryStorage,
  savePersistedWorkspace,
  WORKSPACE_VERSION,
} from "../../repos/persist";
import { createRepoStore, type InvokeFn } from "../repoStore";

const DELAY_MS = 12;

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

function makeFilter() {
  const store = writable({ searchQuery: "", selectedBranch: null as string | null });
  return {
    subscribe: store.subscribe,
    setSearch: (searchQuery: string) => store.update((s) => ({ ...s, searchQuery })),
    selectBranch: (selectedBranch: string | null) =>
      store.update((s) => ({ ...s, selectedBranch })),
    clear: () => store.set({ searchQuery: "", selectedBranch: null }),
  };
}

function delayedInvoke(onRead?: (path: string) => void): InvokeFn {
  return async (cmd, args) => {
    const path = String(args?.repoPath ?? "");
    switch (cmd) {
      case "cmd_resolve_repo":
        await sleep(DELAY_MS);
        return {
          path,
          name: path.split("/").pop() ?? path,
          is_bare: false,
          common_dir: `${path}/.git`,
        } as never;
      case "cmd_watch_repo":
        await sleep(DELAY_MS);
        return path as never;
      case "cmd_get_status":
        await sleep(DELAY_MS);
        onRead?.(path);
        return [] as never;
      case "cmd_list_branches":
        return [] as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_repo_operation":
        return null as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_branch_stats":
        return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false } as never;
      default:
        return undefined as never;
    }
  };
}

/** Baseline serial model matching pre-change restoreWorkspace behavior. */
async function baselineSerialRestore(count: number, invoke: InvokeFn): Promise<number> {
  const paths = Array.from({ length: count }, (_, i) => `/bench/r-${i}`);
  const start = performance.now();
  // 1. Serial resolve for every saved tab
  for (const path of paths) {
    await invoke("cmd_resolve_repo", { repoPath: path });
  }
  // 2. Active tab watch + hydrate serially
  await invoke("cmd_watch_repo", { repoPath: paths[0] });
  await invoke("cmd_get_status", { repoPath: paths[0] });
  // 3. Remaining tabs watch + hydrate serially (all <= WATCH_POOL_SIZE for 12/24)
  for (let i = 1; i < paths.length; i += 1) {
    await invoke("cmd_watch_repo", { repoPath: paths[i] });
    await invoke("cmd_get_status", { repoPath: paths[i] });
  }
  return performance.now() - start;
}

async function parallelRestore(count: number): Promise<{ readyMs: number; settledMs: number }> {
  const paths = Array.from({ length: count }, (_, i) => `/bench/r-${i}`);
  const storage = memoryStorage();
  savePersistedWorkspace(storage, {
    version: WORKSPACE_VERSION,
    tabs: paths.map((path) => ({
      path,
      pinned: false,
      viewTab: "work" as const,
      terminalOpen: false,
      searchQuery: "",
      selectedBranch: null,
    })),
    activePath: paths[0],
    recents: [],
    lastClosed: [],
  });

  const readPaths = new Set<string>();
  const store = createRepoStore({
    invoke: delayedInvoke((path) => readPaths.add(path)),
    storage,
    caseInsensitive: false,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: makeFilter(),
  });

  const start = performance.now();
  await store.restoreWorkspace();
  const readyMs = performance.now() - start;

  await vi.waitFor(() => expect(readPaths.size).toBe(count), { timeout: 5_000 });
  const settledMs = performance.now() - start;
  return { readyMs, settledMs };
}

describe("parallel IPC orchestration benchmarks", () => {
  it("speeds up 12-tab and 24-tab restoreWorkspace compared to serial execution", async () => {
    const invoke = delayedInvoke();
    const serial12 = await baselineSerialRestore(12, invoke);
    const par12 = await parallelRestore(12);

    const serial24 = await baselineSerialRestore(24, invoke);
    const par24 = await parallelRestore(24);

    process.stdout.write(
      `[bench] restore 12 tabs: serial=${serial12.toFixed(1)}ms, parallel-ready=${par12.readyMs.toFixed(1)}ms (${(serial12 / par12.readyMs).toFixed(2)}x), parallel-settled=${par12.settledMs.toFixed(1)}ms (${(serial12 / par12.settledMs).toFixed(2)}x)\n`,
    );
    process.stdout.write(
      `[bench] restore 24 tabs: serial=${serial24.toFixed(1)}ms, parallel-ready=${par24.readyMs.toFixed(1)}ms (${(serial24 / par24.readyMs).toFixed(2)}x), parallel-settled=${par24.settledMs.toFixed(1)}ms (${(serial24 / par24.settledMs).toFixed(2)}x)\n`,
    );

    expect(par12.readyMs).toBeLessThan(serial12 * 0.4);
    expect(par12.settledMs).toBeLessThan(serial12 * 0.6);
    expect(par24.readyMs).toBeLessThan(serial24 * 0.4);
    expect(par24.settledMs).toBeLessThan(serial24 * 0.6);
  }, 15_000);

  it("speeds up openRepo and activateTab by overlapping watch setup with snapshot hydration", async () => {
    const invoke = delayedInvoke();

    // Baseline serial: resolve + watch + hydrate
    const serialOpenStart = performance.now();
    await invoke("cmd_resolve_repo", { repoPath: "/bench/open" });
    await invoke("cmd_watch_repo", { repoPath: "/bench/open" });
    await invoke("cmd_get_status", { repoPath: "/bench/open" });
    const serialOpenMs = performance.now() - serialOpenStart;

    // Parallel openRepo
    const store = createRepoStore({
      invoke,
      storage: memoryStorage(),
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: makeFilter(),
    });
    const parOpenStart = performance.now();
    await store.openRepo("/bench/open");
    const parOpenMs = performance.now() - parOpenStart;

    await store.openRepo("/bench/other");
    const firstId = "/bench/open";

    // Baseline serial activate: watch + hydrate
    const serialActStart = performance.now();
    await invoke("cmd_watch_repo", { repoPath: "/bench/open" });
    await invoke("cmd_get_status", { repoPath: "/bench/open" });
    const serialActMs = performance.now() - serialActStart;

    // Parallel activateTab (forced to ensure hydration runs)
    const parActStart = performance.now();
    await store.activateTab(firstId, { force: true });
    const parActMs = performance.now() - parActStart;

    process.stdout.write(
      `[bench] openRepo: serial=${serialOpenMs.toFixed(1)}ms, parallel=${parOpenMs.toFixed(1)}ms (${(serialOpenMs / parOpenMs).toFixed(2)}x)\n`,
    );
    process.stdout.write(
      `[bench] activateTab: serial=${serialActMs.toFixed(1)}ms, parallel=${parActMs.toFixed(1)}ms (${(serialActMs / parActMs).toFixed(2)}x)\n`,
    );

    expect(parOpenMs).toBeLessThan(serialOpenMs * 0.85);
    expect(parActMs).toBeLessThan(serialActMs * 0.75);
  });

  it("speeds up refresh until both hydration and cmd_get_commit_graph settle", async () => {
    const invoke = delayedInvoke();

    // Baseline serial refresh: hydrate then loadGraph
    const serialStart = performance.now();
    await invoke("cmd_get_status", { repoPath: "/bench/refresh" });
    await sleep(DELAY_MS); // simulated cmd_get_commit_graph
    const serialMs = performance.now() - serialStart;

    let graphPromise: Promise<void> = Promise.resolve();
    const store = createRepoStore({
      invoke,
      storage: memoryStorage(),
      caseInsensitive: false,
      graph: {
        showRepo: () => {},
        loadGraph: async () => {
          graphPromise = sleep(DELAY_MS);
          await graphPromise;
        },
        evict: () => {},
      },
      filter: makeFilter(),
    });
    await store.openRepo("/bench/refresh");

    const parStart = performance.now();
    await store.refresh(undefined, "all");
    await graphPromise;
    const parMs = performance.now() - parStart;

    process.stdout.write(
      `[bench] refresh (hydrate + graph): serial=${serialMs.toFixed(1)}ms, parallel=${parMs.toFixed(1)}ms (${(serialMs / parMs).toFixed(2)}x)\n`,
    );

    expect(parMs).toBeLessThan(serialMs * 0.75);
  });
});
