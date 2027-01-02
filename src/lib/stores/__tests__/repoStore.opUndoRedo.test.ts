// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { IpcError } from "../../ipc/invoke";
import { toastStore } from "../toastStore";
import { buildMenuState } from "../../desktop/menuState";
import { DEFAULT_INTERFACE_PREFS } from "../interfaceStore";
import { dispatchGitShortcutAction, type GitShortcutRepoApi } from "../../keyboard/gitShortcutActions";
import type { LatestOpSnapshot, OpUndoOutcome, OpUndoPlan } from "../../ops/model";

const { askConfirmMock } = vi.hoisted(() => ({ askConfirmMock: vi.fn() }));
vi.mock("../modalStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../modalStore")>();
  return { ...actual, askConfirm: (...args: unknown[]) => askConfirmMock(...args) };
});

const SAMPLE_LATEST_OP: LatestOpSnapshot = {
  seq: 4,
  op_ref: "refs/gitpulse/ops/00000004",
  created_at: 1_700_000_000,
  command: "commit: add feature",
  label: "Commit: add feature",
  is_redo: false,
  head_ref: "refs/heads/main",
  head_oid: "1111111111111111111111111111111111111111",
  has_stash: true,
  expected_refs: [
    {
      refname: "refs/heads/main",
      expected_oid: "2222222222222222222222222222222222222222",
    },
  ],
  changed_since: [],
  result_known: true,
};

const SAMPLE_REDO_OP: LatestOpSnapshot = {
  seq: 5,
  op_ref: "refs/gitpulse/ops/00000005",
  created_at: 1_700_000_010,
  command: "undo: commit: add feature",
  label: "Commit: add feature",
  is_redo: true,
  head_ref: "refs/heads/main",
  head_oid: "2222222222222222222222222222222222222222",
  has_stash: false,
  expected_refs: [
    {
      refname: "refs/heads/main",
      expected_oid: "1111111111111111111111111111111111111111",
    },
  ],
  changed_since: [],
  result_known: true,
};

const UNDO_OUTCOME: OpUndoOutcome = {
  seq: 4,
  op_ref: "refs/gitpulse/ops/00000004",
  restored_refs: 1,
  head_before: "2222222222222222222222222222222222222222",
  head_after: "1111111111111111111111111111111111111111",
  kept: [],
  pre_undo_seq: 5,
};

function makeInvoke(overrides: Record<string, (args?: Record<string, unknown>) => unknown> = {}): InvokeFn {
  return (async (command: string, args?: Record<string, unknown>) => {
    if (command in overrides) return overrides[command](args);
    switch (command) {
      case "cmd_resolve_repo":
        return { path: String(args?.repoPath ?? "/repo"), name: "repo", is_bare: false, common_dir: null };
      case "cmd_get_status":
        return [];
      case "cmd_list_branches":
        return [{ name: "main", is_current: true, is_remote: false, is_default: true, tip_commit_id: "11111111" }];
      case "cmd_list_tags":
        return { tags: [], truncated: false };
      case "cmd_repo_operation":
        return null;
      case "cmd_stash_list":
        return { entries: [], truncated: false };
      case "cmd_last_fetch_at":
        return null;
      case "cmd_latest_op_snapshot":
        return SAMPLE_LATEST_OP;
      case "cmd_branch_stats":
        return { items: [], remaining: 0 };
      case "cmd_watch_repo":
      case "cmd_unwatch_repo":
      case "cmd_commit":
      case "cmd_quick_commit":
      case "cmd_merge_branch":
      case "cmd_reset":
      case "cmd_cherry_pick":
      case "cmd_delete_branch":
        return { output: "ok", op_seq: SAMPLE_LATEST_OP.seq };
      case "cmd_rebase_interactive":
        return {
          output: { status: "completed", message: "done", conflicted_files: [] },
          op_seq: SAMPLE_LATEST_OP.seq,
        };
      case "cmd_undo_op_snapshot":
        return { output: UNDO_OUTCOME };
      default:
        return null;
    }
  }) as InvokeFn;
}

describe("repoStore unified pre-op snapshots, Undo/Redo toasts, and entry points", () => {
  beforeEach(() => {
    toastStore.clear();
    askConfirmMock.mockReset();
  });

  it("attaches a 12s Undo action toast after each covered operation succeeds", async () => {
    const store = createRepoStore({ invoke: makeInvoke(), persistWorkspace: false });
    await store.openRepo("/repo");

    const ops: Array<() => Promise<{ ok: boolean }>> = [
      () => store.commit("add feature"),
      () => store.quickCommit("quick feature"),
      () => store.mergeBranch("feat"),
      () => store.resetTo("hard", "HEAD~1"),
      () => store.rebaseInteractive("main", [{ action: "Pick", commit_id: "abc1234" }]),
      () => store.cherryPick(["abc123456789"]),
    ];

    for (const run of ops) {
      toastStore.clear();
      const outcome = await run();
      expect(outcome.ok).toBe(true);
      const toasts = get(toastStore);
      const undoToast = toasts.find((t) => t.action?.label === "Undo");
      expect(undoToast).toBeDefined();
      expect(undoToast?.duration).toBe(12_000);
    }
  });

  it("does not emit an Undo toast when interactive rebase stops on conflicts", async () => {
    const store = createRepoStore({
      invoke: makeInvoke({
        cmd_rebase_interactive: () => ({
          output: { status: "conflicts", message: "conflict", conflicted_files: ["a.txt"] },
        }),
      }),
      persistWorkspace: false,
    });
    await store.openRepo("/repo");
    toastStore.clear();

    const outcome = await store.rebaseInteractive("main", [{ action: "Pick", commit_id: "abc1234" }]);
    expect(outcome.ok).toBe(true);
    expect(get(toastStore).find((t) => t.action?.label === "Undo")).toBeUndefined();
  });

  it("executes undo -> Redo toast -> redo -> Undo toast round-trip", async () => {
    let latest: LatestOpSnapshot | null = SAMPLE_LATEST_OP;
    const undoPlans: OpUndoPlan[] = [];
    const store = createRepoStore({
      invoke: makeInvoke({
        cmd_latest_op_snapshot: () => latest,
        cmd_undo_op_snapshot: (args) => {
          const plan = args?.plan as OpUndoPlan;
          undoPlans.push(plan);
          latest = plan.seq === SAMPLE_LATEST_OP.seq ? SAMPLE_REDO_OP : SAMPLE_LATEST_OP;
          return { output: UNDO_OUTCOME };
        },
      }),
      persistWorkspace: false,
    });
    await store.openRepo("/repo");

    const undone = await store.undoLastOp();
    expect(undone.ok).toBe(true);
    expect(undoPlans).toHaveLength(1);
    expect(undoPlans[0]).toMatchObject({ seq: 4, confirm_dirty: false });
    const redoToast = get(toastStore).find((t) => t.action?.label === "Redo");
    expect(redoToast).toBeDefined();
    expect(redoToast?.duration).toBe(12_000);

    toastStore.clear();
    const redone = await store.redoLastOp();
    expect(redone.ok).toBe(true);
    expect(undoPlans).toHaveLength(2);
    expect(undoPlans[1]).toMatchObject({ seq: 5, confirm_dirty: false });
    const undoToast = get(toastStore).find((t) => t.action?.label === "Undo");
    expect(undoToast).toBeDefined();
    expect(undoToast?.duration).toBe(12_000);
  });

  it("prompts for confirmation on dirty-worktree refusal and retries with confirm_dirty: true", async () => {
    const undoPlans: OpUndoPlan[] = [];
    const store = createRepoStore({
      invoke: makeInvoke({
        cmd_undo_op_snapshot: (args) => {
          const plan = args?.plan as OpUndoPlan;
          undoPlans.push(plan);
          if (!plan.confirm_dirty) {
            throw new IpcError(
              "restore_would_overwrite",
              "Working tree has uncommitted changes; confirm dirty-worktree overwrite before undoing this op.",
            );
          }
          return { output: UNDO_OUTCOME };
        },
      }),
      persistWorkspace: false,
    });
    await store.openRepo("/repo");

    // Declining confirmation cancels without retrying.
    askConfirmMock.mockResolvedValueOnce(false);
    const declined = await store.undoLastOp();
    expect(declined.ok).toBe(false);
    expect(undoPlans).toHaveLength(1);
    expect(undoPlans[0].confirm_dirty).toBe(false);

    // Confirming retries with confirm_dirty: true and succeeds.
    askConfirmMock.mockResolvedValueOnce(true);
    const confirmed = await store.undoLastOp();
    expect(confirmed.ok).toBe(true);
    expect(undoPlans).toHaveLength(3);
    expect(undoPlans[1].confirm_dirty).toBe(false);
    expect(undoPlans[2].confirm_dirty).toBe(true);
  });

  it("enables and dynamically labels undo-op and redo-op in native menu state", async () => {
    let latest: LatestOpSnapshot | null = null;
    const store = createRepoStore({
      invoke: makeInvoke({ cmd_latest_op_snapshot: () => latest }),
      persistWorkspace: false,
    });
    await store.openRepo("/repo");

    // No snapshot -> both disabled with default labels.
    const emptyMenu = buildMenuState(get(store), DEFAULT_INTERFACE_PREFS, "system", {}, false);
    expect(emptyMenu.enabled).not.toContain("undo-op");
    expect(emptyMenu.enabled).not.toContain("redo-op");

    // Regular pre-op snapshot -> undo enabled, redo disabled.
    latest = SAMPLE_LATEST_OP;
    await store.refresh();
    const undoMenu = buildMenuState(get(store), DEFAULT_INTERFACE_PREFS, "system", {}, false);
    expect(undoMenu.enabled).toContain("undo-op");
    expect(undoMenu.enabled).not.toContain("redo-op");
    expect(undoMenu.labels.find((l) => l.id === "undo-op")?.text).toBe("Undo Commit: add feature");

    // Pre-undo snapshot (is_redo: true) -> only redo: an undo never applies again.
    latest = SAMPLE_REDO_OP;
    await store.refresh();
    const redoMenu = buildMenuState(get(store), DEFAULT_INTERFACE_PREFS, "system", {}, false);
    expect(redoMenu.enabled).not.toContain("undo-op");
    expect(redoMenu.labels.find((l) => l.id === "undo-op")?.text).toBe("Undo Last Git Operation");
    expect(redoMenu.enabled).toContain("redo-op");
    expect(redoMenu.labels.find((l) => l.id === "redo-op")?.text).toBe("Redo Commit: add feature");
  });

  /** Commits, and answers with the toast's Undo once `latest` is what the repository has by then. */
  async function clickUndoOfCommit(
    latest: LatestOpSnapshot,
    commit: { output: string; op_seq: number | null } = { output: "ok", op_seq: SAMPLE_LATEST_OP.seq },
  ) {
    const plans: OpUndoPlan[] = [];
    const store = createRepoStore({
      invoke: makeInvoke({
        cmd_commit: () => commit,
        cmd_latest_op_snapshot: () => latest,
        cmd_undo_op_snapshot: (args) => {
          plans.push(args?.plan as OpUndoPlan);
          return { output: UNDO_OUTCOME };
        },
      }),
      persistWorkspace: false,
    });
    await store.openRepo("/repo");
    toastStore.clear();
    await store.commit("add feature");
    const [toast] = get(toastStore);
    return { store, plans, toast, done: await toast.action?.onClick() };
  }

  it("a toast undoes the operation it names and no later one", async () => {
    const own = await clickUndoOfCommit(SAMPLE_LATEST_OP);
    expect(own.done).toBe(true);
    expect(own.plans.map((plan) => plan.seq)).toEqual([4]);

    // A merge ran after the commit; then the merge was undone.
    for (const latest of [{ ...SAMPLE_LATEST_OP, seq: 6, label: "Merge 'feat'" }, { ...SAMPLE_REDO_OP, seq: 7 }]) {
      const late = await clickUndoOfCommit(latest);
      expect(late.done).toBe(false);
      expect(late.plans).toEqual([]);
      expect(get(toastStore).find((t) => t.kind === "error")?.message).toContain("Another Git operation ran since");
    }
  });

  it("offers no Undo for an operation that has no snapshot to go back to", async () => {
    const { toast } = await clickUndoOfCommit(SAMPLE_LATEST_OP, { output: "ok", op_seq: null });
    expect(toast.message).toBe("Committed: add feature");
    expect(toast.action).toBeUndefined();
  });

  it("the Redo of an undo's toast is bound to that undo", async () => {
    let latest = SAMPLE_LATEST_OP;
    const plans: OpUndoPlan[] = [];
    const store = createRepoStore({
      invoke: makeInvoke({
        cmd_latest_op_snapshot: () => latest,
        cmd_undo_op_snapshot: (args) => {
          plans.push(args?.plan as OpUndoPlan);
          return { output: UNDO_OUTCOME };
        },
      }),
      persistWorkspace: false,
    });
    await store.openRepo("/repo");
    await store.undoLastOp();
    const redo = get(toastStore).find((t) => t.action?.label === "Redo");
    // Another undo is the latest by now.
    latest = { ...SAMPLE_REDO_OP, seq: 9 };
    expect(await redo?.action?.onClick()).toBe(false);
    latest = SAMPLE_REDO_OP;
    expect(await redo?.action?.onClick()).toBe(true);
    expect(plans.map((plan) => plan.seq)).toEqual([4, 5]);
  });

  it("a second Undo does not apply the operation again", async () => {
    const undo = vi.fn();
    const store = createRepoStore({
      invoke: makeInvoke({ cmd_latest_op_snapshot: () => SAMPLE_REDO_OP, cmd_undo_op_snapshot: undo }),
      persistWorkspace: false,
    });
    await store.openRepo("/repo");
    expect(await store.undoLastOp()).toMatchObject({ ok: false, error: "No Git operation to undo." });
    expect(undo).not.toHaveBeenCalled();
  });

  it("leaves Undo of a deleted branch to its caller", async () => {
    const store = createRepoStore({ invoke: makeInvoke(), persistWorkspace: false });
    await store.openRepo("/repo");
    toastStore.clear();
    expect((await store.deleteBranch("old-branch")).ok).toBe(true);
    expect(get(toastStore)).toEqual([]);
  });

  it("lists the refs that changed since and undoes them only when that is agreed to", async () => {
    const changed_since = [
      { refname: "refs/heads/idea", current_oid: "3".repeat(40), restored_oid: null },
      { refname: "refs/heads/main", current_oid: "3".repeat(40), restored_oid: "1".repeat(40) },
      { refname: "refs/tags/v1", current_oid: null, restored_oid: "1".repeat(40) },
    ];
    const plans: OpUndoPlan[] = [];
    const store = createRepoStore({
      invoke: makeInvoke({
        cmd_latest_op_snapshot: () => ({ ...SAMPLE_LATEST_OP, changed_since }),
        cmd_undo_op_snapshot: (args) => {
          plans.push(args?.plan as OpUndoPlan);
          return { output: { ...UNDO_OUTCOME, kept: ["busy was kept: in use"] } };
        },
      }),
      persistWorkspace: false,
    });
    await store.openRepo("/repo");

    askConfirmMock.mockResolvedValueOnce(false);
    expect((await store.undoLastOp()).ok).toBe(false);
    expect(plans).toEqual([]);
    const { message } = askConfirmMock.mock.calls[0][0] as { message: string };
    expect(message).toContain("idea: deleted (now at 33333333)");
    expect(message).toContain("main: moved from 33333333 back to 11111111");
    expect(message).toContain("tag v1: made again at 11111111");

    askConfirmMock.mockResolvedValueOnce(true);
    expect((await store.undoLastOp()).ok).toBe(true);
    // What was agreed to goes along, so the backend can refuse another list.
    expect(plans[0].reviewed_since).toEqual(changed_since);
    expect(get(toastStore).at(-1)?.message).toContain("busy was kept: in use");
  });

  it("dispatches git.undo_op and git.redo_op keyboard shortcuts", async () => {
    const undoLastOp = vi.fn(async () => ({ ok: true }));
    const redoLastOp = vi.fn(async () => ({ ok: true }));
    const repo = { undoLastOp, redoLastOp } as unknown as GitShortcutRepoApi;
    const deps = {
      getRepoState: () => ({
        currentPath: "/repo",
        selectedFilePath: null,
        selectionKind: "file" as const,
        statuses: [],
        isAmending: false,
      }),
      repo,
      openCommandPalette: vi.fn(),
    };

    expect(dispatchGitShortcutAction("git.undo_op", false, deps)).toBe(true);
    expect(dispatchGitShortcutAction("git.redo_op", false, deps)).toBe(true);
    expect(undoLastOp).toHaveBeenCalledTimes(1);
    expect(redoLastOp).toHaveBeenCalledTimes(1);
  });
});
