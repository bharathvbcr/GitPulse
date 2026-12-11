import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  diffTurnCheckpoint,
  filterTurnCheckpoints,
  formatOmissionSummary,
  formatRelativeTurnTime,
  formatRuntimeBadge,
  getTurnCheckpointSettings,
  inferTurnRuntime,
  isDirtyWorktreeError,
  listCommandSafetyVerdicts,
  listRecentRestoreSnapshots,
  listTurnCheckpoints,
  parseCommandSafetyVerdict,
  restoreTurnCheckpoint,
  saveTurnCheckpointSettings,
  totalOmittedFiles,
  undoTurnCheckpointRestore,
  verdictsForTurn,
  type CommandSafetyVerdictEntry,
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

  it("calls settings, undo restore, verdicts, and op snapshot commands with exact parameters", async () => {
    invoke.mockClear();
    invoke.mockResolvedValueOnce({
      global_enabled: false,
      repo_override: true,
      effective_enabled: true,
      repositories: {},
    });
    invoke.mockResolvedValueOnce({
      global_enabled: false,
      repo_override: false,
      effective_enabled: false,
      repositories: {},
    });
    invoke.mockResolvedValueOnce({
      op_snapshot_ref: "refs/gitpulse/ops/42",
      op_snapshot_seq: 42,
      restored_from_stash: true,
      head_before: "abc",
      head_after: "def",
    });
    invoke.mockResolvedValueOnce([
      {
        id: "ev-1",
        seq: 1,
        ts: 1_700_000_000_000,
        actor: "broker",
        session_id: "sess-42",
        action: "command.safety.verdict",
        outcome: "blocked",
        detail: JSON.stringify({
          runtime: "codex",
          command: "git push --force origin main",
          decision: "deny",
          rule: "force-push",
          reason: "Protected branch",
          source: "codex",
        }),
      },
    ]);
    invoke.mockResolvedValueOnce({
      entries: [
        {
          seq: 42,
          op_ref: "refs/gitpulse/ops/42",
          op_kind: "turn_checkpoint_restore",
          label: "restore turn-001",
          timestamp: 1_700_000_100,
          stash_oid: "111",
          head_oid: "222",
          refs: [],
        },
        {
          seq: 41,
          op_ref: "refs/gitpulse/ops/41",
          op_kind: "rebase",
          label: "rebase main",
          timestamp: 1_700_000_050,
          stash_oid: null,
          head_oid: "222",
          refs: [],
        },
      ],
      total: 2,
    });

    await getTurnCheckpointSettings("/tmp/repo");
    await saveTurnCheckpointSettings("/tmp/repo", false);
    await undoTurnCheckpointRestore("/tmp/repo", "refs/gitpulse/ops/42", { worktreePath: "/tmp/wt" });
    const verdicts = await listCommandSafetyVerdicts("/tmp/repo", 100);
    const restores = await listRecentRestoreSnapshots("/tmp/repo", 10);

    expect(invoke.mock.calls).toEqual([
      ["cmd_turn_checkpoint_settings", { repoPath: "/tmp/repo" }],
      ["cmd_turn_checkpoint_settings_save", { repoPath: "/tmp/repo", enabled: false }],
      [
        "cmd_undo_turn_checkpoint_restore",
        {
          repoPath: "/tmp/repo",
          worktreePath: "/tmp/wt",
          opSnapshotRef: "refs/gitpulse/ops/42",
        },
      ],
      [
        "cmd_ledger_tail",
        {
          repoPath: "/tmp/repo",
          cursor: 0,
          limit: 100,
          newest: true,
          sessionIds: null,
          action: "command.safety.verdict",
        },
      ],
      ["cmd_list_op_snapshots", { repoPath: "/tmp/repo", limit: 10 }],
    ]);
    expect(verdicts).toHaveLength(1);
    expect(verdicts[0]).toMatchObject({
      runtime: "codex",
      decision: "deny",
      rule: "force-push",
    });
    expect(restores).toEqual([
      {
        seq: 42,
        op_ref: "refs/gitpulse/ops/42",
        label: "restore turn-001",
        created_at: 1_700_000_100,
        has_stash: true,
      },
    ]);
  });

  it("links verdicts to turns, prioritizes denials, and infers runtime badges", () => {
    const turn = sampleTurn({ created_at: 1_700_000_200, session_id: "sess-42" });
    const verdicts: CommandSafetyVerdictEntry[] = [
      {
        id: "v-1",
        ts: 1_700_000_180,
        session_id: "sess-42",
        runtime: "codex",
        command: "cargo test --lib broker",
        decision: "allow",
        rule: null,
        reason: null,
        source: "codex",
        target: "local",
      },
      {
        id: "v-2",
        ts: 1_700_000_150,
        session_id: "sess-42",
        runtime: "codex",
        command: "git push --force origin main",
        decision: "deny",
        rule: "force-push",
        reason: "Blocked force push",
        source: "codex",
        target: "local",
      },
      {
        id: "v-3",
        ts: 1_700_000_170,
        session_id: "other-session",
        runtime: "claude",
        command: "ls",
        decision: "allow",
        rule: null,
        reason: null,
        source: "claude",
        target: "local",
      },
    ];

    const linked = verdictsForTurn(turn, verdicts, 1_700_000_100);
    expect(linked.map((v) => v.id)).toEqual(["v-2", "v-1"]);
    expect(inferTurnRuntime(turn, linked)).toBe("Codex");
    expect(formatRuntimeBadge("acp")).toBe("ACP");
    expect(formatRuntimeBadge("claude")).toBe("Claude");
    expect(isDirtyWorktreeError("Working tree has uncommitted changes; pass force=true")).toBe(true);
    expect(isDirtyWorktreeError("unknown ref")).toBe(false);
    expect(
      parseCommandSafetyVerdict({
        id: "bad",
        seq: 1,
        ts: 1,
        actor: "broker",
        session_id: null,
        action: "command.safety.verdict",
        outcome: "ok",
        detail: "not-json",
      }),
    ).toBeNull();
  });
});
