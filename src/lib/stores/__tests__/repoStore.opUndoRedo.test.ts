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
import { IpcError } from "../../ipc/invoke";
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
        return { output: "ok" };
      case "cmd_rebase_interactive":
        return { output: { status: "completed", message: "done", conflicted_files: [] } };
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

  it("attaches a 12s Undo action toast after all 6 covered operations succeed", async () => {
    const store = createRepoStore({ invoke: makeInvoke(), persistWorkspace: false });
    await store.openRepo("/repo");

    const ops: Array<() => Promise<{ ok: boolean }>> = [
      () => store.commit("add feature"),
      () => store.quickCommit("quick feature"),
      () => store.mergeBranch("feat"),
      () => store.resetTo("hard", "HEAD~1"),
      () => store.rebaseInteractive("main", [{ action: "Pick", commit_id: "abc1234" }]),
      () => store.cherryPick(["abc123456789"]),
      () => store.deleteBranch("old-branch"),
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

    // Pre-undo snapshot (is_redo: true) -> both undo and redo enabled.
    latest = SAMPLE_REDO_OP;
    await store.refresh();
    const redoMenu = buildMenuState(get(store), DEFAULT_INTERFACE_PREFS, "system", {}, false);
    expect(redoMenu.enabled).toContain("undo-op");
    expect(redoMenu.enabled).toContain("redo-op");
    expect(redoMenu.labels.find((l) => l.id === "redo-op")?.text).toBe("Redo Commit: add feature");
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
