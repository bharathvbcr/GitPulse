import { describe, expect, it } from "vitest";
import type { Omissions, TurnCheckpointRestorePreview } from "./turnCheckpoints";
import {
  buildTurnRestoreUndoPlan,
  canConfirmRestore,
  deriveRestoreDialogPhase,
  displayBranchName,
  formatBranchSafetyCopy,
  formatParkedOpRemediation,
} from "./turnRestoreDialog";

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
    cap_files: 5000,
    cap_bytes: 256 * 1024 * 1024,
    found_bytes: 0,
    ...overrides,
  };
}

function samplePreview(
  overrides: Partial<TurnCheckpointRestorePreview> = {},
): TurnCheckpointRestorePreview {
  return {
    checkpoint_ref: "refs/gitpulse/turns/key/001",
    commit: "9d4e01abcdef1234567890abcdef1234567890ab",
    tree: "123456abcdef1234567890abcdef1234567890ab",
    current_branch: "refs/heads/main",
    head_oid: "fedcba0987654321fedcba0987654321fedcba09",
    parked_operation: null,
    dirty: false,
    dirty_files: [],
    dirty_files_truncated: false,
    changed_files: ["src/auth/middleware.ts"],
    changed_file_count: 1,
    changed_files_truncated: false,
    omissions: baseOmissions(),
    has_omissions: false,
    ...overrides,
  };
}

describe("TurnRestoreDialog state machine", () => {
  it("disables confirm while loading or on error", () => {
    const loadingState = {
      loading: true,
      restoring: false,
      error: null,
      preview: null,
      overwriteUncommitted: false,
    };
    expect(deriveRestoreDialogPhase(loadingState)).toBe("loading");
    expect(canConfirmRestore(loadingState)).toBe(false);

    const errorState = {
      loading: false,
      restoring: false,
      error: "Failed to read ref",
      preview: null,
      overwriteUncommitted: false,
    };
    expect(deriveRestoreDialogPhase(errorState)).toBe("error");
    expect(canConfirmRestore(errorState)).toBe(false);
  });

  it("allows immediate confirm for a clean worktree without parked operations", () => {
    const cleanState = {
      loading: false,
      restoring: false,
      error: null,
      preview: samplePreview(),
      overwriteUncommitted: false,
    };
    expect(deriveRestoreDialogPhase(cleanState)).toBe("ready");
    expect(canConfirmRestore(cleanState)).toBe(true);
  });

  it("requires Overwrite uncommitted changes checkbox when the working tree is dirty", () => {
    const dirtyPreview = samplePreview({
      dirty: true,
      dirty_files: [
        { path: "src/auth/middleware.ts", status: " M", additions: 14, deletions: 6 },
      ],
    });
    const unconfirmed = {
      loading: false,
      restoring: false,
      error: null,
      preview: dirtyPreview,
      overwriteUncommitted: false,
    };
    expect(deriveRestoreDialogPhase(unconfirmed)).toBe("dirty_unconfirmed");
    expect(canConfirmRestore(unconfirmed)).toBe(false);

    const confirmed = { ...unconfirmed, overwriteUncommitted: true };
    expect(deriveRestoreDialogPhase(confirmed)).toBe("ready");
    expect(canConfirmRestore(confirmed)).toBe(true);
  });

  it("blocks restore when a parked merge or rebase is in progress even if overwrite is checked", () => {
    const parkedState = {
      loading: false,
      restoring: false,
      error: null,
      preview: samplePreview({
        parked_operation: "merge",
        dirty: true,
      }),
      overwriteUncommitted: true,
    };
    expect(deriveRestoreDialogPhase(parkedState)).toBe("blocked_parked_op");
    expect(canConfirmRestore(parkedState)).toBe(false);
    expect(formatParkedOpRemediation("merge")).toContain("merge is in progress");
    expect(formatParkedOpRemediation("rebase")).toContain("Finish or abort the rebase first");
  });

  it("locks confirmation while restore is in flight", () => {
    const restoringState = {
      loading: false,
      restoring: true,
      error: null,
      preview: samplePreview(),
      overwriteUncommitted: true,
    };
    expect(deriveRestoreDialogPhase(restoringState)).toBe("restoring");
    expect(canConfirmRestore(restoringState)).toBe(false);
  });

  it("formats attached branch and detached HEAD safety messages", () => {
    expect(displayBranchName("refs/heads/main")).toBe("main");
    expect(displayBranchName("feat/turns")).toBe("feat/turns");
    expect(displayBranchName(null)).toBeNull();

    expect(formatBranchSafetyCopy(samplePreview())).toEqual({
      prefix: "HEAD stays attached to ",
      target: "main",
      suffix: ". A recovery snapshot will be saved first.",
    });

    expect(
      formatBranchSafetyCopy(samplePreview({ current_branch: null, head_oid: "9d4e01abcdef123456" })),
    ).toEqual({
      prefix: "HEAD stays detached at ",
      target: "9d4e01a",
      suffix: ". A recovery snapshot will be saved first.",
    });
  });

  it("builds a confirm_dirty undo plan for post-restore op snapshots", () => {
    const plan = buildTurnRestoreUndoPlan({
      seq: 42,
      refs: [
        { refname: "refs/heads/main", current_oid: "aaa111" },
        { refname: "refs/tags/v1", current_oid: null },
      ],
    });
    expect(plan).toEqual({
      seq: 42,
      expected_refs: [
        { refname: "refs/heads/main", expected_oid: "aaa111" },
        { refname: "refs/tags/v1", expected_oid: null },
      ],
      confirm_dirty: true,
    });
  });
});
