// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { QUICK_COMMIT_NO_REPO } from "../commit/quickCommit";
import { repoStore } from "../stores/repoStore";
import { dispatchGitShortcutAction, type GitShortcutRepoState } from "./gitShortcutActions";

const state = (currentPath: string | null): GitShortcutRepoState => ({
  currentPath,
  selectedFilePath: null,
  selectionKind: "none" as GitShortcutRepoState["selectionKind"],
  statuses: [],
  isAmending: false,
});

afterEach(() => repoStore.setError(null));

describe("the quick commit shortcut without a prompt of its own", () => {
  it("runs the app's quick commit, which says why it cannot commit", async () => {
    // The store has no repository: quick commit itself judges that, not the shortcut.
    const taken = dispatchGitShortcutAction("git.quick_commit", false, {
      getRepoState: () => state("/work/repo"),
      openCommandPalette: vi.fn(),
    });
    expect(taken).toBe(true);
    await vi.waitFor(() =>
      expect(get(repoStore).errorNotice?.message).toBe(QUICK_COMMIT_NO_REPO),
    );
    expect(get(repoStore).error).toBeNull();
  });

  it("leaves the key alone when no repository is open", () => {
    const deps = { getRepoState: () => state(null), openCommandPalette: vi.fn() };
    expect(dispatchGitShortcutAction("git.quick_commit", false, deps)).toBe(false);
    expect(dispatchGitShortcutAction("git.quick_commit", true, deps)).toBe(true);
    expect(get(repoStore).errorNotice).toBeNull();
    expect(get(repoStore).error).toBeNull();
  });
});
