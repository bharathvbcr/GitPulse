// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, type Writable } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import { pullRequestFixture as pr } from "./pullRequestFixture";
import type { GitHubContext } from "./types";

const repo = vi.hoisted(() => ({ path: null as unknown, tabs: null as unknown }));
vi.mock("../stores/repoStore", async () => {
  const { writable } = await import("svelte/store");
  repo.path = writable<string | null>("/a");
  repo.tabs = writable([]);
  return { repoStore: { currentPath: repo.path, openTabs: repo.tabs } };
});

const { currentPullRequests } = await import("./currentPullRequests");
const { notePullRequests } = await import("./pullRequestReads");

const context = (number: number) =>
  ({ available: true, host: "github.com", owner: "o", repo: "r", pull_requests: [pr({ number })] }) as unknown as GitHubContext;

describe("currentPullRequests", () => {
  it("follows the open repository and keeps one map per read", () => {
    const path = repo.path as Writable<string | null>;
    const tabs = repo.tabs as Writable<unknown[]>;
    const stop = currentPullRequests.subscribe(() => {});
    // Unread is null, not an empty list.
    expect(get(currentPullRequests).read).toBeNull();

    notePullRequests("/a", context(1));
    const first = get(currentPullRequests);
    expect(first.byHead.get("feature/search")?.number).toBe(1);

    tabs.set([{ path: "/a", family: null }]);
    expect(get(currentPullRequests).byHead).toBe(first.byHead);

    path.set("/b");
    expect(get(currentPullRequests)).toMatchObject({ repoPath: "/b", read: null });
    expect(get(currentPullRequests).byHead.size).toBe(0);
    stop();
  });
});
