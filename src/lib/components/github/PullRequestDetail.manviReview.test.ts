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
    { severity: "high", summary: "<b>Bad</b>", note: "", quote: "<i>x</i>", persona: "security", path: "a.ts", line: 3, line_at_head: true },
  ],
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
      const body = draw({ onJump: () => {}, review: { ...review, findings: [{ ...finding, ...other }] } });
      expect(body).not.toContain("manvi-pr-review-jump");
    }
    // The page takes the link away while its files are of another head.
    expect(read("./PullRequestDetail.svelte")).toContain('onJump={patchHead === "other" ? undefined : jumpToLine}');
  });

  it("shows text as text, a withheld verdict as none, and what was left out", () => {
    const { body } = render(ManviReviewSection, { props: { ...base, enabled: true, review } });
    expect(body).not.toContain("<img");
    expect(body).not.toContain("<b>Bad");
    expect(body).not.toContain("<i>x");
    expect(body).toContain("No recommendation");
    expect(body).toContain("another commit than the one shown here");
    expect(body).toContain("a.ts:3");
    expect(body).toContain("Cargo.lock (lockfile)");
    expect(body).toContain("not independently verified");
    expect(body).toContain("It does not approve, comment or merge.");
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
  });
});
