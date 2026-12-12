import { describe, expect, it, vi } from "vitest";
import {
  createPrPreviewCache,
  extractPrPreviewExcerpt,
  formatMergeReadiness,
  summarizePrChecks,
} from "./prPreview";
import type { PullRequestCheck, PullRequestDetail } from "./types";

function makeDetail(overrides: Partial<PullRequestDetail> = {}): PullRequestDetail {
  return {
    number: 42,
    title: "Consolidate PR visibility",
    body: "## Summary\nAdds inline hover previews.",
    state: "OPEN",
    is_draft: false,
    author: "octocat",
    head_ref: "feat/pr-preview",
    base_ref: "main",
    head_oid: "abc1234",
    url: "https://github.com/acme/repo/pull/42",
    mergeable: "MERGEABLE",
    merge_state_status: "CLEAN",
    review_decision: "APPROVED",
    additions: 120,
    deletions: 18,
    changed_files: 4,
    checks: [],
    ...overrides,
  };
}

describe("prPreview cache & helpers", () => {
  it("deduplicates in-flight loads, serves fresh cache hits, and expires after TTL", async () => {
    let clock = 1_000;
    const loader = vi.fn(async (_repo: string, num: number) => makeDetail({ number: num }));
    const cache = createPrPreviewCache(loader, { ttlMs: 5_000, now: () => clock });

    const [first, second] = await Promise.all([
      cache.load("/repo", 42),
      cache.load("/repo", 42),
    ]);
    expect(loader).toHaveBeenCalledTimes(1);
    expect(first.number).toBe(42);
    expect(second.number).toBe(42);
    expect(cache.peek("/repo", 42)?.number).toBe(42);

    // Within TTL: no second fetch.
    clock += 3_000;
    await cache.load("/repo", 42);
    expect(loader).toHaveBeenCalledTimes(1);

    // Past TTL: re-fetches.
    clock += 3_000;
    expect(cache.peek("/repo", 42)).toBeNull();
    await cache.load("/repo", 42);
    expect(loader).toHaveBeenCalledTimes(2);
  });

  it("invalidates per PR, per repo, or globally", async () => {
    const loader = vi.fn(async (_repo: string, num: number) => makeDetail({ number: num }));
    const cache = createPrPreviewCache(loader);

    await cache.load("/repo-a", 1);
    await cache.load("/repo-a", 2);
    await cache.load("/repo-b", 1);

    cache.invalidate("/repo-a", 1);
    expect(cache.peek("/repo-a", 1)).toBeNull();
    expect(cache.peek("/repo-a", 2)).not.toBeNull();

    cache.invalidate("/repo-a");
    expect(cache.peek("/repo-a", 2)).toBeNull();
    expect(cache.peek("/repo-b", 1)).not.toBeNull();

    cache.invalidate();
    expect(cache.peek("/repo-b", 1)).toBeNull();
  });

  it("extracts compact Markdown excerpts while stripping HTML comments", () => {
    const raw = "<!-- template comment -->\n\n## Summary\n\n\nFixes **pagination** and adds hover previews.";
    const short = extractPrPreviewExcerpt(raw, 280);
    expect(short.truncated).toBe(false);
    expect(short.text).toBe("## Summary\n\nFixes **pagination** and adds hover previews.");

    const long = extractPrPreviewExcerpt("word ".repeat(80), 50);
    expect(long.truncated).toBe(true);
    expect(long.text.endsWith("…")).toBe(true);
    expect(long.text.length).toBeLessThanOrEqual(51);
  });

  it("summarizes PR check outcomes and merge readiness accurately", () => {
    const checks: PullRequestCheck[] = [
      { name: "test", workflow_name: "CI", status: "COMPLETED", conclusion: "SUCCESS", outcome: "passed", url: "", run_id: 1, job_id: 1, started_at: "", completed_at: "" },
      { name: "lint", workflow_name: "CI", status: "COMPLETED", conclusion: "FAILURE", outcome: "failed", url: "", run_id: 1, job_id: 2, started_at: "", completed_at: "" },
      { name: "build", workflow_name: "CI", status: "IN_PROGRESS", conclusion: "", outcome: "in_flight", url: "", run_id: 1, job_id: 3, started_at: "", completed_at: "" },
    ];
    expect(summarizePrChecks(checks)).toEqual({
      total: 3,
      passed: 1,
      failed: 1,
      running: 1,
    });

    expect(formatMergeReadiness(makeDetail({ is_draft: true }))).toEqual({ label: "Draft", tone: "neutral" });
    expect(formatMergeReadiness(makeDetail({ mergeable: "CONFLICTING" }))).toEqual({ label: "Conflicts", tone: "danger" });
    expect(formatMergeReadiness(makeDetail({ review_decision: "CHANGES_REQUESTED" }))).toEqual({ label: "Changes requested", tone: "danger" });
    expect(formatMergeReadiness(makeDetail({ merge_state_status: "CLEAN" }))).toEqual({ label: "Ready to merge", tone: "ok" });
    expect(formatMergeReadiness(makeDetail({ merge_state_status: "BLOCKED", review_decision: "" }))).toEqual({ label: "Blocked", tone: "warn" });
  });
});
