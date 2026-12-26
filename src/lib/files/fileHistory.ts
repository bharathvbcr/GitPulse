// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { FileHistoryPage } from "./types";
import { formatError } from "../ui/formatError";

/**
 * The commits that changed one file, newest first: the read behind Live
 * pulse's "Recent file history" and the open file's History menu.
 *
 * It is read from HEAD, the checked-out history, which is the open file's
 * past: a walk of every branch lists commits that were never merged here. It
 * follows the file back through its renames, so a commit's `path` is the name
 * the file had then. The backend hands the path to `git log` as a literal
 * pathspec, so spaces, `[`, `*` and `?` in a file name match only themselves.
 *
 * A failed read is `error`, never an empty list: "no commits touch this file"
 * and "the history could not be read" must not look the same.
 */
export interface FileHistoryCommit {
  id: string;
  author: string;
  /** Commit time in milliseconds. */
  date: number;
  message: string;
  /** The file's path in this commit. */
  path: string;
  /** The name this commit renamed the file from, or null. */
  renamedFrom: string | null;
}

export type FileHistory =
  | { status: "loaded"; commits: FileHistoryCommit[]; hasMore: boolean }
  | { status: "error"; message: string };

/** Most commits one read will ask for. */
export const MAX_FILE_HISTORY = 50;

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

/**
 * Reads up to `limit` of the newest commits that changed `path`. `hasMore`
 * says the backend found older ones past the limit, so a caller can say the
 * list is the newest N rather than all of them.
 */
export async function loadFileHistory(
  invoke: Invoke,
  repoPath: string,
  path: string,
  limit: number,
): Promise<FileHistory> {
  const cap = Math.max(1, Math.min(MAX_FILE_HISTORY, Math.trunc(limit) || 1));
  try {
    const page = await invoke<FileHistoryPage>("cmd_get_file_history", {
      repoPath,
      filePath: path,
      limit: cap,
    });
    const entries = Array.isArray(page?.entries) ? page.entries : [];
    return {
      status: "loaded",
      commits: entries.slice(0, cap).map((entry) => ({
        id: entry.id,
        author: entry.author_name,
        date: entry.timestamp * 1000,
        message: entry.summary,
        path: entry.path,
        renamedFrom: entry.renamed_from ?? null,
      })),
      hasMore: entries.length > cap || page?.has_more === true,
    };
  } catch (error) {
    return { status: "error", message: formatError(error) };
  }
}
