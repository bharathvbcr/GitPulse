import { listRepoFiles, peekRepoListing, type RepoFileListing } from "../files/repoListing";
import { describeError } from "../ui/copy/describeFailure";

export interface ComposerInputDeps {
  listFiles: (repoPath: string, options?: { force?: boolean }) => Promise<RepoFileListing>;
  peekListing: (repoPath: string) => RepoFileListing | null;
}

const defaultDeps: ComposerInputDeps = {
  listFiles: (repoPath, options) => listRepoFiles(repoPath, options),
  peekListing: (repoPath) => peekRepoListing(repoPath),
};

/**
 * Shared `@` file-mention listing state for Mavi composers.
 *
 * Reads go through the canonical `repoListing.ts` owner, surface truncation
 * (`filesTruncated`, `filesTotalCount`), and fail loud (`filesError`) instead
 * of silently swallowing listing rejections.
 */
export function createComposerInput(deps: ComposerInputDeps = defaultDeps) {
  let files = $state<readonly string[]>([]);
  let filesLoading = $state(false);
  let filesError = $state<string | null>(null);
  let filesTruncated = $state(false);
  let filesTotalCount = $state(0);

  let activeRepo = "";
  let loadedRepo = "";
  let generation = 0;

  function applyListing(listing: RepoFileListing) {
    files = listing.files;
    filesTruncated = listing.truncated;
    filesTotalCount = listing.total_count;
    filesError = null;
  }

  function syncRepo(repoPath: string | null | undefined): void {
    const next = repoPath ?? "";
    if (next === activeRepo) return;
    activeRepo = next;
    loadedRepo = "";
    generation += 1;
    filesLoading = false;
    filesError = null;
    if (!next) {
      files = [];
      filesTruncated = false;
      filesTotalCount = 0;
      return;
    }
    const held = deps.peekListing(next);
    if (held) {
      applyListing(held);
    } else {
      files = [];
      filesTruncated = false;
      filesTotalCount = 0;
    }
  }

  async function load(repoPath: string | null | undefined, force: boolean): Promise<void> {
    const path = repoPath ?? "";
    if (!path) return;
    if (path !== activeRepo) {
      syncRepo(path);
    }
    if (!force && loadedRepo === path && !filesError) return;
    if (!force && filesLoading && loadedRepo === path) return;

    const myGen = ++generation;
    loadedRepo = path;
    filesLoading = true;
    filesError = null;

    try {
      const listing = await deps.listFiles(path, { force });
      if (myGen !== generation || activeRepo !== path) return;
      applyListing(listing);
    } catch (error: unknown) {
      if (myGen !== generation || activeRepo !== path) return;
      loadedRepo = "";
      filesError = describeError(error, "mavi:files");
    } finally {
      if (myGen === generation && activeRepo === path) {
        filesLoading = false;
      }
    }
  }

  return {
    get files(): readonly string[] {
      return files;
    },
    get filesLoading(): boolean {
      return filesLoading;
    },
    get filesError(): string | null {
      return filesError;
    },
    get filesTruncated(): boolean {
      return filesTruncated;
    },
    get filesTotalCount(): number {
      return filesTotalCount;
    },
    syncRepo,
    ensureFiles(repoPath: string | null | undefined): Promise<void> {
      return load(repoPath, false);
    },
    retryFiles(repoPath: string | null | undefined): Promise<void> {
      return load(repoPath, true);
    },
  };
}
