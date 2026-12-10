import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import type { BranchInfo, TagInfo } from "../branches/types";
import type { StashEntry } from "../repos/stash";
import { createRepoStore, type FileStatus } from "./repoStore";

interface RepoFixture {
  statuses: FileStatus[];
  branches: BranchInfo[];
  tags: TagInfo[];
  stashes: StashEntry[];
  diffs: Record<string, string>;
}

function makeBranch(name: string, ahead = 0, behind = 0): BranchInfo {
  return {
    name,
    is_current: true,
    is_remote: false,
    remote_name: null,
    tip_commit_id: `tip-${name}`,
    ahead_count: ahead,
    behind_count: behind,
    is_default: name === "main",
    is_gone: false,
    last_commit_timestamp: 1_700_000_000,
    last_author: "dev",
    last_summary: "commit",
    commits_ahead_of_base: 0,
  } as BranchInfo;
}

function makeHarness(repos: Record<string, RepoFixture>) {
  const calls: Array<{ cmd: string; args: Record<string, unknown> }> = [];
  const deferredDiffs: Array<{
    cmd: string;
    args: Record<string, unknown>;
    resolve: (text: string) => void;
  }> = [];
  let holdDiffs = false;
  let holdCommit: (() => void) | null = null;
  let notifyCommitStarted: (() => void) | null = null;
  let commitStarted = Promise.resolve();
  let blockCommit = false;

  const invoke = vi.fn(async (cmd: string, args: Record<string, unknown> = {}) => {
    calls.push({ cmd, args });
    const repoPath = String(args.repoPath ?? "");
    const fixture = repos[repoPath];
    switch (cmd) {
      case "cmd_resolve_repo":
        return {
          path: repoPath,
          name: repoPath.split("/").pop() ?? repoPath,
          is_bare: false,
          common_dir: `${repoPath}/.git`,
        };
      case "cmd_watch_repo":
      case "cmd_unwatch_repo":
      case "cmd_note_tab_activated":
      case "cmd_set_recent_menu":
        return null;
      case "cmd_get_status":
        return fixture?.statuses ?? [];
      case "cmd_list_branches":
        return fixture?.branches ?? [];
      case "cmd_list_tags":
        return { tags: fixture?.tags ?? [], truncated: false };
      case "cmd_repo_operation":
        return null;
      case "cmd_stash_list":
        return { entries: fixture?.stashes ?? [], truncated: false };
      case "cmd_last_fetch_at":
        return 1_700_000_000_000;
      case "cmd_branch_stats":
        return {
          compared_to: "main",
          updates: [],
          computed: 0,
          cached: 0,
          capped: false,
          compute_failures: 0,
        };
      case "cmd_get_file_diff":
      case "cmd_get_commit_diff":
      case "cmd_get_commit_file_diff":
      case "cmd_get_range_diff":
      case "cmd_get_compare_diff": {
        const key = `${cmd}:${String(args.filePath ?? args.commitId ?? `${args.from}..${args.to}`)}`;
        const text = fixture?.diffs[key] ?? `diff:${repoPath}:${key}`;
        if (holdDiffs) {
          return new Promise((resolve) => {
            deferredDiffs.push({
              cmd,
              args,
              resolve: (override) =>
                resolve({ text: override, truncated: false, truncation_reason: null }),
            });
          });
        }
        return { text, truncated: false, truncation_reason: null };
      }
      case "cmd_commit":
        if (blockCommit) {
          return new Promise((resolve) => {
            holdCommit = () => resolve({ output: "ok" });
            notifyCommitStarted?.();
            notifyCommitStarted = null;
          });
        }
        return { output: "ok" };
      default:
        return null;
    }
  });

  const store = createRepoStore({
    invoke: invoke as never,
    storage: null,
    caseInsensitive: false,
    graph: {
      showRepo: vi.fn(),
      loadGraph: vi.fn(async () => {}),
      evict: vi.fn(),
    },
    terminals: {
      countFor: () => 0,
      hostedFor: () => 0,
    },
  });

  return {
    store,
    calls,
    deferredDiffs,
    setHoldDiffs: (v: boolean) => {
      holdDiffs = v;
    },
    setBlockCommit: (v: boolean) => {
      blockCommit = v;
      if (v) {
        commitStarted = new Promise<void>((resolve) => {
          notifyCommitStarted = resolve;
        });
      }
    },
    waitForCommitStart: () => commitStarted,
    releaseCommit: () => {
      holdCommit?.();
      holdCommit = null;
    },
  };
}

describe("repoStore active-only heavy payloads and scalar tab summaries", () => {
  it("retains accurate tab-strip and Fleet summaries for background tabs while holding heavy payloads only for the active tab", async () => {
    const h = makeHarness({
      "/repo/alpha": {
        statuses: [
          {
            path: "a.ts",
            status_code: " M",
            is_staged: false,
            is_conflicted: false,
            additions: 12,
            deletions: 3,
          },
          {
            path: "conflict.ts",
            status_code: "UU",
            is_staged: false,
            is_conflicted: true,
            additions: 2,
            deletions: 1,
            warnings: ["numstat skipped"],
          },
        ],
        branches: [makeBranch("feat/alpha", 3, 1)],
        tags: [{ name: "v1.0.0", commit_id: "abc", commits_ahead_of_base: 0, commits_behind_base: 0 }],
        stashes: [
          {
            index: 0,
            oid: "deadbeef01",
            selector: "stash@{0}",
            subject: "wip",
            message: "WIP on feat/alpha",
            branch: "feat/alpha",
            timestamp: 1_700_000_001,
          },
          {
            index: 1,
            oid: "deadbeef02",
            selector: "stash@{1}",
            subject: "old",
            message: "old stash",
            branch: "feat/alpha",
            timestamp: 1_700_000_000,
          },
        ],
        diffs: { "cmd_get_file_diff:a.ts": "diff-alpha-a" },
      },
      "/repo/beta": {
        statuses: [
          {
            path: "b.ts",
            status_code: "M ",
            is_staged: true,
            is_conflicted: false,
            additions: 5,
            deletions: 0,
          },
        ],
        branches: [makeBranch("main", 0, 2)],
        tags: [],
        stashes: [],
        diffs: {},
      },
    });

    await h.store.openRepo("/repo/alpha");
    await h.store.selectFileDiff("a.ts", false);
    h.store.commitDraft.set("WIP alpha commit");
    expect(get(h.store).selectedDiff).toBe("diff-alpha-a");
    expect(get(h.store).statuses).toHaveLength(2);
    expect(get(h.store).stashEntries).toHaveLength(2);

    // Switch to beta (new tab)
    await h.store.openRepo("/repo/beta");
    const stateOnBeta = get(h.store);
    expect(stateOnBeta.currentPath).toBe("/repo/beta");
    expect(stateOnBeta.statuses.map((s) => s.path)).toEqual(["b.ts"]);
    expect(stateOnBeta.selectedDiff).toBeNull();

    // Alpha is now a background tab: its scalar indicators stay accurate in openTabs and repoFacts
    const alphaTab = stateOnBeta.openTabs.find((t) => t.path === "/repo/alpha")!;
    expect(alphaTab.isActive).toBe(false);
    expect(alphaTab.isDirty).toBe(true);
    expect(alphaTab.changedCount).toBe(2);
    expect(alphaTab.conflictedCount).toBe(1);
    expect(alphaTab.sync).toEqual({ ahead: 3, behind: 1 });
    expect(alphaTab.countsKnown).toBe(true);

    const alphaFacts = h.store.repoFacts().find((f) => f.path === "/repo/alpha")!;
    expect(alphaFacts).toMatchObject({
      changedFiles: 2,
      conflictedFiles: 1,
      stagedFiles: 0,
      additions: 14,
      deletions: 4,
      churnPartial: true,
      unpushedCommits: 3,
      behindCommits: 1,
      stashEntries: 2,
      hydrated: true,
    });

    // Switch back to alpha: rehydrates snapshot and asynchronously refetches selectedDiff
    // even within ACTIVATION_FRESH_MS because hydratedAt was cleared on switch-away
    h.calls.length = 0;
    h.setHoldDiffs(true);
    await h.store.activateTab(alphaTab.id);

    // Snapshot rehydrated without waiting for the async diff refetch
    expect(get(h.store).currentPath).toBe("/repo/alpha");
    expect(get(h.store).statuses.map((s) => s.path)).toEqual(["a.ts", "conflict.ts"]);
    expect(get(h.store).selectedFilePath).toBe("a.ts");
    expect(get(h.store).selectedDiff).toBeNull();
    expect(get(h.store.commitDraft)).toBe("WIP alpha commit");

    // Diff refetch was issued asynchronously and populates selectedDiff on completion
    expect(h.deferredDiffs).toHaveLength(1);
    expect(h.deferredDiffs[0].cmd).toBe("cmd_get_file_diff");
    h.deferredDiffs[0].resolve("diff-alpha-a-refetched");
    await Promise.resolve();
    await Promise.resolve();
    expect(get(h.store).selectedDiff).toBe("diff-alpha-a-refetched");
  });

  it("releases outgoing activePayload immediately on activateTab before async hydration resolves", async () => {
    const h = makeHarness({
      "/repo/a": {
        statuses: [
          { path: "a.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 },
        ],
        branches: [makeBranch("main", 1, 0)],
        tags: [],
        stashes: [],
        diffs: { "cmd_get_file_diff:a.ts": "heavy-diff-a" },
      },
      "/repo/b": {
        statuses: [],
        branches: [makeBranch("dev", 0, 0)],
        tags: [],
        stashes: [],
        diffs: {},
      },
    });

    await h.store.openRepo("/repo/a");
    await h.store.selectFileDiff("a.ts", false);
    await h.store.openRepo("/repo/b", { activate: false });
    const tabB = get(h.store).openTabs.find((t) => t.path === "/repo/b")!;

    const observedDuringSwitch: Array<{ path: string | null; diff: string | null; statuses: number }> = [];
    const unsub = h.store.subscribe((s) => {
      observedDuringSwitch.push({ path: s.currentPath, diff: s.selectedDiff, statuses: s.statuses.length });
    });

    await h.store.activateTab(tabB.id);
    unsub();

    // First publish after switching to /repo/b must already have released /repo/a's diff and statuses
    const firstB = observedDuringSwitch.find((entry) => entry.path === "/repo/b");
    expect(firstB).toEqual({ path: "/repo/b", diff: null, statuses: 0 });
  });

  it("shedActivePayload clears heavy payload while keeping summaries, UI state, and drafts, and restoreActivePayload reloads them", async () => {
    const h = makeHarness({
      "/repo/a": {
        statuses: [
          { path: "a.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 7, deletions: 2 },
        ],
        branches: [makeBranch("main", 2, 0)],
        tags: [{ name: "v0.1", commit_id: "111", commits_ahead_of_base: 0, commits_behind_base: 0 }],
        stashes: [
          {
            index: 0,
            oid: "cafebabe00",
            selector: "stash@{0}",
            subject: "save",
            message: "save",
            branch: "main",
            timestamp: 1_700_000_000,
          },
        ],
        diffs: { "cmd_get_file_diff:a.ts": "large-diff-body" },
      },
    });

    await h.store.openRepo("/repo/a");
    await h.store.selectFileDiff("a.ts", false);
    h.store.setTerminalOpen(true);
    h.store.commitDraft.set("Draft survives deep shed");

    expect(get(h.store).selectedDiff).toBe("large-diff-body");
    expect(get(h.store).statuses).toHaveLength(1);
    expect(get(h.store).branches).toHaveLength(1);
    expect(get(h.store).tags).toHaveLength(1);
    expect(get(h.store).stashEntries).toHaveLength(1);

    // Shed during deep idle
    expect(h.store.shedActivePayload()).toBe(true);
    const shed = get(h.store);
    expect(shed.selectedDiff).toBeNull();
    expect(shed.statuses).toEqual([]);
    expect(shed.branches).toEqual([]);
    expect(shed.tags).toEqual([]);
    expect(shed.stashEntries).toEqual([]);

    // Summaries, UI state, selection pointers, and commitDraftStore remain intact
    expect(shed.selectedFilePath).toBe("a.ts");
    expect(shed.terminalOpen).toBe(true);
    expect(shed.openTabs[0]).toMatchObject({
      isDirty: true,
      changedCount: 1,
      sync: { ahead: 2, behind: 0 },
      countsKnown: true,
    });
    expect(h.store.repoFacts()[0]).toMatchObject({
      changedFiles: 1,
      additions: 7,
      deletions: 2,
      unpushedCommits: 2,
      stashEntries: 1,
      hydrated: true,
    });
    expect(get(h.store.commitDraft)).toBe("Draft survives deep shed");

    // Second shed is a noop
    expect(h.store.shedActivePayload()).toBe(false);

    // Resume reloads both snapshot and selected diff
    await h.store.restoreActivePayload();
    await Promise.resolve();
    const restored = get(h.store);
    expect(restored.statuses).toHaveLength(1);
    expect(restored.branches).toHaveLength(1);
    expect(restored.tags).toHaveLength(1);
    expect(restored.stashEntries).toHaveLength(1);
    expect(restored.selectedDiff).toBe("large-diff-body");
  });

  it("refuses to shed activePayload while a Git mutation is in progress on the active tab", async () => {
    const h = makeHarness({
      "/repo/a": {
        statuses: [
          { path: "a.ts", status_code: "M ", is_staged: true, is_conflicted: false, additions: 1, deletions: 0 },
        ],
        branches: [makeBranch("main", 0, 0)],
        tags: [],
        stashes: [],
        diffs: {},
      },
    });

    await h.store.openRepo("/repo/a");
    h.setBlockCommit(true);
    const pendingCommit = h.store.commit("wip");
    await h.waitForCommitStart();

    expect(h.store.shedActivePayload()).toBe(false);
    expect(get(h.store).statuses).toHaveLength(1);

    h.releaseCommit();
    await pendingCommit;
  });
});
