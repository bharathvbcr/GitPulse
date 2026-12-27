// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Turns the entries of GitHub's pull request file list into the same parsed
 * files a whole patch gives, so a diff too large to load in one piece keeps its
 * line numbers and comment anchors.
 */

import type { PullRequestFileDiff, PullRequestFileEntry } from "../github/types";
import {
  splitUnifiedPatch,
  type UnifiedFileStatus,
  type UnifiedPatchFile,
  type UnifiedPatchFileState,
} from "./unifiedPatch";

function entryStatus(status: string): UnifiedFileStatus {
  switch (status) {
    case "added":
      return "added";
    case "removed":
      return "deleted";
    case "renamed":
      return "renamed";
    default:
      return "modified";
  }
}

/** A listed file. The counts are GitHub's, so they hold before its lines are loaded. */
export function patchFileFromEntry(entry: PullRequestFileEntry): UnifiedPatchFile {
  return {
    path: entry.filename,
    oldPath: entry.previous_filename,
    status: entryStatus(entry.status),
    additions: entry.additions,
    deletions: entry.deletions,
    binary: false,
    ...(entry.sha ? { sha: entry.sha } : {}),
    // An entry's patch is bare hunks, with no file header.
    hunks: entry.patch ? splitUnifiedPatch(entry.patch).flatMap((part) => part.hunks) : [],
  };
}

/** Adds one page to the list, dropping a file an earlier page already held. */
export function appendPullRequestFiles(
  files: readonly UnifiedPatchFile[],
  states: Readonly<Record<string, UnifiedPatchFileState>>,
  entries: readonly PullRequestFileEntry[],
): { files: UnifiedPatchFile[]; states: Record<string, UnifiedPatchFileState> } {
  const seen = new Set(files.map((file) => file.path));
  const nextFiles = [...files];
  const nextStates = { ...states };
  for (const entry of entries) {
    if (seen.has(entry.filename)) continue;
    seen.add(entry.filename);
    nextFiles.push(patchFileFromEntry(entry));
    if (entry.patch === null) nextStates[entry.filename] = { missing: true };
  }
  return { files: nextFiles, states: nextStates };
}

/** Puts one file's separately loaded diff in its place in the list. */
export function withLoadedFileDiff(
  files: readonly UnifiedPatchFile[],
  loaded: PullRequestFileDiff,
): UnifiedPatchFile[] {
  const parts = splitUnifiedPatch(loaded.patch);
  const binary = parts.some((part) => part.binary);
  return files.map((file) =>
    file.path === loaded.file_path
      ? {
          ...file,
          binary,
          status: binary ? "binary" : file.status,
          hunks: parts.flatMap((part) => part.hunks),
        }
      : file,
  );
}
