import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { flushSync } from "svelte";
import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { groupBranches } from "../../branches/groupBranches";
import type { BranchInfo, TagInfo } from "../../branches/types";
import type { FeatureState } from "../../features/featureStore";

const mockFeatureState = vi.hoisted(() => ({
  disabled: [] as readonly string[],
  unknown: [] as readonly string[],
  unreadable: false,
  error: null as string | null,
  loaded: true,
}));

const featureWritable = vi.hoisted(() => ({
  set: (_next: FeatureState) => {},
}));

vi.mock("../../features/featureStore", async () => {
  const { get: readStore, writable: makeWritable } = await import("svelte/store");
  const inner = makeWritable<FeatureState>({ ...mockFeatureState });
  featureWritable.set = (next: FeatureState) => inner.set(next);
  return {
    featureStore: {
      subscribe: inner.subscribe,
      load: async () => {},
      save: async () => true,
      setFeature: async () => true,
    },
    disabledFeatures: () => readStore(inner).disabled,
  };
});

import { buildRefsByCommit } from "../../graph/graphDecorations";
import { memoryStorage } from "../../repos/persist";
import { emptyProjected } from "../../repos/projection";
import type { FileStatus, RepoState } from "../../repos/storeTypes";
import { sortNavigatorRepositories } from "../../workbench/taskRepositories";
import { tabGroups } from "../../workbench/workspaceImport";
import { createRepoReactiveState, REPO_STATE_KEYS } from "../repoState.svelte";
import { createRepoStore, type InvokeFn } from "../repoStore";

function makeBranch(name: string, overrides: Partial<BranchInfo> = {}): BranchInfo {
  return {
    name,
    is_current: false,
    is_remote: false,
    tip_commit_id: `sha-${name}`,
    ahead_count: 0,
    behind_count: 0,
    is_default: name === "main",
    is_gone: false,
    last_commit_timestamp: Math.floor(Date.now() / 1000),
    last_author: "Ada",
    last_summary: "feat: work",
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    additions: 0,
    deletions: 0,
    files_changed: 0,
    ...overrides,
  };
}

function makeTag(name: string, commit_id = "c1"): TagInfo {
  return {
    name,
    commit_id,
    message: null,
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    compared_to: null,
  };
}

function makeStatus(path: string, additions = 1, deletions = 0): FileStatus {
  return {
    path,
    status_code: "M",
    is_staged: false,
    is_conflicted: false,
    additions,
    deletions,
  };
}

async function createOpenedHarness() {
  let branches: BranchInfo[] = [makeBranch("main", { is_current: true }), makeBranch("feat/a")];
  let tags: TagInfo[] = [makeTag("v1.0.0", "c1")];
  let statuses: FileStatus[] = [makeStatus("src/a.ts", 5, 2)];

  const invoke: InvokeFn = async (cmd, args) => {
    switch (cmd) {
      case "cmd_resolve_repo":
        return {
          path: String(args?.repoPath),
          name: String(args?.repoPath).split("/").pop() ?? "repo",
          is_bare: false,
          common_dir: `${String(args?.repoPath)}/.git`,
        } as never;
      case "cmd_list_branches":
        return branches as never;
      case "cmd_get_status":
        return statuses as never;
      case "cmd_list_tags":
        return { tags, truncated: false } as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_repo_operation":
        return null as never;
      case "cmd_watch_repo":
        return String(args?.repoPath) as never;
      case "cmd_unwatch_repo":
      case "cmd_note_tab_activated":
      case "cmd_set_recent_menu":
        return undefined as never;
      default:
        return undefined as never;
    }
  };

  const store = createRepoStore({
    invoke,
    storage: memoryStorage(),
    caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    terminals: { countFor: () => 0, hostedFor: () => 0 },
  });

  await store.openRepo("/r/alpha");

  return {
    store,
    setBranches: (next: BranchInfo[]) => {
      branches = next;
    },
    setTags: (next: TagInfo[]) => {
      tags = next;
    },
    setStatuses: (next: FileStatus[]) => {
      statuses = next;
    },
  };
}

afterEach(() => {
  featureWritable.set({ ...mockFeatureState, disabled: [] });
});

describe("RepoReactiveState fine-grained Svelte 5 reactivity (client mode)", () => {
  it("tracks every RepoState property in REPO_STATE_KEYS and applies every field", () => {
    const empty = emptyProjected();
    expect([...REPO_STATE_KEYS].sort()).toEqual(Object.keys(empty).sort());

    const state = createRepoReactiveState(empty);
    const updated: RepoState = {
      ...empty,
      openTabs: [
        {
          id: "t1",
          path: "/r/1",
          name: "1",
          label: "1",
          pinned: false,
          isActive: true,
          isBare: false,
          isDirty: false,
          isLoading: false,
          error: null,
          currentBranch: "main",
          conflictedCount: 0,
          changedCount: 0,
        },
      ],
      activeTabId: "t1",
      recentRepos: ["/r/1"],
      lastClosed: ["/r/old"],
      collapsedGroups: ["work"],
      groupColors: [{ group: "work", color: "blue" }],
      currentPath: "/r/1",
      branches: [makeBranch("main")],
      tags: [makeTag("v1")],
      currentBranch: "main",
      defaultBranch: "main",
      statuses: [makeStatus("a.ts")],
      conflictedCount: 1,
      stagedCount: 2,
      selectedCommitId: "abc",
      selectedCompareBase: "def",
      selectedFilePath: "a.ts",
      selectedIsStaged: true,
      selectedIgnoreWhitespace: true,
      selectedDiff: "diff",
      selectedDiffTruncated: true,
      selectedDiffTruncationReason: "too large",
      selectedDiffPending: true,
      selectedDiffError: "err",
      selectionKind: "compare",
      activeTab: "history",
      viewSections: { history: "graph" },
      historyList: "moves",
      terminalOpen: true,
      isLoading: true,
      error: "boom",
      trustRequired: true,
      isAmending: true,
      isBare: true,
      generation: 7,
      statsPending: true,
      statsFailed: true,
      statusUnavailableSince: 12345,
      operation: { operation: null, probeFailed: true },
      stashEntries: [{ index: 0, oid: "s1", selector: "stash@{0}", subject: "wip", message: "wip", branch: "main", timestamp: 1 }],
      stashFailed: true,
      stashTruncated: true,
      tagsTruncated: true,
      tagsFailed: true,
      watch: { status: "watching", reason: null },
      fetchedAt: 99999,
    };

    state.apply(updated);
    for (const key of REPO_STATE_KEYS) {
      expect(state[key], key).toBe(updated[key]);
    }
    // Applying the exact same reference is a fast-path no-op.
    state.apply(updated);
    expect(state.branches).toBe(updated.branches);
  });

  it("uses $state.raw so arrays preserve identity without proxy wrapping and unrelated updates do not trigger $derived", () => {
    const base = emptyProjected();
    const branches = [makeBranch("main")];
    const tags = [makeTag("v1")];
    const state = createRepoReactiveState({ ...base, branches, tags });

    let branchRuns = 0;
    let errorRuns = 0;
    let observedBranches: BranchInfo[] = [];

    const cleanup = $effect.root(() => {
      const branchNames = $derived.by(() => {
        branchRuns += 1;
        return state.branches.map((b) => b.name);
      });
      const currentError = $derived.by(() => {
        errorRuns += 1;
        return state.error;
      });

      $effect(() => {
        observedBranches = state.branches;
        void branchNames;
      });
      $effect(() => {
        void currentError;
      });
    });

    flushSync();
    expect(observedBranches).toBe(branches);
    expect(branchRuns).toBe(1);
    expect(errorRuns).toBe(1);

    // Unrelated update (new object with same branches reference, new error).
    state.apply({ ...base, branches, tags, error: "network" });
    flushSync();
    expect(errorRuns).toBe(2);
    expect(branchRuns).toBe(1);

    // Updating branches wakes branchNames but not currentError.
    const nextBranches = [makeBranch("main"), makeBranch("feat/new")];
    state.apply({ ...base, branches: nextBranches, tags, error: "network" });
    flushSync();
    expect(branchRuns).toBe(2);
    expect(errorRuns).toBe(2);
    expect(observedBranches).toBe(nextBranches);

    cleanup();
  });

  it("keeps subscribe, get(store), and field(...) stores in sync and isolates featureStore clamping", async () => {
    const { store } = await createOpenedHarness();
    const state = store.state;

    let branchRuns = 0;
    let activeTabRuns = 0;
    let latestTab = "";
    const observedStoreTabs: string[] = [];
    const unsubscribe = store.subscribe((snapshot) => {
      observedStoreTabs.push(snapshot.activeTab);
    });

    const cleanup = $effect.root(() => {
      const count = $derived.by(() => {
        branchRuns += 1;
        return state.branches.length;
      });
      const tab = $derived.by(() => {
        activeTabRuns += 1;
        return state.activeTab;
      });
      $effect(() => {
        void count;
      });
      $effect(() => {
        latestTab = tab;
      });
    });

    flushSync();
    expect(branchRuns).toBe(1);
    expect(activeTabRuns).toBe(1);
    expect(get(store).branches).toBe(state.branches);
    expect(get(store.branches)).toBe(state.branches);

    store.setActiveTab("history");
    flushSync();
    expect(state.activeTab).toBe("history");
    expect(get(store).activeTab).toBe("history");
    expect(observedStoreTabs.at(-1)).toBe("history");
    expect(latestTab).toBe("history");
    expect(activeTabRuns).toBe(2);
    expect(branchRuns).toBe(1);

    // Disabling the history view clamps activeTab back to "work" without waking branches.
    featureWritable.set({ ...mockFeatureState, disabled: ["view:history"] });
    flushSync();
    expect(state.activeTab).toBe("work");
    expect(get(store).activeTab).toBe("work");
    expect(observedStoreTabs.at(-1)).toBe("work");
    expect(latestTab).toBe("work");
    expect(activeTabRuns).toBe(3);
    expect(branchRuns).toBe(1);

    unsubscribe();
    cleanup();
  });
});

describe("Migrated component $derived pipelines skip unrelated repoStore publishes", () => {
  it("BranchList: skips groupBranches, counts, and workAdd/workDel on unrelated publishes", async () => {
    const { store, setBranches, setStatuses } = await createOpenedHarness();
    const state = store.state;
    const pinned = new Set<string>();

    let groupRuns = 0;
    let countRuns = 0;
    let workRuns = 0;

    const cleanup = $effect.root(() => {
      const groupedSections = $derived.by(() => {
        groupRuns += 1;
        return groupBranches(state.branches, state.tags, pinned);
      });
      const localCount = $derived.by(() => {
        countRuns += 1;
        return state.branches.filter((b) => !b.is_remote).length;
      });
      const workAdd = $derived.by(() => {
        workRuns += 1;
        return state.statuses.reduce((n, s) => n + (s.additions || 0), 0);
      });

      $effect(() => {
        void groupedSections;
        void localCount;
        void workAdd;
      });
    });

    flushSync();
    expect(groupRuns).toBe(1);
    expect(countRuns).toBe(1);
    expect(workRuns).toBe(1);

    // Unrelated publishes: file selection, error, view tab, terminal dock.
    store.selectFilePath("src/a.ts");
    store.setError("transient");
    store.setError(null);
    store.setActiveTab("history");
    store.toggleTerminal();
    flushSync();

    expect(groupRuns).toBe(1);
    expect(countRuns).toBe(1);
    expect(workRuns).toBe(1);

    // Status poll changes statuses only: wakes workAdd, NOT groupBranches or localCount.
    setStatuses([makeStatus("src/a.ts", 10, 1), makeStatus("src/b.ts", 3, 0)]);
    await store.refresh("/r/alpha", "status");
    flushSync();

    expect(workRuns).toBe(2);
    expect(groupRuns).toBe(1);
    expect(countRuns).toBe(1);

    // Branch refresh changes branches: wakes groupBranches and localCount, NOT workAdd.
    setBranches([makeBranch("main", { is_current: true }), makeBranch("feat/a"), makeBranch("feat/b")]);
    await store.refresh("/r/alpha", "branches");
    flushSync();

    expect(groupRuns).toBe(2);
    expect(countRuns).toBe(2);
    expect(workRuns).toBe(2);

    cleanup();
  });

  it("CommitTable & CommitGraphRail: skips buildRefsByCommit on unrelated publishes", async () => {
    const { store, setTags, setStatuses } = await createOpenedHarness();
    const state = store.state;
    const refs = [{ name: "main", commit_id: "c1", kind: "local" as const, is_head: true }];

    let refsRuns = 0;

    const cleanup = $effect.root(() => {
      const refsByCommit = $derived.by(() => {
        refsRuns += 1;
        return buildRefsByCommit(refs, state.tags);
      });
      $effect(() => {
        void refsByCommit;
      });
    });

    flushSync();
    expect(refsRuns).toBe(1);

    // Unrelated publishes and status polls do not rebuild refsByCommit.
    store.selectFilePath("src/a.ts");
    store.setError("boom");
    store.setError(null);
    setStatuses([makeStatus("src/a.ts", 9, 0)]);
    await store.refresh("/r/alpha", "status");
    flushSync();
    expect(refsRuns).toBe(1);

    // Tag update (metadata facet) rebuilds refsByCommit once.
    setTags([makeTag("v1.0.0", "c1"), makeTag("v1.1.0", "c2")]);
    await store.refresh("/r/alpha", "metadata");
    flushSync();
    expect(refsRuns).toBe(2);

    cleanup();
  });

  it("TaskBoard: skips openTabRefs, sortNavigatorRepositories, and tabGroups on unrelated publishes", async () => {
    const { store, setBranches } = await createOpenedHarness();
    const state = store.state;
    const pathOpts = { caseInsensitive: true };
    const repos = [
      { id: "r1", name: "alpha", identity_key: "local:/r/alpha", created_at: "2026-01-01", updated_at: "2026-01-01" },
      { id: "r2", name: "beta", identity_key: "local:/r/beta", created_at: "2026-01-01", updated_at: "2026-01-01" },
    ];

    let openTabRefRuns = 0;
    let sortRuns = 0;
    let groupRuns = 0;

    const cleanup = $effect.root(() => {
      const openTabRefs = $derived.by(() => {
        openTabRefRuns += 1;
        return state.openTabs.map((tab) => ({ path: tab.path, label: tab.label }));
      });
      const orderedRepositories = $derived.by(() => {
        sortRuns += 1;
        return sortNavigatorRepositories(repos as never, "open", openTabRefs, pathOpts);
      });
      const importableGroups = $derived.by(() => {
        groupRuns += 1;
        return tabGroups(state.openTabs, state.groupColors);
      });
      $effect(() => {
        void orderedRepositories;
        void importableGroups;
      });
    });

    flushSync();
    expect(openTabRefRuns).toBe(1);
    expect(sortRuns).toBe(1);
    expect(groupRuns).toBe(1);

    // Unrelated publishes that leave openTabs and groupColors unchanged.
    store.selectFilePath("src/a.ts");
    store.setActiveTab("history");
    store.toggleTerminal();
    setBranches([makeBranch("main", { is_current: true }), makeBranch("feat/c")]);
    await store.refresh("/r/alpha", "branches");
    flushSync();

    expect(openTabRefRuns).toBe(1);
    expect(sortRuns).toBe(1);
    expect(groupRuns).toBe(1);

    // Opening a second tab changes openTabs and recomputes the TaskBoard derivations.
    await store.openRepo("/r/beta");
    flushSync();

    expect(openTabRefRuns).toBeGreaterThan(1);
    expect(sortRuns).toBeGreaterThan(1);
    expect(groupRuns).toBeGreaterThan(1);

    cleanup();
  });

  it("migrated component sources read migrated derivations from repoState without $repoStore property reads", () => {
    const componentsDir = resolve(import.meta.dirname, "../../components");
    const cases: Array<{ file: string; expectedExpressions: string[] }> = [
      {
        file: "BranchList.svelte",
        expectedExpressions: [
          "groupBranches(repoState.branches, repoState.tags, pinnedNames)",
          "repoState.statuses.reduce(",
        ],
      },
      {
        file: "CommitTable.svelte",
        expectedExpressions: [
          "buildRefsByCommit($graphStore.refs, repoState.tags)",
        ],
      },
      {
        file: "CommitGraphRail.svelte",
        expectedExpressions: [
          "buildRefsByCommit($graphStore.refs, repoState.tags)",
          "workingTreeCount={repoState.statuses.length}",
        ],
      },
      {
        file: "TaskBoard.svelte",
        expectedExpressions: [
          "repoState.openTabs.map(",
          "tabGroups(repoState.openTabs, repoState.groupColors)",
        ],
      },
    ];

    for (const { file, expectedExpressions } of cases) {
      const source = readFileSync(resolve(componentsDir, file), "utf8");
      expect(source, `${file} must not read $repoStore.*`).not.toMatch(/\$repoStore\./);
      for (const expr of expectedExpressions) {
        expect(source, `${file} should contain ${expr}`).toContain(expr);
      }
    }
  });
});
