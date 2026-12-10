import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  buildRestoreConfirmMessage,
  diffTurnCheckpoint,
  executeGuardedCheckpointRestore,
  filterTurnCheckpoints,
  formatOmissionSummary,
  formatRelativeTurnTime,
  getTurnCheckpointSettings,
  isDirtyWorktreeRestoreError,
  listTurnCheckpoints,
  restoreTurnCheckpoint,
  saveTurnCheckpointSettings,
  totalOmittedFiles,
  undoTurnCheckpointRestore,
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

  it("calls settings get/save commands with exact parameter names", async () => {
    invoke.mockClear();
    await getTurnCheckpointSettings();
    await saveTurnCheckpointSettings({ enabled: true });
    expect(invoke.mock.calls).toEqual([
      ["cmd_turn_checkpoint_settings"],
      ["cmd_turn_checkpoint_settings_save", { settings: { enabled: true } }],
    ]);
  });

  it("detects dirty-worktree restore refusals without matching unrelated errors", () => {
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
    expect(isDirtyWorktreeRestoreError(new Error("a merge is in progress"))).toBe(false);
  });

  it("builds restore confirmation copy with label, short hash, and omission warnings", () => {
    const cleanMsg = buildRestoreConfirmMessage(sampleTurn(), "abcdef1");
    expect(cleanMsg).toContain("Fix auth retry");
    expect(cleanMsg).toContain("abcdef1");
    expect(cleanMsg).not.toContain("checkpoint omissions");

    const omittedMsg = buildRestoreConfirmMessage(
      sampleTurn({ omissions: baseOmissions({ env_files: 2 }) }),
      "abcdef1",
    );
    expect(omittedMsg).toContain("Warning — checkpoint omissions");
    expect(omittedMsg).toContain("2 .env files excluded");

    const wholesaleMsg = buildRestoreConfirmMessage(
      sampleTurn({ omissions: baseOmissions({ wholesale: "cap_files" }) }),
      "abcdef1",
    );
    expect(wholesaleMsg).toContain("Skipped untracked snapshot (cap_files)");
  });

  it("resolves pre-restore op snapshot and calls cmd_undo_op_snapshot", async () => {
    invoke.mockReset();
    invoke
      .mockResolvedValueOnce({
        entries: [
          {
            seq: 9,
            op_ref: "refs/gitpulse/ops/9",
            snapshot_oid: "abc",
            created_at: 1,
            command: "turn_checkpoint.restore",
            head_ref: "refs/heads/main",
            head_oid: "111",
            stash_oid: null,
            refs: [{ refname: "refs/heads/main", oid: "111", current_oid: "111" }],
          },
        ],
        total: 1,
        truncated: false,
      })
      .mockResolvedValueOnce({ policy: {}, output: { seq: 9 } });

    await undoTurnCheckpointRestore("/tmp/repo", "refs/gitpulse/ops/9", 9);
    expect(invoke.mock.calls).toEqual([
      ["cmd_list_op_snapshots", { repoPath: "/tmp/repo", limit: 50 }],
      [
        "cmd_undo_op_snapshot",
        {
          repoPath: "/tmp/repo",
          plan: {
            seq: 9,
            expected_refs: [{ refname: "refs/heads/main", expected_oid: "111" }],
            confirm_dirty: true,
          },
        },
      ],
    ]);

    invoke.mockReset();
    invoke.mockResolvedValueOnce({ entries: [], total: 0, truncated: false });
    await expect(
      undoTurnCheckpointRestore("/tmp/repo", "refs/gitpulse/ops/99", 99),
    ).rejects.toThrow("refs/gitpulse/ops/99");
  });

  it("handles cancel, non-dirty failure, retry failure, and undo failure in executeGuardedCheckpointRestore", async () => {
    const sampleRestored: TurnCheckpointRestore = {
      checkpoint_ref: "refs/gitpulse/turns/repo/turn-001",
      commit: "abcdef123456",
      tree: "123456abcdef",
      branch: "refs/heads/main",
      head_before: "111",
      head_after: "111",
      op_snapshot_ref: "refs/gitpulse/ops/2",
      op_snapshot_seq: 2,
      forced: false,
    };

    // 1. User cancels initial confirm.
    const restoreCancel = vi.fn();
    expect(
      await executeGuardedCheckpointRestore("/tmp/repo", sampleTurn(), {
        confirm: vi.fn().mockResolvedValue(false),
        restore: restoreCancel,
        notifySuccess: vi.fn(),
        notifyInfo: vi.fn(),
        notifyError: vi.fn(),
        describeFailure: String,
        shortCommit: (s) => s.slice(0, 7),
      }),
    ).toBeNull();
    expect(restoreCancel).not.toHaveBeenCalled();

    // 2. Non-dirty error notifies error without second confirm.
    const notifyError = vi.fn();
    const confirmNonDirty = vi.fn().mockResolvedValue(true);
    expect(
      await executeGuardedCheckpointRestore("/tmp/repo", sampleTurn(), {
        confirm: confirmNonDirty,
        restore: vi.fn().mockRejectedValue(new Error("rebase in progress")),
        notifySuccess: vi.fn(),
        notifyInfo: vi.fn(),
        notifyError,
        describeFailure: (e) => (e as Error).message,
        shortCommit: (s) => s.slice(0, 7),
      }),
    ).toBeNull();
    expect(confirmNonDirty).toHaveBeenCalledTimes(1);
    expect(notifyError).toHaveBeenCalledWith("rebase in progress");

    // 3. Force retry fails and notifies error.
    const notifyRetryError = vi.fn();
    expect(
      await executeGuardedCheckpointRestore("/tmp/repo", sampleTurn(), {
        confirm: vi.fn().mockResolvedValue(true),
        restore: vi
          .fn()
          .mockRejectedValueOnce(new Error("working tree has uncommitted changes; pass force=true"))
          .mockRejectedValueOnce(new Error("policy denied")),
        notifySuccess: vi.fn(),
        notifyInfo: vi.fn(),
        notifyError: notifyRetryError,
        describeFailure: (e) => (e as Error).message,
        shortCommit: (s) => s.slice(0, 7),
      }),
    ).toBeNull();
    expect(notifyRetryError).toHaveBeenCalledWith("policy denied");

    // 4. Undo failure notifies error and returns false so toast stays open.
    let capturedOnClick: (() => Promise<boolean | void>) | undefined;
    const notifyUndoError = vi.fn();
    await executeGuardedCheckpointRestore("/tmp/repo", sampleTurn(), {
      confirm: vi.fn().mockResolvedValue(true),
      restore: vi.fn().mockResolvedValue(sampleRestored),
      undo: vi.fn().mockRejectedValue(new Error("snapshot moved")),
      notifySuccess: (_msg, action) => {
        capturedOnClick = action.onClick;
      },
      notifyInfo: vi.fn(),
      notifyError: notifyUndoError,
      describeFailure: (e) => (e as Error).message,
      shortCommit: (s) => s.slice(0, 7),
    });
    expect(await capturedOnClick?.()).toBe(false);
    expect(notifyUndoError).toHaveBeenCalledWith("snapshot moved");
  });
});
