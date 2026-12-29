// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import type { ManviReview } from "../../github/manviReview";
import ManviReviewSection from "./ManviReviewSection.svelte";

const read = (file: string) => readFileSync(new URL(file, import.meta.url), "utf8");
const base = { repoPath: "/repo", number: 7, headOid: "a".repeat(40) };

const review: ManviReview = {
  number: 7,
  head_oid: base.headOid,
  target: { provider: "anthropic_api", model: "m" },
  recommendation: null,
  withheld: "Manvi reviewed another commit than the one shown here.",
  summary: "<img src=x onerror=alert(1)>",
  findings: [
    {
      id: "f-1",
      severity: "high",
      summary: "<b>Bad</b>",
      note: "",
      quote: "<i>x</i>",
      persona: "security",
      confidence: "high",
      path: "a.ts",
      line: 3,
    },
    {
      id: "f-2",
      severity: "medium",
      summary: "Slow loop",
      note: "Consider indexing.",
      quote: "",
      persona: "correctness",
      confidence: "medium",
      path: "b.ts",
      line: 12,
    },
  ],
  comments: [],
  unanchored_findings: [],
  redaction: "dcredact",
  degraded: [{ code: "learnings_unreadable", reviewer_id: "sec-1", detail: "<em>bad yaml</em>" }],
  attestation: { status: "verified", key_id: "key-1", detail: "Attestation signed and bound." },
  files_reviewed: 1,
  files_omitted: [{ path: "Cargo.lock", reason: "lockfile" }],
  spent_usd: 0.12,
  warnings: [],
};

describe("Manvi's review in a pull request", () => {
  it("is not there until the setting is on", () => {
    expect(render(ManviReviewSection, { props: base }).body).not.toContain("Manvi");
    expect(render(ManviReviewSection, { props: { ...base, enabled: true } }).body).toContain("Review with Manvi");
    expect(read("./ManviReviewSection.svelte")).toContain("stored = view.config.manvi_pr_review === true;");
    expect(read("./ManviReviewSection.svelte")).toContain("void harnessStore.refreshAi();");
    const detailSource = read("./PullRequestDetail.svelte");
    expect(detailSource).toContain("<ManviReviewSection");
    expect(detailSource).toContain("manviFindings=");
    expect(detailSource).toContain("onJumpToFinding=");
    expect(detailSource).toContain("addPrComment(");
  });

  it("shows text as text, a withheld verdict as none, trust banners, confidence, filters, and actions", () => {
    const { body } = render(ManviReviewSection, {
      props: {
        ...base,
        enabled: true,
        review,
        onJumpToFinding: () => {},
        onPostFindingToReview: () => {},
        onSendFindingToAgent: () => {},
        onDismissFinding: () => {},
      },
    });
    expect(body).not.toContain("<img");
    expect(body).not.toContain("<b>Bad");
    expect(body).not.toContain("<i>x");
    expect(body).not.toContain("<em>bad yaml");
    expect(body).toContain("No recommendation");
    expect(body).toContain("another commit than the one shown here");
    expect(body).toContain("a.ts:3");
    expect(body).toContain("Cargo.lock (lockfile)");
    expect(body).toContain("not independently verified");
    expect(body).toContain("It does not approve, comment or merge.");
    expect(body).toContain("Attestation verified");
    expect(body).toContain("Redaction: dcredact");
    expect(body).toContain("Degraded: learnings unreadable");
    expect(body).toContain("Confidence: High");
    expect(body).toContain("All personas");
    expect(body).toContain("Post to GitHub review");
    expect(body).toContain("Send to agent");
    expect(body).toContain("Dismiss");
    expect(body).toContain("Jump to line");
  });

  it("filters visible findings by severity, persona, and dismissed IDs", () => {
    const { body } = render(ManviReviewSection, {
      props: {
        ...base,
        enabled: true,
        review,
        severityFilter: "medium",
        personaFilter: "correctness",
      },
    });
    expect(body).toContain("Slow loop");
    expect(body).not.toContain("a.ts:3");

    const dismissed = render(ManviReviewSection, {
      props: {
        ...base,
        enabled: true,
        review,
        dismissedIds: new Set(["f-1", "f-2"]),
      },
    }).body;
    expect(dismissed).not.toContain("Slow loop");
    expect(dismissed).not.toContain("a.ts:3");
  });
});
