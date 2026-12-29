// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

import { invoke } from "../ipc/invoke";
import { toastStore } from "../stores/toastStore";
import { clearExplorerBrowseFolder, explorerBrowseFolder, type ResolvedPathTarget } from "./explorerFolder";
import { MAX_DROPPED, openDroppedPaths, pickAndOpenFolder, type DropOpeners } from "./openDropped";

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
    openFolder,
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
    expect(open.report).not.toHaveBeenCalled();
    // A disk's root has no folder to browse.
    const root = openers({ resolve: async () => target({ targetKind: "directory" }) });
    await openDroppedPaths(["/"], root);
    expect(root.folders).not.toHaveBeenCalled();
    expect(root.report).toHaveBeenCalledTimes(1);
    // Nor has a file directly in it, which is not itself the root.
    expect(root.report.mock.calls[0][0]).toContain("at the root of a disk");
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

describe("pickAndOpenFolder", () => {
  const invokeMock = vi.mocked(invoke);
  beforeEach(() => {
    invokeMock.mockReset();
    clearExplorerBrowseFolder();
  });

  it("browses a plain folder with no repository open", async () => {
    invokeMock.mockImplementation((async (cmd: string) => {
      if (cmd === "cmd_pick_folder") return "/notes";
      if (cmd === "cmd_resolve_path_target") return DISK["/notes"];
      if (cmd === "cmd_list_folder_files") return { folderPath: "/notes", files: ["n.md"], truncated: false };
      throw new Error(`unexpected ${cmd}`);
    }) as typeof invoke);
    await pickAndOpenFolder();
    expect(invokeMock).toHaveBeenCalledWith("cmd_pick_folder", { anyFolder: true });
    expect(get(explorerBrowseFolder)).toEqual({ folderPath: "/notes", sourceRepoPath: null, truncated: false });
  });

  it("does nothing on a cancelled picker and reports one that failed", async () => {
    const error = vi.spyOn(toastStore, "error").mockImplementation(() => "");
    invokeMock.mockResolvedValueOnce(null);
    await pickAndOpenFolder();
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(error).not.toHaveBeenCalled();
    invokeMock.mockRejectedValueOnce("The folder picker stopped unexpectedly: x");
    await pickAndOpenFolder();
    expect(error).toHaveBeenCalledWith(expect.stringContaining("stopped unexpectedly"));
    expect(get(explorerBrowseFolder)).toBeNull();
    error.mockRestore();
  });
});
