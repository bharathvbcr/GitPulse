import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  confirmAndRestoreTurnCheckpoint,
  diffTurnCheckpoint,
  filterTurnCheckpoints,
  formatOmissionSummary,
  formatRelativeTurnTime,
  isDirtyWorktreeRestoreError,
  listTurnCheckpoints,
  restoreTurnCheckpoint,
  totalOmittedFiles,
  type Omissions,
  type TurnCheckpointRestore,
  type TurnCheckpointSummary,
} from "./turnCheckpoints";

function baseOmissions(overrides: Partial<Omissions> = {}): Omissions {
  return {
    untracked_found: 2,
    untracked_admitted: 2,
    env_files: 0,
    secret_flagged: 0,
    unreadable_or_special: 0,
    too_large: 0,
    nested_repos: 0,
    tool_state: 0,
    wholesale: null,
    wholesale_detail: null,
    cap_files: 200,
    cap_bytes: 5_000_000,
    found_bytes: 1_024,
    ...overrides,
  };
}

function sampleTurn(overrides: Partial<TurnCheckpointSummary> = {}): TurnCheckpointSummary {
  return {
    id: "turn-001",
    ref_name: "refs/gitpulse/turns/repo/turn-001",
    commit: "abcdef123456",
    tree: "123456abcdef",
    parent: "000000111111",
    created_at: 1_700_000_000,
    label: "Fix auth retry",
    event: "turn_end",
    session_id: "sess-42",
    branch: "feat/auth",
    files: 3,
    additions: 20,
    deletions: 5,
    stats_complete: true,
    omissions: baseOmissions(),
    ...overrides,
  };
}

describe("turnCheckpoints IPC wrappers", () => {
  it("calls list, diff, and restore commands with exact parameter names", async () => {
    invoke.mockClear();
    await listTurnCheckpoints("/tmp/repo", 25);
    await diffTurnCheckpoint("/tmp/repo", "turn-001", "turn-000");
    await restoreTurnCheckpoint("/tmp/repo", "refs/gitpulse/turns/key/001", {
      worktreePath: "/tmp/wt",
      force: true,
    });
    expect(invoke.mock.calls).toEqual([
      ["cmd_list_turn_checkpoints", { repoPath: "/tmp/repo", limit: 25 }],
      ["cmd_diff_turn_checkpoint", { repoPath: "/tmp/repo", id: "turn-001", against: "turn-000" }],
      [
        "cmd_restore_turn_checkpoint",
        {
          repoPath: "/tmp/repo",
          worktreePath: "/tmp/wt",
          checkpointRef: "refs/gitpulse/turns/key/001",
          force: true,
        },
      ],
    ]);
  });
});

describe("turnCheckpoints helpers", () => {
  it("counts and formats guardrail omissions", () => {
    const omissions = baseOmissions({
      untracked_found: 5,
      untracked_admitted: 3,
      env_files: 1,
      secret_flagged: 2,
      too_large: 1,
      wholesale: "cap_bytes",
      wholesale_detail: "12 MB",
    });
    expect(totalOmittedFiles(omissions)).toBe(6);
    expect(formatOmissionSummary(omissions)).toEqual([
      "Skipped untracked snapshot (cap_bytes: 12 MB)",
      "1 .env file excluded",
      "2 secret-flagged files excluded",
      "1 oversized file skipped",
    ]);

    const perFileOmissions = baseOmissions({
      untracked_found: 4,
      untracked_admitted: 1,
      unreadable_or_special: 2,
      nested_repos: 1,
    });
    expect(totalOmittedFiles(perFileOmissions)).toBe(6);
    expect(formatOmissionSummary(perFileOmissions)).toEqual([
      "3 untracked files skipped by cap",
      "2 unreadable or special files skipped",
      "1 nested repository skipped",
    ]);
  });

  it("filters turns across label, branch, session, id, and commit", () => {
    const turns = [
      sampleTurn({ id: "t-1", label: "Implement billing", branch: "feat/pay" }),
      sampleTurn({ id: "t-2", label: "Refactor sidebar", session_id: "codex-9" }),
    ];
    expect(filterTurnCheckpoints(turns, "")).toHaveLength(2);
    expect(filterTurnCheckpoints(turns, "feat/pay").map((t) => t.id)).toEqual(["t-1"]);
    expect(filterTurnCheckpoints(turns, "codex-9").map((t) => t.id)).toEqual(["t-2"]);
  });

  it("formats relative timestamps cleanly", () => {
    const now = 1_700_005_000;
    expect(formatRelativeTurnTime(now - 30, now)).toBe("just now");
    expect(formatRelativeTurnTime(now - 300, now)).toBe("5m ago");
    expect(formatRelativeTurnTime(now - 7_200, now)).toBe("2h ago");
    expect(formatRelativeTurnTime(now - 172_800, now)).toBe("2d ago");
  });

  it("detects dirty-worktree restore errors across string, Error, and IPC error objects", () => {
    expect(isDirtyWorktreeRestoreError("working tree has uncommitted changes; pass force=true")).toBe(true);
    expect(isDirtyWorktreeRestoreError(new Error("working tree became dirty before restore"))).toBe(true);
    expect(isDirtyWorktreeRestoreError({ message: "pass force=true to overwrite" })).toBe(true);
    expect(isDirtyWorktreeRestoreError({ message: "checkpoint ref not found" })).toBe(false);
    expect(isDirtyWorktreeRestoreError(null)).toBe(false);
  });
});

describe("confirmAndRestoreTurnCheckpoint", () => {
  const sampleOutcome: TurnCheckpointRestore = {
    checkpoint_ref: "refs/gitpulse/turns/key/001",
    commit: "abcdef123456",
    tree: "123456abcdef",
    branch: "main",
    head_before: "000000111111",
    head_after: "000000111111",
    op_snapshot_ref: "refs/gitpulse/ops/00042",
    op_snapshot_seq: 42,
    forced: false,
  };

  it("restores a clean worktree after one confirmation with force=false and returns undo snapshot ref", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true);
    const restore = vi.fn().mockResolvedValueOnce(sampleOutcome);

    const outcome = await confirmAndRestoreTurnCheckpoint({
      repoPath: "/tmp/repo",
      checkpointRef: sampleOutcome.checkpoint_ref,
      label: "Fix auth",
      shortCommit: "abcdef1",
      confirm,
      restore,
    });

    expect(confirm).toHaveBeenCalledTimes(1);
    expect(restore).toHaveBeenCalledTimes(1);
    expect(restore).toHaveBeenCalledWith("/tmp/repo", sampleOutcome.checkpoint_ref, { force: false });
    expect(outcome?.op_snapshot_ref).toBe("refs/gitpulse/ops/00042");
  });

  it("prompts a second destructive confirmation before forcing a dirty worktree", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(true);
    const restore = vi
      .fn()
      .mockRejectedValueOnce({
        message: "working tree has uncommitted changes; pass force=true to overwrite them",
      })
      .mockResolvedValueOnce({ ...sampleOutcome, forced: true });

    const outcome = await confirmAndRestoreTurnCheckpoint({
      repoPath: "/tmp/repo",
      checkpointRef: sampleOutcome.checkpoint_ref,
      label: "Fix auth",
      shortCommit: "abcdef1",
      confirm,
      restore,
    });

    expect(confirm).toHaveBeenCalledTimes(2);
    expect(confirm.mock.calls[1][0].destructive).toBe(true);
    expect(restore).toHaveBeenNthCalledWith(1, "/tmp/repo", sampleOutcome.checkpoint_ref, {
      force: false,
    });
    expect(restore).toHaveBeenNthCalledWith(2, "/tmp/repo", sampleOutcome.checkpoint_ref, {
      force: true,
    });
    expect(outcome?.forced).toBe(true);
  });

  it("aborts cleanly when the user cancels either confirmation", async () => {
    const cancelFirst = vi.fn().mockResolvedValueOnce(false);
    const restore = vi.fn();
    expect(
      await confirmAndRestoreTurnCheckpoint({
        repoPath: "/tmp/repo",
        checkpointRef: sampleOutcome.checkpoint_ref,
        label: "Fix auth",
        shortCommit: "abcdef1",
        confirm: cancelFirst,
        restore,
      }),
    ).toBeNull();
    expect(restore).not.toHaveBeenCalled();

    const cancelSecond = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(false);
    restore.mockRejectedValueOnce(new Error("working tree has uncommitted changes"));
    expect(
      await confirmAndRestoreTurnCheckpoint({
        repoPath: "/tmp/repo",
        checkpointRef: sampleOutcome.checkpoint_ref,
        label: "Fix auth",
        shortCommit: "abcdef1",
        confirm: cancelSecond,
        restore,
      }),
    ).toBeNull();
    expect(restore).toHaveBeenCalledTimes(1);
  });

  it("rethrows non-dirty errors without prompting to force", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true);
    const restore = vi.fn().mockRejectedValueOnce(new Error("bare repository"));

    await expect(
      confirmAndRestoreTurnCheckpoint({
        repoPath: "/tmp/repo",
        checkpointRef: sampleOutcome.checkpoint_ref,
        label: "Fix auth",
        shortCommit: "abcdef1",
        confirm,
        restore,
      }),
    ).rejects.toThrow("bare repository");
    expect(confirm).toHaveBeenCalledTimes(1);
  });
});
