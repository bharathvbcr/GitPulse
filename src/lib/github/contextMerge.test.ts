// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { mergeContext } from "./contextMerge";
import type { GitHubContext, PullRequestInfo } from "./types";

const pr = (number: number) => ({ number, title: `PR ${number}` }) as PullRequestInfo;

function context(extra: Partial<GitHubContext> = {}): GitHubContext {
  return {
    available: true, cli_present: true, host: "github.com", owner: "acme", repo: "app",
    html_url: "https://github.com/acme/app",
    pull_requests: [], prs_truncated: false, prs_error: null,
    issues: [], issues_truncated: false, issues_error: null,
    workflow_runs: [], runs_error: null, runs_truncated: false,
    releases: [], releases_truncated: false, releases_error: null,
    warnings: [], error: null, ...extra,
  };
}

describe("mergeContext", () => {
  const held = context({ pull_requests: [pr(1), pr(2)], prs_truncated: true });

  it("keeps the good list, and says it failed, when only the pull-request listing failed", () => {
    const next = context({ prs_error: "HTTP 502", warnings: ["w"] });
    const merged = mergeContext(held, next);
    expect(merged.pull_requests).toEqual(held.pull_requests);
    expect(merged.prs_truncated).toBe(true);
    expect(merged.prs_error).toBe("HTTP 502");
    expect(merged.warnings).toEqual(["w"]);
  });

  it("keeps where the held list ends, so the next page still follows it", () => {
    const paged = context({ ...held, prs_total_count: 80, prs_end_cursor: "c1" });
    const merged = mergeContext(paged, context({ prs_error: "HTTP 502", prs_end_cursor: undefined, prs_total_count: undefined }));
    expect(merged.prs_end_cursor).toBe("c1");
    expect(merged.prs_total_count).toBe(80);
  });

  it("keeps it through a second failure in a row", () => {
    const once = mergeContext(held, context({ prs_error: "first" }));
    const twice = mergeContext(once, context({ prs_error: "second" }));
    expect(twice.pull_requests).toHaveLength(2);
    expect(twice.prs_error).toBe("second");
  });

  it("takes a listing that worked as it is, an empty one included", () => {
    const next = context();
    expect(mergeContext(held, next)).toBe(next);
  });

  it("never carries a list to another repository, or from a read that failed", () => {
    const failed = context({ prs_error: "x" });
    expect(mergeContext(null, failed)).toBe(failed);
    expect(mergeContext({ ...held, error: "down" }, failed)).toBe(failed);
    const elsewhere = context({ prs_error: "x", owner: "other" });
    expect(mergeContext(held, elsewhere)).toBe(elsewhere);
  });
});
