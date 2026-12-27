// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const h = vi.hoisted(() => ({ state: null as unknown as { set(value: object): void }, openRepo: vi.fn(), setActiveTab: vi.fn(), setGlobalSurface: vi.fn(), openExternal: vi.fn() }));

vi.mock("../stores/repoStore", async () => {
  const { writable } = await import("svelte/store");
  const state = writable({});
  h.state = state;
  return { repoStore: { subscribe: state.subscribe, openRepo: h.openRepo, setActiveTab: h.setActiveTab } };
});
vi.mock("../stores/interfaceStore", () => ({ interfaceStore: { setGlobalSurface: h.setGlobalSurface } }));
vi.mock("../stores/toastStore", () => ({ toastStore: { error: vi.fn() } }));
vi.mock("../desktop/openExternal", () => ({ openExternal: h.openExternal }));

const { openPullRequest } = await import("./openPullRequest");
const { terminalDockExpanded } = await import("../terminal/dockExpansion");
const { pullRequestFocusRequest, requestPullRequestFocus, takePullRequestFocus } = await import("./pullRequestFocus");

const tabs = [
  { path: "/r/a", family: "/r/a/.git" },
  { path: "/r/a-linked", family: "/r/a/.git" },
  { path: "/r/b", family: "/r/b/.git" },
];
let current: string | null = null;
const at = (currentPath: string | null, section = "overview") => {
  current = currentPath;
  h.state.set({ currentPath, openTabs: tabs, activeTab: section === "remote" ? "work" : "code", viewSections: { work: section } });
};

beforeEach(() => {
  vi.clearAllMocks();
  takePullRequestFocus("/r/a");
  takePullRequestFocus("/r/b");
  h.openExternal.mockResolvedValue(undefined);
  h.setActiveTab.mockImplementation(() => at(current, "remote"));
  at("/r/a");
});

describe("openPullRequest", () => {
  it("leaves the request for the open repository's panel and brings it on screen", async () => {
    expect(await openPullRequest(12, { tab: "conversation" })).toBe(true);
    expect(h.setGlobalSurface).toHaveBeenCalledWith("repository");
    expect(h.setActiveTab).toHaveBeenCalledWith("work", "remote");
    expect(takePullRequestFocus("/r/b")).toBeNull();
    expect(takePullRequestFocus("/r/a")).toMatchObject({ number: 12, tab: "conversation" });
    expect(takePullRequestFocus("/r/a")).toBeNull();
  });

  it("stays in the open checkout for another checkout of the same repository", async () => {
    await openPullRequest(12, { repoPath: "/r/a-linked" });
    expect(h.openRepo).not.toHaveBeenCalled();
    expect(takePullRequestFocus("/r/a")?.number).toBe(12);
  });

  it("opens another repository before switching section, and asks under the path it resolved to", async () => {
    h.openRepo.mockImplementation(async (_path: string, extras: { onReady(p: string): void }) => {
      expect(h.setActiveTab).not.toHaveBeenCalled();
      extras.onReady("/r/b");
      at("/r/b");
      return true;
    });
    expect(await openPullRequest(3, { repoPath: "/link/to/b" })).toBe(true);
    expect(takePullRequestFocus("/r/b")?.number).toBe(3);
  });

  it("shrinks a terminal dock that covers the view", async () => {
    terminalDockExpanded.set(true);
    await openPullRequest(12);
    expect(get(terminalDockExpanded)).toBe(false);
  });

  it("gives way to a newer click while its repository was still opening", async () => {
    let finish = () => {};
    h.openRepo.mockImplementation((_path: string, extras: { onReady(p: string): void }) => {
      at("/r/b");
      return new Promise<boolean>((resolve) => { finish = () => { extras.onReady("/r/b"); resolve(true); }; });
    });
    const older = openPullRequest(12, { repoPath: "/r/b" });
    expect(await openPullRequest(20, { repoPath: "/r/b" })).toBe(true);
    finish();
    expect(await older).toBe(false);
    expect(takePullRequestFocus("/r/b")?.number).toBe(20);
  });

  it("stays out of the way when the reader moved on in the repository it opened", async () => {
    h.openRepo.mockImplementation(async () => { at("/r/b"); return true; });
    expect(await openPullRequest(12, { repoPath: "/r/b" })).toBe(false);
    expect(h.setActiveTab).not.toHaveBeenCalled();
  });

  it("asks nothing when the other repository did not open", async () => {
    h.openRepo.mockResolvedValue(false);
    expect(await openPullRequest(3, { repoPath: "/r/b" })).toBe(false);
    expect(get(pullRequestFocusRequest)).toBeNull();
    expect(h.setActiveTab).not.toHaveBeenCalled();
  });

  it("falls back to the browser, leaving no request behind, when the section is turned off", async () => {
    h.setActiveTab.mockImplementation(() => {});
    expect(await openPullRequest(12, { url: "https://github.com/o/r/pull/12" })).toBe(false);
    expect(h.openExternal).toHaveBeenCalledWith("https://github.com/o/r/pull/12");
    expect(get(pullRequestFocusRequest)).toBeNull();
  });

  it("refuses a number that names nothing", () => {
    for (const bad of [0, -1, 1.5, NaN]) expect(requestPullRequestFocus("/r/a", bad)).toBeNull();
    expect(requestPullRequestFocus("", 1)).toBeNull();
  });
});
