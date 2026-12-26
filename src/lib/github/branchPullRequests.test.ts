// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { localBranchPullRequests, pullRequestsByCheckout } from "./branchPullRequests";
import { pullRequestFixture as pr, readFixture as read } from "./pullRequestFixture";
import { pullRequestsByHead } from "./pullRequestMatch";

describe("localBranchPullRequests", () => {
  const byHead = pullRequestsByHead([pr()]);

  it("matches a branch pushed under another name through its upstream", () => {
    const find = localBranchPullRequests(
      byHead,
      [{ name: "wip", upstream: "origin/feature/search" }, { name: "other", upstream: "origin/other" }],
      { defaultBranch: "main" },
    );
    expect(find("wip")?.number).toBe(12);
    expect(find("other")).toBeNull();
  });

  it("matches by name when the branch list does not hold it, and nothing for a detached worktree", () => {
    const find = localBranchPullRequests(byHead, [], {});
    expect(find("feature/search")?.number).toBe(12);
    expect(find(null)).toBeNull();
  });

  it("never matches a fork's branch", () => {
    const find = localBranchPullRequests(pullRequestsByHead([pr({ is_cross_repository: true })]), [], {});
    expect(find("feature/search")).toBeNull();
  });
});

describe("pullRequestsByCheckout", () => {
  const options = { caseInsensitive: false };

  it("answers each row from its own repository's read, never another's", () => {
    const reads = new Map([
      ["/a", read([pr()])],
      ["/b", read([pr({ number: 7, head_ref: "other" })])],
    ]);
    const found = pullRequestsByCheckout(
      reads,
      [
        { path: "/a", branch: "feature/search" },
        { path: "/b", branch: "feature/search" },
        { path: "/unread", branch: "feature/search" },
        { path: "/a-detached", branch: null },
      ],
      [],
      options,
    );
    expect([...found.keys()]).toEqual(["/a"]);
  });

  it("shares a read between checkouts of one repository", () => {
    const tabs = [
      { path: "/a", family: "f" },
      { path: "/a-linked", family: "f" },
    ];
    const found = pullRequestsByCheckout(
      new Map([["/a", read([pr()])]]),
      [{ path: "/a-linked", branch: "feature/search" }],
      tabs,
      options,
    );
    expect(found.get("/a-linked")?.number).toBe(12);
  });
});
