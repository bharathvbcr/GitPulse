// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Files and folders from Finder or Explorer dropped on the window, outside
 * every pane that takes files itself.
 *
 * A repository opens; a file or folder inside one is shown in it; anything else
 * is browsed as a plain folder. The window used to keep only the repository a path was
 * in, so dropping a file of the open repository did nothing at all.
 */

import { get } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { relativeToRepo } from "../terminal/dropFormatting";
import { toastStore } from "../stores/toastStore";
import { formatError } from "../ui/formatError";
import { clearExplorerBrowseFolder, explorerBrowseFolder, resolvePathTarget, type ResolvedPathTarget } from "./explorerFolder";
import { bringRepositoryForward, openFileInBrowsedFolder, openFileInCode, openFolderInCode, showExplorerPage } from "./openInCode";
import { requestTreeReveal } from "./revealRequests";

export interface DropOpeners {
  resolve(path: string): Promise<ResolvedPathTarget>;
  /** Opens or activates the repository; false when it stayed closed. */
  openRepository(root: string): Promise<boolean>;
  openFile(root: string, path: string, keep: boolean): Promise<boolean>;
  openFolder(folder: string, file: string | null): Promise<void>;
  /** The plain folder being browsed now, if one is. */
  browsing(): string | null;
  /** Opens a file of that folder, by its path in it. */
  openBrowsed(path: string): void;
  /** Shows a folder of the repository in front in the Explorer's tree. */
  revealFolder(path: string): void;
  report(message: string): void;
}

/** More than this is a slip of the hand, not a set of things to read. */
export const MAX_DROPPED = 20;

function liveOpeners(): DropOpeners {
  return {
    resolve: (path) => resolvePathTarget(path),
    openRepository: bringRepositoryForward,
    openFile: (root, path, keep) => openFileInCode({ root, path, keep }),
    openFolder: (folder, file) => openFolderInCode(folder, file),
    browsing: () => get(explorerBrowseFolder)?.folderPath ?? null,
    openBrowsed: openFileInBrowsedFolder,
    revealFolder: (path) => {
      clearExplorerBrowseFolder();
      showExplorerPage();
      requestTreeReveal(path);
    },
    report: (message) => toastStore.error(message),
  };
}

export async function openDroppedPaths(paths: readonly string[], open: DropOpeners = liveOpeners()): Promise<void> {
  const failures: string[] = [];
  const taken = paths.filter((path) => path.length > 0).slice(0, MAX_DROPPED);
  if (paths.length > MAX_DROPPED) failures.push(`Only the first ${MAX_DROPPED} of ${paths.length} items were opened.`);

  for (const path of taken) {
    try {
      const target = await open.resolve(path);
      const browsing = open.browsing();
      const browsed = browsing && target.targetKind === "file" ? relativeToRepo(target.canonicalPath, browsing) : null;
      if (!target.exists) {
        failures.push(`${path} is no longer there.`);
      } else if (target.gitRoot) {
        const root = target.gitRoot;
        const inside = target.relativeToGitRoot;
        if (target.targetKind === "file" && inside) {
          // One dropped file is a preview, as a click is; several each keep a tab.
          await open.openFile(root, inside, taken.length > 1);
        } else if (await open.openRepository(root)) {
          if (inside && inside !== ".") open.revealFolder(inside);
        }
      } else if (browsed) {
        // Its folder is on screen already: opening it again would shrink the tree to the file's own parent.
        open.openBrowsed(browsed);
      } else if (target.folderPath) {
        await open.openFolder(target.folderPath, target.targetKind === "file" ? target.fileName : null);
      } else {
        failures.push(`${path} is at the root of a disk, which Waylode doesn't browse. Open a folder instead.`);
      }
    } catch (cause) {
      failures.push(formatError(cause));
    }
  }
  for (const failure of failures) open.report(failure);
}

/** "Open folder…": a repository opens as one, anything else as a plain folder. */
export async function pickAndOpenFolder(): Promise<void> {
  try {
    const picked = await invoke<string | null>("cmd_pick_folder", { anyFolder: true });
    if (picked) await openDroppedPaths([picked]);
  } catch (cause) {
    toastStore.error(formatError(cause));
  }
}
