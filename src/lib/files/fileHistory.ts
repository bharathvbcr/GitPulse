import type { CommitGraphPayload } from "../stores/graphStore";
import { buildPathToken } from "../graph/filterQuery";
import { formatError } from "../ui/formatError";

/**
 * The commits that changed one file, newest first: the read behind Live
 * pulse's "Recent file history" and the open file's History menu.
 *
 * It is the commit graph limited to the file (`path:"..." follow:true` in the
 * graph query), walked from HEAD. Without a revision the graph walks HEAD plus
 * every branch, remote branch and tag (`graph/ref_scope.rs`), which listed
 * commits from branches that were never merged here as this file's past.
 * The backend quotes paths safely, hands the path to `git log` as a literal
 * pathspec with `--follow`, and returns each commit's historical path when the
 * file was renamed.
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
  /** File path at this commit when `--follow` crossed a rename. */
  pathAtCommit?: string;
}

export type FileHistory =
  | { status: "loaded"; commits: FileHistoryCommit[]; hasMore: boolean }
  | { status: "error"; message: string };

/** Where the walk starts: the checked-out history, which is the open file's past. */
export const FILE_HISTORY_REVISION = "HEAD";

/** Most commits one read will ask for. */
export const MAX_FILE_HISTORY = 50;

/** The graph query for `path`'s rename-following history, or null when `path` is empty. */
export function fileHistoryQuery(path: string): string | null {
  if (!path) return null;
  return `${buildPathToken(path)} follow:true`;
}

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

/**
 * Reads up to `limit` commits that changed `path`, starting after `skip`
 * commits. `hasMore` says the backend found older ones past the limit, so a
 * caller can paginate or jump to History.
 */
export async function loadFileHistory(
  invoke: Invoke,
  repoPath: string,
  path: string,
  limit: number,
  skip = 0,
): Promise<FileHistory> {
  const query = fileHistoryQuery(path);
  if (query === null) return { status: "loaded", commits: [], hasMore: false };
  const cap = Math.max(1, Math.min(MAX_FILE_HISTORY, Math.trunc(limit) || 1));
  const offset = Math.max(0, Math.trunc(skip) || 0);
  try {
    const graph = await invoke<CommitGraphPayload>("cmd_get_commit_graph", {
      repoPath,
      maxCommits: cap,
      query,
      revision: FILE_HISTORY_REVISION,
      skip: offset,
    });
    const rows = Array.isArray(graph?.rows) ? graph.rows : [];
    return {
      status: "loaded",
      commits: rows.slice(0, cap).map((row) => ({
        id: row.id,
        author: row.author_name,
        date: row.timestamp * 1000,
        message: row.summary,
        ...(row.path_at_commit ? { pathAtCommit: row.path_at_commit } : {}),
      })),
      hasMore: rows.length > cap || graph?.has_more === true,
    };
  } catch (error) {
    return { status: "error", message: formatError(error) };
  }
}
