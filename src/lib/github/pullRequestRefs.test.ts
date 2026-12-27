// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { wallClockBudget } from "../testing/wallClock";
import {
  findPullRequestRefs,
  knownPullRequests,
  knownSignature,
  MAX_REF_SCAN_LENGTH,
  MAX_REFS,
  parsePullRequestNumber,
  pullRequestFromUrl,
  segmentPullRequestRefs,
  type KnownPullRequests,
} from "./pullRequestRefs";

const url = (n: number) => `https://github.com/ada/engine/pull/${n}`;
const known: KnownPullRequests = {
  repoPath: "/r", host: "github.com", owner: "ada", repo: "engine", urls: new Map([[12, url(12)], [7, url(7)]]),
};
const numbers = (text: string) => findPullRequestRefs(text, known).map((ref) => ref.number);

describe("findPullRequestRefs", () => {
  it("finds a listed number, and leaves an unlisted one alone: it may be an issue", () => {
    expect(numbers("Fixed in #12, see #99.")).toEqual([12]);
    expect(numbers("(#7) and #12")).toEqual([7, 12]);
  });

  it("is not fooled by lookalikes", () => {
    for (const text of ["other/repo#12", "color #12abc", "a#12", "##12", "&#12;", "#012", "#12-3", "page.html#12", "/#12"]) {
      expect(numbers(text), text).toEqual([]);
    }
  });

  it("takes this repository's own slug, whatever its case", () => {
    expect(numbers("Ada/Engine#12")).toEqual([12]);
    const [ref] = findPullRequestRefs("see ada/engine#12", known);
    expect(ref).toMatchObject({ start: 4, end: 17 });
  });

  it("does not read a number cut in two as a shorter one", () => {
    const long = `${"x".repeat(MAX_REF_SCAN_LENGTH - 4)} #1234`;
    expect(numbers(long)).toEqual([]);
  });

  it("takes an address of this repository even for a number the read does not list", () => {
    expect(numbers(`merged as ${url(400)}.`)).toEqual([400]);
    // A place inside one is not the pull request: opening its overview would drop the place.
    for (const place of ["/files#diff-1", "#discussion_r99", "/commits/abc"]) expect(numbers(url(12) + place)).toEqual([]);
    expect(numbers(`${url(12)}/`)).toEqual([12]);
    expect(findPullRequestRefs(`merged as ${url(400)}.`, known)[0]?.url).toBe(url(400));
  });

  it("links to the address it builds, not to the text it found", () => {
    const typed = "https://GitHub.com/ADA/Engine/pull/77?x=%22onclick";
    expect(findPullRequestRefs(`see ${typed}.`, known)).toEqual([
      { start: 4, end: 4 + typed.length, number: 77, url: url(77) },
    ]);
  });

  it("refuses an address of another repository, host or scheme", () => {
    for (const address of [
      "https://github.com/ada/other/pull/12", "https://github.com.evil.example/ada/engine/pull/12",
      "http://github.com/ada/engine/pull/12", "https://github.com/ada/engine/issues/12",
      "https://user@github.com/ada/engine/pull/12", "https://github.com/ada/engine/pull/12x",
    ]) expect(numbers(address), address).toEqual([]);
  });

  it("finds nothing without a read, and stops at its cap", () => {
    expect(findPullRequestRefs("#12", null)).toEqual([]);
    expect(findPullRequestRefs("#12 ".repeat(MAX_REFS + 50), known)).toHaveLength(MAX_REFS);
  });

  it("stays linear on hostile text", () => {
    const start = performance.now();
    findPullRequestRefs("a-".repeat(40_000), known);
    findPullRequestRefs("a/".repeat(40_000), known);
    expect(performance.now() - start).toBeLessThan(wallClockBudget(2000));
  });
});

describe("segmentPullRequestRefs", () => {
  it("gives the text back when its segments are joined", () => {
    const text = `#12 then ${url(7)}, then #99`;
    const segments = segmentPullRequestRefs(text, known);
    expect(segments.map((s) => s.text).join("")).toBe(text);
    expect(segments.filter((s) => s.kind === "ref")).toHaveLength(2);
  });
});

describe("helpers", () => {
  it("parses only whole positive numbers", () => {
    expect(["12", "0", "012", "1.5", "-1", "", "1234567890", null].map(parsePullRequestNumber)).toEqual([12, null, null, null, null, null, null, null]);
    expect(pullRequestFromUrl("not an address", known)).toBeNull();
  });

  it("signs what would be decorated, not the ages or checks of a read", () => {
    const pr = (over = {}) => ({
      number: 12, title: "t", state: "OPEN", head_ref: "f", base_ref: "m", url: url(12), is_draft: false,
      ci_status: "success", created_at: "", updated_at: "", review_decision: "", first_review_at: "", ...over,
    });
    const read = (over = {}, at = 1) => ({ prs: [pr(over)], at, startedAt: at, truncated: false, host: "github.com", owner: "ada", repo: "engine", remote: "origin" });
    const sign = (r: ReturnType<typeof read>) => knownSignature(knownPullRequests("/r", r));
    expect(sign(read())).toBe(sign(read({ ci_status: "failure" }, 9)));
    expect(sign(read())).not.toBe(sign(read({ number: 13 })));
    expect(knownPullRequests("/r", null)).toBeNull();
    expect(knownSignature(null)).toBe("");
  });
});
