// Dedicated "turn" selection mode in viewNavigation / repoStore:
// verifies turn state transitions, per-file redacted routing, cleanup on mode
// switch, and stale async response protection.
import { describe, expect, it } from "vitest";
import { get, writable } from "svelte/store";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { memoryStorage } from "../../repos/persist";
import type { FilterState } from "../filterStore";

function makeStore(onDiff: (cmd: string, args: Record<string, unknown>) => unknown) {
  const calls: Array<{ cmd: string; args: Record<string, unknown> }> = [];
  const invoke: InvokeFn = async (cmd, args) => {
    const path = String(args?.repoPath ?? "");
    switch (cmd) {
      case "cmd_resolve_repo": return { path, name: "r", is_bare: false } as never;
      case "cmd_list_branches": return [] as never;
      case "cmd_get_status": return [] as never;
      case "cmd_list_tags": return { tags: [], truncated: false } as never;
      case "cmd_repo_operation": return null as never;
      case "cmd_stash_list": return { entries: [], truncated: false } as never;
      case "cmd_watch_repo": return path as never;
      case "cmd_unwatch_repo":
      case "cmd_note_tab_activated":
      case "cmd_set_recent_menu":
        return undefined as never;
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
        calls.push({ cmd, args: args ?? {} });
        return onDiff(cmd, args ?? {}) as never;
    }
  };
  const filter = writable<FilterState>({ searchQuery: "", selectedBranch: null });
  const store = createRepoStore({
    invoke,
    storage: memoryStorage(),
    caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: { subscribe: filter.subscribe, setSearch: () => {}, selectBranch: () => {}, clear: () => {} },
  });
  return { store, calls };
}

const TURN_REF = "refs/gitpulse/turns/k1/0000000000000002";

describe("turn selection mode", () => {
  it("enters turn mode via selectTurnDiff and records turnId, againstTurnId, checkpointRef, and redacted", async () => {
    const { store, calls } = makeStore(() => ({
      id: "0000000000000002",
      against: "0000000000000001",
      base_commit: "aaaa",
      commit: "bbbb",
      patch: "diff --git a/a.ts b/a.ts\n+[REDACTED]\n",
      truncated: false,
      redacted: true,
    }));
    await store.openRepo("/r/turn");
    await store.selectTurnDiff("0000000000000002", "0000000000000001", TURN_REF);

    expect(calls.at(-1)).toEqual({
      cmd: "cmd_diff_turn_checkpoint",
      args: { repoPath: "/r/turn", id: "0000000000000002", against: "0000000000000001" },
    });
    const state = get(store);
    expect(state.selectionKind).toBe("turn");
    expect(state.selectedTurnId).toBe("0000000000000002");
    expect(state.selectedTurnAgainstId).toBe("0000000000000001");
    expect(state.selectedTurnCheckpointRef).toBe(TURN_REF);
    expect(state.selectedFilePath).toBeNull();
    expect(state.selectedDiffRedacted).toBe(true);
    expect(state.selectedDiff).toContain("[REDACTED]");
  });

  it("routes single-file turn clicks through cmd_diff_turn_checkpoint_file with rename oldPath", async () => {
    const { store, calls } = makeStore(() => ({
      id: "0000000000000002",
      against: null,
      base_commit: "aaaa",
      commit: "bbbb",
      file_path: "src/new.ts",
      text: "diff --git a/src/old.ts b/src/new.ts\nrename from src/old.ts\nrename to src/new.ts\n",
      truncated: false,
      truncation_reason: null,
      redacted: true,
    }));
    await store.openRepo("/r/turn-file");
    await store.selectTurnFileDiff(
      "0000000000000002",
      null,
      TURN_REF,
      "src/new.ts",
      "src/old.ts",
    );

    expect(calls.at(-1)).toEqual({
      cmd: "cmd_diff_turn_checkpoint_file",
      args: {
        repoPath: "/r/turn-file",
        id: "0000000000000002",
        against: null,
        filePath: "src/new.ts",
        oldPath: "src/old.ts",
      },
    });
    const state = get(store);
    expect(state.selectionKind).toBe("turn");
    expect(state.selectedTurnId).toBe("0000000000000002");
    expect(state.selectedTurnAgainstId).toBeNull();
    expect(state.selectedTurnCheckpointRef).toBe(TURN_REF);
    expect(state.selectedFilePath).toBe("src/new.ts");
    expect(state.selectedDiffRedacted).toBe(true);
  });

  it("clears all turn session fields when switching to any other selection mode", async () => {
    const { store } = makeStore((cmd) =>
      cmd === "cmd_diff_turn_checkpoint"
        ? { patch: "turn patch", truncated: false, redacted: true }
        : { text: "other diff", truncated: false, truncation_reason: null },
    );
    await store.openRepo("/r/turn-clear");

    for (const [label, next] of [
      ["worktree file", () => store.selectFileDiff("a.ts")],
      ["commit", () => store.selectCommitDiff("c1")],
      ["commit file", () => store.selectCommitFileDiff("c1", "a.ts")],
      ["range", () => store.selectRangeDiff("main", "feat")],
      ["compare", () => store.selectCompareDiff("base1", "target1")],
      ["inspect", async () => store.inspectCommitInHistory("c1")],
      ["file path", async () => store.selectFilePath("a.ts")],
    ] as const) {
      await store.selectTurnDiff("0000000000000002", "0000000000000001", TURN_REF);
      expect(get(store).selectionKind, label).toBe("turn");
      expect(get(store).selectedTurnId, label).toBe("0000000000000002");

      await next();
      const after = get(store);
      expect(after.selectionKind, label).not.toBe("turn");
      expect(after.selectedTurnId, label).toBeNull();
      expect(after.selectedTurnAgainstId, label).toBeNull();
      expect(after.selectedTurnCheckpointRef, label).toBeNull();
      expect(after.selectedDiffRedacted, label).toBe(false);
    }
  });

  it("drops stale async turn diff responses once a newer selection lands", async () => {
    let releaseSlowTurn!: (value: unknown) => void;
    const { store } = makeStore((cmd) => {
      if (cmd === "cmd_diff_turn_checkpoint_file") {
        return new Promise((resolve) => {
          releaseSlowTurn = resolve;
        });
      }
      return { text: "fresh commit diff", truncated: false, truncation_reason: null };
    });
    await store.openRepo("/r/turn-race");

    const slow = store.selectTurnFileDiff("0000000000000002", null, TURN_REF, "src/slow.ts");
    await store.selectCommitDiff("c2");
    releaseSlowTurn({
      text: "stale turn diff",
      truncated: false,
      truncation_reason: null,
      redacted: true,
    });
    await slow;

    const state = get(store);
    expect(state.selectionKind).toBe("commit");
    expect(state.selectedTurnId).toBeNull();
    expect(state.selectedDiff).toBe("fresh commit diff");
    expect(state.selectedDiffRedacted).toBe(false);
  });
});
