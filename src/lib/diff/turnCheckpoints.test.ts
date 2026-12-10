import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  canApplyTurnCheckpointRewind,
  diffTurnCheckpoint,
  filterTurnCheckpoints,
  formatCheckpointScopeLabel,
  formatOmissionSummary,
  formatRelativeTurnTime,
  getTurnCheckpointSettings,
  listTurnCheckpoints,
  previewTurnCheckpointRestore,
  restoreTurnCheckpoint,
  saveTurnCheckpointSettings,
  totalOmittedFiles,
  undoTurnCheckpointRestore,
  type Omissions,
  type TurnCheckpointRestorePreview,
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

  it("calls settings, preview, and undo commands with exact parameter names", async () => {
    invoke.mockReset();
    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_list_op_snapshots") {
        return {
          entries: [
            {
              seq: 7,
              op_ref: "refs/gitpulse/ops/7",
              snapshot_oid: "bbbb",
              created_at: 1_700_000_000,
              command: "turn_checkpoint.restore",
              head_ref: "refs/heads/main",
              head_oid: "aaaa",
              stash_oid: null,
              refs: [
                {
                  refname: "refs/heads/main",
                  oid: "aaaa",
                  current_oid: "aaaa",
                },
              ],
            },
          ],
          total: 1,
          truncated: false,
        };
      }
      return {};
    });

    await getTurnCheckpointSettings("/tmp/repo");
    await saveTurnCheckpointSettings({ repoPath: "/tmp/repo", repoEnabled: true });
    await previewTurnCheckpointRestore("/tmp/repo", "refs/gitpulse/turns/key/001");
    await undoTurnCheckpointRestore("/tmp/repo", "refs/gitpulse/ops/7", 7);

    expect(invoke.mock.calls).toEqual([
      ["cmd_turn_checkpoint_settings", { repoPath: "/tmp/repo" }],
      [
        "cmd_turn_checkpoint_settings_save",
        {
          repoPath: "/tmp/repo",
          globalEnabled: null,
          repoEnabled: true,
          clearRepoOverride: false,
        },
      ],
      [
        "cmd_preview_turn_checkpoint_restore",
        {
          repoPath: "/tmp/repo",
          worktreePath: null,
          checkpointRef: "refs/gitpulse/turns/key/001",
        },
      ],
      ["cmd_list_op_snapshots", { repoPath: "/tmp/repo", limit: 50 }],
      [
        "cmd_undo_op_snapshot",
        {
          repoPath: "/tmp/repo",
          plan: {
            seq: 7,
            expected_refs: [{ refname: "refs/heads/main", expected_oid: "aaaa" }],
            confirm_dirty: true,
          },
        },
      ],
    ]);
  });
});

describe("turnCheckpoints rewind helpers", () => {
  it("formats per-repo and global scope labels", () => {
    expect(formatCheckpointScopeLabel(null)).toBe("Checkpoints: Off (Global)");
    expect(
      formatCheckpointScopeLabel({
        global_enabled: false,
        repo_common_dir: "/repo/.git",
        repo_override: true,
        effective_enabled: true,
        repos: { "/repo/.git": true },
      }),
    ).toBe("Checkpoints: On (This repo)");
    expect(
      formatCheckpointScopeLabel({
        global_enabled: true,
        repo_common_dir: "/repo/.git",
        repo_override: false,
        effective_enabled: false,
        repos: { "/repo/.git": false },
      }),
    ).toBe("Checkpoints: Off (This repo)");
    expect(
      formatCheckpointScopeLabel({
        global_enabled: true,
        repo_common_dir: "/repo/.git",
        repo_override: null,
        effective_enabled: true,
        repos: {},
      }),
    ).toBe("Checkpoints: On (Global)");
  });

  it("gates Apply rewind on overwrite confirmation when dirty and on parked operations", () => {
    const cleanPreview: TurnCheckpointRestorePreview = {
      checkpoint_ref: "refs/gitpulse/turns/k/1",
      commit: "abcdef123456",
      tree: "123456abcdef",
      branch: "main",
      dirty: false,
      parked_op: null,
      tracked_to_revert: [{ path: "src/auth.ts", status: "modified" }],
      tracked_revert_count: 1,
      overwritten_files: [],
      overwritten_count: 0,
      omissions: baseOmissions(),
      truncated: false,
    };
    expect(canApplyTurnCheckpointRewind(cleanPreview, false)).toBe(true);
    expect(canApplyTurnCheckpointRewind({ ...cleanPreview, dirty: true }, false)).toBe(false);
    expect(canApplyTurnCheckpointRewind({ ...cleanPreview, dirty: true }, true)).toBe(true);
    expect(canApplyTurnCheckpointRewind({ ...cleanPreview, parked_op: "rebase" }, true)).toBe(false);
    expect(canApplyTurnCheckpointRewind(cleanPreview, true, true)).toBe(false);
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
