// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The one way a file reaches the Code page from somewhere else: a dock pane, a
 * tree's menu, a drop. Each caller used to do its own part of this, and what a
 * caller left out (the section, the worktree, a dock covering the page) was a
 * file that opened where nobody could see it.
 */

import { tick } from "svelte";
import { get } from "svelte/store";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
import { currentRepoPath, repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";
import { revealViewUnderDock } from "../terminal/dockExpansion";
import { clearExplorerBrowseFolder, explorerBrowseFolder, isExplorerBrowseFolder, setExplorerBrowseFolder } from "./explorerFolder";
import { requestPin } from "./pinRequests";
import { listFolderFiles } from "./repoListing";
import { requestReveal } from "./revealRequests";

export interface CodeLocation {
  /** The checkout, or the plain folder, the file is in. */
  root: string;
  /** Relative to `root`. */
  path: string;
  line?: number | null;
  column?: number | null;
  /** Keep the tab rather than open it as a preview. */
  keep?: boolean;
}

/** Brings the Explorer page forward, from under an expanded dock if need be. */
export function showExplorerPage(): void {
  interfaceStore.setGlobalSurface("repository");
  revealViewUnderDock();
  repoStore.setActiveTab("code", "explorer");
}

/** Whether `root` is, or could be made, the repository in front. */
export async function bringRepositoryForward(root: string): Promise<boolean> {
  // A resolved Windows path carries the `\\?\` prefix; the repository's own may not.
  const plain = (path: string) => path.replace(/^\\\\\?\\UNC\\/i, "\\\\").replace(/^\\\\\?\\/, "");
  const same = () => {
    const current = get(currentRepoPath);
    return Boolean(current && sameRepo(plain(current), plain(root), { caseInsensitive: isCaseInsensitiveFs() }));
  };
  if (same()) return true;
  return Boolean(await repoStore.openRepo(root)) && same();
}

/** Opens a file of a repository or worktree in Code. False when that checkout could not be opened. */
export async function openFileInCode(at: CodeLocation): Promise<boolean> {
  if (!at.root || !at.path || !(await bringRepositoryForward(at.root))) return false;
  const front = get(currentRepoPath);
  if (get(explorerBrowseFolder)) {
    clearExplorerBrowseFolder();
    // The editor restores the repository's own tab as it leaves the folder, over a choice made in the same breath.
    await tick();
    if (get(currentRepoPath) !== front) return false;
  }
  land(at, front ?? at.root);
  return true;
}

/** Opens a plain folder in the Explorer, on `path` when one is named. It needs no repository beside it. */
export async function openFolderInCode(folder: string, path: string | null, line: number | null = null): Promise<void> {
  const listing = await listFolderFiles(folder);
  repoStore.selectFilePath(null);
  setExplorerBrowseFolder({
    folderPath: listing.folderPath,
    sourceRepoPath: get(currentRepoPath),
    truncated: listing.truncated,
  });
  if (!path) {
    showExplorerPage();
    return;
  }
  // The editor ignores the selection it finds as it enters a folder, so the file is chosen after that.
  await tick();
  if (isExplorerBrowseFolder(listing.folderPath)) land({ root: listing.folderPath, path, line }, listing.folderPath);
}

/** Opens a file of the plain folder being browsed, whose tree stays as it is. */
export function openFileInBrowsedFolder(path: string): void {
  const folder = get(explorerBrowseFolder)?.folderPath;
  if (folder) land({ root: folder, path }, folder);
}

function land(at: CodeLocation, root: string): void {
  // With no repository there is no selection to follow: a pin reaches the editor, mounted or not yet.
  if (at.keep || !get(currentRepoPath)) requestPin(root, at.path);
  if (at.line) requestReveal(at.path, at.line, at.column ?? null);
  repoStore.selectFilePath(at.path);
  showExplorerPage();
}
