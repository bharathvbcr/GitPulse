import { readFileSync } from "node:fs";
import { writable } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createRepoStore, type InvokeFn } from "../stores/repoStore";
import type { ChangeKind, RepoChange } from "./events";
import { CHANGE_KINDS, dependsOnStorage, readRepoChange, routeRepoChange } from "./changeScope";
import { memoryStorage } from "./persist";

const REPO = "/repos/app";

function change(kinds: ChangeKind[], paths: string[] = []): RepoChange {
  return { kinds, paths, paths_truncated: false };
}

function route(touched: RepoChange | null, blocked = false, path: string | null = REPO) {
  const calls: string[] = [];
  routeRepoChange(path ?? undefined, touched, blocked, {
    repoState: (repo, given) => calls.push(`state:${repo ?? "current"}:${given === touched}`),
    metrics: (repo, given) => calls.push(`metrics:${repo}:${given === touched}`),
    codeIndex: (repo) => calls.push(`index:${repo}`),
    docs: (repo) => calls.push(`docs:${repo}`),
    openDocuments: (repo, given) => calls.push(`openDocuments:${repo}:${given === touched}`),
  });
  return calls;
}

describe("routing a repository change to the views that depend on it", () => {
  it("a coverage artifact write routes to metrics without waking the code index, open documents, or document vault", () => {
    expect(route(change(["coverage"], ["coverage/lcov.info"]))).toEqual([
      `state:${REPO}:true`, `metrics:${REPO}:true`,
    ]);
  });

  it("a fetch refreshes repository state but neither the code index, open documents, nor the document vault", () => {
    expect(route(change(["refs", "objects"]))).toEqual([`state:${REPO}:true`, `metrics:${REPO}:true`]);
  });

  it("a source edit reaches the code index and open documents but not the document vault", () => {
    expect(route(change(["worktree"], ["src"]))).toEqual([
      `state:${REPO}:true`, `metrics:${REPO}:true`, `index:${REPO}`, `openDocuments:${REPO}:true`,
    ]);
  });

  it("a document edit reaches the vault and open documents", () => {
    expect(route(change(["worktree", "documents"], ["README.md"]))).toEqual([
      `state:${REPO}:true`, `metrics:${REPO}:true`, `index:${REPO}`, `openDocuments:${REPO}:true`, `docs:${REPO}`,
    ]);
  });

  it("an index write may have rewritten any tracked file, so it reaches every content view", () => {
    for (const kinds of [["index"], ["ignore"]] as ChangeKind[][]) {
      expect(route(change(kinds))).toEqual([
        `state:${REPO}:true`, `metrics:${REPO}:true`, `index:${REPO}`, `openDocuments:${REPO}:true`, `docs:${REPO}`,
      ]);
    }
  });

  it("an unknown change, or none, refreshes every view", () => {
    const all = [
      `state:${REPO}:true`, `metrics:${REPO}:true`, `index:${REPO}`, `openDocuments:${REPO}:true`, `docs:${REPO}`,
    ];
    expect(route(change(["config", "unknown"]))).toEqual(all);
    expect(route(null)).toEqual(all);
  });

  it("a repository awaiting trust refreshes its state and nothing derived from its files", () => {
    expect(route(change(["worktree", "documents"]), true)).toEqual([`state:${REPO}:true`]);
  });

  it("a pathless event still refreshes the current repository's state", () => {
    expect(route(change(["worktree"]), false, null)).toEqual(["state:current:true"]);
  });
});

describe("routing repository state changes into repoStore.handleRepoChanged", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  function makeRepoStoreHarness() {
    const calls: Record<string, number> = {};
    const loadGraph = vi.fn(async () => {});
    const invoke: InvokeFn = async (cmd, args) => {
      calls[cmd] = (calls[cmd] ?? 0) + 1;
      const repoPath = String(args?.repoPath ?? REPO);
      switch (cmd) {
        case "cmd_resolve_repo":
          return {
            path: repoPath,
            name: repoPath.split("/").pop() ?? "app",
            is_bare: false,
            common_dir: `${repoPath}/.git`,
          } as never;
        case "cmd_get_status":
          return [] as never;
        case "cmd_list_branches":
          return [
            {
              name: "main",
              is_current: true,
              is_remote: false,
              tip_commit_id: "a1b2c3d4",
              ahead_count: 0,
              behind_count: 0,
              is_default: true,
              is_gone: false,
              last_commit_timestamp: 1700000000,
              last_author: "Alice",
              last_summary: "initial",
            },
          ] as never;
        case "cmd_list_tags":
          return { tags: [], truncated: false } as never;
        case "cmd_stash_list":
          return { entries: [], truncated: false } as never;
        case "cmd_repo_operation":
          return null as never;
        case "cmd_last_fetch_at":
          return null as never;
        case "cmd_watch_repo":
          return repoPath as never;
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

    const store = createRepoStore({
      invoke,
      storage: memoryStorage(),
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
      terminals: { countFor: () => 0, hostedFor: () => 0 },
    });

    const resetCounts = () => {
      for (const key of Object.keys(calls)) calls[key] = 0;
      loadGraph.mockClear();
    };

    const routeIntoStore = (touched: RepoChange | null) => {
      routeRepoChange(REPO, touched, false, {
        repoState: (repo, forwarded) => void store.handleRepoChanged(repo, forwarded),
        metrics: () => {},
        codeIndex: () => {},
        docs: () => {},
        openDocuments: () => {},
      });
    };

    return { store, calls, loadGraph, resetCounts, routeIntoStore };
  }

  it("runs only the status facet when a worktree change is routed", async () => {
    vi.useFakeTimers();
    const { store, calls, loadGraph, resetCounts, routeIntoStore } = makeRepoStoreHarness();

    await store.openRepo(REPO);
    await vi.advanceTimersByTimeAsync(300);
    resetCounts();

    routeIntoStore(change(["worktree"], ["src/main.ts"]));
    await vi.advanceTimersByTimeAsync(500);

    expect(calls.cmd_get_status).toBe(1);
    expect(calls.cmd_list_branches ?? 0).toBe(0);
    expect(calls.cmd_list_tags ?? 0).toBe(0);
    expect(calls.cmd_stash_list ?? 0).toBe(0);
    expect(calls.cmd_repo_operation ?? 0).toBe(0);
    expect(calls.cmd_last_fetch_at ?? 0).toBe(0);
    expect(loadGraph).not.toHaveBeenCalled();
  });

  it("runs a full refresh when null or an unknown change is routed", async () => {
    vi.useFakeTimers();
    const { store, calls, loadGraph, resetCounts, routeIntoStore } = makeRepoStoreHarness();

    await store.openRepo(REPO);
    await vi.advanceTimersByTimeAsync(300);

    for (const payload of [null, change(["unknown"])]) {
      resetCounts();
      routeIntoStore(payload);
      await vi.advanceTimersByTimeAsync(500);

      expect(calls.cmd_get_status).toBe(1);
      expect(calls.cmd_list_branches).toBe(1);
      expect(calls.cmd_list_tags).toBe(1);
      expect(calls.cmd_stash_list).toBe(1);
      expect(calls.cmd_repo_operation).toBe(1);
      expect(calls.cmd_last_fetch_at).toBe(1);
      expect(loadGraph).toHaveBeenCalledTimes(1);
    }
  });
});

describe("dependsOnStorage", () => {
  it("ignores object-only writes while still invalidating on checkout and git state changes", () => {
    expect(dependsOnStorage(change(["objects"]))).toBe(false);
    expect(dependsOnStorage(change(["refs", "objects"]))).toBe(false);
    for (const kind of ["worktree", "index", "ignore", "git_state", "unknown"] as ChangeKind[]) {
      expect(dependsOnStorage(change([kind])), kind).toBe(true);
    }
  });
});

describe("the kind list is the watcher's", () => {
  it("names every ChangeKind variant the Rust watcher can emit, and no other", () => {
    // Transcribed, so derived here rather than trusted: a variant added in Rust
    // and missed here would make every event carrying it read as no
    // information — safe, but every view would refresh on it forever.
    const rust = readFileSync(new URL("../../../src-tauri/src/watcher/mod.rs", import.meta.url), "utf8");
    const body = /pub enum ChangeKind \{([\s\S]*?)\n\}/.exec(rust)?.[1];
    expect(body, "ChangeKind not found in watcher/mod.rs").toBeDefined();
    const variants = [...(body ?? "").matchAll(/^\s{4}([A-Z][A-Za-z]*),$/gm)].map((m) =>
      m[1].replace(/([a-z])([A-Z])/g, "$1_$2").toLowerCase(),
    );
    expect(variants.length).toBeGreaterThan(0);
    expect([...CHANGE_KINDS].sort()).toEqual(variants.sort());
  });
});

describe("reading the change off the wire", () => {
  it("accepts the watcher's shape", () => {
    expect(readRepoChange({ kinds: ["refs", "documents"], paths: ["a.md"], paths_truncated: true }))
      .toEqual({ kinds: ["refs", "documents"], paths: ["a.md"], paths_truncated: true });
  });

  it("treats anything it cannot trust as no information, which refreshes everything", () => {
    for (const hostile of [
      undefined,
      null,
      "refs",
      {},
      { kinds: [], paths: [], paths_truncated: false },
      // A kind a newer backend added: this build does not know what it
      // touches, so it must not guess that nothing depends on it.
      { kinds: ["submodules"], paths: [], paths_truncated: false },
      { kinds: ["refs"], paths: [1], paths_truncated: false },
      { kinds: ["refs"], paths: [], paths_truncated: "no" },
    ]) {
      expect(readRepoChange(hostile)).toBeNull();
    }
  });
});
