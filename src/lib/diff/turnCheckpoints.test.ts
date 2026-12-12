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
  diffTurnCheckpoint,
  filterTurnCheckpoints,
  formatOmissionSummary,
  formatRelativeTurnTime,
  getTurnCheckpointSettings,
  isDirtyWorktreeRestoreError,
  listTurnCheckpoints,
  loadTurnCheckpointSettings,
  resetTurnCheckpointSettingsCacheForTests,
  restoreTurnCheckpoint,
  saveTurnCheckpointSettings,
  totalOmittedFiles,
  turnCheckpointSettings,
  updateTurnCheckpointSettings,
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

  it("loads and saves turn checkpoint settings via IPC and updates the shared store", async () => {
    resetTurnCheckpointSettingsCacheForTests();
    invoke.mockReset();
    invoke.mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === "cmd_turn_checkpoint_settings") return { enabled: false };
      if (cmd === "cmd_turn_checkpoint_settings_save") {
        return (args as { settings: { enabled: boolean } }).settings;
      }
      return {};
    });

    const initial = await getTurnCheckpointSettings();
    expect(initial).toEqual({ enabled: false });

    const loaded = await loadTurnCheckpointSettings(true);
    expect(loaded).toEqual({ enabled: false });

    let latest = { enabled: false };
    const unsub = turnCheckpointSettings.subscribe((val) => {
      latest = val;
    });
    const saved = await updateTurnCheckpointSettings(true);
    expect(saved).toEqual({ enabled: true });
    expect(latest).toEqual({ enabled: true });

    const directSaved = await saveTurnCheckpointSettings({ enabled: false });
    expect(directSaved).toEqual({ enabled: false });
    unsub();

    expect(invoke.mock.calls).toContainEqual(["cmd_turn_checkpoint_settings"]);
    expect(invoke.mock.calls).toContainEqual([
      "cmd_turn_checkpoint_settings_save",
      { settings: { enabled: true } },
    ]);
  });

  it("detects dirty-worktree restore refusal errors by typed IpcError kind", () => {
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
    expect(
      isDirtyWorktreeRestoreError(
        new IpcError("unclassified", "working tree has uncommitted changes"),
      ),
    ).toBe(false);
    expect(isDirtyWorktreeRestoreError("checkpoint ref not found")).toBe(false);
    expect(isDirtyWorktreeRestoreError(null)).toBe(false);
  });
});
