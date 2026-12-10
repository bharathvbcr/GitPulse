import { describe, expect, it, vi } from "vitest";
import {
  confirmAndRestoreTurnCheckpoint,
  isDirtyWorktreeRestoreError,
} from "./turnCheckpointRestore";
import type { TurnCheckpointRestore } from "./turnCheckpoints";

const sampleTarget = {
  id: "0000000001000000",
  ref_name: "refs/gitpulse/turns/abc123/0000000001000000",
  label: "Refactor auth middleware",
};

const sampleRestore: TurnCheckpointRestore = {
  checkpoint_ref: sampleTarget.ref_name,
  commit: "1111111111111111111111111111111111111111",
  tree: "2222222222222222222222222222222222222222",
  branch: "refs/heads/main",
  head_before: "3333333333333333333333333333333333333333",
  head_after: "3333333333333333333333333333333333333333",
  op_snapshot_ref: "refs/gitpulse/ops/0000000000000007",
  op_snapshot_seq: 7,
  forced: false,
};

describe("isDirtyWorktreeRestoreError", () => {
  it("recognizes backend dirty-worktree refusal messages", () => {
    expect(
      isDirtyWorktreeRestoreError(
        new Error("working tree has uncommitted changes; pass force=true to overwrite them"),
      ),
    ).toBe(true);
    expect(
      isDirtyWorktreeRestoreError(
        "working tree became dirty before restore; pass force=true to overwrite",
      ),
    ).toBe(true);
    expect(isDirtyWorktreeRestoreError(new Error("checkpoint ref does not exist"))).toBe(false);
  });
});

describe("confirmAndRestoreTurnCheckpoint", () => {
  it("cancels without calling restore when the user declines the initial confirmation", async () => {
    const confirm = vi.fn().mockResolvedValue(false);
    const restore = vi.fn();
    const refreshRepo = vi.fn();

    const outcome = await confirmAndRestoreTurnCheckpoint("/tmp/repo", sampleTarget, {
      confirm,
      restore,
      refreshRepo,
    });

    expect(outcome).toEqual({ status: "cancelled" });
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(restore).not.toHaveBeenCalled();
    expect(refreshRepo).not.toHaveBeenCalled();
  });

  it("restores cleanly with force=false, refreshes repo, and reports op_snapshot_ref", async () => {
    const confirm = vi.fn().mockResolvedValue(true);
    const restore = vi.fn().mockResolvedValue(sampleRestore);
    const refreshRepo = vi.fn().mockResolvedValue(undefined);
    const notifySuccess = vi.fn();
    const notifyError = vi.fn();

    const outcome = await confirmAndRestoreTurnCheckpoint("/tmp/repo", sampleTarget, {
      confirm,
      restore,
      refreshRepo,
      notifySuccess,
      notifyError,
    });

    expect(outcome).toEqual({ status: "restored", result: sampleRestore });
    expect(restore).toHaveBeenCalledTimes(1);
    expect(restore).toHaveBeenCalledWith("/tmp/repo", sampleTarget.ref_name, { force: false });
    expect(refreshRepo).toHaveBeenCalledWith("/tmp/repo");
    expect(notifySuccess).toHaveBeenCalledWith(
      expect.stringContaining(sampleRestore.op_snapshot_ref),
      sampleRestore.op_snapshot_ref,
    );
    expect(notifyError).not.toHaveBeenCalled();
  });

  it("never calls force=true when the user declines overwriting a dirty worktree", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(false);
    const restore = vi
      .fn()
      .mockRejectedValueOnce(
        new Error("working tree has uncommitted changes; pass force=true to overwrite them"),
      );
    const refreshRepo = vi.fn();
    const notifyError = vi.fn();

    const outcome = await confirmAndRestoreTurnCheckpoint("/tmp/repo", sampleTarget, {
      confirm,
      restore,
      refreshRepo,
      notifyError,
    });

    expect(outcome).toEqual({ status: "cancelled" });
    expect(confirm).toHaveBeenCalledTimes(2);
    expect(confirm.mock.calls[1][0]).toMatchObject({ destructive: true });
    expect(restore).toHaveBeenCalledTimes(1);
    expect(restore).toHaveBeenCalledWith("/tmp/repo", sampleTarget.ref_name, { force: false });
    expect(refreshRepo).not.toHaveBeenCalled();
    expect(notifyError).not.toHaveBeenCalled();
  });

  it("retries with force=true only after the user confirms overwriting uncommitted edits", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(true);
    const forcedResult: TurnCheckpointRestore = { ...sampleRestore, forced: true };
    const restore = vi
      .fn()
      .mockRejectedValueOnce(
        new Error("working tree has uncommitted changes; pass force=true to overwrite them"),
      )
      .mockResolvedValueOnce(forcedResult);
    const refreshRepo = vi.fn().mockResolvedValue(undefined);
    const notifySuccess = vi.fn();

    const outcome = await confirmAndRestoreTurnCheckpoint("/tmp/repo", sampleTarget, {
      confirm,
      restore,
      refreshRepo,
      notifySuccess,
    });

    expect(outcome).toEqual({ status: "restored", result: forcedResult });
    expect(restore).toHaveBeenNthCalledWith(1, "/tmp/repo", sampleTarget.ref_name, { force: false });
    expect(restore).toHaveBeenNthCalledWith(2, "/tmp/repo", sampleTarget.ref_name, { force: true });
    expect(refreshRepo).toHaveBeenCalledWith("/tmp/repo");
    expect(notifySuccess).toHaveBeenCalledWith(
      expect.stringContaining(forcedResult.op_snapshot_ref),
      forcedResult.op_snapshot_ref,
    );
  });

  it("reports non-dirty errors without offering force overwrite", async () => {
    const confirm = vi.fn().mockResolvedValue(true);
    const restore = vi
      .fn()
      .mockRejectedValueOnce(new Error("cannot restore checkpoint while a merge is in progress"));
    const notifyError = vi.fn();

    const outcome = await confirmAndRestoreTurnCheckpoint("/tmp/repo", sampleTarget, {
      confirm,
      restore,
      notifyError,
    });

    expect(outcome.status).toBe("error");
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(restore).toHaveBeenCalledTimes(1);
    expect(notifyError).toHaveBeenCalledTimes(1);
  });
});
