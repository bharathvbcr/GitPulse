import type { FileHistoryReport } from "../investigation/types";
import { formatError } from "../ui/formatError";

/**
 * The commits that changed one file, newest first: the read behind Live
 * pulse's "Recent file history" and the open file's History menu.
 *
 * Routed through `cmd_investigate_file_history` (`git log --follow` with a
 * literal pathspec), so paths containing spaces, brackets, or glob characters
 * load cleanly and history follows renames across commits.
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
  /** File path at this commit (may differ from current path across renames). */
  path?: string;
  /** Previous file path before a rename in this commit. */
  previousPath?: string;
  /** Git status code (`A`, `M`, `R100`, …). */
  status?: string;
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

/** Most commits one read will ask for. */
export const MAX_FILE_HISTORY = 50;

export const EMPTY_PATH_REASON = "Select a file to inspect its history.";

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
  if (!path) return { status: "unsupported", reason: EMPTY_PATH_REASON };
  const cap = Math.max(1, Math.min(MAX_FILE_HISTORY, Math.trunc(limit) || 1));
  const offset = Math.max(0, Math.trunc(skip) || 0);
  try {
    const report = await invoke<FileHistoryReport>("cmd_investigate_file_history", {
      repoPath,
      filePath: path,
      options: {
        revision: FILE_HISTORY_REVISION,
        max_commits: cap,
        skip: offset,
        follow: true,
      },
      cancelToken: null,
    });
    const entries = Array.isArray(report?.entries) ? report.entries : [];
    return {
      status: "loaded",
      commits: entries.slice(0, cap).map((entry) => ({
        id: entry.id,
        author: entry.author_name,
        date: entry.timestamp * 1000,
        message: entry.summary,
        path: entry.path,
        previousPath: entry.previous_path,
        status: entry.status,
      })),
      hasMore: entries.length > cap || report?.has_more === true,
      ...(report?.truncated
        ? { truncated: true, truncationReason: report.truncated_reason ?? undefined }
        : {}),
    };
  } catch (error) {
    return { status: "error", message: formatError(error) };
  }
}
