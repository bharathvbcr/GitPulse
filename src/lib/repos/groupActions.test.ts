// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";

const modal = vi.hoisted(() => ({ askText: vi.fn(), askConfirm: vi.fn() }));
const store = vi.hoisted(() => ({ renameGroup: vi.fn(), closeGroup: vi.fn() }));
vi.mock("../stores/modalStore", () => modal);
vi.mock("../stores/repoStore", () => ({ repoStore: store }));

import { confirmCloseGroup, promptRenameGroup } from "./groupActions";

beforeEach(() => vi.clearAllMocks());

describe("group actions", () => {
  it("renames only when the prompt returns a name", async () => {
    modal.askText.mockResolvedValueOnce("api");
    await promptRenameGroup("backend");
    expect(store.renameGroup).toHaveBeenCalledWith("backend", "api");
    modal.askText.mockResolvedValueOnce(null);
    await promptRenameGroup("backend");
    expect(store.renameGroup).toHaveBeenCalledTimes(1);
  });

  it("closes a group only after a confirmed, destructive prompt naming its count", async () => {
    modal.askConfirm.mockResolvedValueOnce(false);
    await confirmCloseGroup("tools", 1);
    expect(store.closeGroup).not.toHaveBeenCalled();
    expect(modal.askConfirm.mock.calls[0][0]).toMatchObject({ destructive: true, message: 'Close all 1 repository tab in "tools"?' });
    modal.askConfirm.mockResolvedValueOnce(true);
    await confirmCloseGroup("tools", 3);
    expect(store.closeGroup).toHaveBeenCalledWith("tools");
  });

  it("is what the eager tab bar's header keys call, so they work before the menu chunk loads", () => {
    // F2, Delete and middle-click on a group header used to call functions that
    // had moved into the lazily loaded RepoTabBarMenus: a ReferenceError.
    const bar = readFileSync(new URL("../components/RepoTabBar.svelte", import.meta.url), "utf8");
    const menus = readFileSync(new URL("../components/RepoTabBarMenus.svelte", import.meta.url), "utf8");
    for (const source of [bar, menus]) {
      expect(source).toContain('from "../repos/groupActions"');
      expect(source).toContain("async function promptRenameGroup(group: string) {");
      expect(source).toContain("async function confirmCloseGroup(group: string, count: number) {");
    }
  });
});
