import { describe, expect, it } from "vitest";
import { get, writable } from "svelte/store";
import { DEFAULT_FAN_OUT } from "../../async/pool";
import { IpcError } from "../../ipc/invoke";
import {
  memoryStorage,
  savePersistedWorkspace,
  WORKSPACE_VERSION,
  type StorageLike,
} from "../../repos/persist";
import { createRepoStore, type InvokeFn } from "../repoStore";

function makeStore(invoke: InvokeFn, storage: StorageLike = memoryStorage()) {
  return createRepoStore({
    invoke,
    storage,
    caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: {
      subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
      setSearch: () => {},
      selectBranch: () => {},
      clear: () => {},
    },
  });
}

function seedWorkspace(paths: string[], activePath: string): StorageLike {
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
  return storage;
}

describe("restoreWorkspace batch resolution and bounded background hydration", () => {
  it("issues a single cmd_resolve_repos_batch call for multi-tab workspaces and preserves mixed outcomes", async () => {
    const paths = ["/code/alpha", "/code/untrusted", "/code/missing", "/code/omega"];
    const storage = seedWorkspace(paths, "/code/omega");

    let batchCalls = 0;
    let singleResolveCalls = 0;
    const watched: string[] = [];

    const invoke: InvokeFn = async (cmd, args) => {
      switch (cmd) {
        case "cmd_resolve_repos_batch": {
          batchCalls += 1;
          const requested = (args?.repoPaths as string[]) ?? [];
          return requested.map((path) => {
            if (path === "/code/untrusted") {
              return {
                Err: {
                  kind: "repository_trust_required",
                  message: "REPOSITORY_TRUST_REQUIRED: approval needed",
                },
              };
            }
            if (path === "/code/missing") {
              return {
                Err: {
                  kind: "unclassified",
                  message: "Repository path does not exist",
                },
              };
            }
            return {
              Ok: {
                path,
                name: path.split("/").pop() ?? "repo",
                is_bare: false,
                common_dir: `${path}/.git`,
              },
            };
          }) as never;
        }
        case "cmd_resolve_repo":
          singleResolveCalls += 1;
          throw new Error("restoreWorkspace should not call cmd_resolve_repo when batch succeeds");
        case "cmd_watch_repo":
          watched.push(String(args?.repoPath ?? ""));
          return String(args?.repoPath ?? "") as never;
        case "cmd_get_status":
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

    const store = makeStore(invoke, storage);
    await store.restoreWorkspace();

    expect(batchCalls).toBe(1);
    expect(singleResolveCalls).toBe(0);

    const state = get(store);
    expect(state.openTabs.map((t) => t.path)).toEqual(paths);
    expect(state.currentPath).toBe("/code/omega");
    expect(watched[0]).toBe("/code/omega");
    expect(new Set(watched)).toEqual(new Set(["/code/omega", "/code/alpha"]));

    const untrustedTab = state.openTabs.find((t) => t.path === "/code/untrusted")!;
    expect(untrustedTab.trustRequired).toBe(true);
    expect(untrustedTab.error).toBeTruthy();

    const missingTab = state.openTabs.find((t) => t.path === "/code/missing")!;
    expect(missingTab.trustRequired).toBe(false);
    expect(missingTab.error).toBe("Repository is unavailable");

    const alphaTab = state.openTabs.find((t) => t.path === "/code/alpha")!;
    expect(alphaTab.trustRequired).toBe(false);
    expect(alphaTab.error).toBeNull();
    expect(alphaTab.watch).toBe("watching");
  });

  it("runs background acquireWatch and hydrate concurrently up to DEFAULT_FAN_OUT after active tab", async () => {
    const total = 12;
    const paths = Array.from({ length: total }, (_, i) => `/code/r${i}`);
    const storage = seedWorkspace(paths, "/code/r0");

    let activeHydrated = false;
    let inFlightBg = 0;
    let peakBg = 0;
    const order: string[] = [];

    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      switch (cmd) {
        case "cmd_resolve_repos_batch": {
          const requested = (args?.repoPaths as string[]) ?? [];
          return requested.map((p) => ({
            Ok: { path: p, name: p.split("/").pop(), is_bare: false, common_dir: `${p}/.git` },
          })) as never;
        }
        case "cmd_watch_repo": {
          order.push(`watch:${path}`);
          if (path !== "/code/r0") {
            expect(activeHydrated).toBe(true);
            inFlightBg += 1;
            peakBg = Math.max(peakBg, inFlightBg);
            await new Promise((r) => setTimeout(r, 10));
            inFlightBg -= 1;
          }
          return path as never;
        }
        case "cmd_get_status": {
          if (path === "/code/r0") {
            activeHydrated = true;
          } else {
            inFlightBg += 1;
            peakBg = Math.max(peakBg, inFlightBg);
            await new Promise((r) => setTimeout(r, 10));
            inFlightBg -= 1;
          }
          return [] as never;
        }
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

    const store = makeStore(invoke, storage);
    await store.restoreWorkspace();

    expect(order[0]).toBe("watch:/code/r0");
    expect(peakBg).toBeGreaterThan(1);
    expect(peakBg).toBeLessThanOrEqual(DEFAULT_FAN_OUT);
    expect(get(store).openTabs).toHaveLength(total);
  });

  it("falls back cleanly to bounded cmd_resolve_repo when batch command is absent in older mocks", async () => {
    const paths = ["/code/a", "/code/b", "/code/c"];
    const storage = seedWorkspace(paths, "/code/a");

    let singleCalls = 0;
    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      switch (cmd) {
        case "cmd_resolve_repo":
          singleCalls += 1;
          if (path === "/code/b") {
            throw new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED");
          }
          return { path, name: path.split("/").pop(), is_bare: false, common_dir: `${path}/.git` } as never;
        case "cmd_watch_repo":
          return path as never;
        case "cmd_get_status":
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

    const store = makeStore(invoke, storage);
    await store.restoreWorkspace();

    expect(singleCalls).toBe(3);
    const tabs = get(store).openTabs;
    expect(tabs.map((t) => t.path)).toEqual(paths);
    expect(tabs.find((t) => t.path === "/code/b")?.trustRequired).toBe(true);
  });

  it("keeps single-tab openRepo calling cmd_resolve_repo", async () => {
    const commands: string[] = [];
    const invoke: InvokeFn = async (cmd, args) => {
      commands.push(cmd);
      const path = String(args?.repoPath ?? "");
      switch (cmd) {
        case "cmd_resolve_repo":
          return { path, name: "solo", is_bare: false, common_dir: `${path}/.git` } as never;
        case "cmd_watch_repo":
          return path as never;
        case "cmd_get_status":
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

    const store = makeStore(invoke);
    expect(await store.openRepo("/code/solo")).toBe(true);
    expect(commands).toContain("cmd_resolve_repo");
    expect(commands).not.toContain("cmd_resolve_repos_batch");
  });
});
