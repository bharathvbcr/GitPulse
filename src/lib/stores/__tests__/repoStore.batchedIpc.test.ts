/**
 * Regression tests and before-vs-after benchmarks for batched Tauri IPC commands:
 * - `cmd_resolve_repos_batch` during `restoreWorkspace`
 * - `cmd_open_or_activate_repo` during `openRepo` and `activateTab`
 * - `cmd_refresh_repo_bundle` during `refresh` (snapshot + commit graph concurrently)
 */
import { describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { IpcError } from "../../ipc/invoke";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { createGraphStore, type CommitGraphPayload } from "../graphStore";
import { memoryStorage, savePersistedWorkspace, WORKSPACE_VERSION } from "../../repos/persist";
import { runBootSequence } from "../../boot/bootSequence";
import type {
  OpenOrActivateRepoPayload,
  RefreshRepoBundlePayload,
  RepoSnapshotBundle,
  ResolvedRepoBatchEntry,
} from "../../repos/hydration";

function makeSnapshot(repoPath: string): RepoSnapshotBundle {
  return {
    statuses: [
      {
        path: "README.md",
        status_code: "M",
        is_staged: false,
        is_conflicted: false,
        additions: 2,
        deletions: 0,
      },
    ],
    branches: [
      {
        name: "main",
        is_current: true,
        is_remote: false,
        remote_name: null,
        tip_commit_id: `tip-${repoPath}`,
        ahead_count: 0,
        behind_count: 0,
        upstream: null,
        is_default: true,
        is_gone: false,
        last_commit_timestamp: 1700000000,
        last_author: "ada",
        last_summary: "init",
        commits_ahead_of_base: 0,
        commits_behind_base: 0,
        additions: 0,
        deletions: 0,
        files_changed: 0,
      },
    ],
    metadata: {
      tags: { tags: [], truncated: false },
      tags_failed: false,
      operation: null,
      operation_probe_failed: false,
      stash: { entries: [], truncated: false },
      stash_failed: false,
      fetched_at: 1700000000,
    },
  };
}

function makeGraphPayload(repoPath: string, token = `tok-${repoPath}`, unchanged = false): CommitGraphPayload {
  return {
    rows: unchanged
      ? []
      : [
          {
            id: "1111111111111111111111111111111111111111",
            short_id: "1111111",
            summary: `init ${repoPath}`,
            author_name: "ada",
            author_email: "ada@example.com",
            author_date: "2026-01-01T00:00:00Z",
            parent_ids: [],
            lane: 0,
            color_index: 0,
            connections: [],
            is_merge: false,
            is_branch_tip: true,
          },
        ],
    head_id: "1111111111111111111111111111111111111111",
    refs: [],
    has_more: false,
    graph_token: token,
    unchanged,
    window_unchanged: false,
  };
}

function makeFilter() {
  const store = writable({ searchQuery: "", selectedBranch: null as string | null });
  return {
    subscribe: store.subscribe,
    setSearch: (query: string) => store.update((s) => ({ ...s, searchQuery: query })),
    selectBranch: (branch: string | null) => store.update((s) => ({ ...s, selectedBranch: branch })),
    clear: () => store.set({ searchQuery: "", selectedBranch: null }),
  };
}

describe("batched Tauri IPC lifecycle commands", () => {
  it("restoreWorkspace resolves 24 tabs in 1 cmd_resolve_repos_batch call, isolates untrusted/missing tabs, and does not stall runBootSequence", async () => {
    const paths = Array.from({ length: 24 }, (_, i) => `/code/repo-${String(i).padStart(2, "0")}`);
    const untrustedPath = paths[3]!;
    const missingPath = paths[7]!;
    const activePath = paths[12]!;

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
      activePath,
      recents: [],
      lastClosed: [],
    });

    const ipcLog: string[] = [];
    let releaseBackground!: () => void;
    const backgroundGate = new Promise<void>((resolve) => {
      releaseBackground = resolve;
    });

    const invoke: InvokeFn = async (cmd, args) => {
      ipcLog.push(cmd);
      if (cmd === "cmd_resolve_repos_batch") {
        const repoPaths = (args?.repoPaths as string[]) ?? [];
        const out: ResolvedRepoBatchEntry[] = repoPaths.map((path) => {
          if (path === untrustedPath) {
            return {
              Err: new IpcError("repository_trust_required", `REPOSITORY_TRUST_REQUIRED: ${path}`),
            };
          }
          if (path === missingPath) {
            return { Err: new Error(`No such directory: ${path}`) };
          }
          return {
            Ok: {
              path,
              name: path.split("/").pop() ?? path,
              is_bare: false,
              common_dir: `${path}/.git`,
            },
          };
        });
        return out as never;
      }
      if (cmd === "cmd_open_or_activate_repo") {
        const repoPath = String(args?.repoPath ?? "");
        // Stall background tabs to prove runBootSequence does not wait for them.
        if (repoPath !== activePath) {
          await backgroundGate;
        }
        const payload: OpenOrActivateRepoPayload = {
          watch_path: repoPath,
          watch_error: null,
          resolved: null,
          snapshot: makeSnapshot(repoPath),
        };
        return payload as never;
      }
      if (cmd === "cmd_branch_stats") {
        return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false } as never;
      }
      return undefined as never;
    };

    const store = createRepoStore({
      invoke,
      storage,
      caseInsensitive: true,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: makeFilter(),
    });

    const bootSteps: string[] = [];
    await runBootSequence(
      {
        subscribeNativeShell: async () => {
          bootSteps.push("native-shell");
          return () => {};
        },
        takePendingOpen: async () => {
          bootSteps.push("pending-open");
          return null;
        },
        safeMode: async () => false,
        restoreWorkspace: async () => {
          bootSteps.push("workspace-restore");
          await store.restoreWorkspace();
        },
        openRepo: async () => {
          bootSteps.push("open-pending");
        },
        syncRecentMenu: async () => {
          bootSteps.push("recent-menu");
        },
        handleRepoChanged: () => {},
        listenRepoChanged: async () => {
          bootSteps.push("repo-changed-listen");
          return () => {};
        },
        track: () => {},
        onError: (_step, err) => {
          throw err;
        },
      },
      [],
      {} as never,
    );

    // Boot finished while background tabs are still gated!
    expect(bootSteps).toEqual([
      "native-shell",
      "pending-open",
      "workspace-restore",
      "recent-menu",
      "repo-changed-listen",
    ]);

    // Exactly 1 batched resolve call and 0 single cmd_resolve_repo calls
    expect(ipcLog.filter((c) => c === "cmd_resolve_repos_batch")).toHaveLength(1);
    expect(ipcLog.filter((c) => c === "cmd_resolve_repo")).toHaveLength(0);

    // Active tab is presented immediately, exact persisted order preserved, and untrusted/missing isolated
    const state = get(store);
    expect(state.openTabs.map((t) => t.path)).toEqual(paths);
    expect(state.currentPath).toBe(activePath);
    expect(state.openTabs.find((t) => t.path === untrustedPath)?.trustRequired).toBe(true);
    expect(state.openTabs.find((t) => t.path === missingPath)?.error).toBeTruthy();
    expect(state.openTabs.find((t) => t.path === activePath)?.error).toBeNull();

    // Unblock background warming and confirm all remaining trusted tabs warm up
    releaseBackground();
    await vi.waitFor(() => {
      const watched = get(store).openTabs.filter((t) => t.watch === "watching");
      expect(watched).toHaveLength(22);
    });
  });

  it("openRepo, activateTab, and refresh each complete with one composite IPC call while preserving onReady, metadata degradation, and graphStore knownToken", async () => {
    const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
    let graphTokens = 0;

    const invoke: InvokeFn = async (cmd, args) => {
      calls.push({ cmd, args });
      const repoPath = String(args?.repoPath ?? "");
      if (cmd === "cmd_resolve_repo") {
        return {
          path: repoPath,
          name: repoPath.split("/").pop() ?? repoPath,
          is_bare: false,
          common_dir: `${repoPath}/.git`,
        } as never;
      }
      if (cmd === "cmd_open_or_activate_repo") {
        const snap = makeSnapshot(repoPath);
        // Simulate partial metadata probe failure (tags failed, stash/op ok)
        snap.metadata!.tags = null;
        snap.metadata!.tags_failed = true;
        const payload: OpenOrActivateRepoPayload = {
          watch_path: repoPath,
          watch_error: null,
          resolved: null,
          snapshot: args?.includeSnapshot === false ? null : snap,
        };
        return payload as never;
      }
      if (cmd === "cmd_refresh_repo_bundle") {
        const graphReq = args?.graph as { knownToken?: string } | undefined;
        const token = "tok-stable";
        const unchanged = Boolean(graphReq?.knownToken && graphReq.knownToken === token);
        graphTokens += 1;
        const payload: RefreshRepoBundlePayload = {
          resolved: null,
          snapshot: makeSnapshot(repoPath),
          graph: graphReq ? makeGraphPayload(repoPath, token, unchanged) : null,
          graph_error: null,
        };
        return payload as never;
      }
      if (cmd === "cmd_get_commit_graph") {
        return makeGraphPayload(repoPath, "tok-stable", false) as never;
      }
      if (cmd === "cmd_get_status") {
        return makeSnapshot(repoPath).statuses as never;
      }
      if (cmd === "cmd_branch_stats") {
        return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false } as never;
      }
      return undefined as never;
    };

    const graphStore = createGraphStore({ invoke });
    const store = createRepoStore({
      invoke,
      storage: memoryStorage(),
      caseInsensitive: true,
      graph: graphStore,
      filter: makeFilter(),
    });

    // 1. openRepo
    const readyPaths: string[] = [];
    await store.openRepo("/code/alpha", { onReady: (p) => readyPaths.push(p) });
    expect(readyPaths).toEqual(["/code/alpha"]);
    expect(get(store).tagsFailed).toBe(true);
    expect(get(store).error).toBeNull();
    expect(calls.filter((c) => c.cmd === "cmd_open_or_activate_repo")).toHaveLength(1);
    expect(calls.filter((c) => c.cmd === "cmd_get_status")).toHaveLength(0);
    expect(calls.filter((c) => c.cmd === "cmd_list_branches")).toHaveLength(0);
    expect(calls.filter((c) => c.cmd === "cmd_watch_repo")).toHaveLength(0);

    // 2. Manual refresh bundles snapshot + graph in ONE cmd_refresh_repo_bundle call
    calls.length = 0;
    await store.refresh("/code/alpha");
    const bundleCalls = calls.filter((c) => c.cmd === "cmd_refresh_repo_bundle");
    expect(bundleCalls).toHaveLength(1);
    expect(bundleCalls[0]?.args?.graph).toBeTruthy();
    expect(calls.filter((c) => c.cmd === "cmd_get_commit_graph")).toHaveLength(0);
    expect(graphTokens).toBe(1);

    // Second refresh sends knownToken from graphStore and revalidates in 1 IPC call
    calls.length = 0;
    await store.refresh("/code/alpha");
    const revalCalls = calls.filter((c) => c.cmd === "cmd_refresh_repo_bundle");
    expect(revalCalls).toHaveLength(1);
    expect((revalCalls[0]?.args?.graph as { knownToken?: string })?.knownToken).toBe("tok-stable");

    // 3. Single-facet status refresh still uses fine-grained cmd_get_status
    calls.length = 0;
    await store.refresh("/code/alpha", "status");
    expect(calls.filter((c) => c.cmd === "cmd_get_status")).toHaveLength(1);
    expect(calls.filter((c) => c.cmd === "cmd_refresh_repo_bundle")).toHaveLength(0);
  });

  it("benchmark: batched IPC cuts IPC round trips and wall-clock latency for 24-tab restore and active-tab refresh", async () => {
    const IPC_BRIDGE_MS = 2;
    const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
    const paths = Array.from({ length: 24 }, (_, i) => `/bench/repo-${String(i).padStart(2, "0")}`);

    // --- Baseline (legacy serial IPC model: 24 serial resolves + 24x(watch + 6 snapshot reads) blocking boot) ---
    let baselineRestoreIpcs = 0;
    const baselineRestoreStart = performance.now();
    for (const _p of paths) {
      baselineRestoreIpcs += 1;
      await sleep(IPC_BRIDGE_MS); // cmd_resolve_repo
    }
    for (const _p of paths) {
      baselineRestoreIpcs += 1;
      await sleep(IPC_BRIDGE_MS); // cmd_watch_repo
      // 6 snapshot reads crossing bridge
      baselineRestoreIpcs += 6;
      await Promise.all(Array.from({ length: 6 }, () => sleep(IPC_BRIDGE_MS)));
    }
    const baselineRestoreMs = performance.now() - baselineRestoreStart;

    // --- Batched (1 cmd_resolve_repos_batch + 1 cmd_open_or_activate_repo on critical boot path) ---
    let batchedRestoreBootIpcs = 0;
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
      activePath: paths[0]!,
      recents: [],
      lastClosed: [],
    });

    const batchedInvoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_resolve_repos_batch") {
        batchedRestoreBootIpcs += 1;
        await sleep(IPC_BRIDGE_MS);
        return ((args?.repoPaths as string[]) ?? []).map((path) => ({
          Ok: { path, name: path.split("/").pop() ?? path, is_bare: false, common_dir: `${path}/.git` },
        })) as never;
      }
      if (cmd === "cmd_open_or_activate_repo") {
        if (args?.repoPath === paths[0]) batchedRestoreBootIpcs += 1;
        await sleep(IPC_BRIDGE_MS);
        return {
          watch_path: String(args?.repoPath),
          watch_error: null,
          resolved: null,
          snapshot: makeSnapshot(String(args?.repoPath)),
        } satisfies OpenOrActivateRepoPayload as never;
      }
      if (cmd === "cmd_refresh_repo_bundle") {
        await sleep(IPC_BRIDGE_MS);
        return {
          resolved: null,
          snapshot: makeSnapshot(String(args?.repoPath)),
          graph: makeGraphPayload(String(args?.repoPath)),
          graph_error: null,
        } satisfies RefreshRepoBundlePayload as never;
      }
      if (cmd === "cmd_branch_stats") {
        return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false } as never;
      }
      return undefined as never;
    };

    const graphStore = createGraphStore({ invoke: batchedInvoke });
    const store = createRepoStore({
      invoke: batchedInvoke,
      storage,
      caseInsensitive: true,
      graph: graphStore,
      filter: makeFilter(),
    });

    const batchedRestoreStart = performance.now();
    await store.restoreWorkspace();
    const batchedRestoreMs = performance.now() - batchedRestoreStart;

    // --- Baseline vs Batched active-tab refresh ---
    let baselineRefreshIpcs = 0;
    const baselineRefreshStart = performance.now();
    // Wave 1: 6 snapshot reads
    baselineRefreshIpcs += 6;
    await Promise.all(Array.from({ length: 6 }, () => sleep(IPC_BRIDGE_MS)));
    // Wave 2: serial cmd_get_commit_graph
    baselineRefreshIpcs += 1;
    await sleep(IPC_BRIDGE_MS);
    const baselineRefreshMs = performance.now() - baselineRefreshStart;

    let batchedRefreshIpcs = 0;
    const countingRefreshStore = createRepoStore({
      invoke: async (cmd, args, opts) => {
        if (cmd === "cmd_refresh_repo_bundle" || cmd === "cmd_get_commit_graph" || cmd === "cmd_get_status") {
          batchedRefreshIpcs += 1;
        }
        return batchedInvoke(cmd, args, opts);
      },
      storage: memoryStorage(),
      caseInsensitive: true,
      graph: graphStore,
      filter: makeFilter(),
    });
    await countingRefreshStore.openRepo(paths[0]!);
    batchedRefreshIpcs = 0;
    const batchedRefreshStart = performance.now();
    await countingRefreshStore.refresh(paths[0]!);
    const batchedRefreshMs = performance.now() - batchedRefreshStart;

    console.info(
      `[bench] 24-tab restore (boot critical path): baseline=${baselineRestoreIpcs} IPCs (${baselineRestoreMs.toFixed(1)}ms) -> batched=${batchedRestoreBootIpcs} IPCs (${batchedRestoreMs.toFixed(1)}ms)`,
    );
    console.info(
      `[bench] active-tab refresh (snapshot+graph): baseline=${baselineRefreshIpcs} IPCs (${baselineRefreshMs.toFixed(1)}ms) -> batched=${batchedRefreshIpcs} IPCs (${batchedRefreshMs.toFixed(1)}ms)`,
    );

    expect(batchedRestoreBootIpcs).toBe(2);
    expect(baselineRestoreIpcs).toBe(192);
    expect(batchedRestoreMs).toBeLessThan(baselineRestoreMs);

    expect(batchedRefreshIpcs).toBe(1);
    expect(baselineRefreshIpcs).toBe(7);
    expect(batchedRefreshMs).toBeLessThan(baselineRefreshMs);
  });

  it("degrades malformed/null stash metadata in a composite bundle without aborting status hydration", async () => {
    const repoPath = "/repos/malformed-stash";
    const invoke: InvokeFn = async (cmd) => {
      if (cmd === "cmd_resolve_repo") {
        return { path: repoPath, name: "malformed-stash", is_bare: false, common_dir: null } as never;
      }
      if (cmd === "cmd_open_or_activate_repo") {
        return {
          resolved: null,
          watch_path: repoPath,
          watch_error: null,
          snapshot: {
            statuses: [
              {
                path: "src/dirty.ts",
                old_path: null,
                status_code: "M",
                is_staged: false,
                is_conflicted: false,
                additions: 1,
                deletions: 0,
              },
            ],
            branches: [
              {
                name: "main",
                is_current: true,
                is_remote: false,
                remote_name: null,
                tip_commit_id: "abc1234",
                ahead_count: 0,
                behind_count: 0,
                upstream: null,
                is_gone: false,
                is_default: true,
                last_commit_timestamp: 1_700_000_000,
                last_author: "Alice",
                last_summary: "init",
              },
            ],
            metadata: {
              tags: null,
              tags_failed: false,
              operation: null,
              operation_probe_failed: false,
              stash: null,
              stash_failed: false,
              fetched_at: null,
            },
          },
        } as never;
      }
      if (cmd === "cmd_get_commit_graph") {
        return { nodes: [], edges: [], total_commits: 0, truncated: false } as never;
      }
      return null as never;
    };

    const store = createRepoStore({
      invoke,
      storage: memoryStorage(),
      caseInsensitive: true,
      graph: createGraphStore({ invoke }),
      filter: makeFilter(),
    });

    await store.openRepo(repoPath);
    const snap = get(store);
    expect(snap.statuses).toHaveLength(1);
    expect(snap.statuses[0]?.path).toBe("src/dirty.ts");
    expect(snap.branches).toHaveLength(1);
    expect(snap.stashFailed).toBe(true);
    expect(snap.tagsFailed).toBe(true);
  });
});
