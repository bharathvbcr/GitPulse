// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";

const askText = vi.fn(async (_opts: unknown): Promise<string | null> => "core");
const askConfirm = vi.fn(async (_opts: unknown) => true);
const renameGroup = vi.fn();
const closeGroup = vi.fn();

vi.mock("../stores/modalStore", () => ({
  askText: (opts: unknown) => askText(opts),
  askConfirm: (opts: unknown) => askConfirm(opts),
}));
vi.mock("../stores/repoStore", () => ({
  repoStore: {
    renameGroup: (...args: unknown[]) => renameGroup(...args),
    closeGroup: (...args: unknown[]) => closeGroup(...args),
  },
}));

const { confirmCloseGroup, promptRenameGroup } = await import("./groupPrompts");

beforeEach(() => vi.clearAllMocks());

describe("group prompts", () => {
  it("renames to the entered name, and does nothing when cancelled", async () => {
    await promptRenameGroup("devtools");
    expect(renameGroup).toHaveBeenCalledExactlyOnceWith("devtools", "core");
    askText.mockResolvedValueOnce(null);
    await promptRenameGroup("devtools");
    expect(renameGroup).toHaveBeenCalledTimes(1);
  });

  it("closes a group only after confirmation, naming how many tabs go", async () => {
    askConfirm.mockResolvedValueOnce(false);
    await confirmCloseGroup("devtools", 3);
    expect(closeGroup).not.toHaveBeenCalled();
    await confirmCloseGroup("devtools", 1);
    expect(closeGroup).toHaveBeenCalledExactlyOnceWith("devtools");
    const messages = askConfirm.mock.calls.map(([o]) => (o as { message: string }).message);
    expect(messages[0]).toContain("3 repository tabs");
    expect(messages[1]).toContain("1 repository tab ");
  });

  it("is what the eager tab bar's header keys call, so they work before the menu chunk loads", () => {
    // F2, Delete and middle-click on a group header used to call functions that
    // had moved into the lazily loaded RepoTabBarMenus: a ReferenceError.
    for (const name of ["RepoTabBar", "RepoTabBarMenus"]) {
      const source = readFileSync(new URL(`../components/${name}.svelte`, import.meta.url), "utf8");
      expect(source, name).toContain('import { confirmCloseGroup, promptRenameGroup } from "../repos/groupPrompts";');
      expect(source, name).toContain("closeGroupMenu();");
    }
  });
});
