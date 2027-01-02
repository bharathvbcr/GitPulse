// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  arrangeChecks,
  branchProtectionBlocks,
  buildBranchProtectionChecklist,
  checksSummary,
  detailBlocksAutoMerge,
  detailBlocksMerge,
  newCommitsArrived,
  patchHeadState,
  preflightBlocks,
  preflightBlocksAutoMerge,
  preflightUnknownMergeabilityReason,
} from "./prDetailView";
import { webAddress } from "./webAddress";
import type { PrBranchProtectionSummary, PrPreflightReport, PullRequestCheckRun } from "./types";

const check = (name: string, bucket: string): PullRequestCheckRun => ({
  name,
  bucket,
  status: "",
  conclusion: "",
  check_run_id: 1,
  workflow_run_id: null,
  is_actions_job: false,
  details_url: "",
  workflow_name: "",
});
const preflight = (over: Partial<PrPreflightReport> = {}): PrPreflightReport => ({
  verdict: "ready",
  number: 7,
  head_ref: "",
  base_ref: "",
  head_oid: "aaa",
  base_oid: "",
  working_tree_clean: true,
  dirty_files_count: 0,
  ci_note: { status: "missing", verdict: null, checked_by: null, verified_at: null, reason: null },
  mergeability: { state: "clean", conflict_paths: [], conflict_paths_total: 0, reason: null },
  collision_radar: { state: "clean", odb_conflicts: 0, claim_conflicts: 0, semantic_conflicts: 0, conflict_paths: [], truncated: false, reason: null },
  devmap_blast: { available: false, changed_files_count: 0, total_impacted: 0, affected_tests_count: 0, truncated: false, reason: null },
  ci_status: "success",
  failing_checks: [],
  pending_checks: [],
  warnings: [],
  blockers: [],
  ...over,
});

describe("checks", () => {
  const checks = [check("a", "pass"), check("b", "unknown"), check("c", "pending"), check("d", "fail"), check("e", "pass")];

  it("puts failing first, then running, then unclear, and only real passes among the folded", () => {
    const { attention, passing } = arrangeChecks(checks);
    expect(attention.map((row) => row.check.name)).toEqual(["d", "c", "b"]);
    expect(passing.map((row) => row.check.name)).toEqual(["a", "e"]);
  });

  it("gives same-named checks their own keys", () => {
    const { passing } = arrangeChecks([check("a", "pass"), check("a", "pass")]);
    expect(new Set(passing.map((row) => row.key)).size).toBe(2);
  });

  it("sums them up", () => {
    expect(checksSummary(checks)).toBe("1 failing, 1 running, 1 other, 2 passed");
  });
});

describe("preflightBlocks", () => {
  it("lets only a clean report for this head through", () => {
    expect(preflightBlocks(preflight(), "aaa")).toBe(false);
    expect(preflightBlocks(preflight(), "bbb")).toBe(true);
    expect(preflightBlocks(preflight({ verdict: "blocked" }), "aaa")).toBe(true);
    expect(preflightBlocks(preflight({ failing_checks: [check("a", "fail")] }), "aaa")).toBe(true);
    expect(preflightBlocks(preflight({ merge_state: "BLOCKED" }), "aaa")).toBe(true);
    expect(preflightBlocks(preflight({ merge_state: "BEHIND" }), "aaa")).toBe(true);
    expect(preflightBlocks(preflight({ review_decision: "REVIEW_REQUIRED" }), "aaa")).toBe(true);
    expect(preflightBlocks(preflight({ review_decision: "CHANGES_REQUESTED" }), "aaa")).toBe(true);
    expect(
      preflightBlocks(
        preflight({
          branch_protection: {
            available: true,
            required_checks: [],
            required_approving_review_count: 1,
            approving_review_count: 1,
            requires_code_owner_reviews: false,
            code_owner_approval_satisfied: null,
            requires_conversation_resolution: true,
            unresolved_thread_count: 1,
            unresolved_threads_truncated: false,
            fallback_notice: null,
          },
        }),
        "aaa",
      ),
    ).toBe(true);
  });

  it("blocks when preflight verdict is unknown, mergeability is non-clean, or merge_gate_passes is false", () => {
    expect(preflightBlocks(preflight({ verdict: "unknown" }), "aaa")).toBe(true);
    // Like the host's gate, a verdict this build does not know is not a pass.
    expect(preflightBlocks(preflight({ verdict: "later" as PrPreflightReport["verdict"] }), "aaa")).toBe(true);
    expect(
      preflightBlocks(
        preflight({
          verdict: "warn",
          mergeability: { state: "unknown", conflict_paths: [], conflict_paths_total: 0, reason: "base ref not fetched" },
        }),
        "aaa",
      ),
    ).toBe(true);
    expect(
      preflightBlocks(
        preflight({
          verdict: "ready",
          mergeability: { state: "clean", conflict_paths: [], conflict_paths_total: 0, reason: null },
          merge_gate_passes: false,
        }),
        "aaa",
      ),
    ).toBe(true);
    expect(
      preflightBlocks(
        preflight({
          verdict: "ready",
          mergeability: { state: "clean", conflict_paths: [], conflict_paths_total: 0, reason: null },
          merge_gate_passes: true,
        }),
        "aaa",
      ),
    ).toBe(false);
  });

  it("explains unknown mergeability and prompts for Override preflight", () => {
    expect(preflightUnknownMergeabilityReason(preflight())).toBeNull();
    expect(
      preflightUnknownMergeabilityReason(
        preflight({
          verdict: "blocked",
          mergeability: { state: "conflict", conflict_paths: ["a.ts"], conflict_paths_total: 1, reason: null },
        }),
      ),
    ).toBeNull();
    expect(
      preflightUnknownMergeabilityReason(
        preflight({
          verdict: "unknown",
          mergeability: { state: "unknown", conflict_paths: [], conflict_paths_total: 0, reason: "base ref not fetched" },
          merge_gate_passes: true,
        }),
      ),
    ).toBeNull();
    expect(
      preflightUnknownMergeabilityReason(
        preflight({
          verdict: "unknown",
          mergeability: { state: "unknown", conflict_paths: [], conflict_paths_total: 0, reason: "base ref not fetched" },
          merge_gate_passes: false,
        }),
      ),
    ).toContain("base ref not fetched");
    expect(
      preflightUnknownMergeabilityReason(
        preflight({
          verdict: "unknown",
          mergeability: { state: "unknown", conflict_paths: [], conflict_paths_total: 0, reason: null },
        }),
      ),
    ).toContain('Override preflight');
  });
});

describe("a repository whose gate policy makes branch protection advisory", () => {
  const facts = { merge_state: "BLOCKED", review_decision: "REVIEW_REQUIRED" };
  const detail = { mergeable: "MERGEABLE", ...facts };
  const report = (over: Partial<PrPreflightReport> = {}) =>
    preflight({ verdict: "blocked", blockers: ["merge state: BLOCKED"], ...facts, ...over });

  it("does not hold a merge back where the host's own gate lets it through", () => {
    const advisory = report({ merge_gate_passes: true });
    expect(preflightBlocks(advisory, "aaa")).toBe(false);
    expect(detailBlocksMerge(detail, advisory)).toBe(false);
  });

  it("still blocks where the gate refuses or did not say", () => {
    for (const strict of [report({ merge_gate_passes: false }), report()]) {
      expect(preflightBlocks(strict, "aaa")).toBe(true);
      expect(detailBlocksMerge(detail, strict)).toBe(true);
    }
    expect(detailBlocksMerge(detail, null)).toBe(true);
  });

  it("trusts the gate only for the head and the state it judged", () => {
    const advisory = report({ merge_gate_passes: true });
    expect(preflightBlocks(advisory, "bbb")).toBe(true);
    const earlier = report({ merge_gate_passes: true, merge_state: "CLEAN", review_decision: "APPROVED" });
    expect(detailBlocksMerge(detail, earlier)).toBe(true);
    expect(detailBlocksMerge({ ...detail, mergeable: "CONFLICTING" }, advisory)).toBe(true);
  });
});

describe("detailBlocksAutoMerge & preflightBlocksAutoMerge", () => {
  const waitingDetail = {
    mergeable: "MERGEABLE",
    merge_state: "BLOCKED",
    review_decision: "REVIEW_REQUIRED",
  };

  it("allows waiting states without override and trusts auto_merge_gate_passes for matching head and state", () => {
    expect(detailBlocksAutoMerge(waitingDetail, null)).toBe(false);
    expect(
      detailBlocksAutoMerge(
        { mergeable: "MERGEABLE", merge_state: "BEHIND", review_decision: "REVIEW_REQUIRED" },
        null,
      ),
    ).toBe(false);
    const waitingReport = preflight({
      verdict: "blocked",
      merge_state: "BLOCKED",
      review_decision: "REVIEW_REQUIRED",
      merge_gate_passes: false,
      auto_merge_gate_passes: true,
      blockers: ["GitHub branch protection blocks merge (merge state: BLOCKED)"],
    });
    expect(preflightBlocks(waitingReport, "aaa")).toBe(true);
    expect(preflightBlocksAutoMerge(waitingReport, "aaa")).toBe(false);
    expect(detailBlocksAutoMerge(waitingDetail, waitingReport)).toBe(false);
    expect(
      preflightBlocksAutoMerge(
        preflight({
          verdict: "warn",
          merge_state: "BLOCKED",
          review_decision: "REVIEW_REQUIRED",
          branch_protection: {
            available: true,
            required_checks: ["CI"],
            required_approving_review_count: 1,
            approving_review_count: 0,
            requires_code_owner_reviews: true,
            code_owner_approval_satisfied: false,
            requires_conversation_resolution: true,
            unresolved_thread_count: 2,
            unresolved_threads_truncated: false,
            fallback_notice: null,
          },
        }),
        "aaa",
      ),
    ).toBe(false);
  });

  it("blocks auto-merge on hard blockers and refuses stale head or auto_merge_gate_passes=false", () => {
    expect(detailBlocksAutoMerge({ ...waitingDetail, mergeable: "CONFLICTING" }, null)).toBe(true);
    expect(detailBlocksAutoMerge({ ...waitingDetail, merge_state: "DIRTY" }, null)).toBe(true);
    expect(detailBlocksAutoMerge({ ...waitingDetail, review_decision: "CHANGES_REQUESTED" }, null)).toBe(true);

    const passingReport = preflight({
      verdict: "blocked",
      merge_state: "BLOCKED",
      review_decision: "REVIEW_REQUIRED",
      auto_merge_gate_passes: true,
    });
    // Stale head always blocks even when auto_merge_gate_passes is true.
    expect(preflightBlocksAutoMerge(passingReport, "bbb")).toBe(true);
    // Detail conflicts always block even when auto_merge_gate_passes is true.
    expect(detailBlocksAutoMerge({ ...waitingDetail, mergeable: "CONFLICTING" }, passingReport)).toBe(true);
    // State mismatch does not trust stale auto_merge_gate_passes for CHANGES_REQUESTED.
    expect(
      detailBlocksAutoMerge({ ...waitingDetail, review_decision: "CHANGES_REQUESTED" }, passingReport),
    ).toBe(true);

    // Explicit host refusal blocks auto-merge.
    expect(preflightBlocksAutoMerge(preflight({ verdict: "blocked", auto_merge_gate_passes: false }), "aaa")).toBe(true);
    expect(preflightBlocksAutoMerge(preflight({ verdict: "blocked" }), "aaa")).toBe(true);
    expect(preflightBlocksAutoMerge(preflight({ verdict: "unknown" }), "aaa")).toBe(true);
    expect(
      preflightBlocksAutoMerge(
        preflight({ mergeability: { state: "conflict", conflict_paths: ["a.ts"], conflict_paths_total: 1, reason: null } }),
        "aaa",
      ),
    ).toBe(true);
    expect(
      preflightBlocksAutoMerge(
        preflight({ mergeability: { state: "unknown", conflict_paths: [], conflict_paths_total: 0, reason: "no gh" } }),
        "aaa",
      ),
    ).toBe(true);
    expect(preflightBlocksAutoMerge(preflight({ failing_checks: [check("CI", "fail")] }), "aaa")).toBe(true);
    expect(
      preflightBlocksAutoMerge(
        preflight({ ci_note: { status: "failed", verdict: "fail", checked_by: null, verified_at: null, reason: null } }),
        "aaa",
      ),
    ).toBe(true);
    expect(preflightBlocksAutoMerge(preflight({ review_decision: "CHANGES_REQUESTED" }), "aaa")).toBe(true);
    expect(preflightBlocksAutoMerge(preflight({ merge_state: "DIRTY" }), "aaa")).toBe(true);
  });
});

describe("branchProtectionBlocks & buildBranchProtectionChecklist", () => {
  const fullBp: PrBranchProtectionSummary = {
    available: true,
    required_checks: ["CI / test", "lint"],
    required_approving_review_count: 2,
    approving_review_count: 1,
    requires_code_owner_reviews: true,
    code_owner_approval_satisfied: false,
    requires_conversation_resolution: true,
    unresolved_thread_count: 1,
    unresolved_threads_truncated: false,
    fallback_notice: null,
  };

  it("blocks on BLOCKED, BEHIND, REVIEW_REQUIRED, CHANGES_REQUESTED, CODEOWNERS, and unresolved threads", () => {
    expect(branchProtectionBlocks("CLEAN", "APPROVED", null)).toBe(false);
    expect(branchProtectionBlocks("BLOCKED", "APPROVED", null)).toBe(true);
    expect(branchProtectionBlocks("BEHIND", "APPROVED", null)).toBe(true);
    expect(branchProtectionBlocks("CLEAN", "REVIEW_REQUIRED", null)).toBe(true);
    expect(branchProtectionBlocks("CLEAN", "CHANGES_REQUESTED", null)).toBe(true);
    expect(branchProtectionBlocks("CLEAN", "APPROVED", fullBp)).toBe(true);
    expect(
      detailBlocksMerge({
        mergeable: "MERGEABLE",
        merge_state: "BLOCKED",
        review_decision: "APPROVED",
      }),
    ).toBe(true);
  });

  it("blocks on open threads only where the repository requires them resolved", () => {
    const open: PrBranchProtectionSummary = {
      ...fullBp,
      required_checks: ["lint"],
      approving_review_count: 2,
      code_owner_approval_satisfied: true,
    };
    const threadsOf = (requires_conversation_resolution: boolean | null) => {
      const branch_protection = { ...open, requires_conversation_resolution };
      const { items } = buildBranchProtectionChecklist(
        { merge_state: "CLEAN", review_decision: "APPROVED", ci_status: "success", checks: [check("lint", "skipping")] },
        preflight({ branch_protection }),
      );
      expect(items.find((item) => item.id === "checks")?.blocking).toBe(false);
      return {
        blocks: branchProtectionBlocks("CLEAN", "APPROVED", branch_protection),
        blocking: items.find((item) => item.id === "threads")?.blocking,
      };
    };
    expect(threadsOf(true)).toEqual({ blocks: true, blocking: true });
    expect(threadsOf(false)).toEqual({ blocks: false, blocking: false });
    expect(threadsOf(null)).toEqual({ blocks: false, blocking: false });
  });

  it("goes by the review decision where the reviews could not be read", () => {
    const approvals = (available: boolean) => {
      const branch_protection: PrBranchProtectionSummary = {
        ...fullBp,
        available,
        approving_review_count: 0,
        requires_code_owner_reviews: false,
        requires_conversation_resolution: false,
      };
      const { items } = buildBranchProtectionChecklist(
        { merge_state: "CLEAN", review_decision: "APPROVED", ci_status: "success", checks: [] },
        preflight({ branch_protection }),
      );
      const item = items.find(({ id }) => id === "approvals");
      return [branchProtectionBlocks("CLEAN", "APPROVED", branch_protection), item?.blocking, item?.detail];
    };
    expect(approvals(false)).toEqual([false, false, "Approved"]);
    expect(approvals(true)).toEqual([true, true, "0/2 approved"]);
  });

  it("builds a structured checklist for required checks, approvals, CODEOWNERS, and unresolved threads", () => {
    const checklist = buildBranchProtectionChecklist(
      {
        merge_state: "BLOCKED",
        review_decision: "REVIEW_REQUIRED",
        ci_status: "success",
        checks: [check("CI / test", "pass")],
      },
      preflight({ branch_protection: fullBp }),
    );
    expect(checklist.fallbackNotice).toBeNull();
    const byId = Object.fromEntries(checklist.items.map((item) => [item.id, item]));
    expect(byId.checks.blocking).toBe(true);
    expect(byId.checks.detail).toContain("lint");
    expect(byId.approvals.blocking).toBe(true);
    expect(byId.approvals.detail).toContain("1/2 approved");
    expect(byId.codeowners.blocking).toBe(true);
    expect(byId.threads.blocking).toBe(true);
    expect(byId.threads.detail).toContain("1 unresolved");
    expect(byId.merge_state.blocking).toBe(true);
  });

  it("degrades gracefully with a non-fatal fallback notice when GraphQL rulesets are unavailable", () => {
    const checklist = buildBranchProtectionChecklist(
      {
        merge_state: "BLOCKED",
        review_decision: "REVIEW_REQUIRED",
        ci_status: "success",
        checks: [],
      },
      preflight({
        branch_protection: {
          available: false,
          required_checks: [],
          required_approving_review_count: null,
          approving_review_count: 0,
          requires_code_owner_reviews: null,
          code_owner_approval_satisfied: null,
          requires_conversation_resolution: null,
          unresolved_thread_count: 0,
          unresolved_threads_truncated: false,
          fallback_notice: "Branch-protection ruleset details unavailable via GraphQL; falling back to merge state and review decision.",
        },
      }),
    );
    expect(checklist.fallbackNotice).toContain("falling back to merge state and review decision");
    const byId = Object.fromEntries(checklist.items.map((item) => [item.id, item]));
    expect(byId.threads.detail).toBe("Not checked");
    expect(byId.approvals.blocking).toBe(true);
    expect(byId.merge_state.blocking).toBe(true);
  });
});

describe("newCommitsArrived", () => {
  it("announces a head the list saw after the read", () => {
    expect(newCommitsArrived("bbb", "aaa", "aaa")).toBe(true);
    expect(newCommitsArrived("aaa", "aaa", "aaa")).toBe(false);
  });

  it("does not announce the list's older head when the detail is the newer read", () => {
    expect(newCommitsArrived("aaa", "bbb", "aaa")).toBe(false);
  });

  it("says nothing without both heads", () => {
    expect(newCommitsArrived(undefined, "aaa", undefined)).toBe(false);
    expect(newCommitsArrived("aaa", "", undefined)).toBe(false);
  });
});

it("a patch without a head is unknown, not the same commit", () => {
  expect(patchHeadState("aaa", "aaa")).toBe("same");
  expect(patchHeadState("bbb", "aaa")).toBe("other");
  expect(patchHeadState("", "aaa")).toBe("unknown");
  expect(patchHeadState(undefined, "aaa")).toBe("unknown");
});

it("only web addresses are opened", () => {
  expect(webAddress("https://ci.example/1")).toBe("https://ci.example/1");
  expect(webAddress("javascript:alert(1)")).toBeNull();
  expect(webAddress("")).toBeNull();
});
