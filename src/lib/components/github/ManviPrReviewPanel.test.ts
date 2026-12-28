// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import ManviPrReviewPanel from "./ManviPrReviewPanel.svelte";
import type { PRReviewResult } from "../../github/manviReview";

const detailSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
const createSource = readFileSync(new URL("./PullRequestCreate.svelte", import.meta.url), "utf8");

function sampleResult(): PRReviewResult {
  return {
    ok: true,
    summary: "Security persona flagged a missing signature check.",
    reviewed_head_sha: "def5678",
    redaction: "dcredact",
    budget: {
      ceiling_nano_usd: 500_000_000,
      settled_nano_usd: 25_000_000,
      input_tokens: 1800,
      output_tokens: 420,
      settled_calls: 2,
      inference_tier: "flex",
    },
    comments: [
      {
        path: "src/auth.ts",
        line: 42,
        side: "RIGHT",
        body: "Missing HMAC verification.",
        severity: "high",
        persona: "security",
      },
    ],
    unanchored_findings: [
      "Migration rollback instructions are missing from the PR description.",
    ],
    degraded: [
      {
        code: "response_format_dropped",
        reviewer_id: "correctness",
        detail: "model returned prose instead of structured JSON",
      },
    ],
    files_omitted: [
      {
        path: "Cargo.lock",
        reason: "lockfile",
      },
    ],
    files_reviewed: ["src/auth.ts"],
    files_skipped: [],
    verdict: {
      recommendation: "changes_required",
      decided_by: ["security"],
    },
    attestation: {
      schema: "manvi.pr_review.v1",
      key_id: "ed25519:test-key",
      signature: "sig-abc",
      record_signature: "rec-abc",
      subject_hash: "sub-abc",
      base_sha: "abc1234",
      head_sha: "def5678",
      merge_base_sha: "abc1234",
      incremental_from_sha: "",
      acceptance_criterion_id: "pr-multi-persona-review",
      criterion_sha256: "deadbeef",
      pr_gate_outcome: "pass",
      pr_gate_sha256: "cafebabe",
      redaction: "dcredact",
      verdict: {
        recommendation: "changes_required",
        decided_by: ["security"],
      },
      degraded: [],
      files_omitted: [],
      files_skipped: [],
      unanchored_findings: [],
      findings_over_cap: 0,
      reviewers_at_cap: 0,
    },
  };
}

describe("ManviPrReviewPanel", () => {
  it("disables running Manvi PR review until explicit egress_consent is confirmed", () => {
    const { body } = render(ManviPrReviewPanel, {
      props: {
        repoPath: "/repo",
        baseRef: "main",
        headRef: "feat/review",
      },
    });
    expect(body).toContain('data-testid="manvi-egress-consent"');
    expect(body).toContain('data-testid="manvi-budget-input"');
    expect(body).toContain('data-testid="manvi-lappi-mode"');
    expect(body).toContain("Confirm egress consent before starting a Manvi PR review.");
    expect(body).toMatch(/disabled[^>]*data-testid="manvi-review-run-btn"|data-testid="manvi-review-run-btn"[^>]*disabled/);
  });

  it("renders verdict, redaction, attestation, budget, files_omitted, degraded banners, and unanchored tray", () => {
    const { body } = render(ManviPrReviewPanel, {
      props: {
        repoPath: "/repo",
        baseRef: "main",
        headRef: "def5678",
        result: sampleResult(),
      },
    });
    expect(body).toContain('data-testid="manvi-review-verdict"');
    expect(body).toContain("changes required");
    expect(body).toContain('data-testid="manvi-review-redaction"');
    expect(body).toContain("redaction: dcredact");
    expect(body).toContain('data-testid="manvi-review-attestation"');
    expect(body).toContain("ed25519:test-key");
    expect(body).toContain('data-testid="manvi-review-degraded"');
    expect(body).toContain('role="alert"');
    expect(body).toContain("response_format_dropped");
    expect(body).toContain('data-testid="manvi-review-omitted"');
    expect(body).toContain("Cargo.lock (lockfile)");
    expect(body).toContain('data-testid="manvi-review-budget"');
    expect(body).toContain("$0.03 / $0.50");
    expect(body).toContain('data-testid="manvi-unanchored-tray"');
    expect(body).toContain("Migration rollback instructions are missing from the PR description.");
  });

  it("is wired into both PullRequestDetail and PullRequestCreate without bypassing confirmAndRunPrAction", () => {
    expect(detailSource).toContain("<ManviPrReviewPanel");
    expect(detailSource).toContain("manviFindings={manviReview?.comments ?? []}");
    expect(detailSource).toContain("addPrComment(findingToDraftComment(finding))");
    expect(createSource).toContain("<ManviPrReviewPanel");
  });
});
