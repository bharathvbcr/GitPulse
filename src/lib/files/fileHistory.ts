import type { FileHistoryPage } from "./types";
import { formatError } from "../ui/formatError";

/**
 * The commits that changed one file, newest first: the read behind Live
 * pulse's "Recent file history" and the open file's History menu.
 *
 * Uses `cmd_get_file_history` (`git log --follow --name-status -z` with a
 * literal pathspec), so paths containing spaces, glob metacharacters, or
 * historical renames are all followed cleanly, and each entry carries the
 * path the file had at that commit.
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
  /** The file's path at this commit (may differ from the current path across renames). */
  path: string;
  /** Previous path before a rename/copy in this commit, if applicable. */
  renamedFrom?: string;
}

export type FileHistory =
  | {
      status: "loaded";
      commits: FileHistoryCommit[];
      hasMore: boolean;
      truncated?: boolean;
      truncationReason?: string;
    }
  | { status: "unsupported"; reason: string }
  | { status: "error"; message: string };

/** Where the walk starts: the checked-out history, which is the open file's past. */
export const FILE_HISTORY_REVISION = "HEAD";

/** Most commits one page will ask for. */
export const MAX_FILE_HISTORY_PAGE = 200;

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

/**
 * Reads one page (`skip`, `limit`) of the commits that changed `path`,
 * following renames. `hasMore` says older commits exist past this page so
 * callers can paginate with a Load more control.
 */
export async function loadFileHistory(
  invoke: Invoke,
  repoPath: string,
  path: string,
  limit: number,
  skip = 0,
): Promise<FileHistory> {
  if (!path) {
    return { status: "loaded", commits: [], hasMore: false };
  }
  const cap = Math.max(1, Math.min(MAX_FILE_HISTORY_PAGE, Math.trunc(limit) || 1));
  const offset = Math.max(0, Math.trunc(skip) || 0);
  try {
    const page = await invoke<FileHistoryPage>("cmd_get_file_history", {
      repoPath,
      filePath: path,
      revision: FILE_HISTORY_REVISION,
      skip: offset,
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
        path: entry.path || path,
        ...(entry.renamed_from ? { renamedFrom: entry.renamed_from } : {}),
      })),
      hasMore: entries.length > cap || page?.has_more === true,
      ...(page?.truncated ? { truncated: true, truncationReason: page.truncation_reason } : {}),
    };
  } catch (error) {
    return { status: "error", message: formatError(error) };
  }
}
