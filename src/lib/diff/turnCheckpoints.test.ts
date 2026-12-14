import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  captureTurnCheckpoint,
  checkpointKeyOf,
  defaultForkBranchName,
  diffTurnCheckpoint,
  filterTurnCheckpoints,
  forkTurnCheckpoint,
  formatOmissionSummary,
  formatRelativeTurnTime,
  getTurnCheckpointSettings,
  isDirtyTreeRestoreError,
  listTurnCheckpoints,
  restoreTurnCheckpoint,
  saveTurnCheckpointSettings,
  totalOmittedFiles,
  type Omissions,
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
  it("calls list, diff, restore, capture, fork, and settings commands with exact parameter names", async () => {
    invoke.mockClear();
    await listTurnCheckpoints("/tmp/repo", 25);
    await listTurnCheckpoints("/tmp/repo", 50, true);
    await diffTurnCheckpoint("/tmp/repo", "turn-001", "turn-000");
    await diffTurnCheckpoint("/tmp/repo", "turn-001", null, {
      checkpointRef: "refs/gitpulse/turns/other/turn-001",
      againstRef: "refs/gitpulse/turns/other/turn-000",
    });
    await restoreTurnCheckpoint("/tmp/repo", "refs/gitpulse/turns/key/001", {
      worktreePath: "/tmp/wt",
      force: true,
    });
    await getTurnCheckpointSettings();
    await saveTurnCheckpointSettings({ enabled: true });
    await captureTurnCheckpoint("/tmp/repo", "Before refactor");
    await forkTurnCheckpoint(
      "/tmp/repo",
      "refs/gitpulse/turns/key/001",
      "checkpoint/try-1",
      "/tmp/wt-fork",
    );
    expect(invoke.mock.calls).toEqual([
      ["cmd_list_turn_checkpoints", { repoPath: "/tmp/repo", limit: 25, allBranches: false }],
      ["cmd_list_turn_checkpoints", { repoPath: "/tmp/repo", limit: 50, allBranches: true }],
      [
        "cmd_diff_turn_checkpoint",
        {
          repoPath: "/tmp/repo",
          id: "turn-001",
          against: "turn-000",
          checkpointRef: null,
          againstRef: null,
        },
      ],
      [
        "cmd_diff_turn_checkpoint",
        {
          repoPath: "/tmp/repo",
          id: "turn-001",
          against: null,
          checkpointRef: "refs/gitpulse/turns/other/turn-001",
          againstRef: "refs/gitpulse/turns/other/turn-000",
        },
      ],
      [
        "cmd_restore_turn_checkpoint",
        {
          repoPath: "/tmp/repo",
          worktreePath: "/tmp/wt",
          checkpointRef: "refs/gitpulse/turns/key/001",
          force: true,
        },
      ],
      ["cmd_turn_checkpoint_settings"],
      ["cmd_turn_checkpoint_settings_save", { settings: { enabled: true } }],
      ["cmd_capture_turn_checkpoint", { repoPath: "/tmp/repo", label: "Before refactor" }],
      [
        "cmd_fork_turn_checkpoint",
        {
          repoPath: "/tmp/repo",
          checkpointRef: "refs/gitpulse/turns/key/001",
          branchName: "checkpoint/try-1",
          worktreePath: "/tmp/wt-fork",
        },
      ],
    ]);
  });
});

describe("turnCheckpoints helpers", () => {
  it("extracts checkpoint keys, detects dirty-tree restore errors, and builds fork branch names", () => {
    expect(checkpointKeyOf("refs/gitpulse/turns/abc123/turn-001")).toBe("abc123");
    expect(checkpointKeyOf("refs/heads/main")).toBeNull();
    expect(isDirtyTreeRestoreError("Refused: worktree has uncommitted changes; pass force=true")).toBe(
      true,
    );
    expect(isDirtyTreeRestoreError("Repository not found")).toBe(false);
    expect(defaultForkBranchName(sampleTurn({ id: "turn-001", branch: "feat/auth" }))).toBe(
      "checkpoint/rn-001",
    );
    expect(defaultForkBranchName(sampleTurn({ id: "!!!", commit: "abcdef123456" }))).toBe(
      "checkpoint/abcdef1",
    );
  });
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
