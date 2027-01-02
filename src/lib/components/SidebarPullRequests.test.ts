// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import type { CurrentPullRequests } from "../github/currentPullRequests";
import type { PullRequestInfo } from "../github/types";
import PullRequestHoverCard from "./github/PullRequestHoverCard.svelte";
import SidebarPullRequests from "./SidebarPullRequests.svelte";

const current = vi.hoisted(() => ({ value: null as unknown }));

vi.mock("../github/currentPullRequests", () => ({
  currentPullRequests: {
    subscribe: (run: (value: unknown) => void) => {
      run(current.value);
      return () => {};
    },
  },
}));

const pr = (number: number, extra: Partial<PullRequestInfo> = {}): PullRequestInfo => ({
  number,
  title: `Change ${number}`,
  state: "OPEN",
  head_ref: `feature-${number}`,
  base_ref: "main",
  url: `https://github.com/o/r/pull/${number}`,
  is_draft: false,
  ci_status: "success",
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-01T00:00:00Z",
  review_decision: "",
  first_review_at: "",
  ...extra,
});

function holding(prs: PullRequestInfo[] | null, truncated = false): void {
  current.value = {
    repoPath: "/work/app",
    read:
      prs === null
        ? null
        : { prs, at: Date.now(), startedAt: Date.now(), truncated, host: "github.com", owner: "o", repo: "r", remote: "origin" },
    byHead: new Map(),
  } satisfies CurrentPullRequests;
}

const draw = (props: { collapsed?: boolean; currentNumber?: number | null } = {}) =>
  render(SidebarPullRequests, { props: { collapsed: false, onToggle: () => {}, ...props } }).body;

beforeEach(() => holding(null));

describe("SidebarPullRequests", () => {
  it("does not call an unread list empty", () => {
    const body = draw();
    expect(body).toContain("Not read yet");
    expect(body).not.toContain("No open pull requests");
    expect(body).toContain('aria-label="Refresh pull requests"');
  });

  it("says a read with nothing open has none", () => {
    holding([]);
    expect(draw()).toContain("No open pull requests");
  });

  it("names each row for the shared hover card, opened beside the column", () => {
    holding([pr(7), pr(9, { is_draft: true })]);
    const body = draw({ currentNumber: 9 });
    expect(body).toContain('data-tip-place="beside"');
    expect(body).toMatch(/data-tip-pr="7"[^>]*data-tip-pr-repo="\/work\/app"/);
    expect(body).toMatch(/Draft pull request #9[^"]*Change 9\. Open"[^>]*aria-current="true"/);
    expect(body.match(/aria-current="true"/g)).toHaveLength(1);
  });

  it("marks a capped list as a lower bound", () => {
    holding([pr(1)], true);
    const body = draw();
    expect(body).toContain("Pull Requests (1+)");
    expect(body).toContain("Showing the first 1");
  });

  it("draws no rows while collapsed", () => {
    holding([pr(1)]);
    expect(draw({ collapsed: true })).not.toContain("data-sidebar-pr");
  });
});

describe("pull request hover card details", () => {
  const card = (extra: Partial<PullRequestInfo>) =>
    render(PullRequestHoverCard, { props: { pr: pr(3, extra), readAt: Date.now() } }).body;

  it("lists labels, assignees and the shared check count", () => {
    const body = card({
      labels: ["bug"],
      assignees: ["app/renovate"],
      checks_total: 4,
      checks_failed: 1,
      checks_passed: 3,
      checks_truncated: true,
    });
    const text = body.replace(/<!--.*?-->|<[^>]*>/g, " ").replace(/\s+/g, " ");
    expect(text).toContain("3/4+ checks (1 failed)");
    expect(text).toContain("bug");
    expect(text).toContain("Assignees: renovate");
  });

  it("cuts long lists and says how many are left out", () => {
    const body = card({ labels: Array.from({ length: 11 }, (_, i) => `l${i}`) });
    expect(body).not.toContain("l10<");
    expect(body.replace(/<!--.*?-->/g, "")).toContain("+3 more");
  });

  it("draws no check, label or assignee line when the read had none", () => {
    const body = card({});
    expect(body).not.toMatch(/\d+ checks/);
    expect(body).not.toContain("data-pr-card-labels");
    expect(body).not.toContain("Assignees");
  });
});
