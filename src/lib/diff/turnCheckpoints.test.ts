import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  diffTurnCheckpoint,
  diffTurnCheckpointFile,
  executeTurnRestoreAttempt,
  filterTurnCheckpoints,
  formatOmissionSummary,
  formatRelativeTurnTime,
  isDirtyWorktreeRestoreError,
  listTurnCheckpointFiles,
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

  it("calls per-file list and diff commands with exact parameter names", async () => {
    invoke.mockClear();
    await listTurnCheckpointFiles("/tmp/repo", "turn-002", "turn-001");
    await diffTurnCheckpointFile("/tmp/repo", "turn-002", "src/new.ts", {
      against: "turn-001",
      oldPath: "src/old.ts",
    });
    expect(invoke.mock.calls).toEqual([
      [
        "cmd_list_turn_checkpoint_files",
        { repoPath: "/tmp/repo", id: "turn-002", against: "turn-001" },
      ],
      [
        "cmd_diff_turn_checkpoint_file",
        {
          repoPath: "/tmp/repo",
          id: "turn-002",
          against: "turn-001",
          filePath: "src/new.ts",
          oldPath: "src/old.ts",
        },
      ],
    ]);
  });
});

describe("turn checkpoint restore state transitions", () => {
  const sampleRestore: TurnCheckpointRestore = {
    checkpoint_ref: "refs/gitpulse/turns/key/001",
    commit: "abcdef123456",
    tree: "123456abcdef",
    branch: "main",
    head_before: "111111",
    head_after: "111111",
    op_snapshot_ref: "refs/gitpulse/ops/00000001",
    op_snapshot_seq: 1,
    forced: false,
  };

  it("detects dirty-worktree restore refusals", () => {
    expect(
      isDirtyWorktreeRestoreError(
        "working tree has uncommitted changes; pass force=true to overwrite them",
      ),
    ).toBe(true);
    expect(
      isDirtyWorktreeRestoreError({
        message: "working tree became dirty before restore; pass force=true to overwrite",
      }),
    ).toBe(true);
    expect(isDirtyWorktreeRestoreError("cannot restore checkpoint while a rebase is in progress")).toBe(
      false,
    );
  });

  it("succeeds directly on a clean worktree with force: false", async () => {
    const restoreFn = vi.fn().mockResolvedValue(sampleRestore);
    const state = await executeTurnRestoreAttempt(
      "/tmp/repo",
      sampleRestore.checkpoint_ref,
      false,
      String,
      restoreFn,
    );
    expect(restoreFn).toHaveBeenCalledWith("/tmp/repo", sampleRestore.checkpoint_ref, { force: false });
    expect(state).toEqual({ phase: "success", result: sampleRestore });
  });

  it("prompts for force confirmation on a dirty worktree before retrying with force: true", async () => {
    const restoreFn = vi
      .fn()
      .mockRejectedValueOnce(
        new Error("working tree has uncommitted changes; pass force=true to overwrite them"),
      )
      .mockResolvedValueOnce({ ...sampleRestore, forced: true });

    const first = await executeTurnRestoreAttempt(
      "/tmp/repo",
      sampleRestore.checkpoint_ref,
      false,
      (e) => (e instanceof Error ? e.message : String(e)),
      restoreFn,
    );
    expect(restoreFn).toHaveBeenNthCalledWith(1, "/tmp/repo", sampleRestore.checkpoint_ref, {
      force: false,
    });
    expect(first.phase).toBe("confirm-dirty");

    const retry = await executeTurnRestoreAttempt(
      "/tmp/repo",
      sampleRestore.checkpoint_ref,
      true,
      (e) => (e instanceof Error ? e.message : String(e)),
      restoreFn,
    );
    expect(restoreFn).toHaveBeenNthCalledWith(2, "/tmp/repo", sampleRestore.checkpoint_ref, {
      force: true,
    });
    expect(retry).toEqual({ phase: "success", result: { ...sampleRestore, forced: true } });
  });

  it("surfaces non-dirty errors without entering confirm-dirty", async () => {
    const restoreFn = vi
      .fn()
      .mockRejectedValue(new Error("cannot restore checkpoint while a rebase is in progress"));
    const state = await executeTurnRestoreAttempt(
      "/tmp/repo",
      sampleRestore.checkpoint_ref,
      false,
      (e) => (e instanceof Error ? e.message : String(e)),
      restoreFn,
    );
    expect(state).toEqual({
      phase: "error",
      message: "cannot restore checkpoint while a rebase is in progress",
    });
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
