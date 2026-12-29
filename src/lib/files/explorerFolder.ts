// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Non-git folder browse state and IPC wrappers for Explorer path navigation.
 *
 * When a user pastes or opens a filesystem path outside the active Git
 * repository that is not itself inside a Git repository, the Explorer enters a
 * browse-folder mode rooted at that canonical directory. It is read-only until
 * the person allows editing in it through an OS dialog
 * ({@link allowBrowseFolderEdits}), which lasts until Waylode quits. Switching
 * repository tabs clears browse mode automatically via
 * {@link syncBrowseFolderWithRepo}.
 */

import { writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { FileBlob } from "./types";

/** Metadata returned by `cmd_resolve_path_target` without reading file bytes. */
export interface ResolvedPathTarget {
  exists: boolean;
  targetKind: "file" | "directory" | "missing";
  canonicalPath: string;
  folderPath: string | null;
  fileName: string | null;
  gitRoot: string | null;
  relativeToGitRoot: string | null;
}

/** Bounded recursive listing returned by `cmd_list_folder_files`. */
export interface FolderFileListing {
  folderPath: string;
  files: string[];
  truncated: boolean;
}

/** Active plain-folder browse state in the Explorer. */
export interface BrowseFolderState {
  folderPath: string;
  /** The repo that was active when browse mode was entered (so switching repos auto-clears). */
  sourceRepoPath: string | null;
  truncated: boolean;
  /**
   * The person allowed the editor to save files in this folder. Only what the
   * interface shows: every save is judged again by `cmd_write_folder_file`.
   */
  writable?: boolean;
}

const browseFolderStore = writable<BrowseFolderState | null>(null);
let currentBrowseFolder: BrowseFolderState | null = null;

/** Current non-git folder being browsed in the Explorer, or null when showing the active repo. */
export const explorerBrowseFolder: Readable<BrowseFolderState | null> = {
  subscribe: browseFolderStore.subscribe,
};

function stripTrailingSeparator(path: string): string {
  if (path.length <= 1) return path;
  if (/^[A-Za-z]:[\\/]$/.test(path)) return path.slice(0, 2) + "/";
  return path.replace(/[\\/]+$/, "") || path;
}

/** Enter (or update) Explorer browse-folder mode. */
export function setExplorerBrowseFolder(state: BrowseFolderState): void {
  // Opening the folder on screen again (a drop, a pasted path) says nothing about editing.
  const writable = state.writable ?? isWritableBrowseFolder(state.folderPath);
  const next: BrowseFolderState = {
    folderPath: state.folderPath,
    sourceRepoPath: state.sourceRepoPath,
    truncated: state.truncated,
    ...(writable ? { writable } : {}),
  };
  currentBrowseFolder = next;
  browseFolderStore.set(next);
}

/** Exit Explorer browse-folder mode and return to the active repository. */
export function clearExplorerBrowseFolder(): void {
  if (currentBrowseFolder === null) return;
  currentBrowseFolder = null;
  browseFolderStore.set(null);
}

/** True when `path` matches the currently active non-git browse folder. */
export function isExplorerBrowseFolder(path: string | null | undefined): boolean {
  if (!path || !currentBrowseFolder) return false;
  return stripTrailingSeparator(path) === stripTrailingSeparator(currentBrowseFolder.folderPath);
}

/** True when `path` is the folder being browsed and the person allowed editing in it. */
export function isWritableBrowseFolder(path: string | null | undefined): boolean {
  return isExplorerBrowseFolder(path) && currentBrowseFolder?.writable === true;
}

/** Asks the person, in an OS dialog, to let the editor save files in the browsed folder. False is their no. */
export async function allowBrowseFolderEdits(): Promise<boolean> {
  const folderPath = currentBrowseFolder?.folderPath;
  if (!folderPath) return false;
  const allowed = await invoke<boolean>("cmd_allow_folder_edits", { folderPath });
  // The explorer can have moved to another folder while the question was up.
  if (allowed && currentBrowseFolder?.folderPath === folderPath) {
    setExplorerBrowseFolder({ ...currentBrowseFolder, writable: true });
  }
  return allowed;
}

/** Clears browse-folder mode whenever the active repository changes. */
export function syncBrowseFolderWithRepo(currentRepo: string | null): void {
  if (!currentBrowseFolder) return;
  if (currentBrowseFolder.sourceRepoPath !== currentRepo) {
    clearExplorerBrowseFolder();
  }
}

/** Resolve a user-supplied filesystem path to its target kind, parent folder, and enclosing git root. */
export function resolvePathTarget(
  path: string,
  baseDir?: string | null,
): Promise<ResolvedPathTarget> {
  return invoke<ResolvedPathTarget>("cmd_resolve_path_target", {
    path,
    baseDir: baseDir ?? null,
  });
}

/** Read a single file from a registered read-only browse folder. */
export function getFolderFileBlob(
  folderPath: string,
  filePath: string,
  withDigest?: boolean,
): Promise<FileBlob> {
  return invoke<FileBlob>("cmd_get_folder_file_blob", {
    folderPath,
    filePath,
    withDigest: withDigest ?? null,
  });
}
