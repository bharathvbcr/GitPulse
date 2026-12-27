// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import GitBranch from "@lucide/svelte/icons/git-branch";
import { describe, expect, it, vi } from "vitest";
import { pullRequestFixture as pr, readFixture as read } from "../github/pullRequestFixture";
import { rankItems, type PaletteItem } from "./model";
import { pullRequestItems, pullRequestNumberNote, pullRequestsNumbered, unlistedPullRequestItem, withPullRequests } from "./pullRequests";

const branch = (label: string): PaletteItem => ({ id: label, label, category: "Local branches", icon: GitBranch, action: () => {} });
const numbers = (items: PaletteItem[]) => items.map((item) => item.label.split(" ")[0]);

describe("palette pull requests", () => {
  const items = pullRequestItems(read([124, 1, 12, 312].map((number) => pr({ number }))), "/a", () => {});

  it("lists the numbers the digits begin, the exact one first", () => {
    expect(numbers(pullRequestsNumbered(items, "12"))).toEqual(["#12", "#124"]);
    expect(numbers(pullRequestsNumbered(items, "1"))).toEqual(["#1", "#12", "#124"]);
  });

  it("leaves the commits mode alone for anything but a number", () => {
    for (const text of ["", "12a", "fix", "0", "-1", "1 2"]) expect(pullRequestsNumbered(items, text)).toEqual([]);
  });

  it("opens the pull request it names", () => {
    const open = vi.fn();
    void pullRequestItems(read([pr()]), "/a", open)[0].action();
    expect(open).toHaveBeenCalledWith(expect.objectContaining({ number: 12 }));
  });

  it("puts a title match under branches of that name and above loose ones", () => {
    const branches = [branch("feature/search"), branch("s-e-a-r-c-h")];
    const prs = pullRequestItems(read([pr()]), "/a", () => {});
    const listed = withPullRequests(rankItems(branches, "search"), rankItems(prs, "search"), "search");
    expect(listed.map((item) => item.label)).toEqual(["feature/search", "#12 Add search", "s-e-a-r-c-h"]);
    expect(withPullRequests(branches, prs, "").at(-1)?.label).toBe("#12 Add search");
  });

  it("offers a number the list does not hold, as unknown rather than absent", () => {
    const open = vi.fn();
    const [item, ...rest] = unlistedPullRequestItem(read([pr()]), "/a", "500", open);
    expect(rest).toEqual([]);
    expect(item.description).toContain("may be merged, closed or an issue");
    void item.action();
    expect(open).toHaveBeenCalledWith(500, "https://github.com/o/r/pull/500");
    expect(unlistedPullRequestItem(read([pr()]), "/a", String(pr().number), open)).toEqual([]);
    expect(unlistedPullRequestItem(null, "/a", "500", open)).toEqual([]);
  });

  it("says when the list is unread or cut short, and nothing when it is whole", () => {
    expect(pullRequestItems(null, "/a", () => {})).toEqual([]);
    expect(pullRequestNumberNote(null)).toContain("No pull request list has been read");
    expect(pullRequestNumberNote(read([pr()], { truncated: true }))).toContain("Only 1");
    expect(pullRequestNumberNote(read([]))).toBeNull();
  });
});
