import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviChanges from "./MaviChanges.svelte";
import MaviTimeline from "./MaviTimeline.svelte";
import { applyLine, emptyThread } from "../../mavi/reduce";
import {
  buildTurnRewindPlan,
  filterCheckpointsForSession,
  isDirtyWorktreeRestoreError,
  shortCheckpointStamp,
  slugFromCheckpoint,
} from "../../ops/turnRewind";
import { IpcError } from "../../ipc/invoke";
import { planWorktree } from "../../mavi/worktreeStart";
import type { Omissions, TurnCheckpointSummary } from "../../diff/turnCheckpoints";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn(async () => ({})),
}));

vi.mock("../../ipc/invoke", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../ipc/invoke")>();
  return { ...actual, invoke };
});

function baseOmissions(overrides: Partial<Omissions> = {}): Omissions {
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
    cap_files: 500,
    cap_bytes: 50_000_000,
    found_bytes: 0,
    ...overrides,
  };
}

function checkpoint(overrides: Partial<TurnCheckpointSummary> = {}): TurnCheckpointSummary {
  return {
    id: "turn-002",
    ref_name: "refs/gitpulse/turns/repo-key/turn-002",
    commit: "a8f3c19999999999999999999999999999999999",
    tree: "1111111111111111111111111111111111111111",
    parent: "9d12e48888888888888888888888888888888888",
    created_at: 1_700_000_000,
    label: "Turn 2",
    event: "turn_end",
    session_id: "mavi-session-1",
    branch: "main",
    files: 3,
    additions: 42,
    deletions: 11,
    stats_complete: true,
    omissions: baseOmissions(),
    ...overrides,
  };
}

describe("Mavi Checkpoints tab, timeline chips, rewind, and fork", () => {
  it("renders Turn, Thread, and Checkpoints scope tabs and embeds TurnRewindTimeline in Checkpoints mode", () => {
    const thread = emptyThread();
    const entries = [
      checkpoint(),
      checkpoint({
        id: "turn-001",
        ref_name: "refs/gitpulse/turns/repo-key/turn-001",
        commit: "9d12e48888888888888888888888888888888888",
        label: "Turn 1",
        files: 2,
        additions: 18,
        deletions: 4,
      }),
    ];

    const html = render(MaviChanges, {
      props: {
        thread,
        root: "/tmp/auth-service",
        sessionId: "mavi-session-1",
        scopeTab: "checkpoints",
        initialCheckpoints: entries,
        onHide: () => {},
      },
    }).body;

    expect(html).toContain('data-testid="mavi-changes-tab-turn"');
    expect(html).toContain('data-testid="mavi-changes-tab-thread"');
    expect(html).toContain('data-testid="mavi-changes-tab-checkpoints"');
    expect(html).toContain('data-testid="turn-rewind-timeline"');
    expect(html).toContain("Turn 2");
    expect(html).toContain("Latest");
    expect(html).toContain("cp: a8f3c1");
    expect(html).toContain("Turn 1");
    expect(html).toContain("cp: 9d12e4");
    expect(html).toContain("Diff");
    expect(html).toContain("Rewind");
    expect(html).toContain("Fork");
  });

  it("gates SSH remote threads with an explicit local-only checkpoints notice", () => {
    const html = render(MaviChanges, {
      props: {
        thread: emptyThread(),
        root: null,
        sessionId: "mavi-remote-1",
        remote: true,
        scopeTab: "checkpoints",
        onHide: () => {},
      },
    }).body;

    expect(html).toContain('data-testid="turn-checkpoints-remote-notice"');
    expect(html).toContain("local repositories only");
  });

  it("renders a clickable checkpoint chip on turn_end rows in MaviTimeline", () => {
    const thread = emptyThread();
    applyLine(thread, JSON.stringify({ type: "mavi_user", turn: 1, text: "Rotate JWT tokens" }));
    applyLine(thread, JSON.stringify({ type: "result", subtype: "success", duration_ms: 1200, total_cost_usd: 0.02 }));
    applyLine(
      thread,
      JSON.stringify({
        type: "mavi_turn_checkpoint",
        turn: 1,
        event: "turn_end",
        outcome: "captured",
        id: "turn-001",
        ref_name: "refs/gitpulse/turns/repo-key/turn-001",
        commit: "9d12e48888888888888888888888888888888888",
        omissions: baseOmissions(),
        reason: null,
      }),
    );

    const html = render(MaviTimeline, {
      props: {
        thread,
        root: "/tmp/auth-service",
        working: false,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
      },
    }).body;

    expect(html).toContain('data-testid="mavi-turn-checkpoint-chip"');
    expect(html).toContain("cp: 9d12e4");
  });

  it("includes omission summaries in fork and rewind plans for partial checkpoints", () => {
    const partialCp = checkpoint({
      id: "turn-001",
      ref_name: "refs/gitpulse/turns/repo-key/turn-001",
      commit: "9d12e48888888888888888888888888888888888",
      label: "Turn 1",
      omissions: baseOmissions({ env_files: 1, untracked_found: 4, untracked_admitted: 2 }),
    });

    const forkPlan = buildTurnRewindPlan("fork", partialCp);
    expect(forkPlan.title).toBe("Confirm fork from Turn 1");
    expect(forkPlan.confirmLabel).toBe("Fork worktree");
    expect(forkPlan.isPartial).toBe(true);
    expect(forkPlan.omissions).toContain("1 .env file excluded");
    expect(forkPlan.omissions).toContain("2 untracked files skipped by cap");

    const rewindPlan = buildTurnRewindPlan("rewind", partialCp);
    expect(rewindPlan.title).toBe("Confirm rewind to Turn 1");
    expect(rewindPlan.confirmLabel).toBe("Rewind worktree");
    expect(rewindPlan.isPartial).toBe(true);

    expect(shortCheckpointStamp(partialCp.commit)).toBe("9d12e4");
    const slug = slugFromCheckpoint(partialCp);
    const wtPlan = planWorktree("/tmp/auth-service", slug);
    expect(wtPlan).not.toBeNull();
    expect(wtPlan?.path).toContain("/tmp/auth-service.wt-fork-turn-1-9d12e4");
    expect(wtPlan?.branch).toBe("mavi/fork-turn-1-9d12e4");
  });

  it("filters checkpoints by session_id with an option to show all worktree checkpoints", () => {
    const entries = [
      checkpoint({ id: "t2", session_id: "sess-a" }),
      checkpoint({ id: "t1", session_id: "sess-b" }),
    ];
    expect(filterCheckpointsForSession(entries, "sess-a", false).map((e) => e.id)).toEqual(["t2"]);
    expect(filterCheckpointsForSession(entries, "sess-a", true).map((e) => e.id)).toEqual(["t2", "t1"]);
  });

  it("identifies dirty-worktree restore refusals by typed IpcErrorKind without matching text", () => {
    expect(
      isDirtyWorktreeRestoreError(
        new IpcError(
          "dirty_worktree",
          "working tree has uncommitted changes; pass force=true to overwrite them",
        ),
      ),
    ).toBe(true);
    expect(
      isDirtyWorktreeRestoreError(
        new IpcError(
          "unclassified",
          "cannot restore checkpoint while a merge is in progress; finish or abort it first",
        ),
      ),
    ).toBe(false);
    expect(
      isDirtyWorktreeRestoreError(
        "working tree has uncommitted changes; pass force=true to overwrite them",
      ),
    ).toBe(false);
    expect(isDirtyWorktreeRestoreError(new Error("checkpoint ref not found"))).toBe(false);
  });
});
