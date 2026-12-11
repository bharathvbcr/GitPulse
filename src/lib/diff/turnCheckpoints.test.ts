import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../ipc/invoke")>();
  return { ...actual, invoke };
});

import { IpcError } from "../ipc/invoke";

import {
  classifyTurnCheckpointsEmptyState,
  diffTurnCheckpoint,
  filterTurnCheckpoints,
  formatOmissionSummary,
  formatRelativeTurnTime,
  getTurnCheckpointSettings,
  isDirtyWorktreeRestoreError,
  listTurnCheckpoints,
  restoreTurnCheckpoint,
  runRestoreTurnCheckpointFlow,
  saveTurnCheckpointSettings,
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
  it("calls settings get and save commands with exact parameter names", async () => {
    invoke.mockClear();
    await getTurnCheckpointSettings();
    await saveTurnCheckpointSettings({ enabled: true });
    expect(invoke.mock.calls).toEqual([
      ["cmd_turn_checkpoint_settings"],
      ["cmd_turn_checkpoint_settings_save", { settings: { enabled: true } }],
    ]);
  });
});

describe("turnCheckpoints empty-state and restore helpers", () => {
  const sampleRestore = (forced = false): TurnCheckpointRestore => ({
    checkpoint_ref: "refs/gitpulse/turns/repo/turn-001",
    commit: "abcdef123456",
    tree: "123456abcdef",
    branch: "feat/auth",
    head_before: "000000111111",
    head_after: "000000111111",
    op_snapshot_ref: "refs/gitpulse/ops/repo/000042",
    op_snapshot_seq: 42,
    forced,
  });

  it("classifies empty states for filtered, non-macOS, disabled, and active waiting hosts", () => {
    expect(
      classifyTurnCheckpointsEmptyState({ isMac: true, captureEnabled: false, totalEntries: 3 }),
    ).toBe("filtered");
    expect(
      classifyTurnCheckpointsEmptyState({ isMac: false, captureEnabled: false, totalEntries: 0 }),
    ).toBe("unsupported");
    expect(
      classifyTurnCheckpointsEmptyState({ isMac: false, captureEnabled: true, totalEntries: 0 }),
    ).toBe("unsupported");
    expect(
      classifyTurnCheckpointsEmptyState({ isMac: true, captureEnabled: false, totalEntries: 0 }),
    ).toBe("disabled");
    expect(
      classifyTurnCheckpointsEmptyState({ isMac: true, captureEnabled: true, totalEntries: 0 }),
    ).toBe("waiting");
  });

  it("detects dirty-worktree restore refusal errors accurately via typed IpcErrorKind", () => {
    expect(
      isDirtyWorktreeRestoreError(
        new IpcError(
          "dirty_worktree",
          "working tree has uncommitted changes; pass force=true to overwrite them",
        ),
      ),
    ).toBe(true);
    expect(
      isDirtyWorktreeRestoreError({
        kind: "dirty_worktree",
        message: "working tree became dirty before restore; pass force=true to overwrite",
      }),
    ).toBe(true);
    // Unclassified errors with matching prose must never trigger a forced overwrite prompt.
    expect(
      isDirtyWorktreeRestoreError(
        new Error("working tree has uncommitted changes; pass force=true to overwrite them"),
      ),
    ).toBe(false);
    expect(
      isDirtyWorktreeRestoreError(
        new IpcError("unclassified", "working tree has uncommitted changes; pass force=true to overwrite them"),
      ),
    ).toBe(false);
    expect(isDirtyWorktreeRestoreError(new Error("cannot restore checkpoint into a bare repository"))).toBe(
      false,
    );
  });

  it("restores a clean worktree on the first attempt with force: false after confirmation", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true);
    const restore = vi.fn().mockResolvedValueOnce(sampleRestore(false));
    const checkpoint = sampleTurn();

    const outcome = await runRestoreTurnCheckpointFlow({
      repoPath: "/tmp/repo",
      checkpoint,
      confirm,
      restore,
    });

    expect(outcome).toEqual({ status: "restored", result: sampleRestore(false) });
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(restore).toHaveBeenCalledTimes(1);
    expect(restore).toHaveBeenCalledWith("/tmp/repo", checkpoint.ref_name, { force: false });
  });

  it("cancels restore without calling backend when initial confirmation is declined", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(false);
    const restore = vi.fn();

    const outcome = await runRestoreTurnCheckpointFlow({
      repoPath: "/tmp/repo",
      checkpoint: sampleTurn(),
      confirm,
      restore,
    });

    expect(outcome).toEqual({ status: "cancelled" });
    expect(restore).not.toHaveBeenCalled();
  });

  it("prompts for destructive overwrite and retries with force: true on dirty worktree refusal", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(true);
    const restore = vi
      .fn()
      .mockRejectedValueOnce(
        new IpcError(
          "dirty_worktree",
          "working tree has uncommitted changes; pass force=true to overwrite them",
        ),
      )
      .mockResolvedValueOnce(sampleRestore(true));
    const checkpoint = sampleTurn();

    const outcome = await runRestoreTurnCheckpointFlow({
      repoPath: "/tmp/repo",
      checkpoint,
      confirm,
      restore,
    });

    expect(outcome).toEqual({ status: "restored", result: sampleRestore(true) });
    expect(confirm).toHaveBeenCalledTimes(2);
    expect(confirm.mock.calls[1][0]).toMatchObject({
      destructive: true,
      confirmLabel: "Overwrite and restore",
    });
    expect(restore.mock.calls).toEqual([
      ["/tmp/repo", checkpoint.ref_name, { force: false }],
      ["/tmp/repo", checkpoint.ref_name, { force: true }],
    ]);
  });

  it("does not retry with force: true when dirty worktree overwrite confirmation is declined", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(false);
    const restore = vi
      .fn()
      .mockRejectedValueOnce(
        new IpcError(
          "dirty_worktree",
          "working tree has uncommitted changes; pass force=true to overwrite them",
        ),
      );
    const checkpoint = sampleTurn();

    const outcome = await runRestoreTurnCheckpointFlow({
      repoPath: "/tmp/repo",
      checkpoint,
      confirm,
      restore,
    });

    expect(outcome).toEqual({ status: "cancelled" });
    expect(restore).toHaveBeenCalledTimes(1);
    expect(restore).toHaveBeenCalledWith("/tmp/repo", checkpoint.ref_name, { force: false });
  });

  it("rethrows non-dirty restore errors without prompting for overwrite", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true);
    const restore = vi.fn().mockRejectedValueOnce(new Error("checkpoint ref not found"));

    await expect(
      runRestoreTurnCheckpointFlow({
        repoPath: "/tmp/repo",
        checkpoint: sampleTurn(),
        confirm,
        restore,
      }),
    ).rejects.toThrow("checkpoint ref not found");
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(restore).toHaveBeenCalledTimes(1);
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
});
