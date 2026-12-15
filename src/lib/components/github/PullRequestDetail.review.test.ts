import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import PrChecksStrip from "./PrChecksStrip.svelte";
import PrReviewSection from "./PrReviewSection.svelte";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";
import {
  buildAttestationSigningBytes,
  ciStatusTone,
  confirmAndRunPrReview,
  describePrReviewConsent,
  PR_REVIEW_ATTESTATION_SCHEMA,
  verifyPrReviewResult,
  type PrReviewAttestation,
  type PrReviewResponse,
} from "../../github/prReview";
import type { PullRequestDetail } from "../../github/types";

const mockInvoke = vi.hoisted(() => vi.fn());
const mockAskConfirm = vi.hoisted(() => vi.fn());

vi.mock("../../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));

vi.mock("../../stores/modalStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../stores/modalStore")>();
  return {
    ...actual,
    askConfirm: (...args: unknown[]) => mockAskConfirm(...args),
  };
});

const SAMPLE_PATCH = [
  "diff --git a/src/auth.ts b/src/auth.ts",
  "index 1111111..2222222 100644",
  "--- a/src/auth.ts",
  "+++ b/src/auth.ts",
  "@@ -10,2 +10,3 @@ export function check() {",
  "   const ok = true;",
  "+  if (!ok) throw new Error('bad');",
  "   return ok;",
  "}",
].join("\n");

const SAMPLE_PR: PullRequestDetail = {
  number: 42,
  title: "Harden auth middleware",
  state: "OPEN",
  url: "https://github.com/acme/waylode/pull/42",
  is_draft: false,
  author: "ada",
  head_ref: "feat/auth",
  base_ref: "main",
  head_oid: "a".repeat(40),
  body: "Adds token validation.",
  body_truncated: false,
  additions: 12,
  deletions: 3,
  changed_files: 2,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  review_decision: "",
  ci_status: "skipped",
  checks: [
    { name: "lint", status: "success", raw_state: "SUCCESS", details_url: "https://example.com/1" },
    { name: "integration", status: "skipped", raw_state: "SKIPPED", details_url: "" },
    { name: "deploy-preview", status: "pending", raw_state: "IN_PROGRESS", details_url: "" },
    { name: "mystery", status: "unknown", raw_state: "WEIRD", details_url: "" },
  ],
};

async function createSignedReviewResponse(overrides: Partial<PrReviewResponse> = {}): Promise<PrReviewResponse> {
  const keyPair = await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"]);
  const rawPub = new Uint8Array(await crypto.subtle.exportKey("raw", keyPair.publicKey));
  const pubB64 = Buffer.from(rawPub).toString("base64");

  const attestation: PrReviewAttestation = {
    schema: PR_REVIEW_ATTESTATION_SCHEMA,
    record_signature: "rec-sig-123",
    repository: "acme/waylode",
    pull_number: 42,
    base_sha: "b".repeat(40),
    merge_base_sha: "b".repeat(40),
    head_sha: SAMPLE_PR.head_oid,
    pr_gate_sha256: "0".repeat(64),
    pr_gate_outcome: "pass",
    verdict: {
      recommendation: "needs_review",
      decided_by: ["reviewer_finding"],
    },
    files_omitted: [{ path: ".env.prod", reason: "secret_path" }],
    unanchored_findings: ["f-unanchored"],
    findings_over_cap: 0,
    reviewers_at_cap: 0,
    incremental_from_sha: "",
    files_skipped: [],
    key_id: "manvi-prod-key-1",
    signature: "",
  };

  const signingBytes = buildAttestationSigningBytes(attestation);
  const sigBuf = await crypto.subtle.sign("Ed25519", keyPair.privateKey, signingBytes as BufferSource);
  attestation.signature = Buffer.from(sigBuf).toString("base64");

  return {
    ok: true,
    summary: "Found one anchored auth bug and one unanchored note.",
    reviewed_head_sha: SAMPLE_PR.head_oid,
    redaction: "dcredact",
    provider: { name: "bedrock", endpoint_class: "aws_bedrock" },
    verdict: { recommendation: "needs_review", decided_by: ["reviewer_finding"] },
    findings: [
      {
        id: "f-1",
        severity: "high",
        persona: "security",
        path: "src/auth.ts",
        line: 11,
        title: "Unchecked error branch",
        detail: "Throws untyped Error on auth failure.",
        evidence: "+  if (!ok) throw new Error('bad');",
        unanchored: false,
      },
      {
        id: "f-unanchored",
        severity: "low",
        persona: "architecture",
        path: "src/auth.ts",
        line: null,
        title: "Consider rate limiting",
        detail: "Add rate limiting around token verification.",
        evidence: "",
        unanchored: true,
      },
    ],
    unanchored_findings: ["f-unanchored"],
    files_reviewed: ["src/auth.ts"],
    files_omitted: [{ path: ".env.prod", reason: "secret_path" }],
    files_skipped: [],
    findings_over_cap: 0,
    reviewers_at_cap: 0,
    review_record_signature: "rec-sig-123",
    signing_public_key: pubB64,
    pr_gate_outcome: "pass",
    pr_gate_sha256: "0".repeat(64),
    attestation,
    verification: {
      verified: true,
      reason: "Signature verified; redaction confirmed.",
      redaction_mode: "dcredact",
      is_ephemeral_key: false,
    },
    elapsed_ms: 42,
    ...overrides,
  };
}

describe("PullRequestDetail & UnifiedPatchView inline review comments", () => {
  beforeEach(() => {
    reviewCommentsStore.clearScope("pr:/repo#42");
    mockInvoke.mockReset();
    mockAskConfirm.mockReset();
  });

  it("renders per-line review comment action and anchored comment pill in UnifiedPatchView", () => {
    reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Use typed DomainError here",
    });

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        comments: reviewCommentsStore.forScope("pr:/repo#42"),
        onAddComment: () => {},
        onRemoveComment: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-line-comment-btn"');
    expect(body).toContain("src/auth.ts:11");
    expect(body).toContain("Use typed DomainError here");
  });

  it("dispatches anchored PR comments via send_to_agent / Mavi bridge and exposes PR actions", async () => {
    const c1 = reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 12,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Wrap with typed AuthError",
    });
    if (!c1) throw new Error("Expected ReviewComment to be created");

    const sendToTerminal = vi.fn().mockResolvedValue(true);
    const sendToMavi = vi.fn();

    const terminalRes = await dispatchReviewCommentsToAgent(
      [c1],
      { target: "terminal", checkout: "/repo", label: "PR #42", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(terminalRes.sent).toBe(true);
    expect(sendToTerminal).toHaveBeenCalledTimes(1);
    expect(sendToTerminal.mock.calls[0]?.[0]).toContain("src/auth.ts:11-12");
    expect(sendToTerminal.mock.calls[0]?.[0]).toContain("Wrap with typed AuthError");

    const maviRes = await dispatchReviewCommentsToAgent(
      [c1],
      { target: "mavi", checkout: "/repo", label: "PR #42", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(maviRes.sent).toBe(true);
    expect(sendToMavi).toHaveBeenCalledTimes(1);

    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(prSource).toContain('data-testid="pr-send-review-comments"');
    expect(prSource).toContain('data-testid="pr-send-review-comments-mavi"');
    expect(prSource).toContain("Send {prComments.length} review comment");
    expect(prSource).toContain("PrReviewSection");
    expect(prSource).toContain("PrChecksStrip");
    expect(prSource).toContain("confirmAndRunPrReview");
    expect(prSource).toContain("verifyPrReviewResult");
  });
});

describe("Automated PR review egress consent, attestation verification, and evidence cards", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
    mockAskConfirm.mockReset();
  });

  it("canceling the egress consent dialog blocks the cmd_github_pr_review IPC call", async () => {
    mockAskConfirm.mockResolvedValue(false);

    const prompt = describePrReviewConsent(SAMPLE_PR, "acme/waylode", {
      providerLabel: "AWS Bedrock",
      redactionMode: "dcredact",
    });
    expect(prompt.message).toContain("AWS Bedrock");
    expect(prompt.message).toContain("dcredact");
    expect(prompt.message).toContain("aaaaaaa");
    expect(prompt.message).toContain("NOT auto-merge");

    const res = await confirmAndRunPrReview("/repo", SAMPLE_PR, "acme/waylode", {
      providerLabel: "AWS Bedrock",
      redactionMode: "dcredact",
    });
    expect(res).toBeNull();
    expect(mockAskConfirm).toHaveBeenCalledTimes(1);
    expect(mockInvoke).not.toHaveBeenCalled();
  });

  it("invokes cmd_github_pr_review only after explicit consent and verifies Ed25519 attestation", async () => {
    const signed = await createSignedReviewResponse();
    mockAskConfirm.mockResolvedValue(true);
    mockInvoke.mockResolvedValue(signed);

    const res = await confirmAndRunPrReview("/repo", SAMPLE_PR, "acme/waylode");
    expect(res).not.toBeNull();
    expect(mockAskConfirm).toHaveBeenCalledTimes(1);
    expect(mockInvoke).toHaveBeenCalledWith(
      "cmd_github_pr_review",
      expect.objectContaining({
        repoPath: "/repo",
        number: 42,
        baseRef: "main",
        headOid: SAMPLE_PR.head_oid,
        repository: "acme/waylode",
        consentGranted: true,
      }),
    );

    const verification = await verifyPrReviewResult(res!);
    expect(verification.verified).toBe(true);
    expect(verification.redaction_mode).toBe("dcredact");
  });

  it("marks tampered or missing attestations and missing redaction metadata as unverified", async () => {
    const signed = await createSignedReviewResponse();

    const missingAtt = await verifyPrReviewResult({ ...signed, attestation: null });
    expect(missingAtt.verified).toBe(false);
    expect(missingAtt.reason).toContain("Missing PRReviewAttestation");

    const tamperedVerdict = await verifyPrReviewResult({
      ...signed,
      verdict: { recommendation: "no_concerns_found", decided_by: [] },
    });
    expect(tamperedVerdict.verified).toBe(false);
    expect(tamperedVerdict.reason).toContain("verdict");

    const tamperedAttSig = await verifyPrReviewResult({
      ...signed,
      attestation: { ...signed.attestation!, head_sha: "f".repeat(40) },
      reviewed_head_sha: "f".repeat(40),
    });
    expect(tamperedAttSig.verified).toBe(false);
    expect(tamperedAttSig.reason).toContain("signature");

    const missingRedaction = await verifyPrReviewResult({ ...signed, redaction: "" });
    expect(missingRedaction.verified).toBe(false);
    expect(missingRedaction.reason).toContain("redaction");
  });

  it("renders file:line evidence cards, unanchored warnings, files_omitted warnings, and verified badge", async () => {
    const signed = await createSignedReviewResponse();
    const verification = await verifyPrReviewResult(signed);

    const { body } = render(PrReviewSection, {
      props: {
        headOid: SAMPLE_PR.head_oid,
        result: signed,
        verification,
        onRunReview: () => {},
        onJumpToFileLine: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-review-verified-badge"');
    expect(body).not.toContain('data-testid="pr-review-unverified-warning"');
    expect(body).toContain("redaction: dcredact");
    expect(body).toContain("bedrock (aws_bedrock)");
    expect(body).toContain('data-testid="pr-review-finding-card"');
    expect(body).toContain("src/auth.ts:11");
    expect(body).toContain("security");
    expect(body).toContain("high");
    expect(body).toContain("if (!ok) throw new Error('bad');");
    expect(body).toContain('data-testid="pr-review-finding-unanchored"');
    expect(body).toContain("line not verified in diff");
    expect(body).toContain('data-testid="pr-review-omitted-files"');
    expect(body).toContain(".env.prod (secret_path)");
  });

  it("renders unverified warning instead of trusted verdict badge when attestation fails verification", async () => {
    const signed = await createSignedReviewResponse({ attestation: null });
    const verification = await verifyPrReviewResult(signed);
    expect(verification.verified).toBe(false);

    const { body } = render(PrReviewSection, {
      props: {
        headOid: SAMPLE_PR.head_oid,
        result: signed,
        verification,
        onRunReview: () => {},
        onJumpToFileLine: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-review-unverified-warning"');
    expect(body).not.toContain('data-testid="pr-review-verified-badge"');
    expect(body).toContain("Unverified review attestation");
  });

  it("renders fail-closed CI rollup and per-check badges without green tone for skipped/unknown/pending", () => {
    expect(ciStatusTone("success")).toBe("ok");
    expect(ciStatusTone("failure")).toBe("danger");
    expect(ciStatusTone("pending")).toBe("warn");
    expect(ciStatusTone("skipped")).toBe("neutral");
    expect(ciStatusTone("unknown")).toBe("neutral");
    expect(ciStatusTone("")).toBe("neutral");

    const { body } = render(PrChecksStrip, {
      props: {
        ciStatus: SAMPLE_PR.ci_status,
        checks: SAMPLE_PR.checks,
      },
    });

    expect(body).toContain('data-testid="pr-ci-rollup"');
    expect(body).toContain("CI skipped");
    expect(body).toContain("lint: success");
    expect(body).toContain("integration: skipped");
    expect(body).toContain("deploy-preview: pending");
    expect(body).toContain("mystery: unknown");
    // Rollup for skipped must be neutral, never ok.
    expect(body).toMatch(/data-tone="neutral"[^>]*data-testid="pr-ci-rollup"/);
  });
});
