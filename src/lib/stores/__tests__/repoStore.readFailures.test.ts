// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// ft-038e6ba5: reads that fail must not look like empty or successful ones.
import { describe, expect, it } from "vitest";
import { get, writable } from "svelte/store";
import {
  createRepoStore,
  deriveRepoStatusViewState,
  type BranchInfo,
  type InvokeFn,
  type RepoState,
} from "../repoStore";
import { memoryStorage } from "../../repos/persist";
import type { FilterState } from "../filterStore";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => (resolve = res));
  return { promise, resolve };
}

function branch(name: string, tip: string, extras: Partial<BranchInfo> = {}): BranchInfo {
  return {
    name, is_current: false, is_remote: false, remote_name: null, tip_commit_id: tip,
    ahead_count: 0, behind_count: 0, upstream: null, is_default: false, is_gone: false,
    last_commit_timestamp: 0, last_author: "ada", last_summary: "init",
    commits_ahead_of_base: 0, commits_behind_base: 0, additions: 0, deletions: 0, files_changed: 0,
    ...extras,
  };
}

function makeStore(extra: (cmd: string, args?: Record<string, unknown>) => unknown) {
  const state = { listed: [branch("main", "m1", { is_current: true, is_default: true }), branch("deleted-branch", "d1")] };
  const invoke: InvokeFn = async (cmd, args) => {
    const path = String(args?.repoPath ?? "");
    switch (cmd) {
      case "cmd_resolve_repo": return { path, name: "r", is_bare: false } as never;
      case "cmd_list_branches": return state.listed as never;
      case "cmd_get_status": return [] as never;
      case "cmd_list_tags": return { tags: [], truncated: false } as never;
      case "cmd_repo_operation": return null as never;
      case "cmd_stash_list": return { entries: [], truncated: false } as never;
      case "cmd_watch_repo": return path as never;
      case "cmd_unwatch_repo": case "cmd_note_tab_activated": case "cmd_set_recent_menu": return undefined as never;
      default: return extra(cmd, args) as never;
    }
  };
  const filter = writable<FilterState>({ searchQuery: "", selectedBranch: null });
  const store = createRepoStore({
    invoke, storage: memoryStorage(), caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: { subscribe: filter.subscribe, setSearch: () => {}, selectBranch: () => {}, clear: () => {} },
  });
  return { store, state };
}

const flush = async () => { await new Promise((r) => setTimeout(r, 0)); await new Promise((r) => setTimeout(r, 0)); };

describe("ft-038e6ba5 branch stats vs a newer branch list", () => {
  it("does not resurrect a deleted branch nor drop a new one when stats land after a refresh", async () => {
    const stats = deferred<unknown>();
    const { store, state } = makeStore((cmd) => {
      if (cmd === "cmd_branch_stats") return stats.promise;
      throw new Error(`unexpected ${cmd}`);
    });
    await store.openRepo("/r/stats-race");
    expect(get(store).branches.map((b) => b.name)).toEqual(["main", "deleted-branch"]);

    state.listed = [branch("main", "m1", { is_current: true, is_default: true }), branch("new-branch", "n1")];
    await store.refresh();
    expect(get(store).branches.map((b) => b.name)).toEqual(["main", "new-branch"]);

    stats.resolve({
      compared_to: "main",
      updates: [{ name: "main", tip_commit_id: "m1", is_remote: false, remote_name: null,
        additions: 5, deletions: 1, files_changed: 1, commits_ahead_of_base: 0, commits_behind_base: 0 }],
      computed: 1, cached: 0, capped: false,
    });
    await flush();
    const after = get(store).branches;
    expect(after.map((b) => b.name)).toEqual(["main", "new-branch"]);
    // The stats that did arrive still land on the branch they belong to.
    expect(after[0].additions).toBe(5);
  });
});

describe("ft-038e6ba5 a failed diff read", () => {
  const diff = (text: string) => ({ text, truncated: false, truncation_reason: null });

  it("lands on the selection, clears the previous diff, and leaves the status error alone", async () => {
    let fail = false;
    const { store } = makeStore((cmd, args) => {
      if (cmd === "cmd_branch_stats") return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 };
      if (cmd === "cmd_get_file_diff") {
        if (fail && args?.filePath === "b.txt") throw new Error("git diff failed: bad object");
        return diff(`diff for ${String(args?.filePath)}`);
      }
      throw new Error(`unexpected ${cmd}`);
    });
    await store.openRepo("/r/diff-fail");
    await store.selectFileDiff("a.txt");
    expect(get(store).selectedDiff).toBe("diff for a.txt");

    fail = true;
    await store.selectFileDiff("b.txt");
    const failed = get(store);
    expect(failed.error, "the repository status error is not the diff's").toBeNull();
    expect(failed.selectedDiffError).toContain("bad object");
    expect(failed.selectedDiff, "the previous file's diff must not stay under the new name").toBeNull();
    expect(failed.selectedFilePath).toBe("b.txt");
    expect(failed.selectedDiffPending).toBe(false);

    fail = false;
    await store.selectFileDiff("b.txt");
    const retried = get(store);
    expect(retried.selectedDiffError).toBeNull();
    expect(retried.selectedDiff).toBe("diff for b.txt");
  });

  it("every select*Diff reads failure the same way", async () => {
    const { store } = makeStore((cmd) => {
      if (cmd === "cmd_branch_stats") return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 };
      throw new Error("boom");
    });
    await store.openRepo("/r/diff-fail-all");
    for (const run of [
      () => store.selectCommitDiff("abc"),
      () => store.selectCommitFileDiff("abc", "f.txt"),
      () => store.selectRangeDiff("a", "b"),
    ]) {
      await run();
      const state = get(store);
      expect(state.error).toBeNull();
      expect(state.selectedDiffError).toContain("boom");
      expect(state.selectedDiff).toBeNull();
    }
  });
});

describe("tab switching clears stale background hydration errors", () => {
  it("clears a prior error stored on an inactive tab on activateTab instead of surfacing it as fresh", async () => {
    let failA = false;
    const { store } = makeStore((cmd, args) => {
      if (cmd === "cmd_branch_stats") {
        return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 };
      }
      if (cmd === "cmd_list_branches") {
        if (failA && args?.repoPath === "/r/tab-a") {
          throw new Error("git status timed out after 90s");
        }
        return [branch("main", "m1", { is_current: true, is_default: true })];
      }
      throw new Error(`unexpected ${cmd}`);
    });

    await store.openRepo("/r/tab-a");
    const tabAId = get(store).openTabs.find((tab) => tab.path === "/r/tab-a")!.id;
    await store.openRepo("/r/tab-b");
    expect(get(store).currentPath).toBe("/r/tab-b");

    // Simulate a background watcher refresh failing on inactive /r/tab-a.
    failA = true;
    await store.refresh("/r/tab-a", "branches");
    expect(get(store).error).toBeNull();

    // Switching back to /r/tab-a must clear the stale background error while re-hydrating cleanly.
    failA = false;
    await store.activateTab(tabAId);
    expect(get(store).currentPath).toBe("/r/tab-a");
    expect(get(store).error).toBeNull();
  });
});

describe("repoStatusViewState precedence and read failures", () => {
  const baseState = (): Pick<
    RepoState,
    "error" | "isLoading" | "hasHydrated" | "statusUnavailableSince" | "statuses" | "currentPath"
  > => ({
    currentPath: "/r/repo",
    error: null,
    isLoading: false,
    hasHydrated: true,
    statusUnavailableSince: null,
    statuses: [],
  });

  const dirtyStatus = {
    path: "a.ts",
    status_code: "M",
    is_staged: false,
    is_conflicted: false,
    additions: 1,
    deletions: 0,
  };

  it("enforces deterministic precedence: error > loading > stale > dirty > clean", () => {
    expect(
      deriveRepoStatusViewState({
        ...baseState(),
        error: "git failed",
        isLoading: true,
        hasHydrated: false,
        statusUnavailableSince: 1234,
        statuses: [dirtyStatus],
      }),
    ).toBe("error");

    expect(
      deriveRepoStatusViewState({
        ...baseState(),
        error: "git failed",
        statusUnavailableSince: 1234,
      }),
    ).toBe("error");

    expect(
      deriveRepoStatusViewState({
        ...baseState(),
        isLoading: true,
        hasHydrated: false,
        statusUnavailableSince: 1234,
      }),
    ).toBe("loading");

    expect(
      deriveRepoStatusViewState({
        ...baseState(),
        isLoading: false,
        hasHydrated: false,
      }),
    ).toBe("loading");

    expect(
      deriveRepoStatusViewState({
        ...baseState(),
        statusUnavailableSince: 1234,
        statuses: [dirtyStatus],
      }),
    ).toBe("stale");

    expect(
      deriveRepoStatusViewState({
        ...baseState(),
        statuses: [dirtyStatus],
      }),
    ).toBe("dirty");

    expect(deriveRepoStatusViewState(baseState())).toBe("clean");
  });

  it("transitions repoStatusViewState through loading, error, and clean on failed then recovered reads", async () => {
    let failStatus = true;
    const statusGate = deferred<unknown[]>();
    const { store } = makeStore((cmd) => {
      if (cmd === "cmd_branch_stats") {
        return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 };
      }
      throw new Error(`unexpected ${cmd}`);
    });
    void store;

    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      switch (cmd) {
        case "cmd_resolve_repo": return { path, name: "r", is_bare: false } as never;
        case "cmd_list_branches": return [branch("main", "m1", { is_current: true, is_default: true })] as never;
        case "cmd_get_status":
          if (failStatus) {
            await statusGate.promise;
            throw new Error("git status failed");
          }
          return [] as never;
        case "cmd_list_tags": return { tags: [], truncated: false } as never;
        case "cmd_repo_operation": return null as never;
        case "cmd_stash_list": return { entries: [], truncated: false } as never;
        case "cmd_watch_repo": return path as never;
        case "cmd_branch_stats":
          return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 } as never;
        default: return undefined as never;
      }
    };
    const filter = writable<FilterState>({ searchQuery: "", selectedBranch: null });
    const gatedStore = createRepoStore({
      invoke,
      storage: memoryStorage(),
      caseInsensitive: true,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: { subscribe: filter.subscribe, setSearch: () => {}, selectBranch: () => {}, clear: () => {} },
    });

    const open = gatedStore.openRepo("/r/fail-read");
    await flush();
    expect(get(gatedStore.repoStatusViewState)).toBe("loading");

    statusGate.resolve([]);
    await open;
    expect(get(gatedStore).error).not.toBeNull();
    expect(get(gatedStore.repoStatusViewState)).toBe("error");

    failStatus = false;
    await gatedStore.refresh();
    expect(get(gatedStore).error).toBeNull();
    expect(get(gatedStore.repoStatusViewState)).toBe("clean");
  });
});
