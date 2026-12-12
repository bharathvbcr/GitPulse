import { describe, expect, it, vi } from "vitest";
import { emptyThread, applyLine } from "./reduce";
import { buildRestoreConfirmMessage, restoreMaviTurn, undoMaviRestore } from "./restore";
import type { TurnCheckpointRestore } from "../diff/turnCheckpoints";

function threadWithCheckpoint(omissionsOverride: Record<string, unknown> = {}) {
  const state = emptyThread();
  applyLine(state, JSON.stringify({ type: "mavi_user", text: "edit auth", turn: 1 }));
  applyLine(
    state,
    JSON.stringify({
      type: "mavi_turn_checkpoint",
      turn: 1,
      event: "turn_end",
      outcome: "captured",
      checkpoint_id: "0000000000000002",
      ref_name: "refs/gitpulse/turns/deadbeef/0000000000000002",
      omissions: {
        untracked_found: 1,
        untracked_admitted: 1,
        env_files: 0,
        secret_flagged: 0,
        unreadable_or_special: 0,
        too_large: 0,
        nested_repos: 0,
        tool_state: 0,
        wholesale: null,
        wholesale_detail: null,
        cap_files: 5000,
        cap_bytes: 268435456,
        found_bytes: 100,
        ...omissionsOverride,
      },
      reason: null,
    }),
  );
  return state;
}

const SAMPLE_RESTORE: TurnCheckpointRestore = {
  checkpoint_ref: "refs/gitpulse/turns/deadbeef/0000000000000002",
  commit: "1111111111111111111111111111111111111111",
  tree: "2222222222222222222222222222222222222222",
  branch: "refs/heads/feat/auth",
  head_before: "3333333333333333333333333333333333333333",
  head_after: "3333333333333333333333333333333333333333",
  op_snapshot_ref: "refs/gitpulse/ops/7",
  op_snapshot_seq: 7,
  forced: false,
};

function mockToast() {
  return {
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
  };
}

describe("Mavi whole-turn restore", () => {
  it("refuses restore while the thread is working or waiting for approval", async () => {
    const state = threadWithCheckpoint();
    const confirm = vi.fn().mockResolvedValue(true);
    const restore = vi.fn();
    const toast = mockToast();

    expect(
      await restoreMaviTurn({ thread: state, root: "/repo", phase: "working", turn: 1 }, { confirm, restore, toast }),
    ).toBeNull();
    expect(
      await restoreMaviTurn({ thread: state, root: "/repo", phase: "approval", turn: 1 }, { confirm, restore, toast }),
    ).toBeNull();
    expect(confirm).not.toHaveBeenCalled();
    expect(restore).not.toHaveBeenCalled();
    expect(toast.warning).toHaveBeenCalledTimes(2);
  });

  it("refuses restore on SSH threads without invoking restore APIs", async () => {
    const state = threadWithCheckpoint();
    const confirm = vi.fn().mockResolvedValue(true);
    const restore = vi.fn();
    const toast = mockToast();

    expect(
      await restoreMaviTurn({ thread: state, root: null, phase: "idle", turn: 1 }, { confirm, restore, toast }),
    ).toBeNull();
    expect(confirm).not.toHaveBeenCalled();
    expect(restore).not.toHaveBeenCalled();
    expect(toast.warning).toHaveBeenCalledWith("Turn checkpoints apply to local worktrees only.");
  });

  it("includes omission warnings in the confirmation prompt and supports one-click undo", async () => {
    const state = threadWithCheckpoint({ env_files: 2, secret_flagged: 1 });
    const confirm = vi.fn().mockResolvedValue(true);
    const restore = vi.fn().mockResolvedValue(SAMPLE_RESTORE);
    const undo = vi.fn().mockResolvedValue({
      seq: 7,
      op_ref: "refs/gitpulse/ops/7",
      restored_refs: 1,
      head_before: SAMPLE_RESTORE.head_after,
      head_after: SAMPLE_RESTORE.head_before,
    });
    const refreshRepo = vi.fn();
    const toast = mockToast();

    const msg = buildRestoreConfirmMessage(1, state.turnCheckpoints[1]!.end!);
    expect(msg).toContain("2 .env files excluded");
    expect(msg).toContain("1 secret-flagged file excluded");

    const res = await restoreMaviTurn(
      { thread: state, root: "/repo", phase: "idle", turn: 1 },
      { confirm, restore, undo, toast, refreshRepo },
    );
    expect(res).toEqual(SAMPLE_RESTORE);
    expect(restore).toHaveBeenCalledWith("/repo", "refs/gitpulse/turns/deadbeef/0000000000000002", { force: false });
    expect(refreshRepo).toHaveBeenCalledWith("/repo");

    const notice = state.items.find((i) => i.kind === "notice" && i.undoRestore?.opSnapshotSeq === 7);
    expect(notice).toBeDefined();
    expect(notice?.kind === "notice" && notice.text).toContain("refs/gitpulse/ops/7");

    // Trigger one-click undo via toast action
    const toastAction = toast.success.mock.calls[0]?.[1];
    expect(toastAction?.label).toBe("Undo restore");
    const undone = await toastAction.onClick();
    expect(undone).toBe(true);
    expect(undo).toHaveBeenCalledWith("/repo", 7);
    expect(notice?.kind === "notice" && notice.undoRestore?.undone).toBe(true);
  });

  it("prompts a second time before passing force: true on a dirty worktree", async () => {
    const state = threadWithCheckpoint();
    const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(true);
    const restore = vi
      .fn()
      .mockRejectedValueOnce(new Error("working tree has uncommitted changes; pass force=true to overwrite them"))
      .mockResolvedValueOnce({ ...SAMPLE_RESTORE, forced: true });
    const toast = mockToast();

    const res = await restoreMaviTurn(
      { thread: state, root: "/repo", phase: "idle", turn: 1 },
      { confirm, restore, toast },
    );
    expect(res?.forced).toBe(true);
    expect(confirm).toHaveBeenCalledTimes(2);
    expect(restore).toHaveBeenNthCalledWith(1, "/repo", "refs/gitpulse/turns/deadbeef/0000000000000002", {
      force: false,
    });
    expect(restore).toHaveBeenNthCalledWith(2, "/repo", "refs/gitpulse/turns/deadbeef/0000000000000002", {
      force: true,
    });
  });

  it("returns false from undoMaviRestore when cmd_undo_op_snapshot fails", async () => {
    const state = threadWithCheckpoint();
    const toast = mockToast();
    const notice = {
      kind: "notice" as const,
      id: "restore:1:1",
      turn: 1,
      tone: "info" as const,
      text: "Restored",
      undoRestore: {
        repoPath: "/repo",
        turn: 1,
        opSnapshotRef: "refs/gitpulse/ops/7",
        opSnapshotSeq: 7,
        undone: false,
      },
    };
    const undo = vi.fn().mockRejectedValue(new Error("ref moved"));
    expect(await undoMaviRestore(state, notice, { undo, toast })).toBe(false);
    expect(notice.undoRestore.undone).toBe(false);
    expect(toast.error).toHaveBeenCalled();
  });
});
