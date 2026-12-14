/**
 * Remote GitHub Pull Request `DiffDataSource` adapter.
 *
 * Backed strictly by on-demand Tauri commands (`cmd_github_pr_diff`,
 * `cmd_github_pr_commit_diff`, `cmd_github_pr_file_blobs`) with in-memory
 * caching per PR session and commit OID. Performs zero background polling and
 * never reads or mutates global `repoStore` or `graphStore` selection state.
 */

import { writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { createAsyncGuard, type AsyncGuard } from "../async/guard";
import { shortHash } from "../format";
import { formatError } from "../ui/formatError";
import type { PullRequestDetail, PullRequestDiff, PullRequestFileBlobs } from "../github/types";
import { EMPTY_RAIL, type FileRail, type RailEntry } from "./fileRail";
import {
  splitPatchByFile,
  type DiffCommitEntry,
  type DiffDataSource,
  type DiffDataSourceCapabilities,
  type DiffDataSourceState,
  type DiffImageSide,
  type PatchFileSection,
} from "./dataSource";

export const GITHUB_PR_CAPABILITIES: DiffDataSourceCapabilities = Object.freeze({
  localMutations: false,
  canStage: false,
  canOpenInEditor: false,
  supportsCodeintel: false,
  supportsIgnoreWhitespace: false,
  supportsExpandContext: false,
  supportsTurns: false,
  supportsPopout: false,
  supportsCompare: false,
  supportsWorkingTree: false,
});

export interface GitHubPrDiffSourceOptions {
  repoPath: string;
  number: number;
  detail: PullRequestDetail;
}

export interface GitHubPrDiffSource extends DiffDataSource {
  /** Updates PR metadata (e.g. after a manual PR reload) without mutating local stores. */
  updateDetail(detail: PullRequestDetail): void;
  /** Loads the active diff (whole PR or selected commit) on demand. */
  ensureLoaded(force?: boolean): Promise<void>;
}

interface CachedPatch {
  readonly raw: PullRequestDiff;
  readonly sections: readonly PatchFileSection[];
  readonly rail: FileRail;
}

function buildPrCommits(detail: PullRequestDetail): DiffCommitEntry[] {
  const list = detail.commits ?? [];
  return list.map((c) => ({
    oid: c.oid,
    shortOid: shortHash(c.oid),
    summary: c.message_headline || shortHash(c.oid),
    author: c.author,
    committedDate: c.committed_date,
  }));
}

function buildCachedPatch(diff: PullRequestDiff): CachedPatch {
  const sections = splitPatchByFile(diff.patch);
  const rail: FileRail =
    sections.length > 0
      ? {
          source: "commit",
          entries: sections.map((s) => s.entry),
          truncated: diff.truncated,
          totalCount: 0,
        }
      : EMPTY_RAIL;
  return { raw: diff, sections, rail };
}

/**
 * Creates a `DiffDataSource` for a remote GitHub pull request.
 * All network fetches are strictly on-demand and cached per PR/commit OID.
 */
export function createGitHubPrDiffSource(options: GitHubPrDiffSourceOptions): GitHubPrDiffSource {
  const { repoPath, number } = options;
  let detail = options.detail;
  let commits = buildPrCommits(detail);

  // In-memory session caches (cleared only if head_oid changes for whole-PR diff).
  const patchCache = new Map<string, CachedPatch>();
  const blobCache = new Map<string, { oldSide: DiffImageSide; newSide: DiffImageSide }>();

  let activeCommitId: string | null = null;
  let activeFilePath: string | null = null;
  let inflight: AsyncGuard | null = null;
  let disposed = false;

  function wholePrCacheKey(): string {
    return `pr:${detail.head_oid || detail.head_ref || "head"}`;
  }

  function cacheKeyFor(commitId: string | null): string {
    return commitId ? `commit:${commitId}` : wholePrCacheKey();
  }

  function computeChangeLabel(commitId: string | null): string {
    if (commitId) {
      const found = commits.find((c) => c.oid === commitId);
      return found ? `${found.shortOid} · ${found.summary}` : shortHash(commitId);
    }
    return commits.length > 0
      ? `PR #${number} · All commits (${commits.length})`
      : `PR #${number}`;
  }

  function computeViewedScopeKey(commitId: string | null): string {
    return `pr:${repoPath}:${number}:${commitId ?? (detail.head_oid || "head")}`;
  }

  function computeReviewScopeKey(): string {
    return `pr:${repoPath}:${number}:${detail.head_oid ?? ""}`;
  }

  function buildState(overrides: Partial<DiffDataSourceState> = {}): DiffDataSourceState {
    const cached = patchCache.get(cacheKeyFor(activeCommitId)) ?? null;
    const selectedSection =
      cached && activeFilePath
        ? (cached.sections.find((s) => s.entry.path === activeFilePath) ?? null)
        : null;
    const selectedDiff = selectedSection
      ? selectedSection.patch
      : (cached?.raw.patch ?? "");
    const truncationReason = cached?.raw.truncated
      ? `exceeds the ${Math.round(cached.raw.total_bytes / 1024).toLocaleString()} KB inline patch budget`
      : null;

    return {
      repoPath,
      selectedDiff,
      selectedDiffPending: false,
      selectedDiffError: null,
      selectedDiffTruncated: cached?.raw.truncated ?? false,
      selectedDiffTruncationReason: truncationReason,
      selectedFilePath: selectedSection?.entry.path ?? activeFilePath,
      selectedCommitId: activeCommitId,
      selectedCompareBase: null,
      selectedIsStaged: false,
      selectedIgnoreWhitespace: false,
      selectionKind: "commit",
      rail: cached?.rail ?? EMPTY_RAIL,
      filesError: null,
      changeLabel: computeChangeLabel(activeCommitId),
      comparingLabel: null,
      viewedScopeKey: computeViewedScopeKey(activeCommitId),
      reviewScopeKey: computeReviewScopeKey(),
      commits,
      emptyMergeCommit: false,
      prNumber: number,
      ...overrides,
    };
  }

  const store = writable<DiffDataSourceState>(buildState({ selectedDiffPending: true }));

  function publish(overrides: Partial<DiffDataSourceState> = {}): void {
    if (disposed) return;
    store.set(buildState(overrides));
  }

  async function loadTarget(commitId: string | null, force = false): Promise<void> {
    if (disposed) return;
    activeCommitId = commitId;
    const key = cacheKeyFor(commitId);
    const hit = !force ? patchCache.get(key) : undefined;
    if (hit) {
      inflight?.cancel();
      inflight = null;
      if (
        !activeFilePath ||
        !hit.sections.some((s) => s.entry.path === activeFilePath)
      ) {
        activeFilePath = hit.sections[0]?.entry.path ?? null;
      }
      publish({ selectedDiffPending: false, selectedDiffError: null });
      return;
    }

    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    publish({ selectedDiffPending: true, selectedDiffError: null });

    try {
      const diff = commitId
        ? await invoke<PullRequestDiff>("cmd_github_pr_commit_diff", {
            repoPath,
            number,
            commitOid: commitId,
          })
        : await invoke<PullRequestDiff>("cmd_github_pr_diff", {
            repoPath,
            number,
          });
      if (!guard.isLive() || disposed) return;
      const built = buildCachedPatch(diff);
      patchCache.set(key, built);
      if (
        !activeFilePath ||
        !built.sections.some((s) => s.entry.path === activeFilePath)
      ) {
        activeFilePath = built.sections[0]?.entry.path ?? null;
      }
      publish({ selectedDiffPending: false, selectedDiffError: null });
    } catch (err) {
      if (!guard.isLive() || disposed) return;
      publish({
        selectedDiffPending: false,
        selectedDiffError: formatError(err),
      });
    }
  }

  function resolveBlobRefs(commitId: string | null): { baseRef: string; headRef: string } {
    if (commitId) {
      const idx = commits.findIndex((c) => c.oid === commitId);
      const baseRef =
        idx > 0
          ? commits[idx - 1].oid
          : (detail.base_oid || detail.base_ref || `${commitId}^`);
      return { baseRef, headRef: commitId };
    }
    return {
      baseRef: detail.base_oid || detail.base_ref,
      headRef: detail.head_oid || detail.head_ref,
    };
  }

  return {
    kind: "github-pr",
    capabilities: GITHUB_PR_CAPABILITIES,
    state: { subscribe: store.subscribe } as Readable<DiffDataSourceState>,

    updateDetail(next: PullRequestDetail): void {
      const headChanged = next.head_oid !== detail.head_oid;
      detail = next;
      commits = buildPrCommits(detail);
      if (headChanged && activeCommitId === null) {
        void loadTarget(null, false);
      } else {
        publish();
      }
    },

    async ensureLoaded(force = false): Promise<void> {
      await loadTarget(activeCommitId, force);
    },

    openRailEntry(entry: RailEntry): void {
      activeFilePath = entry.path;
      publish();
    },

    async selectCommit(commitId: string | null): Promise<void> {
      if (commitId === activeCommitId && patchCache.has(cacheKeyFor(commitId))) {
        publish();
        return;
      }
      activeFilePath = null;
      await loadTarget(commitId, false);
    },

    async retryDiff(): Promise<void> {
      await loadTarget(activeCommitId, true);
    },

    async loadImageBlobs(
      filePath: string,
      commitId: string | null,
      _baseId: string | null,
    ): Promise<{ oldSide: DiffImageSide; newSide: DiffImageSide }> {
      const { baseRef, headRef } = resolveBlobRefs(commitId);
      const cacheKey = `${filePath}\u0000${baseRef}\u0000${headRef}`;
      const cached = blobCache.get(cacheKey);
      if (cached) return cached;

      try {
        const res = await invoke<PullRequestFileBlobs>("cmd_github_pr_file_blobs", {
          repoPath,
          number,
          filePath,
          baseRef,
          headRef,
        });
        const resolved = {
          oldSide: {
            blob: res.old_blob ?? null,
            path: filePath,
            readError: res.old_error ?? null,
          },
          newSide: {
            blob: res.new_blob ?? null,
            path: filePath,
            readError: res.new_error ?? null,
          },
        };
        // Cache successful fetches (including clean 404 absences); do not
        // permanently cache transient transport errors so Retry can re-fetch.
        if (!resolved.oldSide.readError && !resolved.newSide.readError) {
          blobCache.set(cacheKey, resolved);
        }
        return resolved;
      } catch (err) {
        const msg = formatError(err);
        return {
          oldSide: { blob: null, path: filePath, readError: msg },
          newSide: { blob: null, path: filePath, readError: msg },
        };
      }
    },

    dispose(): void {
      disposed = true;
      inflight?.cancel();
      inflight = null;
    },
  };
}
