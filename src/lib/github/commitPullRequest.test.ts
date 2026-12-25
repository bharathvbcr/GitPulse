// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  commitPullRequest,
  commitPullRequestLine,
  pullRequestNumberInSubject,
  unlistedPullRequestTitle,
} from "./commitPullRequest";
import { pullRequestFixture as pr, readFixture as read } from "./pullRequestFixture";

const SHA = "b".repeat(40);

describe("pullRequestNumberInSubject", () => {
  it("reads the two subjects GitHub writes", () => {
    expect(pullRequestNumberInSubject("Merge pull request #41 from ada/feature")).toBe(41);
    expect(pullRequestNumberInSubject("Add search (#42)")).toBe(42);
    expect(pullRequestNumberInSubject('Revert "Add search (#42)" (#43)')).toBe(43);
    expect(pullRequestNumberInSubject("Add search (#42)\n\nCloses it (#7)")).toBe(42);
  });

  it("ignores a number that is not in one of them", () => {
    for (const subject of [
      "",
      "Fix #12 for real",
      'Revert "Add search (#42)"',
      "Merge pull request #41",
      "Add search (#0)",
      "Add search (#1234567890)",
      "Subject\n\nBody (#7)",
      "Merge branch 'x' (#7) into y",
    ]) {
      expect(pullRequestNumberInSubject(subject), subject).toBeNull();
    }
  });
});

describe("commitPullRequest", () => {
  it("prefers the pull request this commit is the head of over the one it names", () => {
    const found = commitPullRequest(read([pr()]), "a".repeat(40), "Stack on search (#99)");
    expect(found).toMatchObject({ number: 12, isHead: true, pr: { title: "Add search" } });
    expect(commitPullRequestLine(found!)).toBe("Head of pull request #12: Add search (checks passed)");
  });

  it("uses the listed details of a named number", () => {
    const found = commitPullRequest(read([pr()]), SHA, "Merge pull request #12 from o/feature");
    expect(found).toMatchObject({ number: 12, isHead: false, url: pr().url });
    expect(found?.pr).not.toBeNull();
  });

  it("offers an unlisted number without claiming a state for it", () => {
    const found = commitPullRequest(read([pr()]), SHA, "Old work (#3)")!;
    expect(found).toEqual({ number: 3, pr: null, isHead: false, url: "https://github.com/o/r/pull/3" });
    expect(commitPullRequestLine(found)).not.toMatch(/merged|closed|open/i);
    expect(unlistedPullRequestTitle(found, read([]))).toContain("doesn't list it");
  });

  it("says an unread repository is unread, and invents no address for it", () => {
    const found = commitPullRequest(null, SHA, "Old work (#3)")!;
    expect(found.url).toBeUndefined();
    expect(unlistedPullRequestTitle(found, null)).toContain("haven't been read");
  });

  it("is silent for a commit that heads nothing and names nothing", () => {
    expect(commitPullRequest(read([pr({ head_oid: "" })]), "", "Plain subject")).toBeNull();
  });
});
