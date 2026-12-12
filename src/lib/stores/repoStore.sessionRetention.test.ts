import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { createRepoStore, type InvokeFn } from "./repoStore";
import type { DiffPayload } from "../repos/storeTypes";

function makeInvoke(
  overrides: Partial<Record<string, (args: Record<string, unknown>) => unknown>> = {},
) {
  const calls: Array<{ cmd: string; args: Record<string, unknown> }> = [];
  const invoke = vi.fn(async (cmd: string, args: Record<string, unknown> = {}) => {
    calls.push({ cmd, args });
    if (overrides[cmd]) return overrides[cmd]!(args);
    const repoPath = typeof args.repoPath === "string" ? args.repoPath : "/repo";
    switch (cmd) {
      case "cmd_resolve_repo":
        return {
          path: repoPath,
          name: repoPath.split("/").pop() ?? "repo",
          is_bare: false,
          common_dir: `${repoPath}/.git`,
        };
      case "cmd_get_status":
        return [
          {
            path: "src/app.ts",
            status_code: "M",
            is_staged: false,
            is_conflicted: false,
            additions: 12,
            deletions: 3,
          },
        ];
      case "cmd_list_branches":
        return [
          {
            name: "main",
            is_current: true,
            is_default: true,
            is_remote: false,
            remote_name: null,
            tip_commit_id: "abc123",
            ahead_count: 2,
            behind_count: 1,
          },
        ];
      case "cmd_list_tags":
        return { tags: [{ name: "v1.0.0", commit_id: "abc123" }], truncated: false };
      case "cmd_repo_operation":
        return null;
      case "cmd_stash_list":
        return {
          entries: [
            {
              index: 0,
              oid: "deadbeef01",
              selector: "stash@{0}",
              subject: "WIP on main",
              message: "wip",
              branch: "main",
              timestamp: 1_700_000_000,
            },
          ],
          truncated: false,
        };
      case "cmd_last_fetch_at":
        return 1_700_000_000_000;
      case "cmd_branch_stats":
        return { stats: [], remaining: 0, compared_to: "main" };
      case "cmd_watch_repo":
      case "cmd_unwatch_repo":
      case "cmd_set_recent_menu":
      case "cmd_note_tab_activated":
        return null;
      case "cmd_get_file_diff":
        return {
          text: `diff --git a/${String(args.filePath)} b/${String(args.filePath)}\n+changed in ${repoPath}`,
          truncated: true,
          truncation_reason: "larger than budget",
        } satisfies DiffPayload;
      case "cmd_get_commit_diff":
        return {
          text: `commit diff ${String(args.commitId)}`,
          truncated: false,
          truncation_reason: null,
        } satisfies DiffPayload;
      case "cmd_get_commit_file_diff":
        return {
          text: `commit file diff ${String(args.commitId)}:${String(args.filePath)}`,
          truncated: false,
          truncation_reason: null,
        } satisfies DiffPayload;
      case "cmd_get_range_diff":
        return {
          text: `range diff ${String(args.from)}..${String(args.to)}`,
          truncated: false,
          truncation_reason: null,
        } satisfies DiffPayload;
      case "cmd_get_compare_diff":
        return {
          text: `compare diff ${String(args.from)}..${String(args.to)}:${String(args.filePath ?? "")}`,
          truncated: false,
          truncation_reason: null,
        } satisfies DiffPayload;
      default:
        return null;
    }
  });
  return { invoke: invoke as unknown as InvokeFn, spy: invoke, calls };
}

function makeDeps(invoke: InvokeFn, sessionCacheLimit = 3) {
  return {
    invoke,
    storage: null,
    caseInsensitive: false,
    sessionCacheLimit,
    graph: {
      showRepo: vi.fn(),
      loadGraph: vi.fn(async () => {}),
      evict: vi.fn(),
    },
    filter: {
      subscribe: () => () => {},
      setSearch: vi.fn(),
      selectBranch: vi.fn(),
      clear: vi.fn(),
    },
    terminals: {
      countFor: () => 0,
      hostedFor: () => 0,
    },
  };
}

describe("repoStore LRU session retention and idle shedding", () => {
  it("trims the least recently used background sessions when opening and switching past the budget", async () => {
    const { invoke } = makeInvoke();
    const store = createRepoStore(makeDeps(invoke, 2));

    await store.openRepo("/work/repo-a");
    await store.openRepo("/work/repo-b");
    expect(store.retainedSessions()).toBe(2);

    // Opening a 3rd repo trims the oldest background session (/work/repo-a).
    await store.openRepo("/work/repo-c");
    expect(store.retainedSessions()).toBe(2);

    const stateAfterC = get(store);
    const tabA = stateAfterC.openTabs.find((t) => t.path === "/work/repo-a")!;
    const tabB = stateAfterC.openTabs.find((t) => t.path === "/work/repo-b")!;
    const tabC = stateAfterC.openTabs.find((t) => t.path === "/work/repo-c")!;

    expect(tabA.countsKnown).toBe(false);
    expect(tabB.countsKnown).toBe(true);
    expect(tabC.countsKnown).toBe(true);

    const factsAfterC = store.repoFacts();
    expect(factsAfterC.find((f) => f.path === "/work/repo-a")?.hydrated).toBe(false);
    expect(factsAfterC.find((f) => f.path === "/work/repo-b")?.hydrated).toBe(true);
    expect(factsAfterC.find((f) => f.path === "/work/repo-c")?.hydrated).toBe(true);

    // Visiting B promotes B above C; then visiting A trims C (the LRU session), keeping B and A warm.
    await store.activateTab(tabB.id);
    expect(store.retainedSessions()).toBe(2);
    await store.activateTab(tabA.id);
    expect(store.retainedSessions()).toBe(2);

    const stateAfterA = get(store);
    expect(stateAfterA.openTabs.find((t) => t.path === "/work/repo-a")?.countsKnown).toBe(true);
    expect(stateAfterA.openTabs.find((t) => t.path === "/work/repo-b")?.countsKnown).toBe(true);
    expect(stateAfterA.openTabs.find((t) => t.path === "/work/repo-c")?.countsKnown).toBe(false);
  });

  it("preserves UI state, commit drafts, and diff selection pointers across trimming and reloads diff asynchronously", async () => {
    const { invoke, calls } = makeInvoke();
    const store = createRepoStore(makeDeps(invoke, 2));

    await store.openRepo("/work/repo-a");
    const tabAId = get(store).activeTabId!;

    // Populate UI state, commit draft, and file diff selection on repo-a.
    store.setActiveTab("code");
    store.setViewSection("history", "graph");
    store.setHistoryList("moves");
    store.setTerminalOpen(true);
    store.setAmending(true);
    store.setIgnoreWhitespace(true);
    store.commitDraft.set("feat: keep this draft intact");
    await store.selectFileDiff("src/app.ts", true);
    // Return to "code" view after selectFileDiff moved to history/diff.
    store.setActiveTab("code");

    expect(get(store).selectedDiff).toContain("src/app.ts");
    expect(get(store).selectedDiffTruncated).toBe(true);

    // Open two more tabs so repo-a is trimmed.
    await store.openRepo("/work/repo-b");
    await store.openRepo("/work/repo-c");

    expect(get(store).openTabs.find((t) => t.id === tabAId)?.countsKnown).toBe(false);
    expect(store.repoFacts().find((f) => f.path === "/work/repo-a")?.hydrated).toBe(false);
    // Commit draft must remain intact.
    expect(store.commitDraft.read(tabAId)).toBe("feat: keep this draft intact");

    calls.length = 0;

    // Return to repo-a: should rehydrate snapshot and refetch selectedDiff without changing activeTab/viewSections.
    await store.activateTab(tabAId);
    await vi.waitFor(() => {
      expect(get(store).selectedDiff).toContain("src/app.ts");
    });

    const restored = get(store);
    expect(restored.activeTab).toBe("code");
    expect(restored.viewSections.history).toBe("diff");
    expect(restored.historyList).toBe("moves");
    expect(restored.terminalOpen).toBe(true);
    expect(restored.isAmending).toBe(true);
    expect(restored.selectedFilePath).toBe("src/app.ts");
    expect(restored.selectedIsStaged).toBe(true);
    expect(restored.selectedIgnoreWhitespace).toBe(true);
    expect(restored.selectionKind).toBe("file");
    expect(restored.statuses.length).toBeGreaterThan(0);
    expect(restored.branches.length).toBeGreaterThan(0);
    expect(restored.tags.length).toBeGreaterThan(0);
    expect(restored.stashEntries.length).toBeGreaterThan(0);
    expect(store.commitDraft.read(tabAId)).toBe("feat: keep this draft intact");

    // Verify cmd_get_status and cmd_get_file_diff were invoked with preserved flags.
    expect(calls.some((c) => c.cmd === "cmd_get_status" && c.args.repoPath === "/work/repo-a")).toBe(true);
    expect(
      calls.some(
        (c) =>
          c.cmd === "cmd_get_file_diff" &&
          c.args.repoPath === "/work/repo-a" &&
          c.args.filePath === "src/app.ts" &&
          c.args.isStaged === true &&
          c.args.ignoreWhitespace === true,
      ),
    ).toBe(true);
  });

  it("refetches commit, commit-file, range, and compare diff selections after trimming", async () => {
    const { invoke, calls } = makeInvoke();
    const store = createRepoStore(makeDeps(invoke, 1));

    await store.openRepo("/work/repo-commit");
    const commitTabId = get(store).activeTabId!;
    await store.selectCommitDiff("deadbeef");
    expect(get(store).selectedDiff).toBe("commit diff deadbeef");

    await store.openRepo("/work/repo-commit-file");
    const commitFileTabId = get(store).activeTabId!;
    await store.selectCommitFileDiff("cafebabe", "README.md");
    expect(get(store).selectedDiff).toBe("commit file diff cafebabe:README.md");

    await store.openRepo("/work/repo-range");
    const rangeTabId = get(store).activeTabId!;
    await store.selectRangeDiff("v1", "v2");
    expect(get(store).selectedDiff).toBe("range diff v1..v2");

    await store.openRepo("/work/repo-compare");
    const compareTabId = get(store).activeTabId!;
    await store.selectCompareFileDiff("main", "feature", "src/index.ts");
    expect(get(store).selectedDiff).toBe("compare diff main..feature:src/index.ts");

    // Switch away to trim compare tab as well.
    await store.openRepo("/work/repo-other");
    calls.length = 0;

    await store.activateTab(commitTabId);
    await vi.waitFor(() => expect(get(store).selectedDiff).toBe("commit diff deadbeef"));

    await store.activateTab(commitFileTabId);
    await vi.waitFor(() =>
      expect(get(store).selectedDiff).toBe("commit file diff cafebabe:README.md"),
    );

    await store.activateTab(rangeTabId);
    await vi.waitFor(() => expect(get(store).selectedDiff).toBe("range diff v1..v2"));

    await store.activateTab(compareTabId);
    await vi.waitFor(() =>
      expect(get(store).selectedDiff).toBe("compare diff main..feature:src/index.ts"),
    );
  });

  it("supports soft shed (limit 1), deep shed (shedAllPayloads), and resume (rehydrateActive)", async () => {
    const { invoke } = makeInvoke();
    const store = createRepoStore(makeDeps(invoke, 4));

    await store.openRepo("/work/repo-a");
    await store.openRepo("/work/repo-b");
    await store.openRepo("/work/repo-c");
    const activeId = get(store).activeTabId!;
    await store.selectFileDiff("src/app.ts", false);
    store.commitDraft.set("wip commit message");

    expect(store.retainedSessions()).toBe(3);

    // Soft shed: set limit to 1 -> only active tab stays hydrated, all background tabs trimmed.
    store.setSessionCacheLimit(1);
    expect(store.sessionCacheLimit()).toBe(1);
    expect(store.retainedSessions()).toBe(1);
    expect(get(store).openTabs.find((t) => t.path === "/work/repo-a")?.countsKnown).toBe(false);
    expect(get(store).openTabs.find((t) => t.path === "/work/repo-b")?.countsKnown).toBe(false);
    expect(get(store).openTabs.find((t) => t.path === "/work/repo-c")?.countsKnown).toBe(true);
    expect(get(store).selectedDiff).toContain("src/app.ts");

    // Deep shed: clears heavy payloads on ALL sessions including the active tab.
    const shedCount = store.shedAllPayloads();
    expect(shedCount).toBe(1);
    expect(store.retainedSessions()).toBe(0);
    expect(get(store).selectedDiff).toBeNull();
    expect(get(store).selectedDiffTruncated).toBe(false);
    expect(get(store).selectedDiffTruncationReason).toBeNull();
    expect(get(store).statuses).toEqual([]);
    expect(get(store).branches).toEqual([]);
    expect(get(store).tags).toEqual([]);
    expect(get(store).stashEntries).toEqual([]);
    expect(get(store).selectedFilePath).toBe("src/app.ts");
    expect(get(store).openTabs.find((t) => t.id === activeId)?.countsKnown).toBe(false);
    expect(store.repoFacts().find((f) => f.path === "/work/repo-c")?.hydrated).toBe(false);
    expect(store.commitDraft.read(activeId)).toBe("wip commit message");

    // Resume: restore profile limit and rehydrate active tab + diff cleanly.
    store.setSessionCacheLimit(4);
    await store.rehydrateActive();

    expect(store.sessionCacheLimit()).toBe(4);
    expect(store.retainedSessions()).toBe(1);
    expect(get(store).openTabs.find((t) => t.id === activeId)?.countsKnown).toBe(true);
    expect(get(store).statuses.length).toBeGreaterThan(0);
    expect(get(store).branches.length).toBeGreaterThan(0);
    expect(get(store).selectedDiff).toContain("src/app.ts");
    expect(store.commitDraft.read(activeId)).toBe("wip commit message");
  });

  it("ignores non-finite session cache limits and clamps values below 1 to 1", async () => {
    const { invoke } = makeInvoke();
    const store = createRepoStore(makeDeps(invoke, 4));
    store.setSessionCacheLimit(Number.NaN);
    store.setSessionCacheLimit(Number.POSITIVE_INFINITY);
    expect(store.sessionCacheLimit()).toBe(4);

    store.setSessionCacheLimit(0);
    expect(store.sessionCacheLimit()).toBe(1);

    store.setSessionCacheLimit(3.9);
    expect(store.sessionCacheLimit()).toBe(3);
  });

  it("does not invoke cmd_get_file_diff when reactivating a tab that only selected a file path without loading a diff", async () => {
    const { invoke, calls } = makeInvoke();
    const store = createRepoStore(makeDeps(invoke, 2));

    await store.openRepo("/work/repo-a");
    const tabAId = get(store).activeTabId!;
    store.selectFilePath("A.md");
    expect(get(store).selectedFilePath).toBe("A.md");
    expect(get(store).selectedDiff).toBeNull();

    await store.openRepo("/work/repo-b");
    calls.length = 0;

    // Switching back while still warm must not fetch a diff.
    await store.activateTab(tabAId);
    expect(calls.some((c) => c.cmd === "cmd_get_file_diff")).toBe(false);

    // Even after trimming or deep shedding, returning to a tab that never loaded
    // a diff must not spuriously invoke cmd_get_file_diff.
    store.shedAllPayloads();
    calls.length = 0;
    await store.rehydrateActive();
    expect(calls.some((c) => c.cmd === "cmd_get_file_diff")).toBe(false);
    expect(get(store).selectedFilePath).toBe("A.md");
    expect(get(store).selectedDiff).toBeNull();
  });

  it("retains lightweight dirty, sync, and fetchedAt tab metadata when background payloads are trimmed", async () => {
    const { invoke } = makeInvoke();
    const store = createRepoStore(makeDeps(invoke, 1));

    await store.openRepo("/work/repo-a");
    const beforeTrim = get(store).openTabs.find((t) => t.path === "/work/repo-a")!;
    expect(beforeTrim.countsKnown).toBe(true);
    expect(beforeTrim.isDirty).toBe(true);
    expect(beforeTrim.sync).toEqual({ ahead: 2, behind: 1 });
    expect(beforeTrim.fetchedAt).toBe(1_700_000_000_000);

    // Opening repo-b with limit 1 trims repo-a's heavy payloads.
    await store.openRepo("/work/repo-b");
    const afterTrim = get(store).openTabs.find((t) => t.path === "/work/repo-a")!;
    expect(afterTrim.countsKnown).toBe(false);
    expect(afterTrim.changedCount).toBe(0);
    expect(afterTrim.isDirty).toBe(true);
    expect(afterTrim.sync).toEqual({ ahead: 2, behind: 1 });
    expect(afterTrim.fetchedAt).toBe(1_700_000_000_000);
  });
});
