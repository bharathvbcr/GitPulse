import { createAsyncGuard } from "../async/guard";
import { searchRepoFiles, type RepoFileSearchResult } from "../files/repoListing";
import { describeError } from "../ui/copy/describeFailure";

export const MAVI_FILE_SEARCH_DELAY_MS = 120;
export const MAVI_FILE_SEARCH_LIMIT = 12;

export interface ComposerFileSearchState {
  readonly files: readonly string[];
  readonly filesLoading: boolean;
  readonly filesError: string | null;
  readonly filesTruncated: boolean;
  readonly catalogTruncated: boolean;
}

export interface ComposerFileSearchRequest {
  readonly repoPath: string;
  readonly query: string;
  readonly priorityPaths?: readonly string[];
  readonly limit?: number;
}

export type ComposerFileSearchFn = (
  repoPath: string,
  query: string,
  options?: { limit?: number; priorityPaths?: readonly string[] },
) => Promise<RepoFileSearchResult>;

export function emptyComposerFileSearch(): ComposerFileSearchState {
  return {
    files: [],
    filesLoading: false,
    filesError: null,
    filesTruncated: false,
    catalogTruncated: false,
  };
}

/**
 * Debounced, single-flight server-side file search for Mavi `@` mentions.
 *
 * Rejections are never swallowed: any backend catalog or search failure sets
 * `filesError` explicitly so `MaviTriggerMenu` renders an error banner with
 * Retry. Stale responses from earlier queries or repositories are discarded.
 */
export function scheduleComposerFileSearch(
  request: ComposerFileSearchRequest,
  publish: (state: ComposerFileSearchState) => void,
  options: {
    search?: ComposerFileSearchFn;
    delayMs?: number;
    previousFiles?: readonly string[];
  } = {},
): () => void {
  const search = options.search ?? searchRepoFiles;
  const delayMs = options.delayMs ?? MAVI_FILE_SEARCH_DELAY_MS;
  const limit = request.limit ?? MAVI_FILE_SEARCH_LIMIT;
  const guard = createAsyncGuard();

  publish({
    files: options.previousFiles ?? [],
    filesLoading: true,
    filesError: null,
    filesTruncated: false,
    catalogTruncated: false,
  });

  const timer = setTimeout(async () => {
    if (!guard.isLive()) return;
    try {
      const response = await search(request.repoPath, request.query, {
        limit,
        priorityPaths: request.priorityPaths,
      });
      if (!guard.isLive()) return;
      publish({
        files: response.files,
        filesLoading: false,
        filesError: null,
        filesTruncated: response.truncated,
        catalogTruncated: response.catalog_truncated,
      });
    } catch (error: unknown) {
      if (!guard.isLive()) return;
      publish({
        files: [],
        filesLoading: false,
        filesError: describeError(error, "mavi:file-search"),
        filesTruncated: false,
        catalogTruncated: false,
      });
    }
  }, delayMs);

  return () => {
    guard.cancel();
    clearTimeout(timer);
  };
}
