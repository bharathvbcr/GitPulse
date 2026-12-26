// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import type { GitHubContext, PullRequestInfo } from "./types";
import {
  lookupPullRequest,
  MAX_REMEMBERED_REPOSITORIES,
  forgetPullRequests,
  notePullRequests,
  pullRequestReads,
  readForCheckout,
} from "./pullRequestReads";

const prs: PullRequestInfo[] = [{
  number: 7, title: "t", state: "OPEN", head_ref: "feat", base_ref: "main", url: "u", is_draft: false,
  ci_status: "success", created_at: "", updated_at: "", review_decision: "", first_review_at: "",
}];

function context(over: Partial<GitHubContext> = {}): GitHubContext {
  return {
    available: true, owner: "o", repo: "r", workflow_runs: [], releases: [], cli_present: true, host: "github.com",
    html_url: "", pull_requests: prs, issues: [], issues_truncated: false, ...over,
  };
}

// The store is module state shared by every test here, so each test uses its
// own repository paths.
describe("pullRequestReads", () => {
  it("remembers the pull requests of a good read, with its time", () => {
    notePullRequests("/r/good", context(), 1000);
    expect(get(pullRequestReads).get("/r/good")).toMatchObject({ prs, at: 1000, truncated: false, host: "github.com", owner: "o", repo: "r" });
  });

  it("does not record a read that failed, was unavailable or whose pull-request listing failed, and keeps the last good one", () => {
    notePullRequests("/r/keep", context(), 1000);
    notePullRequests("/r/keep", context({ error: "rate limited", pull_requests: [] }), 2000);
    notePullRequests("/r/keep", context({ prs_error: "parse", pull_requests: [] }), 3000);
    notePullRequests("/r/keep", context({ available: false, pull_requests: [] }), 4000);
    expect(get(pullRequestReads).get("/r/keep")?.at).toBe(1000);
    notePullRequests("/r/never", context({ error: "no gh" }), 1000);
    expect(get(pullRequestReads).has("/r/never")).toBe(false);
    notePullRequests("", context(), 1000);
    expect(get(pullRequestReads).has("")).toBe(false);
  });

  it("replaces an older read with a newer one", () => {
    notePullRequests("/r/new", context(), 1000);
    notePullRequests("/r/new", context({ pull_requests: [] }), 2000);
    expect(get(pullRequestReads).get("/r/new")).toMatchObject({ prs: [], at: 2000 });
  });

  it("is bounded: past the cap the least recently read repository is dropped", () => {
    notePullRequests("/r/bound-first", context(), 1);
    for (let i = 0; i < MAX_REMEMBERED_REPOSITORIES; i++) notePullRequests(`/r/bound-${i}`, context(), 2 + i);
    const reads = get(pullRequestReads);
    expect(reads.size).toBe(MAX_REMEMBERED_REPOSITORIES);
    expect(reads.has("/r/bound-first")).toBe(false);
    expect(reads.has(`/r/bound-${MAX_REMEMBERED_REPOSITORIES - 1}`)).toBe(true);
  });

  it("keeps the newer read when an older one that overlapped it lands last", () => {
    // Mount read asked at 100; a forced refresh after a merge asked at 200 and answered first.
    notePullRequests("/r/overlap", context({ pull_requests: [] }), 300, 200);
    notePullRequests("/r/overlap", context(), 400, 100);
    expect(get(pullRequestReads).get("/r/overlap")).toMatchObject({ prs: [], at: 300 });
  });

  it("forgets a repository whose remote changed, and a read asked for before the change", () => {
    notePullRequests("/r/remote", context(), 200, 100);
    forgetPullRequests("/r/remote", 300);
    expect(get(pullRequestReads).has("/r/remote")).toBe(false);
    notePullRequests("/r/remote", context(), 500, 250);
    expect(get(pullRequestReads).has("/r/remote")).toBe(false);
    notePullRequests("/r/remote", context(), 600, 300);
    expect(get(pullRequestReads).get("/r/remote")?.at).toBe(600);
  });
});

describe("readForCheckout", () => {
  const options = { caseInsensitive: false };
  const tabs = [
    { path: "/w/main", family: "/w/main/.git" },
    { path: "/w/linked", family: "/w/main/.git" },
    { path: "/w/other", family: "/w/other/.git" },
    { path: "/w/unknown", family: null },
  ];

  it("answers for another open checkout of the same repository, and for no other", () => {
    notePullRequests("/w/main", context(), 1000);
    const reads = get(pullRequestReads);
    expect(readForCheckout(reads, "/w/main", tabs, options)?.at).toBe(1000);
    expect(readForCheckout(reads, "/w/linked", tabs, options)?.at).toBe(1000);
    expect(readForCheckout(reads, "/w/other", tabs, options)).toBeNull();
    // Two checkouts whose family could not be read are not one family.
    expect(readForCheckout(reads, "/w/unknown", tabs, options)).toBeNull();
    expect(readForCheckout(reads, null, tabs, options)).toBeNull();
  });

  it("takes the read asked for last, though another checkout's older one landed after it", () => {
    notePullRequests("/w/linked", context({ pull_requests: [] }), 6000, 5000);
    notePullRequests("/w/main", context(), 8000, 4000);
    expect(readForCheckout(get(pullRequestReads), "/w/main", tabs, options)?.prs).toEqual([]);
  });
});

describe("lookupPullRequest", () => {
  it("tells a listed number, an unlisted one and an unread repository apart", () => {
    notePullRequests("/r/lookup", context(), 1000);
    const read = get(pullRequestReads).get("/r/lookup");
    expect(lookupPullRequest(read, 7).kind).toBe("found");
    expect(lookupPullRequest(read, 8).kind).toBe("unlisted");
    expect(lookupPullRequest(null, 7).kind).toBe("unread");
  });
});
