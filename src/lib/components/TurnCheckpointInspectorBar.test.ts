import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointInspectorBar from "./TurnCheckpointInspectorBar.svelte";
import type {
  TurnCheckpointDiff,
  TurnCheckpointRestorePreview,
  TurnCheckpointSummary,
} from "../diff/turnCheckpoints";

function sampleTurn(overrides: Partial<TurnCheckpointSummary> = {}): TurnCheckpointSummary {
  return {
    id: "turn-002",
    ref_name: "refs/gitpulse/turns/repo/turn-002",
    commit: "abcdef1234567890",
    tree: "123456abcdef7890",
    parent: "0000001111112222",
    created_at: Math.floor(Date.now() / 1000) - 180,
    label: "Refactor auth session guard",
    event: "turn_end",
    session_id: "sess-12345678",
    branch: "main",
    files: 4,
    additions: 42,
    deletions: 11,
    stats_complete: true,
    omissions: {
      untracked_found: 1,
      untracked_admitted: 1,
      env_files: 1,
      secret_flagged: 0,
      unreadable_or_special: 0,
      too_large: 0,
      nested_repos: 0,
      tool_state: 0,
      wholesale: null,
      wholesale_detail: null,
      cap_files: 200,
      cap_bytes: 5_000_000,
      found_bytes: 512,
    },
    ...overrides,
  };
}

function sampleDiff(): TurnCheckpointDiff {
  return {
    id: "turn-002",
    against: "turn-001",
    base_commit: "1111112222223333",
    commit: "abcdef1234567890",
    patch: "diff --git a/a.ts b/a.ts\n",
    truncated: false,
    redacted: false,
  };
}

function samplePreview(
  overrides: Partial<TurnCheckpointRestorePreview> = {},
): TurnCheckpointRestorePreview {
  return {
    checkpoint_ref: "refs/gitpulse/turns/repo/turn-002",
    commit: "abcdef1234567890",
    tree: "123456abcdef7890",
    branch: "refs/heads/main",
    head: "abcdef1234567890",
    dirty: true,
    dirty_file_count: 2,
    dirty_files: ["src/auth/session.ts", "src/app.ts"],
    parked_operation: null,
    can_restore: true,
    ...overrides,
  };
}

function baseProps() {
  return {
    turn: sampleTurn(),
    hasPreviousTurn: true,
    comparePrevious: true,
    diffData: sampleDiff(),
    reviewOpen: false,
    preview: null,
    previewLoading: false,
    previewError: null,
    restoring: false,
    restoreError: null,
    restoreNotice: null,
    onCompareModeChange: vi.fn(),
    onOpenRestoreReview: vi.fn(),
    onCancelRestoreReview: vi.fn(),
    onRetryPreview: vi.fn(),
    onConfirmRestore: vi.fn(),
    onDismissNotice: vi.fn(),
    onClose: vi.fn(),
  };
}

describe("TurnCheckpointInspectorBar", () => {
  it("renders checkpoint metadata, comparison toggle, restore CTA, and omission disclosure", () => {
    const { body } = render(TurnCheckpointInspectorBar, { props: baseProps() });
    expect(body).toContain("Refactor auth session guard");
    expect(body).toContain("Previous turn");
    expect(body).toContain("Since HEAD");
    expect(body).toContain("Restore to this turn");
    expect(body).toContain("1 .env file excluded");
    expect(body).not.toContain('data-testid="pre-restore-review-panel"');
  });

  it("renders dirty worktree pre-restore review with Overwrite and restore CTA", () => {
    const { body } = render(TurnCheckpointInspectorBar, {
      props: {
        ...baseProps(),
        reviewOpen: true,
        preview: samplePreview({ dirty: true, dirty_file_count: 2 }),
      },
    });
    expect(body).toContain('data-testid="pre-restore-review-panel"');
    expect(body).toContain("2 uncommitted files will be overwritten");
    expect(body).toContain("Pre-restore undo snapshot saved automatically");
    expect(body).toContain("1 .env file excluded and left untouched");
    expect(body).toContain("Overwrite and restore");
  });

  it("renders clean worktree review with Restore checkpoint CTA", () => {
    const { body } = render(TurnCheckpointInspectorBar, {
      props: {
        ...baseProps(),
        reviewOpen: true,
        preview: samplePreview({ dirty: false, dirty_file_count: 0, dirty_files: [] }),
      },
    });
    expect(body).toContain("Clean — no uncommitted edits will be overwritten");
    expect(body).toContain("Restore checkpoint");
  });

  it("disables restore confirmation when a parked operation blocks restore", () => {
    const { body } = render(TurnCheckpointInspectorBar, {
      props: {
        ...baseProps(),
        reviewOpen: true,
        preview: samplePreview({ parked_operation: "rebase", can_restore: false }),
      },
    });
    expect(body).toContain("Blocked — a rebase is in progress");
    expect(body).toMatch(/disabled[^>]*data-testid="confirm-turn-restore-btn"|data-testid="confirm-turn-restore-btn"[^>]*disabled/);
  });

  it("renders the post-restore undo snapshot sequence banner", () => {
    const { body } = render(TurnCheckpointInspectorBar, {
      props: {
        ...baseProps(),
        restoreNotice: {
          opSnapshotSeq: 17,
          checkpointRef: "refs/gitpulse/turns/repo/turn-002",
          commit: "abcdef1234567890",
          forced: true,
        },
      },
    });
    expect(body).toContain('data-testid="turn-restore-success-banner"');
    expect(body).toContain("#17");
  });
});
