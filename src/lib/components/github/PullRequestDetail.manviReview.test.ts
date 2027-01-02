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
      line_at_head: true,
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
      line_at_head: true,
    },
  ],
  comments: [],
  unanchored_findings: [],
  redaction: "dcredact",
  degraded: [{ code: "learnings_unreadable", reviewer_id: "sec-1", detail: "<em>bad yaml</em>" }],
  attestation: { status: "unverified", key_id: "key-1", detail: "Waylode does not check its signature." },
  files_reviewed: 1,
  files_omitted: [{ path: "Cargo.lock", reason: "lockfile" }],
  spent_usd: 0.12,
  warnings: ["Manvi couldn't read its notes. (<em>bad yaml</em>)"],
};

describe("Manvi's review in a pull request", () => {
  it("is not there until the setting is on", () => {
    expect(render(ManviReviewSection, { props: base }).body).not.toContain("Manvi");
    expect(render(ManviReviewSection, { props: { ...base, enabled: true } }).body).toContain("Review with Manvi");
    expect(read("./ManviReviewSection.svelte")).toContain("stored = view.config.manvi_pr_review === true;");
    expect(read("./ManviReviewSection.svelte")).toContain("void harnessStore.refreshAi();");
    expect(read("./PullRequestDetail.svelte")).toMatch(
      /<ManviReviewSection\s+\{repoPath\}\s+\{number\}\s+headOid=\{detail\.head_oid\}/,
    );
  });

  it("follows a finding to its line, unless the diff is of another commit", () => {
    const draw = (props: object) => render(ManviReviewSection, { props: { ...base, enabled: true, review, ...props } }).body;
    const linked = draw({ onJump: () => {} });
    expect(linked).toMatch(/<button type="button"[^>]*aria-label="a\.ts:3, show in the diff"/);
    expect(draw({})).not.toContain("manvi-pr-review-jump");
    expect(draw({})).toContain("a.ts:3");
    const [finding] = review.findings;
    for (const other of [{ line_at_head: false }, { line: null }, { path: "" }]) {
      const body = draw({ onJump: () => {}, onPostFindingToReview: () => {}, review: { ...review, findings: [{ ...finding, ...other }] } });
      expect(body).not.toContain("manvi-pr-review-jump");
      // Nor is a comment offered for a line nobody confirmed.
      expect(body).not.toContain("Post to GitHub review");
    }
    // The page takes the link away while its files are of another head.
    expect(read("./PullRequestDetail.svelte")).toContain('onJump={patchHead === "other" ? undefined : jumpToLine}');
  });

  it("is wired to the diff, its comments and the agent", () => {
    const detailSource = read("./PullRequestDetail.svelte");
    expect(detailSource).toContain("manviFindings=");
    expect(detailSource).toContain("onSendFindingToAgent=");
    expect(detailSource).toContain("addPrComment(");
  });

  it("shows text as text, a withheld verdict as none, trust banners, confidence, filters, and actions", () => {
    const { body } = render(ManviReviewSection, {
      props: {
        ...base,
        enabled: true,
        review,
        onJump: () => {},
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
    expect(body).toContain("Attestation unverified");
    expect(body).toContain("Redaction: dcredact");
    expect(body).toContain("Degraded: learnings unreadable");
    expect(body).toContain("Confidence: High");
    expect(body).toContain("All personas");
    expect(body).toContain("Post to GitHub review");
    expect(body).toContain("Send to agent");
    expect(body).toContain("Dismiss");
    expect(body).toContain("a.ts:3, show in the diff");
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

  it("keeps the Files tab mounted after first open so AI and Manvi reviews survive tab switches", () => {
    const source = read("./PullRequestDetail.svelte");
    expect(source).toContain("let filesOpened = $state(false);");

    const selectTabMatch = source.match(/function selectTab\(tab: PullRequestTab\)\s*\{[\s\S]*?\n  \}/);
    expect(selectTabMatch?.[0]).toBeDefined();
    expect(selectTabMatch![0]).toMatch(/if\s*\(\s*tab\s*===\s*"files"\s*\)\s*\{?[\s\S]*?filesOpened\s*=\s*true;/);

    const detailResetBlocks = [...source.matchAll(/\$effect\(\(\) => \{\s*void detailKey;[\s\S]*?\n  \}\);/g)].map(
      (match) => match[0],
    );
    expect(detailResetBlocks.length).toBeGreaterThan(0);
    expect(detailResetBlocks.some((block) => block.includes("conversationOpened = false;") && block.includes("filesOpened = false;"))).toBe(true);

    expect(source).toMatch(
      /id=\{panelId\(tabGroup,\s*"files"\)\}[^>]*hidden=\{activeTab !== "files"\}>\s*\{#if filesOpened\}/,
    );
    expect(source).not.toMatch(/\{#if activeTab === "files"\}/);
    expect(source).toMatch(/\{#if filesOpened\}[\s\S]*?<AiReviewPanel[\s\S]*?<ManviReviewSection/);
    // The diff reads reply drafts when it is made, so it is made anew on each visit.
    expect(source).toMatch(/<ManviReviewSection[\s\S]*?\{#key filesVisit\}[\s\S]*?<ReviewThreadCard[\s\S]*?<PullRequestDiffViewer[\s\S]*?\{\/key\}/);
  });
});
