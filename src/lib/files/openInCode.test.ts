// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const store = vi.hoisted(() => ({
  setPath: (_path: string | null) => {},
  openRepo: vi.fn(async (_path: string) => true),
  selectFilePath: vi.fn(),
  setActiveTab: vi.fn(),
}));
vi.mock("../stores/repoStore", async () => {
  const { writable } = await import("svelte/store");
  const path = writable<string | null>(null);
  store.setPath = (next) => path.set(next);
  return { currentRepoPath: { subscribe: path.subscribe }, repoStore: store };
});
vi.mock("./repoListing", () => ({
  listFolderFiles: vi.fn(async (folder: string) => ({ folderPath: `/private${folder}`, files: [], truncated: true })),
}));

import { terminalDockExpanded } from "../terminal/dockExpansion";
import { clearExplorerBrowseFolder, explorerBrowseFolder } from "./explorerFolder";
import { openFileInCode, openFolderInCode } from "./openInCode";
import { clearPin, consumePin } from "./pinRequests";
import { consumeReveal } from "./revealRequests";

describe("openInCode", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    clearExplorerBrowseFolder();
    clearPin();
    store.setPath("/repo");
    store.openRepo.mockImplementation(async (path) => (store.setPath(path), true));
    terminalDockExpanded.set(true);
  });

  it("opens a file of the repository in front, on the Explorer page, from under an expanded dock", async () => {
    expect(await openFileInCode({ root: "/repo/", path: "a.ts", line: 3, column: 7 })).toBe(true);
    expect(store.openRepo).not.toHaveBeenCalled();
    expect(store.selectFilePath).toHaveBeenCalledWith("a.ts");
    expect(store.setActiveTab).toHaveBeenCalledWith("code", "explorer");
    expect(get(terminalDockExpanded)).toBe(false);
    expect(consumeReveal("a.ts")).toMatchObject({ line: 3, column: 7 });
  });

  it("brings a worktree forward before opening its file", async () => {
    expect(await openFileInCode({ root: "/repo-wt", path: "a.ts" })).toBe(true);
    expect(store.openRepo).toHaveBeenCalledWith("/repo-wt");
    expect(store.openRepo.mock.invocationCallOrder[0]).toBeLessThan(store.selectFilePath.mock.invocationCallOrder[0]);
  });

  it("opens nothing in another checkout when its own did not open", async () => {
    store.openRepo.mockImplementation(async () => false);
    expect(await openFileInCode({ root: "/repo-wt", path: "a.ts" })).toBe(false);
    // Opened, but the reader has moved on to a third repository.
    store.openRepo.mockImplementation(async () => (store.setPath("/third"), true));
    expect(await openFileInCode({ root: "/repo-wt", path: "a.ts" })).toBe(false);
    expect(store.selectFilePath).not.toHaveBeenCalled();
  });

  it("browses a plain folder beside the repository, and leaves it for a repository file", async () => {
    await openFolderInCode("/notes", "n.md");
    expect(get(explorerBrowseFolder)).toEqual({ folderPath: "/private/notes", sourceRepoPath: "/repo", truncated: true });
    expect(store.selectFilePath.mock.calls).toEqual([[null], ["n.md"]]);
    // The editor restores the repository's own tab as it hears the folder is closed, so the file must be chosen after.
    const order: string[] = [];
    const stop = explorerBrowseFolder.subscribe((state) => state === null && queueMicrotask(() => order.push("editor")));
    store.selectFilePath.mockImplementation((path) => order.push(path));
    await openFileInCode({ root: "/repo", path: "a.ts" });
    stop();
    expect(order).toEqual(["editor", "a.ts"]);
    expect(get(explorerBrowseFolder)).toBeNull();
  });

  it("browses a plain folder with no repository open, and hands its file to the editor by name", async () => {
    store.setPath(null);
    await openFolderInCode("/notes", "n.md");
    expect(get(explorerBrowseFolder)).toEqual({ folderPath: "/private/notes", sourceRepoPath: null, truncated: true });
    // A selection belongs to a repository's session, and there is none.
    expect(consumePin("/private/notes", "n.md")).not.toBeNull();
    // Beside a repository it stays a preview.
    store.setPath("/repo");
    await openFolderInCode("/notes", "n.md");
    expect(consumePin("/private/notes", "n.md")).toBeNull();
  });
});
