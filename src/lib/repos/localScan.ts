// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Asks the app to look for repositories on this computer, and words the answer. */

import { invoke } from "../ipc/invoke";
import type { InvokeFn } from "../stores/graphStore";

export interface FoundRepository {
  name: string;
  path: string;
}

export interface LocalRepositoryScan {
  roots: string[];
  repositories: FoundRepository[];
  max_depth: number;
  repository_limit_reached: boolean;
  entry_limit_reached: boolean;
  timed_out: boolean;
  unreadable: number;
  skipped_protected: number;
  skipped_links: string[];
}

/**
 * `chooseFolder` shows the app's folder dialog and looks through what is
 * picked; otherwise the common code folders in the home folder are read.
 * `null`: the dialog was closed without a folder.
 */
export function findLocalRepositories(
  chooseFolder: boolean,
  invokeFn: InvokeFn = invoke,
): Promise<LocalRepositoryScan | null> {
  return invokeFn<LocalRepositoryScan | null>("cmd_find_local_repositories", { chooseFolder });
}

/**
 * What the result leaves out, one sentence each. A list that a limit cut short
 * must never read as everything there is.
 */
export function scanNotes(scan: LocalRepositoryScan): string[] {
  const notes: string[] = [];
  const stopped: string[] = [];
  if (scan.repository_limit_reached) stopped.push("the repository limit");
  if (scan.entry_limit_reached) stopped.push("the file limit");
  if (scan.timed_out) stopped.push("the time limit");
  if (stopped.length > 0) {
    notes.push(`The search stopped at ${stopped.join(" and ")}, so this list may be incomplete.`);
  }
  if (scan.skipped_protected > 0) {
    notes.push("Folders that macOS protects, such as Desktop, Documents and Downloads, were not searched.");
  }
  for (const link of scan.skipped_links) {
    notes.push(`${link} is a link and was not followed. Use "Search a folder" to search it.`);
  }
  if (scan.unreadable > 0) {
    notes.push(`Couldn't read ${scan.unreadable} ${scan.unreadable === 1 ? "folder" : "folders"}.`);
  }
  return notes;
}

/** The line above the list: how many, and where the search looked. */
export function scanSummary(scan: LocalRepositoryScan): string {
  const count = scan.repositories.length;
  if (scan.roots.length === 0) return "No folder was searched.";
  const found = count === 0 ? "No repositories" : `${count} ${count === 1 ? "repository" : "repositories"}`;
  return `${found} found, up to ${scan.max_depth} folders deep in ${scan.roots.join(", ")}.`;
}
