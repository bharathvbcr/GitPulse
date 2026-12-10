import { describe, expect, it, vi } from "vitest";
import {
  buildOpUndoPlan,
  changedRefCount,
  createOpUndoStore,
  diffRefStatus,
  isCasConflictError,
  latestRestorableSnapshot,
} from "./opUndoStore";
import type { OpSnapshotList, OpSnapshotSummary, OpUndoOutcome } from "./model";

function makeSnapshot(overrides: Partial<OpSnapshotSummary> = {}): OpSnapshotSummary {
  return {
    seq: 4,
    op_ref: "refs/gitpulse/ops/0004",
    snapshot_oid: "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111",
    created_at: 1_700_000_000,
    command: "git reset --hard HEAD~1",
    head_ref: "refs/heads/main",
    head_oid: "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa",
    stash_oid: null,
    refs: [
      {
        refname: "refs/heads/main",
        oid: "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa",
        current_oid: "2222bbbb2222bbbb2222bbbb2222bbbb2222bbbb",
      },
    ],
    ...overrides,
  };
}

describe("opUndoStore helpers", () => {
  it("classifies ref status and skips snapshots with no changed refs", () => {
    const unchangedSnap = makeSnapshot({
      seq: 5,
      refs: [
        {
          refname: "refs/heads/main",
          oid: "1111aaaa",
          current_oid: "1111aaaa",
        },
      ],
    });
    const movedSnap = makeSnapshot({
      seq: 4,
      refs: [
        {
          refname: "refs/heads/main",
          oid: "1111aaaa",
          current_oid: "2222bbbb",
        },
        {
          refname: "refs/heads/deleted",
          oid: "3333cccc",
          current_oid: null,
        },
      ],
    });

    expect(diffRefStatus(unchangedSnap.refs[0])).toBe("unchanged");
    expect(diffRefStatus(movedSnap.refs[0])).toBe("moved");
    expect(diffRefStatus(movedSnap.refs[1])).toBe("deleted");
    expect(changedRefCount(unchangedSnap)).toBe(0);
    expect(changedRefCount(movedSnap)).toBe(2);
    expect(latestRestorableSnapshot([unchangedSnap, movedSnap])?.seq).toBe(4);
    expect(latestRestorableSnapshot([unchangedSnap])).toBeNull();
  });

  it("builds CAS undo plans using observed current_oid values", () => {
    const snap = makeSnapshot();
    expect(buildOpUndoPlan(snap, true)).toEqual({
      seq: 4,
      expected_refs: [
        {
          refname: "refs/heads/main",
          expected_oid: "2222bbbb2222bbbb2222bbbb2222bbbb2222bbbb",
        },
      ],
      confirm_dirty: true,
    });
  });

  it("detects CAS expected_refs conflict errors", () => {
    expect(isCasConflictError(new Error("CAS expected_refs check failed: refs/heads/main moved since snapshot"))).toBe(true);
    expect(isCasConflictError("cannot lock ref 'refs/heads/main'")).toBe(true);
    expect(isCasConflictError("permission denied")).toBe(false);
  });
});

describe("createOpUndoStore", () => {
  it("caches snapshots per repository and refreshes after mutations", async () => {
    const snapA1 = makeSnapshot({ seq: 1, command: "git checkout -b feat" });
    const snapA2 = makeSnapshot({ seq: 2, command: "git rebase main" });
    const snapB1 = makeSnapshot({ seq: 9, command: "git reset --soft HEAD~1" });

    let repoACalls = 0;
    const invokeMock = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      expect(cmd).toBe("cmd_list_op_snapshots");
      if (args?.repoPath === "/repo-a") {
        repoACalls += 1;
        const list: OpSnapshotList = {
          entries: repoACalls === 1 ? [snapA1] : [snapA2, snapA1],
          total: repoACalls === 1 ? 1 : 2,
          truncated: false,
        };
        return list;
      }
      const list: OpSnapshotList = { entries: [snapB1], total: 1, truncated: false };
      return list;
    });

    const store = createOpUndoStore(invokeMock as never);
    await store.load("/repo-a");
    await store.load("/repo-b");

    expect(store.latestRestorable("/repo-a")?.seq).toBe(1);
    expect(store.latestRestorable("/repo-b")?.seq).toBe(9);

    // Refresh after a Git mutation picks up the new snapshot without clobbering /repo-b.
    await store.load("/repo-a");
    expect(store.latestRestorable("/repo-a")?.seq).toBe(2);
    expect(store.latestRestorable("/repo-b")?.seq).toBe(9);
  });

  it("restores a snapshot via cmd_undo_op_snapshot and refreshes snapshots on success", async () => {
    const snap = makeSnapshot({ seq: 7 });
    const restoredSnap = makeSnapshot({
      seq: 7,
      refs: [
        {
          refname: "refs/heads/main",
          oid: "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa",
          current_oid: "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa",
        },
      ],
    });

    let listCalls = 0;
    const invokeMock = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_list_op_snapshots") {
        listCalls += 1;
        return {
          entries: listCalls === 1 ? [snap] : [restoredSnap],
          total: 1,
          truncated: false,
        } satisfies OpSnapshotList;
      }
      if (cmd === "cmd_undo_op_snapshot") {
        expect(args).toEqual({
          repoPath: "/repo-a",
          plan: {
            seq: 7,
            expected_refs: [
              {
                refname: "refs/heads/main",
                expected_oid: "2222bbbb2222bbbb2222bbbb2222bbbb2222bbbb",
              },
            ],
            confirm_dirty: false,
          },
        });
        return {
          policy: null,
          output: {
            seq: 7,
            op_ref: "refs/gitpulse/ops/0007",
            restored_refs: 1,
            head_before: "2222bbbb",
            head_after: "1111aaaa",
          } satisfies OpUndoOutcome,
        };
      }
      throw new Error(`unexpected command ${cmd}`);
    });

    const store = createOpUndoStore(invokeMock as never);
    await store.load("/repo-a");
    expect(store.latestRestorable("/repo-a")?.seq).toBe(7);

    const result = await store.undo("/repo-a", snap, false);
    expect(result.ok).toBe(true);
    if (result.ok) {
      expect(result.message).toContain("Restored 1 reference from snapshot #7.");
    }
    // After refresh, refs match so no restorable snapshot remains.
    expect(store.latestRestorable("/repo-a")).toBeNull();
    expect(store.getRepoState("/repo-a").undoSuccess).toContain("#7");
  });

  it("reports CAS expected_refs conflicts and refreshes snapshots instead of forcing a reset", async () => {
    const staleSnap = makeSnapshot({ seq: 3 });
    const refreshedSnap = makeSnapshot({
      seq: 3,
      refs: [
        {
          refname: "refs/heads/main",
          oid: "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa",
          current_oid: "9999ffff9999ffff9999ffff9999ffff9999ffff",
        },
      ],
    });

    let listCalls = 0;
    const invokeMock = vi.fn(async (cmd: string) => {
      if (cmd === "cmd_list_op_snapshots") {
        listCalls += 1;
        return {
          entries: listCalls === 1 ? [staleSnap] : [refreshedSnap],
          total: 1,
          truncated: false,
        } satisfies OpSnapshotList;
      }
      if (cmd === "cmd_undo_op_snapshot") {
        throw new Error("CAS expected_refs mismatch: refs/heads/main moved since snapshot");
      }
      throw new Error(`unexpected command ${cmd}`);
    });

    const store = createOpUndoStore(invokeMock as never);
    await store.load("/repo-a");
    const result = await store.undo("/repo-a", staleSnap, false);

    expect(result.ok).toBe(false);
    if (!result.ok) {
      expect(result.isCasConflict).toBe(true);
      expect(result.error).toContain("expected_refs");
    }
    expect(store.getRepoState("/repo-a").undoError).toContain("expected_refs");
    // Wait a microtask for the background refresh triggered on CAS conflict.
    await Promise.resolve();
    await Promise.resolve();
    expect(listCalls).toBe(2);
    expect(store.latestRestorable("/repo-a")?.refs[0].current_oid).toBe(
      "9999ffff9999ffff9999ffff9999ffff9999ffff",
    );
  });

  it("coordinates review popover open/close state and loads snapshots", async () => {
    const snap = makeSnapshot({ seq: 11 });
    const invokeMock = vi.fn(async () => ({
      entries: [snap],
      total: 1,
      truncated: false,
    }) satisfies OpSnapshotList);

    const store = createOpUndoStore(invokeMock as never);
    store.openReview("/repo-a");
    expect(store.getState().reviewOpen).toBe(true);
    expect(store.getState().reviewRepoPath).toBe("/repo-a");
    await Promise.resolve();
    expect(invokeMock).toHaveBeenCalledWith("cmd_list_op_snapshots", {
      repoPath: "/repo-a",
      limit: 50,
    });

    store.closeReview();
    expect(store.getState().reviewOpen).toBe(false);
    expect(store.getState().reviewRepoPath).toBeNull();
  });
});
