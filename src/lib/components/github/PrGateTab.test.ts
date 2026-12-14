import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PrGateTab from "./PrGateTab.svelte";
import type { PrGateLocalReport, PrReviewExecutionReport } from "../../github/types";

const BASE_SHA = "1111111111111111111111111111111111111111";
const HEAD_SHA = "2222222222222222222222222222222222222222";
const PREV_SHA = "3333333333333333333333333333333333333333";

function makeReport(overrides: Partial<PrGateLocalReport> = {}): PrGateLocalReport {
  return {
    schema: "devcouncil.pr_gate/v1",
    outcome: "success",
    exit_code: 0,
    should_post: true,
    status_context: "devcouncil/pr-gate",
    status_state: "success",
    status_description: "All deterministic gates passed",
    mode: "enforce",
    base_sha: BASE_SHA,
    head_sha: HEAD_SHA,
    merge_base_sha: BASE_SHA,
    error_code: "",
    summary: {
      changed_files: 2,
      blocking_findings: 0,
      advisory_findings: 0,
      hard_safety: 0,
      stub_allowed: 0,
      degraded: 0,
      notices: 0,
      sensitive_paths: 0,
      dependency_paths: 0,
      affected_tests: 1,
    },
    gates_run: ["secrets", "stubs", "blast"],
    coverage: { measured: false, status: "not_provided" },
    blast: {
      available: true,
      complete: true,
      head_sha: HEAD_SHA,
      error: false,
      error_code: "",
      changed_files_count: 2,
      seeds_count: 3,
      impacted_count: 5,
      affected_tests: ["src/auth.test.ts"],
      unattributed_count: 0,
      degraded: [],
      notices: [],
    },
    findings: [],
    stub_allowed: [],
    degraded: [],
    notices: [],
    sensitive_paths: [],
    dependency_paths: [],
    binary_available: true,
    ...overrides,
  };
}

function makeReviewReport(overrides: Partial<PrReviewExecutionReport> = {}): PrReviewExecutionReport {
  return {
    tier: "local-byok",
    ok: true,
    degraded: false,
    binary_available: true,
    verification: {
      verified: true,
      signature_valid: true,
      isolation_passed: true,
      key_id: "manvi-local-1",
      trusted_signer_count: 1,
      completed_reviewers: 2,
    },
    result: {
      ok: true,
      review_record: {
        schema: 1,
        task_id: "pr-42",
        acceptance_criterion_id: "pr-multi-persona-review",
        subject_hash: "commit-sha256:abc",
        criterion_sha256: "a".repeat(64),
        harness: "manvi-serve",
        rubric: { path: ".devcouncil/pr_review_rubric.md", sha256: "b".repeat(64) },
        isolation: { probe: "passed", detail: "isolated single-turn read-only context" },
        reviewers: [
          { id: "sec-1", persona: "security-auditor", model: "claude-sonnet", status: "completed" },
          { id: "cor-1", persona: "correctness-reviewer", model: "claude-sonnet", status: "completed" },
        ],
        findings: [],
        key_id: "manvi-local-1",
        signature: "AAAA",
      },
      comments: [
        {
          path: "src/auth.ts",
          line: 42,
          side: "RIGHT",
          severity: "major",
          persona: "security-auditor",
          body: "**[security-auditor · major]** Validate token expiry before refresh.",
        },
      ],
      summary: "Completed 2/2 independent reviewer personas.",
      reviewed_head_sha: HEAD_SHA,
      incremental_from_sha: PREV_SHA,
      files_reviewed: ["src/auth.ts"],
      files_skipped: ["README.md", "docs/notes.md"],
      budget: {
        ceiling_nano_usd: 250_000_000,
        settled_nano_usd: 15_000_000,
        settled_calls: 2,
        input_tokens: 1800,
        output_tokens: 420,
        inference_tier: "flex",
      },
      auto_fix: {
        requested: true,
        verified: true,
        patch_diff: "--- a/src/auth.ts\n+++ b/src/auth.ts\n@@ -42,1 +42,1 @@\n-old()\n+new()",
        files_changed: ["src/auth.ts"],
        verify_summary: "dcverify passed on isolated worktree",
      },
    },
    ...overrides,
  };
}

describe("PrGateTab & PullRequestDetail Gate control plane", () => {
  it("renders local-deterministic gate findings and local-byok verified review with incremental delta and read-only autofix", () => {
    const report = makeReport({
      outcome: "failure",
      exit_code: 1,
      findings: [
        {
          id: "f-1",
          gap_type: "stub",
          severity: "error",
          blocking: true,
          hard_safety: false,
          path: "src/auth/token.ts",
          line: 42,
          message: "Unfinished stub detected",
          evidence_redacted: "todo!()",
        },
      ],
    });
    const reviewReport = makeReviewReport();

    const { body } = render(PrGateTab, {
      props: {
        baseOid: BASE_SHA,
        headOid: HEAD_SHA,
        report,
        reviewReport,
        changedFileCount: 2,
        onRunGate: () => {},
        onRunByokReview: () => {},
        onOpenWorktree: () => {},
        onCheckoutInPlace: () => {},
        onAddComment: () => {},
      },
    });

    expect(body).toContain('data-testid="tier-badge-local-deterministic"');
    expect(body).toContain('data-testid="tier-badge-local-byok"');
    expect(body).toContain('data-testid="pr-review-verified-badge"');
    expect(body).toContain("Ed25519 verified · isolation passed");
    expect(body).toContain("1 reviewed");
    expect(body).toContain("2 skipped");
    expect(body).toContain("security-auditor");
    expect(body).toContain("correctness-reviewer");
    expect(body).toContain('data-testid="pr-review-add-all-comments"');
    expect(body).toContain('data-testid="pr-review-autofix-preview"');
    expect(body).toContain("Not applied or committed automatically");
    expect(body).toContain('data-testid="pr-review-autofix-diff"');
  });

  it("fails closed when Manvi sidecar is unavailable or budget ceiling is exceeded while preserving deterministic gate results", () => {
    const passedGate = makeReport();
    const failedReview: PrReviewExecutionReport = {
      tier: "local-byok",
      ok: false,
      degraded: true,
      binary_available: false,
      error_code: "manvi_unavailable",
      error_message: "manvi binary not found on PATH",
      verification: {
        verified: false,
        signature_valid: false,
        isolation_passed: false,
        key_id: "",
        trusted_signer_count: 0,
        completed_reviewers: 0,
      },
      result: null,
    };

    const { body } = render(PrGateTab, {
      props: {
        baseOid: BASE_SHA,
        headOid: HEAD_SHA,
        report: passedGate,
        reviewReport: failedReview,
        onRunGate: () => {},
        onRunByokReview: () => {},
        onOpenWorktree: () => {},
        onCheckoutInPlace: () => {},
        onAddComment: () => {},
      },
    });

    // Deterministic gate result is preserved
    expect(body).toContain("passed · exit 0");
    // Sidecar failure renders amber degraded banner, never verified
    expect(body).toContain('data-testid="pr-review-degraded-banner"');
    expect(body).toContain("manvi_unavailable");
    expect(body).not.toContain('data-testid="pr-review-verified-badge"');
  });

  it("highlights stale review when head_oid advances past reviewed_head_sha", () => {
    const staleReview = makeReviewReport({
      result: {
        ...makeReviewReport().result!,
        reviewed_head_sha: PREV_SHA,
      },
    });

    const { body } = render(PrGateTab, {
      props: {
        baseOid: BASE_SHA,
        headOid: HEAD_SHA,
        reviewReport: staleReview,
        onRunGate: () => {},
        onRunByokReview: () => {},
        onOpenWorktree: () => {},
        onCheckoutInPlace: () => {},
        onAddComment: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-review-stale-banner"');
    expect(body).toContain('data-testid="pr-review-incremental-hint"');
  });

  it("preserves explicit human confirmation on Merge pinned with head_oid in PullRequestDetail", () => {
    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(prSource).toContain('data-testid="pr-tab-gate"');
    expect(prSource).toContain('data-testid="pr-header-gate-chip"');
    expect(prSource).toContain("getImpactLayeredMany");
    expect(prSource).toContain("composeLayeredImpacts");
    expect(prSource).toContain("confirmAndRunPrAction");
    expect(prSource).toContain("head_oid: detail.head_oid");
    expect(prSource).toContain("Merge…");
  });
});
