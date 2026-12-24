// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const stores = await vi.hoisted(async () => {
  const { writable } = await import("svelte/store");
  const state = writable({ openTabs: [{ path: "/work/repo" }], statuses: [] as { path: string; status: string }[] });
  return {
    state,
    path: writable<string | null>("/work/repo"),
    head: writable("tip-1"),
    revisions: writable<Record<string, number>>({}),
  };
});

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
vi.mock("../stores/headTip", () => ({ currentHeadTip: stores.head }));
vi.mock("../stores/repoStore", () => ({
  currentRepoPath: stores.path,
  repoStore: { subscribe: stores.state.subscribe, contentRevisions: stores.revisions },
}));

import { invoke } from "../ipc/invoke";
import { invalidateRepoListing, listRepoFiles, peekRepoListing } from "./repoListing";

const asked = vi.mocked(invoke);
const REPO = "/work/repo";

beforeEach(() => {
  invalidateRepoListing();
  stores.path.set(REPO);
  asked.mockReset();
  asked.mockImplementation(async () => [`file-${asked.mock.calls.length}.ts`]);
});

describe("the shared repository listing", () => {
  it("asks the backend once for the repository on screen", async () => {
    expect(await listRepoFiles(REPO)).toEqual(["file-1.ts"]);
    expect(await listRepoFiles(REPO)).toEqual(["file-1.ts"]);
    expect(peekRepoListing(REPO)).toEqual(["file-1.ts"]);
    expect(asked.mock.calls).toEqual([["cmd_list_repo_files", { repoPath: REPO }]]);
  });

  it.each([
    ["HEAD moved", () => stores.head.set("tip-2")],
    ["the repository was read again", () => stores.revisions.set({ [REPO]: 7 })],
    [
      "a new file appeared",
      () => stores.state.update((state) => ({ ...state, statuses: [{ path: "new.ts", status: "untracked" }] })),
    ],
  ])("lists again when %s", async (_what, change) => {
    await listRepoFiles(REPO);
    change();
    expect(peekRepoListing(REPO)).toBeNull();
    expect(await listRepoFiles(REPO)).toEqual(["file-2.ts"]);
  });

  it("keeps nothing for a repository that is not on screen, because nothing says when it changes", async () => {
    expect(await listRepoFiles("/work/other")).toEqual(["file-1.ts"]);
    expect(peekRepoListing("/work/other")).toBeNull();
    expect(await listRepoFiles("/work/other")).toEqual(["file-2.ts"]);
  });

  it("lets go of a listing when its tab closes", async () => {
    await listRepoFiles(REPO);
    stores.state.update((state) => ({ ...state, openTabs: [] }));
    expect(peekRepoListing(REPO)).toBeNull();
  });
});
