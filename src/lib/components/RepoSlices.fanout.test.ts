import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { derived, get, type Readable } from "svelte/store";
import { describe, expect, it } from "vitest";
import { groupBranches } from "../branches/groupBranches";
import { buildRefsByCommit } from "../graph/graphDecorations";
import { memoryStorage } from "../repos/persist";
import { tabGroups } from "../workbench/workspaceImport";
import { createRepoStore, type BranchInfo, type FileStatus, type InvokeFn, type TagInfo } from "../stores/repoStore";

/**
 * Fanout regression tests for the `repoStore` field slice stores (`statuses`,
 * `branches`, `tags`, `openTabs`, `groupColors`) and the four components that
 * subscribe to them (`BranchList`, `CommitTable`, `CommitGraphRail`,
 * `TaskBoard`).
 *
 * Modeled on `StatusBar.fanout.test.ts`: vitest resolves Svelte's server build
 * where `$derived` is plain, so we verify (1) each component's source binds the
 * slice stores instead of reading `$repoStore` arrays directly, and (2) on a
 * real `createRepoStore`, unrelated publishes emit zero notifications and run
 * zero downstream derivations while actual slice mutations notify immediately.
 */
const COMPONENTS_DIR = dirname(fileURLToPath(import.meta.url));
const readComponent = (name: string) => readFileSync(join(COMPONENTS_DIR, name), "utf8");

function boundFieldStores(source: string): Record<string, string> {
  const bound: Record<string, string> = {};
  for (const match of source.matchAll(/const\s+(\w+)\s*=\s*repoStore\.(\w+)\s*;/g)) {
    bound[match[2]] = match[1];
  }
  return bound;
}

const makeStatus = (path: string, staged = false): FileStatus => ({
  path,
  status_code: "M",
  is_staged: staged,
  is_conflicted: false,
  additions: 2,
  deletions: 1,
});

const makeBranch = (name: string, isCurrent = false): BranchInfo => ({
  name,
  is_current: isCurrent,
  is_remote: false,
  is_default: name === "main",
  is_gone: false,
  tip_commit_id: `tip-${name}`,
  last_commit_timestamp: 1_700_000_000,
  last_author: "dev",
  last_summary: "commit",
  ahead_count: 0,
  behind_count: 0,
  commits_ahead_of_base: 0,
  commits_behind_base: 0,
  additions: 0,
  deletions: 0,
  files_changed: 0,
});

const makeTag = (name: string, commitId = "abc123"): TagInfo => ({
  name,
  commit_id: commitId,
  message: null,
  commits_ahead_of_base: 0,
  commits_behind_base: 0,
  compared_to: null,
});

function createTestStore() {
  let statuses: FileStatus[] = [makeStatus("a.ts")];
  let branches: BranchInfo[] = [makeBranch("main", true)];
  let tags: TagInfo[] = [makeTag("v1.0.0")];

  const invoke: InvokeFn = async (cmd, args) => {
    const repoPath = String(args?.repoPath ?? "");
    switch (cmd) {
      case "cmd_resolve_repo":
        return { path: repoPath, name: repoPath.split("/").pop() ?? "r", is_bare: false } as never;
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
      case "cmd_get_commit_diff":
        return { hunks: [], binary: false, truncated: false } as never;
      case "cmd_watch_repo":
        return repoPath as never;
      case "cmd_unwatch_repo":
      case "cmd_note_tab_activated":
      case "cmd_set_recent_menu":
        return undefined as never;
      default:
        throw new Error(`unexpected command ${cmd}`);
    }
  };

  const store = createRepoStore({
    invoke,
    storage: memoryStorage(),
    caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
  });

  return {
    store,
    setStatuses: (next: FileStatus[]) => { statuses = next; },
    setBranches: (next: BranchInfo[]) => { branches = next; },
    setTags: (next: TagInfo[]) => { tags = next; },
  };
}

describe("BranchList, CommitTable, CommitGraphRail, and TaskBoard bind field slice stores", () => {
  it("BranchList subscribes to statuses, branches, and tags field stores", () => {
    const source = readComponent("BranchList.svelte");
    const bound = boundFieldStores(source);
    expect(bound.statuses).toBeDefined();
    expect(bound.branches).toBeDefined();
    expect(bound.tags).toBeDefined();
    expect(source).not.toMatch(/\$repoStore\.(?:statuses|branches|tags)\b/);
  });

  it("CommitTable subscribes to tags field store for refsByCommit", () => {
    const source = readComponent("CommitTable.svelte");
    const bound = boundFieldStores(source);
    expect(bound.tags).toBeDefined();
    expect(source).not.toMatch(/\$repoStore\.tags\b/);
    expect(source).toMatch(new RegExp(`buildRefsByCommit\\(\\$graphStore\\.refs,\\s*\\$${bound.tags}\\)`));
  });

  it("CommitGraphRail subscribes to tags field store for refsByCommit", () => {
    const source = readComponent("CommitGraphRail.svelte");
    const bound = boundFieldStores(source);
    expect(bound.tags).toBeDefined();
    expect(source).not.toMatch(/\$repoStore\.tags\b/);
    expect(source).toMatch(new RegExp(`buildRefsByCommit\\(\\$graphStore\\.refs,\\s*\\$${bound.tags}\\)`));
  });

  it("TaskBoard subscribes to openTabs and groupColors field stores", () => {
    const source = readComponent("TaskBoard.svelte");
    const bound = boundFieldStores(source);
    expect(bound.openTabs).toBeDefined();
    expect(bound.groupColors).toBeDefined();
    expect(source).not.toMatch(/\$repoStore\.(?:openTabs|groupColors)\b/);
  });
});

describe("repoStore slice stores suppress fanout on unrelated publishes", () => {
  it("tags and groupColors retain reference identity when no repository is open", () => {
    const { store } = createTestStore();
    // Establish the first projected state with no repo open.
    store.setError("first");
    const emptyTags = get(store.tags);
    const emptyGroupColors = get(store.groupColors);
    expect(emptyTags).toEqual([]);
    expect(emptyGroupColors).toEqual([]);

    let tagNotifies = 0;
    let colorNotifies = 0;
    let firstTag = true;
    let firstColor = true;
    const stopTags = store.tags.subscribe(() => {
      if (firstTag) firstTag = false;
      else tagNotifies += 1;
    });
    const stopColors = store.groupColors.subscribe(() => {
      if (firstColor) firstColor = false;
      else colorNotifies += 1;
    });

    store.setError("second");
    store.setError(null);
    store.setError("third");

    expect(tagNotifies).toBe(0);
    expect(colorNotifies).toBe(0);
    expect(Object.is(get(store.tags), emptyTags)).toBe(true);
    expect(Object.is(get(store.groupColors), emptyGroupColors)).toBe(true);

    stopTags();
    stopColors();
  });

  it("does not notify branches, tags, openTabs, or groupColors on selection, error, or no-op status polls, and notifies when each slice changes", async () => {
    const { store, setStatuses, setBranches, setTags } = createTestStore();
    await store.openRepo("/r/slices");

    const sliceNames = ["statuses", "branches", "tags", "openTabs", "groupColors"] as const;
    const stores = store as unknown as Record<(typeof sliceNames)[number], Readable<unknown>>;
    const notified: Record<string, number> = {};
    const stops = sliceNames.map((name) => {
      expect(stores[name], `repoStore.${name} must exist`).toBeDefined();
      let first = true;
      notified[name] = 0;
      return stores[name].subscribe(() => {
        if (first) first = false;
        else notified[name] += 1;
      });
    });

    let groupBranchesRuns = 0;
    let buildRefsRuns = 0;
    let tabGroupsRuns = 0;

    const stopGroupBranches = derived([store.branches, store.tags], ([branches, tags]) => {
      groupBranchesRuns += 1;
      return groupBranches(branches, tags, new Set());
    }).subscribe(() => {});

    const stopRefs = derived(store.tags, (tags) => {
      buildRefsRuns += 1;
      return buildRefsByCommit([], tags);
    }).subscribe(() => {});

    const stopTabGroups = derived([store.openTabs, store.groupColors], ([openTabs, groupColors]) => {
      tabGroupsRuns += 1;
      return tabGroups(openTabs, groupColors);
    }).subscribe(() => {});

    groupBranchesRuns = 0;
    buildRefsRuns = 0;
    tabGroupsRuns = 0;

    // Unrelated selection publishes: file selection and commit selection wake none of the slices.
    store.selectFilePath("a.ts");
    store.selectFilePath("b.ts");
    await store.selectCommitDiff("abc123");

    expect(notified).toEqual({
      statuses: 0,
      branches: 0,
      tags: 0,
      openTabs: 0,
      groupColors: 0,
    });
    expect(groupBranchesRuns).toBe(0);
    expect(buildRefsRuns).toBe(0);
    expect(tabGroupsRuns).toBe(0);

    // Error toggles update OpenRepoTab.error for the tab strip badge, but never wake
    // statuses, branches, tags, or groupColors.
    store.setError("boom");
    store.setError(null);

    expect(notified.statuses).toBe(0);
    expect(notified.branches).toBe(0);
    expect(notified.tags).toBe(0);
    expect(notified.groupColors).toBe(0);
    expect(groupBranchesRuns).toBe(0);
    expect(buildRefsRuns).toBe(0);

    // Status poll with unchanged statuses: zero notifications across all slices.
    await store.refresh("/r/slices", "status");
    expect(notified.branches).toBe(0);
    expect(notified.tags).toBe(0);
    expect(notified.groupColors).toBe(0);
    expect(groupBranchesRuns).toBe(0);
    expect(buildRefsRuns).toBe(0);

    // Status poll with changed statuses: wakes statuses, never branches/tags/groupColors.
    setStatuses([makeStatus("a.ts"), makeStatus("b.ts")]);
    await store.refresh("/r/slices", "status");
    expect(notified.statuses).toBeGreaterThanOrEqual(1);
    expect(notified.branches).toBe(0);
    expect(notified.tags).toBe(0);
    expect(notified.groupColors).toBe(0);
    expect(groupBranchesRuns).toBe(0);
    expect(buildRefsRuns).toBe(0);

    // Branch change: wakes branches and groupBranches only, not tags or buildRefsByCommit.
    setBranches([makeBranch("main", true), makeBranch("feat/slices")]);
    await store.refresh("/r/slices", "branches");
    expect(notified.branches).toBe(1);
    expect(groupBranchesRuns).toBe(1);
    expect(notified.tags).toBe(0);
    expect(buildRefsRuns).toBe(0);

    // Tag change: wakes tags, groupBranches, and buildRefsByCommit.
    setTags([makeTag("v1.0.0"), makeTag("v2.0.0", "def456")]);
    await store.refresh("/r/slices", "metadata");
    expect(notified.tags).toBe(1);
    expect(groupBranchesRuns).toBe(2);
    expect(buildRefsRuns).toBe(1);
    expect(get(store.tags)).toHaveLength(2);

    // openTabs change: opening a second repo notifies openTabs and re-runs tabGroups.
    const openTabsBefore = notified.openTabs;
    const tabGroupsBefore = tabGroupsRuns;
    await store.openRepo("/r/slices-2");
    expect(notified.openTabs).toBeGreaterThan(openTabsBefore);
    expect(tabGroupsRuns).toBeGreaterThan(tabGroupsBefore);

    // groupColors change: grouping a tab and coloring the group notifies groupColors and tabGroups.
    const activeTabId = get(store).activeTabId!;
    store.setTabGroup(activeTabId, "core");
    const colorsBefore = notified.groupColors;
    const tabGroupsBeforeColor = tabGroupsRuns;
    store.setGroupColor("core", "teal");
    expect(notified.groupColors).toBe(colorsBefore + 1);
    expect(tabGroupsRuns).toBe(tabGroupsBeforeColor + 1);
    expect(get(store.groupColors)).toEqual([{ group: "core", color: "teal" }]);

    stopGroupBranches();
    stopRefs();
    stopTabGroups();
    for (const stop of stops) stop();
  });
});
