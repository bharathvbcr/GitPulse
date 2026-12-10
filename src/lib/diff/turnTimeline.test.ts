import { describe, expect, it } from "vitest";
import type { Omissions, TurnCheckpointSummary } from "./turnCheckpoints";
import {
  UNASSIGNED_BRANCH_KEY,
  UNASSIGNED_SESSION_KEY,
  buildTurnTimelineLanes,
  extractTimelineFilterOptions,
  isDirtyWorkingTreeError,
  previousTurnIdFor,
  suggestForkBranchName,
  suggestForkWorktreePath,
  validateForkBranchName,
} from "./turnTimeline";

function baseOmissions(): Omissions {
  return {
    untracked_found: 0,
    untracked_admitted: 0,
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
    found_bytes: 0,
  };
}

function makeTurn(overrides: Partial<TurnCheckpointSummary>): TurnCheckpointSummary {
  return {
    id: "turn-001",
    ref_name: "refs/gitpulse/turns/repo/turn-001",
    commit: "aaaaaaa111111111111111111111111111111111",
    tree: "bbbbbbb111111111111111111111111111111111",
    parent: "0000000111111111111111111111111111111111",
    created_at: 1_700_000_100,
    label: "Edit handler",
    event: "turn_end",
    session_id: "sess-a",
    branch: "feat/timeline",
    files: 2,
    additions: 15,
    deletions: 3,
    stats_complete: true,
    omissions: baseOmissions(),
    ...overrides,
  };
}

describe("turnTimeline swimlane grouping", () => {
  it("groups checkpoints into branch + session swimlanes sorted chronologically within each lane", () => {
    const t1 = makeTurn({
      id: "t-1",
      commit: "1111111111111111111111111111111111111111",
      created_at: 100,
      branch: "feat/a",
      session_id: "sess-1",
    });
    const t2 = makeTurn({
      id: "t-2",
      commit: "2222222222222222222222222222222222222222",
      parent: t1.commit,
      created_at: 200,
      branch: "feat/a",
      session_id: "sess-1",
    });
    const t3 = makeTurn({
      id: "t-3",
      commit: "3333333333333333333333333333333333333333",
      created_at: 300,
      branch: "main",
      session_id: "sess-2",
    });
    const t4 = makeTurn({
      id: "t-4",
      commit: "4444444444444444444444444444444444444444",
      created_at: 150,
      branch: null,
      session_id: null,
    });

    // Feed out of order (newest first as returned by backend).
    const lanes = buildTurnTimelineLanes([t3, t2, t4, t1]);
    expect(lanes).toHaveLength(3);

    // Most recently active lane first.
    expect(lanes[0].branchLabel).toBe("main");
    expect(lanes[0].sessionLabel).toBe("sess-2");
    expect(lanes[0].nodes.map((n) => n.entry.id)).toEqual(["t-3"]);

    expect(lanes[1].branchLabel).toBe("feat/a");
    expect(lanes[1].sessionLabel).toBe("sess-1");
    expect(lanes[1].nodes.map((n) => n.entry.id)).toEqual(["t-1", "t-2"]);
    expect(lanes[1].nodes[0].previousInLaneId).toBeNull();
    expect(lanes[1].nodes[1].previousInLaneId).toBe("t-1");
    expect(lanes[1].nodes[1].continuesParent).toBe(true);

    expect(lanes[2].branchLabel).toBe(UNASSIGNED_BRANCH_KEY);
    expect(lanes[2].sessionLabel).toBe(UNASSIGNED_SESSION_KEY);
  });

  it("extracts filter options and filters by branch, session, and query", () => {
    const entries = [
      makeTurn({ id: "t-1", branch: "feat/auth", session_id: "s-1", label: "Add OAuth" }),
      makeTurn({ id: "t-2", branch: "feat/ui", session_id: "s-2", label: "Polish timeline" }),
      makeTurn({ id: "t-3", branch: null, session_id: null, label: "Detached tweak" }),
    ];

    const opts = extractTimelineFilterOptions(entries);
    expect(opts.branches).toEqual([UNASSIGNED_BRANCH_KEY, "feat/auth", "feat/ui"]);
    expect(opts.sessions).toEqual([UNASSIGNED_SESSION_KEY, "s-1", "s-2"]);

    expect(buildTurnTimelineLanes(entries, { branch: "feat/ui" })).toHaveLength(1);
    expect(buildTurnTimelineLanes(entries, { sessionId: "s-1" })[0].nodes[0].entry.id).toBe("t-1");
    expect(buildTurnTimelineLanes(entries, { query: "oauth" })).toHaveLength(1);
  });

  it("resolves previousTurnIdFor within the same swimlane before falling back globally", () => {
    const a1 = makeTurn({ id: "a-1", created_at: 100, branch: "feat/a", session_id: "s-1" });
    const b1 = makeTurn({ id: "b-1", created_at: 150, branch: "feat/b", session_id: "s-2" });
    const a2 = makeTurn({ id: "a-2", created_at: 200, branch: "feat/a", session_id: "s-1" });
    const all = [a2, b1, a1];
    const lanes = buildTurnTimelineLanes(all);

    expect(previousTurnIdFor(lanes, all, "a-2")).toBe("a-1");
    expect(previousTurnIdFor(lanes, all, "b-1")).toBe("a-1");
    expect(previousTurnIdFor(lanes, all, "a-1")).toBeNull();
  });
});

describe("fork branch validation and suggestions", () => {
  it("accepts valid branch names and rejects unsafe Git ref patterns", () => {
    expect(validateForkBranchName("turn/feat-1234567")).toBeNull();
    expect(validateForkBranchName("exp/v2.1_retry")).toBeNull();

    expect(validateForkBranchName("")).not.toBeNull();
    expect(validateForkBranchName("   ")).not.toBeNull();
    expect(validateForkBranchName("--force")).not.toBeNull();
    expect(validateForkBranchName("HEAD")).not.toBeNull();
    expect(validateForkBranchName("a..b")).not.toBeNull();
    expect(validateForkBranchName("bad space")).not.toBeNull();
    expect(validateForkBranchName("foo/bar.lock")).not.toBeNull();
    expect(validateForkBranchName("/leading")).not.toBeNull();
  });

  it("builds valid suggested branch names and sibling worktree paths", () => {
    const turn = makeTurn({ branch: "feat/Timeline UI", commit: "abcdef1234567890" });
    const branch = suggestForkBranchName(turn);
    expect(branch).toBe("turn/timeline-ui-abcdef1");
    expect(validateForkBranchName(branch)).toBeNull();
    expect(suggestForkWorktreePath("/work/GitPulse", branch)).toBe(
      "/work/GitPulse-turn-timeline-ui-abcdef1",
    );
  });

  it("identifies dirty working tree restore errors", () => {
    expect(
      isDirtyWorkingTreeError("working tree has uncommitted changes; pass force=true to overwrite them"),
    ).toBe(true);
    expect(isDirtyWorkingTreeError("working tree became dirty before restore")).toBe(true);
    expect(isDirtyWorkingTreeError("checkpoint ref not found")).toBe(false);
  });
});
