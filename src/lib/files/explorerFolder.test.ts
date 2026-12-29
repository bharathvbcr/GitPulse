// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

import { invoke } from "../ipc/invoke";
import {
  allowBrowseFolderEdits,
  clearExplorerBrowseFolder,
  explorerBrowseFolder,
  getFolderFileBlob,
  isExplorerBrowseFolder,
  isWritableBrowseFolder,
  resolvePathTarget,
  setExplorerBrowseFolder,
  syncBrowseFolderWithRepo,
  type ResolvedPathTarget,
} from "./explorerFolder";
import type { FileBlob } from "./types";

const invokeMock = vi.mocked(invoke);

beforeEach(() => {
  invokeMock.mockReset();
  clearExplorerBrowseFolder();
});

afterEach(() => {
  clearExplorerBrowseFolder();
});

describe("explorerBrowseFolder store", () => {
  it("starts null and updates via set/clear helpers", () => {
    expect(get(explorerBrowseFolder)).toBeNull();
    expect(isExplorerBrowseFolder("/Users/someone/Code/content/shorts/111-how-i-build")).toBe(false);

    setExplorerBrowseFolder({
      folderPath: "/Users/someone/Code/content/shorts/111-how-i-build",
      sourceRepoPath: "/Users/someone/Code/devtools/GitPulse",
      truncated: false,
    });

    expect(get(explorerBrowseFolder)).toEqual({
      folderPath: "/Users/someone/Code/content/shorts/111-how-i-build",
      sourceRepoPath: "/Users/someone/Code/devtools/GitPulse",
      truncated: false,
    });
    expect(isExplorerBrowseFolder("/Users/someone/Code/content/shorts/111-how-i-build")).toBe(true);
    expect(isExplorerBrowseFolder("/Users/someone/Code/content/shorts/111-how-i-build/")).toBe(true);
    expect(isExplorerBrowseFolder("/Users/someone/Code/devtools/GitPulse")).toBe(false);
    expect(isExplorerBrowseFolder(null)).toBe(false);
    expect(isExplorerBrowseFolder(undefined)).toBe(false);

    clearExplorerBrowseFolder();
    expect(get(explorerBrowseFolder)).toBeNull();
    expect(isExplorerBrowseFolder("/Users/someone/Code/content/shorts/111-how-i-build")).toBe(false);
  });

  it("clears browse folder only when the active repository changes", () => {
    setExplorerBrowseFolder({
      folderPath: "/tmp/notes",
      sourceRepoPath: "/repo/a",
      truncated: true,
    });

    syncBrowseFolderWithRepo("/repo/a");
    expect(get(explorerBrowseFolder)?.folderPath).toBe("/tmp/notes");

    syncBrowseFolderWithRepo("/repo/b");
    expect(get(explorerBrowseFolder)).toBeNull();

    setExplorerBrowseFolder({
      folderPath: "/tmp/notes",
      sourceRepoPath: null,
      truncated: false,
    });
    syncBrowseFolderWithRepo(null);
    expect(get(explorerBrowseFolder)?.folderPath).toBe("/tmp/notes");

    syncBrowseFolderWithRepo("/repo/a");
    expect(get(explorerBrowseFolder)).toBeNull();
  });
});

describe("allowing edits in the browsed folder", () => {
  const notes = { folderPath: "/plain/notes", sourceRepoPath: null, truncated: false };

  it("is read-only until the person says yes, and on a no", async () => {
    setExplorerBrowseFolder(notes);
    expect(isWritableBrowseFolder("/plain/notes")).toBe(false);
    invokeMock.mockResolvedValueOnce(false);
    expect(await allowBrowseFolderEdits()).toBe(false);
    expect(invokeMock).toHaveBeenCalledWith("cmd_allow_folder_edits", { folderPath: "/plain/notes" });
    expect(isWritableBrowseFolder("/plain/notes")).toBe(false);

    invokeMock.mockRejectedValueOnce(new Error("refused"));
    await expect(allowBrowseFolderEdits()).rejects.toThrow("refused");
    expect(isWritableBrowseFolder("/plain/notes")).toBe(false);

    invokeMock.mockResolvedValueOnce(true);
    expect(await allowBrowseFolderEdits()).toBe(true);
    expect(isWritableBrowseFolder("/plain/notes/")).toBe(true);
  });

  it("keeps the answer while that folder stays on screen, and gives it to no other", async () => {
    setExplorerBrowseFolder(notes);
    invokeMock.mockResolvedValueOnce(true);
    await allowBrowseFolderEdits();
    setExplorerBrowseFolder({ ...notes, truncated: true });
    expect(isWritableBrowseFolder("/plain/notes")).toBe(true);
    setExplorerBrowseFolder({ ...notes, folderPath: "/plain/other" });
    expect(isWritableBrowseFolder("/plain/other")).toBe(false);
    expect(isWritableBrowseFolder("/plain/notes")).toBe(false);
  });

  it("gives a late yes to nothing when the Explorer has moved on", async () => {
    setExplorerBrowseFolder(notes);
    let answer = (_: boolean) => {};
    invokeMock.mockReturnValueOnce(new Promise<boolean>((resolve) => (answer = resolve)));
    const asked = allowBrowseFolderEdits();
    setExplorerBrowseFolder({ ...notes, folderPath: "/plain/other" });
    answer(true);
    await asked;
    expect(isWritableBrowseFolder("/plain/other")).toBe(false);
  });
});

describe("explorerFolder IPC wrappers", () => {
  it("invokes cmd_resolve_path_target with optional baseDir", async () => {
    const target: ResolvedPathTarget = {
      exists: true,
      targetKind: "file",
      canonicalPath: "/Users/someone/Code/content/shorts/111-how-i-build/SHORTS.md",
      folderPath: "/Users/someone/Code/content/shorts/111-how-i-build",
      fileName: "SHORTS.md",
      gitRoot: null,
      relativeToGitRoot: null,
    };
    invokeMock.mockResolvedValueOnce(target);

    const first = await resolvePathTarget(
      "/Users/someone/Code/content/shorts/111-how-i-build/SHORTS.md",
    );
    expect(first).toEqual(target);
    expect(invokeMock).toHaveBeenCalledWith("cmd_resolve_path_target", {
      path: "/Users/someone/Code/content/shorts/111-how-i-build/SHORTS.md",
      baseDir: null,
    });

    invokeMock.mockResolvedValueOnce(target);
    await resolvePathTarget("../shorts/SHORTS.md", "/Users/someone/Code/devtools/GitPulse");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_resolve_path_target", {
      path: "../shorts/SHORTS.md",
      baseDir: "/Users/someone/Code/devtools/GitPulse",
    });
  });

  it("invokes cmd_get_folder_file_blob with optional withDigest", async () => {
    const blob: FileBlob = {
      path: "SHORTS.md",
      is_binary: false,
      is_image: false,
      mime: "text/markdown",
      text: "# Shorts\n",
      invalid_utf8_bytes: 0,
      eol: "lf",
      disk_base: "1:abc",
    };
    invokeMock.mockResolvedValueOnce(blob);

    const res = await getFolderFileBlob("/tmp/folder", "SHORTS.md");
    expect(res).toEqual(blob);
    expect(invokeMock).toHaveBeenCalledWith("cmd_get_folder_file_blob", {
      folderPath: "/tmp/folder",
      filePath: "SHORTS.md",
      withDigest: null,
    });

    invokeMock.mockResolvedValueOnce(blob);
    await getFolderFileBlob("/tmp/folder", "SHORTS.md", true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_get_folder_file_blob", {
      folderPath: "/tmp/folder",
      filePath: "SHORTS.md",
      withDigest: true,
    });
  });
});
