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
  getTurnCheckpointSettings,
  listTurnCheckpoints,
  parseTurnCheckpointDiff,
  restoreTurnCheckpoint,
  restoreTurnCheckpointPaths,
  saveTurnCheckpointSettings,
  totalOmittedFiles,
  undoOpSnapshotBySeq,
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
    await restoreTurnCheckpointPaths("/tmp/repo", "refs/gitpulse/turns/key/001", ["src/auth.ts"], {
      worktreePath: "/tmp/wt",
      force: true,
    });
    await getTurnCheckpointSettings();
    await saveTurnCheckpointSettings({ enabled: true });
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
      [
        "cmd_restore_turn_checkpoint_paths",
        {
          repoPath: "/tmp/repo",
          worktreePath: "/tmp/wt",
          checkpointRef: "refs/gitpulse/turns/key/001",
          paths: ["src/auth.ts"],
          force: true,
        },
      ],
      ["cmd_turn_checkpoint_settings"],
      ["cmd_turn_checkpoint_settings_save", { settings: { enabled: true } }],
    ]);
  });

  it("undoes an op snapshot by seq using CAS ref expectations", async () => {
    invoke.mockReset();
    invoke.mockResolvedValueOnce({
      entries: [
        {
          seq: 7,
          refs: [{ refname: "refs/heads/main", current_oid: "abc123" }],
        },
      ],
    });
    invoke.mockResolvedValueOnce({});
    await undoOpSnapshotBySeq("/tmp/repo", 7);
    expect(invoke.mock.calls).toEqual([
      ["cmd_list_op_snapshots", { repoPath: "/tmp/repo", limit: 50 }],
      [
        "cmd_undo_op_snapshot",
        {
          repoPath: "/tmp/repo",
          plan: {
            seq: 7,
            expected_refs: [{ refname: "refs/heads/main", expected_oid: "abc123" }],
            confirm_dirty: true,
          },
        },
      ],
    ]);
  });

  it("parses multi-file checkpoint diffs into modified and added_after entries", () => {
    const patch = [
      "diff --git a/src/lib/auth.ts b/src/lib/auth.ts",
      "index 111..222 100644",
      "--- a/src/lib/auth.ts",
      "+++ b/src/lib/auth.ts",
      "@@ -41,2 +41,3 @@ export function verifyToken(token: string) {",
      "   const decoded = jwt.decode(token);",
      "-  if (!decoded) return null;",
      "+  if (!decoded || !decoded.exp) return null;",
      "+  const leeway = 30;",
      "diff --git a/src/lib/session.ts b/src/lib/session.ts",
      "new file mode 100644",
      "index 0000000..3333333",
      "--- /dev/null",
      "+++ b/src/lib/session.ts",
      "@@ -0,0 +1,2 @@",
      "+export const TTL = 60;",
      "+export function createSession() {}",
    ].join("\n");
    const parsed = parseTurnCheckpointDiff(patch);
    expect(parsed).toHaveLength(2);
    expect(parsed[0]).toMatchObject({
      path: "src/lib/auth.ts",
      kind: "modified",
      added: 2,
      removed: 1,
      binary: false,
    });
    expect(parsed[0]!.hunks).toHaveLength(1);
    expect(parsed[1]).toMatchObject({
      path: "src/lib/session.ts",
      kind: "added_after",
      added: 2,
      removed: 0,
      binary: false,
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
