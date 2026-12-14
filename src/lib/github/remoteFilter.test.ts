import { describe, expect, it } from "vitest";
import type { IssueInfo } from "../ops/model";
import type { PullRequestInfo, WorkflowRunInfo } from "./types";
import {
  filterIssues,
  filterPullRequests,
  filterReleases,
  issueSearchText,
  matchesPrQuery,
  parsePrQuery,
  PR_FACETS,
  PR_QUERY_PRESETS,
  prFacetCounts,
  prInFacet,
  prIsFailing,
  prSearchText,
  relativeAge,
  runsOnBranch,
  shouldOfferRemoteSearch,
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

describe("parsePrQuery and local DSL filtering", () => {
  const richRows = [
    pr(10, {
      title: "Fix crash in parser",
      author: "alice",
      labels: ["bug", "good first issue"],
      review_requests: ["bob", "core-team"],
      assignees: ["alice"],
      review_decision: "APPROVED",
      is_draft: false,
    }),
    pr(11, {
      title: "WIP refactor",
      author: "bob",
      labels: ["chore"],
      review_requests: ["alice"],
      review_decision: "CHANGES_REQUESTED",
      is_draft: true,
    }),
    pr(12, {
      title: "Docs update",
      author: "carol",
      labels: ["docs"],
      review_requests: [],
      review_decision: "REVIEW_REQUIRED",
      first_review_at: "",
      is_draft: false,
    }),
  ];

  it("evaluates author, reviewer, label, review, and is:draft qualifiers locally", () => {
    expect(filterPullRequests(richRows, "all", "author:alice").map((p) => p.number)).toEqual([10]);
    expect(filterPullRequests(richRows, "all", "author:@Alice").map((p) => p.number)).toEqual([10]);
    expect(filterPullRequests(richRows, "all", "reviewer:bob").map((p) => p.number)).toEqual([10]);
    expect(filterPullRequests(richRows, "all", "review-requested:core-team").map((p) => p.number)).toEqual([10]);
    expect(filterPullRequests(richRows, "all", 'label:"good first issue"').map((p) => p.number)).toEqual([10]);
    expect(filterPullRequests(richRows, "all", "label:bug parser").map((p) => p.number)).toEqual([10]);
    expect(filterPullRequests(richRows, "all", "review:approved").map((p) => p.number)).toEqual([10]);
    expect(filterPullRequests(richRows, "all", "review:changes_requested").map((p) => p.number)).toEqual([11]);
    expect(filterPullRequests(richRows, "all", "review:required").map((p) => p.number)).toEqual([12]);
    expect(filterPullRequests(richRows, "all", "is:draft").map((p) => p.number)).toEqual([11]);
    expect(filterPullRequests(richRows, "all", "-is:draft").map((p) => p.number)).toEqual([10, 12]);
  });

  it("flags @me, is:merged, and is:closed for remote execution and strips state tokens from remoteSearch", () => {
    const me = parsePrQuery("review-requested:@me");
    expect(me.requiresRemote).toBe(true);
    expect(me.remoteState).toBe("open");
    expect(me.remoteSearch).toBe("review-requested:@me");

    const myPrs = parsePrQuery("author:@me");
    expect(myPrs.requiresRemote).toBe(true);
    expect(myPrs.remoteState).toBe("open");
    expect(myPrs.remoteSearch).toBe("author:@me");

    const merged = parsePrQuery("is:merged author:alice");
    expect(merged.requiresRemote).toBe(true);
    expect(merged.remoteState).toBe("merged");
    expect(merged.remoteSearch).toBe("author:alice");

    const mergedOnly = parsePrQuery("is:merged");
    expect(mergedOnly.requiresRemote).toBe(true);
    expect(mergedOnly.remoteState).toBe("merged");
    expect(mergedOnly.remoteSearch).toBe("");

    const closed = parsePrQuery("is:closed label:bug");
    expect(closed.requiresRemote).toBe(true);
    expect(closed.remoteState).toBe("closed");
    expect(closed.remoteSearch).toBe("label:bug");
  });

  it("keeps plain text and local qualifiers local unless prs_truncated is true", () => {
    const local = parsePrQuery("author:alice label:bug");
    expect(local.requiresRemote).toBe(false);
    expect(shouldOfferRemoteSearch(local, false)).toBe(false);
    expect(shouldOfferRemoteSearch(local, true)).toBe(true);
    expect(shouldOfferRemoteSearch(parsePrQuery(""), true)).toBe(false);
  });

  it("matches merged and closed states when evaluating remote results", () => {
    const mergedPr = pr(20, { state: "MERGED", author: "alice" });
    expect(matchesPrQuery(mergedPr, parsePrQuery("is:merged author:alice"))).toBe(true);
    expect(matchesPrQuery(mergedPr, parsePrQuery("is:closed"))).toBe(false);
  });

  it("exposes the six triage presets", () => {
    expect(PR_QUERY_PRESETS.map((p) => p.label)).toEqual([
      "Review requested",
      "My PRs",
      "Approved",
      "Changes requested",
      "Merged",
      "Closed",
    ]);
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
