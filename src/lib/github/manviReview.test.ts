// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../ipc/invoke";
import type { AiReadiness } from "../stores/harnessStore";
import {
  attestationBanner,
  coverageNote,
  degradedBanner,
  findingPlace,
  formatManviReviewComment,
  manviBranchReviewQuestion,
  manviFindingAgentMessage,
  manviReviewQuestion,
  manviReviewTarget,
  recommendationChip,
  redactionBanner,
  requestManviBranchReview,
  requestManviReview,
  type ManviReviewFinding,
} from "./manviReview";

vi.mock("../ipc/invoke", async (original) => ({ ...(await original<object>()), invoke: vi.fn() }));
const native = vi.mocked(invoke);
const cloud = { ready: true, target: "cloud", via: "manvi", model: "claude-opus-5-5", reason: "" } as AiReadiness;
const pull = { repoPath: "/repo", number: 7, headOid: "a".repeat(40) };

beforeEach(() => native.mockReset());

describe("requestManviReview", () => {
  it("sends nothing when the question is declined", async () => {
    expect(await requestManviReview(pull, cloud, async () => false)).toBeNull();
    expect(native).not.toHaveBeenCalled();
  });

  it("asks every time, then names the confirmed model to the backend", async () => {
    const ask = vi.fn(async () => true);
    await requestManviReview(pull, cloud, ask);
    await requestManviReview(pull, cloud, ask);
    expect(ask).toHaveBeenCalledTimes(2);
    expect(native).toHaveBeenLastCalledWith("cmd_github_manvi_review", {
      ...pull,
      consent: true,
      confirmed: { provider: "anthropic_api", model: "claude-opus-5-5" },
    });
    const { message } = manviReviewQuestion(7, cloud);
    expect(message).toContain("claude-opus-5-5 (Claude API, via Manvi)");
    expect(message).toContain("asks Manvi to stop at $0.50");
  });

  it("asks nothing while Manvi has no model of its own to offer", async () => {
    const ask = vi.fn(async () => true);
    const loopback = { ...cloud, target: "local", via: "loopback" } as AiReadiness;
    expect(await requestManviReview(pull, loopback, ask)).toBeNull();
    expect(await requestManviReview(pull, { ...cloud, ready: false }, ask)).toBeNull();
    expect(ask).not.toHaveBeenCalled();
    expect(manviReviewTarget({ ...cloud, target: "local" })).toEqual({ provider: "loopback", model: "claude-opus-5-5" });
  });
});

describe("what a review says", () => {
  it("never turns a missing or unknown recommendation into a good one", () => {
    expect(recommendationChip("no_concerns_found").tone).toBe("ok");
    expect(recommendationChip(null).tone).toBe("unknown");
    expect(recommendationChip("ship_it").tone).toBe("unknown");
  });

  it("follows a finding only to a line of the commit on screen", () => {
    const finding = { id: "f-1", severity: "high", summary: "Bad", note: "", quote: "", persona: "", confidence: "", path: "a.ts", line: 3, line_at_head: true } as const;
    expect(findingPlace(finding)).toEqual({ path: "a.ts", line: 3 });
    expect(findingPlace({ ...finding, line_at_head: false })).toBeNull();
    expect(findingPlace({ ...finding, line: null })).toBeNull();
    expect(findingPlace({ ...finding, path: "" })).toBeNull();
  });

  it("says a cost only when Manvi gave one", () => {
    expect(coverageNote({ files_reviewed: 1, spent_usd: 0.12 })).toBe("Read 1 file. Manvi reports $0.12 spent.");
    expect(coverageNote({ files_reviewed: 2, spent_usd: null })).toBe("Read 2 files. Manvi did not say what it cost.");
  });
});

describe("pre-open branch review, trust banners, and finding actions", () => {
  it("invokes cmd_github_manvi_review_branch after explicit consent", async () => {
    const branch = { repoPath: "/repo", baseRef: "main", headRef: "feat/x", title: "T", body: "B" };
    expect(await requestManviBranchReview(branch, cloud, async () => false)).toBeNull();
    expect(native).not.toHaveBeenCalled();

    const ask = vi.fn(async () => true);
    await requestManviBranchReview(branch, cloud, ask);
    expect(ask).toHaveBeenCalledTimes(1);
    expect(native).toHaveBeenLastCalledWith("cmd_github_manvi_review_branch", {
      ...branch,
      consent: true,
      confirmed: { provider: "anthropic_api", model: "claude-opus-5-5" },
    });
    expect(manviBranchReviewQuestion("main", "feat/x", cloud).title).toContain("main..feat/x");
  });

  it("maps attestation, redaction, and degraded banners accurately", () => {
    expect(attestationBanner({ status: "unverified", key_id: "k1", detail: "" })).toMatchObject({
      label: "Attestation unverified",
      tone: "warn",
    });
    // Waylode checks no signature, so nothing Manvi sends may read as verified.
    expect(attestationBanner({ status: "verified", key_id: "k1", detail: "" }).tone).toBe("warn");
    expect(attestationBanner({ status: "ephemeral", key_id: "manvi-pr-review-ephemeral", detail: "" }).tone).toBe("warn");
    expect(attestationBanner({ status: "invalid", key_id: "k1", detail: "bad sig" }).tone).toBe("danger");
    expect(attestationBanner({ status: "missing", key_id: "", detail: "" }).tone).toBe("warn");

    expect(redactionBanner("dcredact", "anthropic_api")).toMatchObject({
      label: "Redaction: dcredact",
      tone: "neutral",
    });
    expect(redactionBanner("builtin", "anthropic_api").tone).toBe("warn");
    expect(redactionBanner(null, "anthropic_api").tone).toBe("danger");
    expect(redactionBanner(null, "loopback").tone).toBe("neutral");

    expect(degradedBanner({ code: "learnings_unreadable", reviewer_id: "", detail: "parse error" }).label).toContain(
      "learnings unreadable",
    );
  });

  it("formats findings for GitHub review comments and framed agent handoff", () => {
    const finding: ManviReviewFinding = {
      id: "f1",
      severity: "high",
      summary: "Empty bearer token fallback",
      note: "Return an explicit error.",
      quote: "unwrap_or_default()",
      persona: "security",
      confidence: "high",
      path: "src/auth.rs",
      line: 42,
      line_at_head: true,
    };
    const comment = formatManviReviewComment(finding);
    expect(comment).toContain("High");
    expect(comment).toContain("security");
    expect(comment).toContain("Empty bearer token fallback");
    expect(comment).toContain("Return an explicit error.");

    const msg = manviFindingAgentMessage({ number: 7, title: "Fix auth", headRef: "fix", headOid: "abc" }, finding);
    expect(msg).toContain("src/auth.rs:42");
    expect(msg).toContain("Empty bearer token fallback");
    expect(msg).toContain("<<<UNTRUSTED_GITHUB_TEXT_BEGIN>>>");
  });
});
