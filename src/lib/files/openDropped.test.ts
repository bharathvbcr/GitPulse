// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import type { ResolvedPathTarget } from "./explorerFolder";
import { MAX_DROPPED, openDroppedPaths, type DropOpeners } from "./openDropped";

const target = (over: Partial<ResolvedPathTarget>): ResolvedPathTarget => ({
  exists: true,
  targetKind: "file",
  canonicalPath: "",
  folderPath: null,
  fileName: null,
  gitRoot: null,
  relativeToGitRoot: null,
  ...over,
});

const DISK: Record<string, ResolvedPathTarget> = {
  "/r": target({ targetKind: "directory", folderPath: "/r", gitRoot: "/r", relativeToGitRoot: "" }),
  "/r/src": target({ targetKind: "directory", folderPath: "/r/src", gitRoot: "/r", relativeToGitRoot: "src" }),
  "/r/a.ts": target({ folderPath: "/r", fileName: "a.ts", gitRoot: "/r", relativeToGitRoot: "a.ts" }),
  "/notes/n.md": target({ folderPath: "/notes", fileName: "n.md" }),
  "/notes": target({ targetKind: "directory", folderPath: "/notes" }),
  "/gone": target({ exists: false, targetKind: "missing" }),
};

function openers(over: Partial<DropOpeners> = {}) {
  const openFolder = vi.fn<(folder: string, file: string | null) => Promise<void>>(async () => {});
  const report = vi.fn<(message: string) => void>();
  return {
    resolve: vi.fn(async (path: string) => DISK[path]),
    openRepository: vi.fn(async () => true),
    openFile: vi.fn(async () => true),
    revealFolder: vi.fn(),
    browsing: vi.fn((): string | null => null),
    openBrowsed: vi.fn(),
    ...over,
    openFolder: over.openFolder === null ? null : openFolder,
    folders: openFolder,
    report,
  };
}

describe("openDroppedPaths", () => {
  it("keeps the browsed folder's tree when one of its own files is dropped", async () => {
    const open = openers({
      browsing: () => "/stuff",
      resolve: async () => target({ canonicalPath: "/stuff/sub/n.md", folderPath: "/stuff/sub", fileName: "n.md" }),
    });
    await openDroppedPaths(["/stuff/sub/n.md"], open);
    expect(open.openBrowsed).toHaveBeenCalledWith("sub/n.md");
    expect(open.folders).not.toHaveBeenCalled();
  });

  it("opens a repository, a folder of it in the tree, and a file of it in Code", async () => {
    const open = openers();
    await openDroppedPaths(["/r"], open);
    expect(open.openRepository).toHaveBeenCalledWith("/r");
    expect(open.revealFolder).not.toHaveBeenCalled();
    await openDroppedPaths(["/r/src"], open);
    expect(open.revealFolder).toHaveBeenCalledWith("src");
    await openDroppedPaths(["/r/a.ts"], open);
    expect(open.openFile).toHaveBeenCalledWith("/r", "a.ts", false);
    expect(open.report).not.toHaveBeenCalled();
  });

  it("browses a folder outside every repository, on the dropped file", async () => {
    const open = openers();
    await openDroppedPaths(["/notes/n.md"], open);
    await openDroppedPaths(["/notes"], open);
    expect(open.folders.mock.calls).toEqual([["/notes", "n.md"], ["/notes", null]]);
    const closed = openers({ openFolder: null });
    await openDroppedPaths(["/notes"], closed);
    expect(closed.report).toHaveBeenCalledWith(expect.stringContaining("not in a Git repository"));
  });

  it("opens the rest when one fails, and says what failed", async () => {
    const open = openers({
      resolve: vi.fn(async (path: string) => {
        if (path === "/denied") throw new Error("Permission denied");
        return DISK[path];
      }),
    });
    await openDroppedPaths(["/gone", "/denied", "/r/a.ts"], open);
    expect(open.openFile).toHaveBeenCalledWith("/r", "a.ts", true);
    expect(open.report.mock.calls.flat()).toEqual([expect.stringContaining("/gone"), expect.stringContaining("Permission denied")]);
  });

  it("reveals nothing in a repository that did not open", async () => {
    const open = openers({ openRepository: vi.fn(async () => false) });
    await openDroppedPaths(["/r/src"], open);
    expect(open.revealFolder).not.toHaveBeenCalled();
  });

  it("stops at its limit and says so", async () => {
    const open = openers();
    await openDroppedPaths(Array.from({ length: MAX_DROPPED + 3 }, () => "/r/a.ts"), open);
    expect(open.openFile).toHaveBeenCalledTimes(MAX_DROPPED);
    expect(open.report).toHaveBeenCalledTimes(1);
  });
});
