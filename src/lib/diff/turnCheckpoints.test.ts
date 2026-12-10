import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  canApplyTurnCheckpointRewind,
  diffTurnCheckpoint,
  diffTurnCheckpointFile,
  executeTurnCheckpointRestore,
  filterTurnCheckpoints,
  formatCheckpointScopeLabel,
  formatOmissionSummary,
  formatRelativeTurnTime,
  getTurnCheckpointPolicy,
  getTurnCheckpointSettings,
  groupTurnsBySession,
  isDirtyWorktreeRestoreError,
  listTurnCheckpointFiles,
  listTurnCheckpoints,
  nextTurnIndexForKey,
  repoDisplayNameFromCommonDir,
  previewTurnCheckpointRestore,
  restoreTurnCheckpoint,
  restoreTurnCheckpointFiles,
  saveTurnCheckpointPolicy,
  saveTurnCheckpointSettings,
  totalOmittedFiles,
  undoTurnCheckpointRestore,
  type Omissions,
  type TurnCheckpointRestore,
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

  it("forwards positive offset to cmd_list_turn_checkpoints when loading older pages", async () => {
    invoke.mockClear();
    await listTurnCheckpoints("/tmp/repo", 50, 50);
    expect(invoke.mock.calls).toEqual([
      ["cmd_list_turn_checkpoints", { repoPath: "/tmp/repo", limit: 50, offset: 50 }],
    ]);
  });

  it("calls get and save turn checkpoint settings commands with exact parameter names", async () => {
    invoke.mockClear();
    await getTurnCheckpointSettings();
    await saveTurnCheckpointSettings({ enabled: true });
    expect(invoke.mock.calls).toEqual([
      ["cmd_turn_checkpoint_settings"],
      ["cmd_turn_checkpoint_settings_save", { settings: { enabled: true } }],
    ]);
  });
});

describe("turnCheckpoint restore workflow", () => {
  function sampleRestore(overrides: Partial<TurnCheckpointRestore> = {}): TurnCheckpointRestore {
    return {
      checkpoint_ref: "refs/gitpulse/turns/repo/turn-001",
      commit: "abcdef123456",
      tree: "123456abcdef",
      branch: "refs/heads/feat/auth",
      head_before: "1111111",
      head_after: "1111111",
      op_snapshot_ref: "refs/gitpulse/ops/00042",
      op_snapshot_seq: 42,
      forced: false,
      ...overrides,
    };
  }

  it("detects dirty-worktree refusals and ignores other backend errors", () => {
    expect(
      isDirtyWorktreeRestoreError(
        "working tree has uncommitted changes; pass force=true to overwrite them",
      ),
    ).toBe(true);
    expect(
      isDirtyWorktreeRestoreError(
        new Error("working tree became dirty before restore; pass force=true to overwrite"),
      ),
    ).toBe(true);
    expect(isDirtyWorktreeRestoreError("cannot restore checkpoint into a bare repository")).toBe(false);
    expect(isDirtyWorktreeRestoreError("rebase in progress; finish or abort it first")).toBe(false);
  });

  it("stops cleanly when the initial confirmation is cancelled", async () => {
    const confirm = vi.fn().mockResolvedValue(false);
    const restore = vi.fn();
    const refreshRepo = vi.fn();
    const refreshTurns = vi.fn();
    const notifySuccess = vi.fn();

    const outcome = await executeTurnCheckpointRestore("/tmp/repo", sampleTurn(), {
      confirm,
      restore,
      refreshRepo,
      refreshTurns,
      notifySuccess,
    });

    expect(outcome).toEqual({ status: "cancelled" });
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(confirm.mock.calls[0][0].message).toContain("undoable pre-restore snapshot");
    expect(restore).not.toHaveBeenCalled();
    expect(refreshRepo).not.toHaveBeenCalled();
    expect(refreshTurns).not.toHaveBeenCalled();
    expect(notifySuccess).not.toHaveBeenCalled();
  });

  it("restores cleanly with force=false, refreshes repo and turns, and notifies with snapshot seq", async () => {
    const result = sampleRestore({ op_snapshot_seq: 17 });
    const confirm = vi.fn().mockResolvedValue(true);
    const restore = vi.fn().mockResolvedValue(result);
    const refreshRepo = vi.fn().mockResolvedValue(undefined);
    const refreshTurns = vi.fn().mockResolvedValue(undefined);
    const notifySuccess = vi.fn();

    const outcome = await executeTurnCheckpointRestore("/tmp/repo", sampleTurn(), {
      confirm,
      restore,
      refreshRepo,
      refreshTurns,
      notifySuccess,
    });

    expect(outcome).toEqual({ status: "restored", result });
    expect(restore).toHaveBeenCalledWith("/tmp/repo", "refs/gitpulse/turns/repo/turn-001", {
      force: false,
    });
    expect(refreshRepo).toHaveBeenCalledWith("/tmp/repo");
    expect(refreshTurns).toHaveBeenCalledTimes(1);
    expect(notifySuccess).toHaveBeenCalledWith('Restored "Fix auth retry" (snapshot #17).');
  });

  it("prompts with a destructive confirmation and retries with force=true on dirty worktree", async () => {
    const forcedResult = sampleRestore({ op_snapshot_seq: 99, forced: true });
    const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(true);
    const restore = vi
      .fn()
      .mockRejectedValueOnce(
        new Error("working tree has uncommitted changes; pass force=true to overwrite them"),
      )
      .mockResolvedValueOnce(forcedResult);
    const refreshRepo = vi.fn().mockResolvedValue(undefined);
    const refreshTurns = vi.fn().mockResolvedValue(undefined);
    const notifySuccess = vi.fn();

    const outcome = await executeTurnCheckpointRestore(
      "/tmp/repo",
      sampleTurn({ label: "" }),
      {
        confirm,
        restore,
        refreshRepo,
        refreshTurns,
        notifySuccess,
      },
    );

    expect(outcome).toEqual({ status: "restored", result: forcedResult });
    expect(confirm).toHaveBeenCalledTimes(2);
    expect(confirm.mock.calls[1][0].destructive).toBe(true);
    expect(restore).toHaveBeenNthCalledWith(1, "/tmp/repo", "refs/gitpulse/turns/repo/turn-001", {
      force: false,
    });
    expect(restore).toHaveBeenNthCalledWith(2, "/tmp/repo", "refs/gitpulse/turns/repo/turn-001", {
      force: true,
    });
    expect(notifySuccess).toHaveBeenCalledWith('Restored "turn-001" (snapshot #99).');
  });

  it("cancels without force-overwriting when the destructive dirty-tree prompt is declined", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(false);
    const restore = vi
      .fn()
      .mockRejectedValueOnce("working tree has uncommitted changes; pass force=true to overwrite them");
    const refreshRepo = vi.fn();
    const refreshTurns = vi.fn();
    const notifySuccess = vi.fn();

    const outcome = await executeTurnCheckpointRestore("/tmp/repo", sampleTurn(), {
      confirm,
      restore,
      refreshRepo,
      refreshTurns,
      notifySuccess,
    });

    expect(outcome).toEqual({ status: "cancelled" });
    expect(restore).toHaveBeenCalledTimes(1);
    expect(refreshRepo).not.toHaveBeenCalled();
    expect(notifySuccess).not.toHaveBeenCalled();
  });

  it("rethrows non-dirty backend refusals without prompting a destructive retry", async () => {
    const confirm = vi.fn().mockResolvedValueOnce(true);
    const restore = vi
      .fn()
      .mockRejectedValueOnce(new Error("cannot restore checkpoint into a bare repository"));
    const refreshRepo = vi.fn();
    const refreshTurns = vi.fn();
    const notifySuccess = vi.fn();

    await expect(
      executeTurnCheckpointRestore("/tmp/repo", sampleTurn(), {
        confirm,
        restore,
        refreshRepo,
        refreshTurns,
        notifySuccess,
      }),
    ).rejects.toThrow("cannot restore checkpoint into a bare repository");

    expect(confirm).toHaveBeenCalledTimes(1);
    expect(restore).toHaveBeenCalledTimes(1);
    expect(refreshRepo).not.toHaveBeenCalled();
  });
});

describe("turnCheckpoints rewind preview IPC", () => {
  it("calls the read-only preview command with exact parameter names", async () => {
    invoke.mockClear();
    invoke.mockResolvedValueOnce({});
    await previewTurnCheckpointRestore("/tmp/repo", "refs/gitpulse/turns/key/001");
    expect(invoke.mock.calls).toEqual([
      [
        "cmd_preview_turn_checkpoint_restore",
        {
          repoPath: "/tmp/repo",
          worktreePath: null,
          checkpointRef: "refs/gitpulse/turns/key/001",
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
        default_enabled: false,
        repo_common_dir: "/repo/.git",
        repo_override: true,
        effective_enabled: true,
        repos: { "/repo/.git": true },
      }),
    ).toBe("Checkpoints: On (This repository)");
    expect(
      formatCheckpointScopeLabel({
        default_enabled: true,
        repo_common_dir: "/repo/.git",
        repo_override: false,
        effective_enabled: false,
        repos: { "/repo/.git": false },
      }),
    ).toBe("Checkpoints: Off (This repository)");
    expect(
      formatCheckpointScopeLabel({
        default_enabled: true,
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

  it("calls policy, selective file restore, and undo commands with exact parameter names", async () => {
    invoke.mockReset();
    invoke.mockResolvedValueOnce({ default_enabled: false, repos: {}, repo_common_dir: null, repo_override: null, effective_enabled: false });
    invoke.mockResolvedValueOnce({ default_enabled: true, repos: { "/tmp/repo/.git": false }, repo_common_dir: "/tmp/repo/.git", repo_override: false, effective_enabled: false });
    invoke.mockResolvedValueOnce({ restored_paths: ["src/a.ts"], op_snapshot_seq: 9 });
    invoke.mockResolvedValueOnce({
      entries: [
        {
          seq: 9,
          op_ref: "refs/gitpulse/ops/9",
          snapshot_oid: "abc",
          created_at: 1,
          command: "turn_checkpoint.restore_files",
          head_ref: "refs/heads/main",
          head_oid: "111",
          stash_oid: null,
          refs: [{ refname: "refs/heads/main", current_oid: "111", saved_oid: "111" }],
        },
      ],
      total: 1,
      truncated: false,
    });
    invoke.mockResolvedValueOnce({ policy: {}, output: { seq: 9, restored_refs: 1 } });

    await getTurnCheckpointPolicy("/tmp/repo");
    await saveTurnCheckpointPolicy({
      defaultEnabled: true,
      repoPath: "/tmp/repo",
      repoEnabled: false,
    });
    await restoreTurnCheckpointFiles(
      "/tmp/repo",
      "refs/gitpulse/turns/key/001",
      ["src/a.ts"],
      { force: true },
    );
    await undoTurnCheckpointRestore("/tmp/repo", 9);

    expect(invoke.mock.calls).toEqual([
      ["cmd_turn_checkpoint_policy", { repoPath: "/tmp/repo" }],
      [
        "cmd_turn_checkpoint_policy_save",
        {
          defaultEnabled: true,
          repoPath: "/tmp/repo",
          repoCommonDir: null,
          repoEnabled: false,
          clearRepoOverride: false,
        },
      ],
      [
        "cmd_restore_turn_checkpoint_files",
        {
          repoPath: "/tmp/repo",
          worktreePath: null,
          checkpointRef: "refs/gitpulse/turns/key/001",
          paths: ["src/a.ts"],
          force: true,
        },
      ],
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
  });

  it("groups turns by session preserving newest-first order", () => {
    const now = Math.floor(new Date(2026, 11, 9, 15, 0, 0).getTime() / 1000);
    const yesterday = Math.floor(new Date(2026, 11, 8, 15, 0, 0).getTime() / 1000);
    const turns = [
      sampleTurn({ id: "t-1", session_id: "a4f91c2e-1", created_at: now - 600 }),
      sampleTurn({ id: "t-2", session_id: "a4f91c2e-1", created_at: now - 1200 }),
      sampleTurn({ id: "t-3", session_id: "7b20e19d-2", created_at: yesterday }),
      sampleTurn({ id: "t-4", session_id: null, created_at: yesterday }),
    ];
    const groups = groupTurnsBySession(turns, now);
    expect(groups.map((g) => ({ label: g.label, day: g.dayLabel, ids: g.entries.map((e) => e.id) }))).toEqual([
      { label: "Session a4f91c2e", day: "Today", ids: ["t-1", "t-2"] },
      { label: "Session 7b20e19d", day: "Yesterday", ids: ["t-3"] },
      { label: "Unassigned session", day: "Yesterday", ids: ["t-4"] },
    ]);
  });

  it("extracts readable repository display names from canonical common dirs", () => {
    expect(repoDisplayNameFromCommonDir("/Users/dev/waylode/.git")).toBe("waylode");
    expect(repoDisplayNameFromCommonDir("/Users/dev/monorepo.git/")).toBe("monorepo");
    expect(repoDisplayNameFromCommonDir("C:\\repos\\service\\.git")).toBe("service");
  });

  it("computes keyboard navigation indices cleanly", () => {
    expect(nextTurnIndexForKey(0, 4, "ArrowDown")).toBe(1);
    expect(nextTurnIndexForKey(3, 4, "ArrowDown")).toBe(3);
    expect(nextTurnIndexForKey(2, 4, "j")).toBe(3);
    expect(nextTurnIndexForKey(2, 4, "ArrowUp")).toBe(1);
    expect(nextTurnIndexForKey(0, 4, "k")).toBe(0);
    expect(nextTurnIndexForKey(2, 4, "Home")).toBe(0);
    expect(nextTurnIndexForKey(1, 4, "End")).toBe(3);
    expect(nextTurnIndexForKey(1, 4, "Enter")).toBeNull();
    expect(nextTurnIndexForKey(-1, 0, "ArrowDown")).toBeNull();
  });
});
