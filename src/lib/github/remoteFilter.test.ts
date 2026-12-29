// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { IssueInfo } from "../ops/model";
import type { PullRequestInfo, WorkflowRunInfo } from "./types";
import {
  filterIssues,
  filterPullRequests,
  filterReleases,
  issueSearchText,
  mergePullRequestPages,
  parseDirectPrNumber,
  refreshFirstPage,
  PR_FACETS,
  PR_SORT_LABELS,
  PR_SORT_ORDERS,
  PR_ME_PRESETS,
  PR_STATES,
  prQueryNeedsGitHub,
  prFacetCounts,
  prInFacet,
  prIsFailing,
  prSearchRequest,
  prSearchText,
  relativeAge,
  runsOnBranch,
  sortPullRequestsByRisk,
} from "./remoteFilter";

const NOW = Date.parse("2026-09-04T12:00:00Z");

function pr(number: number, extra: Partial<PullRequestInfo> = {}): PullRequestInfo {
  return {
    number,
    title: `pull ${number}`,
    state: "OPEN",
    head_ref: `feat-${number}`,
    base_ref: "main",
    url: `https://example.test/pull/${number}`,
    is_draft: false,
    ci_status: "success",
    created_at: "2026-09-01T12:00:00Z",
    updated_at: "2026-09-02T12:00:00Z",
    review_decision: "",
    first_review_at: "2026-09-02T12:00:00Z",
    ...extra,
  };
}

function issue(number: number, extra: Partial<IssueInfo> = {}): IssueInfo {
  return {
    number,
    title: `issue ${number}`,
    state: "OPEN",
    url: `https://example.test/issues/${number}`,
    labels: [],
    updated_at: "2026-09-02T12:00:00Z",
    author: "ada",
    ...extra,
  };
}

function run(id: number, extra: Partial<WorkflowRunInfo> = {}): WorkflowRunInfo {
  return {
    id,
    name: "ci",
    title: `run ${id}`,
    status: "completed",
    conclusion: "success",
    outcome: "passed",
    head_branch: "main",
    url: `https://example.test/runs/${id}`,
    created_at: "2026-09-04T11:00:00Z",
    started_at: "2026-09-04T11:00:05Z",
    updated_at: "2026-09-04T11:02:05Z",
    head_sha: "0123456789abcdef0123456789abcdef01234567",
    event: "push",
    ...extra,
  };
}

describe("prIsFailing", () => {
  it("counts only a red verdict, never a run still going", () => {
    expect(prIsFailing({ ci_status: "failure" })).toBe(true);
    expect(prIsFailing({ ci_status: "TIMED_OUT" })).toBe(true);
    for (const status of ["pending", "in_progress", "queued", "waiting", "success"]) {
      expect(prIsFailing({ ci_status: status }), status).toBe(false);
    }
  });

  it("does not read an absent status as either verdict", () => {
    // A repository whose checks never start reports "", and folding that into
    // passing hides it while folding it into failing invents a red build.
    expect(prIsFailing({ ci_status: "" })).toBe(false);
    expect(prIsFailing({ ci_status: "   " })).toBe(false);
  });
});

describe("prInFacet", () => {
  const drafted = pr(1, { is_draft: true, first_review_at: "" });
  const unreviewed = pr(2, { first_review_at: "" });
  const red = pr(3, { ci_status: "failure" });
  const clean = pr(4);
  const all = [drafted, unreviewed, red, clean];

  it("selects exactly what each facet's label promises", () => {
    expect(all.filter((p) => prInFacet(p, "all"))).toHaveLength(4);
    expect(all.filter((p) => prInFacet(p, "drafts"))).toEqual([drafted]);
    expect(all.filter((p) => prInFacet(p, "failing"))).toEqual([red]);
    // A draft is not waiting on anyone, so it is not awaiting review.
    expect(all.filter((p) => prInFacet(p, "awaitingReview"))).toEqual([unreviewed]);
  });

  it("counts each facet with the same predicate the list filters by", () => {
    const counts = prFacetCounts(all);
    for (const facet of PR_FACETS) {
      expect(counts[facet], facet).toBe(all.filter((p) => prInFacet(p, facet)).length);
    }
  });
});

describe("filterPullRequests", () => {
  const rows = [pr(1, { title: "add caching" }), pr(2, { head_ref: "fix-login" })];

  it("matches number, title and both refs", () => {
    expect(filterPullRequests(rows, "all", "#1")).toHaveLength(1);
    expect(filterPullRequests(rows, "all", "caching")).toHaveLength(1);
    expect(filterPullRequests(rows, "all", "fix-login")).toHaveLength(1);
    expect(filterPullRequests(rows, "all", "main")).toHaveLength(2);
    expect(prSearchText(rows[0])).toContain("#1");
    const fork = pr(3, { head_ref: "main", is_cross_repository: true, head_owner: "octocat" });
    expect(filterPullRequests([...rows, fork], "all", "octocat:main")).toEqual([fork]);
  });

  it("applies facet and query together, and keeps payload order", () => {
    const failing = [pr(9, { ci_status: "failure", title: "zzz" }), pr(1, { title: "aaa" })];
    expect(filterPullRequests(failing, "failing", "zzz").map((p) => p.number)).toEqual([9]);
    expect(filterPullRequests(failing, "all", "").map((p) => p.number)).toEqual([9, 1]);
  });

  it("treats a whitespace query as no query", () => {
    expect(filterPullRequests(rows, "all", "  ")).toHaveLength(2);
  });
});

describe("sortPullRequestsByRisk", () => {
  const rows = [
    pr(1, { head_oid: "aaa" }),
    pr(2, { head_oid: "bbb" }),
    pr(3, { head_oid: "ccc" }),
    pr(4, { head_oid: "ddd" }),
    pr(5, { head_oid: "eee" }),
  ];

  it("exposes default and risk sort options with labels", () => {
    expect(PR_SORT_ORDERS).toEqual(["default", "risk"]);
    expect(PR_SORT_LABELS.default).toBe("Default");
    expect(PR_SORT_LABELS.risk).toBe("Risk");
  });

  it("sorts high -> medium -> low -> unknown while preserving original order on ties", () => {
    const riskByPr: Record<number, string | undefined> = {
      1: "low",
      2: undefined,
      3: "high",
      4: "medium",
      5: "high",
    };
    const sorted = sortPullRequestsByRisk(rows, (p) => riskByPr[p.number]);
    expect(sorted.map((p) => p.number)).toEqual([3, 5, 4, 1, 2]);
    // Input array is not mutated.
    expect(rows.map((p) => p.number)).toEqual([1, 2, 3, 4, 5]);
  });
});

describe("prSearchRequest", () => {
  it("sends qualifiers to GitHub as typed, in the state the picker holds", () => {
    expect(prSearchRequest('  author:@me label:"good first issue" crash ', "open")).toEqual({
      state: "open",
      search: 'author:@me label:"good first issue" crash',
    });
    expect(prSearchRequest("old fix", "merged")).toEqual({ state: "merged", search: "old fix" });
  });

  it("takes the state out of the query, whichever way it is spelled", () => {
    expect(prSearchRequest("is:merged author:alice", "open")).toEqual({ state: "merged", search: "author:alice" });
    expect(prSearchRequest("author:alice STATE:Closed", "open")).toEqual({ state: "closed", search: "author:alice" });
    expect(prSearchRequest("is:merged is:open x", "closed")).toEqual({ state: "open", search: "x" });
    expect(prSearchRequest("is:merged", "open")).toEqual({ state: "merged", search: "" });
  });

  it("leaves other qualifiers, negations and quoted text alone", () => {
    for (const query of ["is:draft", "-is:merged x", "is:mergedish", '"why is:closed wins"', "this:open"]) {
      expect(prSearchRequest(query, "open")).toEqual({ state: "open", search: query });
    }
  });
});

describe("parseDirectPrNumber", () => {
  it("accepts positive integers with or without a leading hash", () => {
    expect(parseDirectPrNumber("74")).toBe(74);
    expect(parseDirectPrNumber("#74")).toBe(74);
    expect(parseDirectPrNumber("  #123  ")).toBe(123);
  });

  it("rejects zero, negative, non-numeric, and unsafe integer inputs", () => {
    for (const raw of ["", "   ", "0", "#0", "-5", "#-5", "74a", "1.5", "##74", "99999999999999999999"]) {
      expect(parseDirectPrNumber(raw), raw).toBeNull();
    }
  });
});

describe("mergePullRequestPages", () => {
  it("appends incoming pull requests and deduplicates by number in order", () => {
    const page1 = [pr(81), pr(80), pr(79)];
    const page2 = [pr(79, { title: "duplicate" }), pr(78), pr(77)];
    const merged = mergePullRequestPages(page1, page2);
    expect(merged.map((p) => p.number)).toEqual([81, 80, 79, 78, 77]);
    expect(merged[2].title).toBe("pull 79");
    expect(PR_STATES).toEqual(["open", "closed", "merged", "all"]);
  });
});

describe("filterPullRequests token qualifiers", () => {
  const prs = [
    pr(10, {
      title: "Add cross-repo inbox",
      author: "bharath",
      labels: ["feature", "ux"],
      assignees: ["bharath"],
    }),
    pr(11, {
      title: "Fix race condition",
      author: "alice",
      labels: ["bug"],
      review_decision: "REVIEW_REQUIRED",
    }),
  ];

  it("leaves what a loaded row does not say to GitHub instead of guessing", () => {
    // 11 needs a review, and nobody says from whom.
    for (const query of ["review-requested:@me", "involves:@me", "review-requested:alice"]) {
      expect(filterPullRequests(prs, "all", query, "bharath"), query).toEqual([]);
      expect(prQueryNeedsGitHub(`fix ${query}`), query).toBe(true);
    }
    expect(prQueryNeedsGitHub("author:@me label:ux inbox")).toBe(false);
    expect(prQueryNeedsGitHub('"involves: everyone"')).toBe(false);
    expect(PR_ME_PRESETS.find((preset) => preset.query === "involves:@me")?.label).toBe("Involving me");
  });

  it("matches author:, label:, and @me tokens", () => {
    expect(filterPullRequests(prs, "all", "author:alice").map((p) => p.number)).toEqual([11]);
    expect(filterPullRequests(prs, "all", "author:@me", "bharath").map((p) => p.number)).toEqual([10]);
    expect(filterPullRequests(prs, "all", "label:ux").map((p) => p.number)).toEqual([10]);
    expect(filterPullRequests(prs, "all", "@me", "bharath").map((p) => p.number)).toEqual([10]);
  });
});

describe("refreshFirstPage", () => {
  const at = (number: number, day: number) =>
    pr(number, { created_at: `2026-01-${String(day).padStart(2, "0")}T00:00:00Z` });
  const loaded = [at(9, 9), at(8, 8), at(7, 7), at(6, 6), at(5, 5)];

  it("drops a row the fresh page no longer has and keeps the pages after it", () => {
    // 8 was merged, so 6 moved up onto the first page.
    const next = refreshFirstPage(loaded, [at(9, 9), at(7, 7), at(6, 6)]);
    expect(next.map((p) => p.number)).toEqual([9, 7, 6, 5]);
  });

  it("keeps a row a new pull request pushed off the first page", () => {
    const next = refreshFirstPage(loaded, [at(10, 10), at(9, 9), at(8, 8)]);
    expect(next.map((p) => p.number)).toEqual([10, 9, 8, 7, 6, 5]);
  });

  it("takes the fresh copy of a row both have", () => {
    const next = refreshFirstPage(loaded, [pr(9, { created_at: "2026-01-09T00:00:00Z", title: "renamed" })]);
    expect(next[0].title).toBe("renamed");
  });

  it("keeps rows whose creation time is unknown", () => {
    const next = refreshFirstPage([pr(3, { created_at: "" })], [at(9, 9)]);
    expect(next.map((p) => p.number)).toEqual([9, 3]);
  });
});

describe("filterIssues", () => {
  const rows = [
    issue(1, { title: "crash on save", labels: ["bug"] }),
    issue(2, { title: "docs typo", author: "grace" }),
  ];

  it("matches number, title, author and labels", () => {
    expect(filterIssues(rows, "bug")).toHaveLength(1);
    expect(filterIssues(rows, "grace")).toHaveLength(1);
    expect(filterIssues(rows, "#2")).toHaveLength(1);
    expect(issueSearchText(rows[0])).toContain("bug");
  });

  it("returns everything for an empty query", () => {
    expect(filterIssues(rows, "")).toHaveLength(2);
  });
});

describe("runsOnBranch", () => {
  const runs = [run(1, { head_branch: "main" }), run(2, { head_branch: "feat" })];

  it("narrows to one branch", () => {
    expect(runsOnBranch(runs, "feat").map((r) => r.id)).toEqual([2]);
  });

  it("shows everything when there is no branch to narrow by", () => {
    // A detached HEAD has no branch name. Filtering on "" would blank the
    // list rather than turning the filter off.
    expect(runsOnBranch(runs, "")).toHaveLength(2);
    expect(runsOnBranch(runs, "   ")).toHaveLength(2);
  });
});

describe("filterReleases", () => {
  const releases = [
    { tag_name: "v2.0.0", name: "Newer", is_latest: false, is_draft: false, is_prerelease: false, published_at: "", created_at: "", url: "" },
    { tag_name: "v1.0.0", name: "Latest", is_latest: true, is_draft: false, is_prerelease: false, published_at: "", created_at: "", url: "" },
  ];

  it("hides releases not marked latest when Latest only is enabled", () => {
    expect(filterReleases(releases, true)).toEqual([releases[1]]);
  });

  it("preserves all releases and their order when disabled", () => {
    expect(filterReleases(releases, false)).toEqual(releases);
  });

  it("returns an empty list when no release is marked latest", () => {
    expect(filterReleases([releases[0]], true)).toEqual([]);
    expect(filterReleases([], true)).toEqual([]);
    expect(filterReleases([], false)).toEqual([]);
  });

  it("preserves multiple latest flags without mutating the input", () => {
    const rows = Object.freeze([releases[1], releases[0], releases[1]]);
    expect(filterReleases(rows, true)).toEqual([releases[1], releases[1]]);
    expect(rows).toEqual([releases[1], releases[0], releases[1]]);
  });
});

describe("relativeAge", () => {
  it("scales from minutes to years", () => {
    expect(relativeAge("2026-09-04T11:59:30Z", NOW)).toBe("just now");
    expect(relativeAge("2026-09-04T11:30:00Z", NOW)).toBe("30m ago");
    expect(relativeAge("2026-09-04T06:00:00Z", NOW)).toBe("6h ago");
    expect(relativeAge("2026-09-01T12:00:00Z", NOW)).toBe("3d ago");
    expect(relativeAge("2026-06-04T12:00:00Z", NOW)).toBe("3mo ago");
    expect(relativeAge("2024-09-04T12:00:00Z", NOW)).toBe("2y ago");
  });

  it("says nothing at all when there is no usable timestamp", () => {
    // A label reading "56y ago" for a missing timestamp is worse than no
    // label: it looks like data.
    expect(relativeAge("", NOW)).toBe("");
    expect(relativeAge(null, NOW)).toBe("");
    expect(relativeAge("not a date", NOW)).toBe("");
  });

  it("clamps a future timestamp rather than counting backwards", () => {
    expect(relativeAge("2027-01-01T00:00:00Z", NOW)).toBe("just now");
  });
});
