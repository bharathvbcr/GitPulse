/**
 * Local repository `DiffDataSource` adapter wrapping `repoStore`, `graphStore`,
 * and local Tauri diff commands so `HistoryView.svelte` and `PopoutShell.svelte`
 * preserve full local diff review behavior.
 */

import { derived, get } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { FileBlob } from "../files/types";
import { repoStore } from "../stores/repoStore";
import { graphStore } from "../stores/graphStore";
import { buildFileRail, type RailEntry } from "./fileRail";
import { commitLabel, compareLabel } from "./historyRail";
import { shortHash } from "../format";
import { formatError } from "../ui/formatError";
import type {
  DiffDataSource,
  DiffDataSourceCapabilities,
  DiffDataSourceState,
  DiffImageSide,
} from "./dataSource";

export const LOCAL_REPO_CAPABILITIES: DiffDataSourceCapabilities = Object.freeze({
  localMutations: true,
  canStage: true,
  canOpenInEditor: true,
  supportsCodeintel: true,
  supportsIgnoreWhitespace: true,
  supportsExpandContext: true,
  supportsTurns: true,
  supportsPopout: true,
  supportsCompare: true,
  supportsWorkingTree: true,
});

async function readLocalImageSide(
  repoPath: string,
  filePath: string,
  commitId: string | null,
): Promise<DiffImageSide> {
  try {
    const blob = await invoke<FileBlob>("cmd_get_file_blob", {
      repoPath,
      filePath,
      commitId,
      withDigest: false,
    });
    return { blob: blob ?? null, path: filePath, readError: null };
  } catch (err) {
    return { blob: null, path: filePath, readError: formatError(err) };
  }
}

/** Creates a `DiffDataSource` backed by the active local repository stores. */
export function createLocalRepoDiffSource(): DiffDataSource {
  const state = derived<[typeof repoStore, typeof graphStore], DiffDataSourceState>(
    [repoStore, graphStore],
    ([$repo, $graph]) => {
      const compareBase = $repo.selectionKind === "compare" ? $repo.selectedCompareBase : null;
      const commitId = $repo.selectedCommitId;
      const details = $graph.selectedCommitDetails;
      const commitFiles =
        commitId && compareBase === null && details?.id === commitId
          ? details.changed_files
          : null;
      const rail = buildFileRail({
        selectionKind: $repo.selectionKind,
        commitFiles,
        commitFilesTruncated: details?.files_list_truncated === true,
        commitFilesTotal: details?.files_total_count ?? 0,
        statuses: $repo.statuses,
      });

      let changeLabel = "Uncommitted changes";
      if (!commitId) {
        if ($repo.selectionKind === "range" && $repo.selectedFilePath) {
          changeLabel = `Range ${$repo.selectedFilePath}`;
        }
      } else {
        const row = $graph.rows.find((r) => r.id === commitId || r.id.startsWith(commitId));
        if (row) changeLabel = commitLabel(row.summary);
        else if (details?.id === commitId) changeLabel = commitLabel(details.summary);
        else changeLabel = shortHash(commitId);
      }

      const selectedGraphRow = commitId
        ? ($graph.rows.find((row) => row.id === commitId) ??
          ($graph.selectedCommit?.id === commitId ? $graph.selectedCommit : null))
        : null;

      return {
        repoPath: $repo.currentPath,
        selectedDiff: $repo.selectedDiff,
        selectedDiffPending: $repo.selectedDiffPending,
        selectedDiffError: $repo.selectedDiffError,
        selectedDiffTruncated: $repo.selectedDiffTruncated,
        selectedDiffTruncationReason: $repo.selectedDiffTruncationReason,
        selectedFilePath: $repo.selectedFilePath,
        selectedCommitId: commitId,
        selectedCompareBase: compareBase,
        selectedIsStaged: $repo.selectedIsStaged,
        selectedIgnoreWhitespace: $repo.selectedIgnoreWhitespace,
        selectionKind: $repo.selectionKind,
        rail,
        filesError: null,
        changeLabel,
        comparingLabel: compareBase !== null && commitId ? compareLabel(compareBase, commitId) : null,
        viewedScopeKey: `${$repo.currentPath ?? ""}\u0000${commitId ?? ""}\u0000${compareBase ?? ""}\u0000${$repo.selectedIsStaged ? "1" : "0"}`,
        reviewScopeKey: `diff:${$repo.currentPath ?? ""}\u0000${commitId ?? ""}\u0000${compareBase ?? ""}`,
        commits: [],
        emptyMergeCommit: commitId !== null && compareBase === null && selectedGraphRow?.is_merge === true,
        prNumber: null,
      };
    },
  );

  return {
    kind: "local",
    capabilities: LOCAL_REPO_CAPABILITIES,
    state,
    openRailEntry(entry: RailEntry): void {
      const $repo = get(repoStore);
      const commitId = $repo.selectedCommitId;
      const compareBase = $repo.selectionKind === "compare" ? $repo.selectedCompareBase : null;
      if ($repo.selectionKind === "compare" && commitId && compareBase) {
        void repoStore.selectCompareFileDiff(compareBase, commitId, entry.path);
        return;
      }
      if ($repo.selectionKind === "commit" && commitId) {
        void repoStore.selectCommitFileDiff(commitId, entry.path);
        return;
      }
      void repoStore.selectFileDiff(entry.path, entry.isStaged);
    },
    selectCommit(commitId: string | null): void {
      if (!commitId) {
        void repoStore.previewUncommitted();
        return;
      }
      void repoStore.selectCommitDiff(commitId);
    },
    retryDiff(): void {
      const {
        selectedCommitId: commitId,
        selectedCompareBase: base,
        selectedFilePath: path,
        selectedIsStaged: staged,
        selectionKind,
      } = get(repoStore);
      if (selectionKind === "range" && path) {
        const [from, to] = path.split("...");
        if (from && to) void repoStore.selectRangeDiff(from, to);
      } else if (selectionKind === "compare" && base && commitId) {
        if (path) void repoStore.selectCompareFileDiff(base, commitId, path);
        else void repoStore.selectCompareDiff(base, commitId);
      } else if (commitId && path) void repoStore.selectCommitFileDiff(commitId, path);
      else if (commitId) void repoStore.selectCommitDiff(commitId);
      else if (path) void repoStore.selectFileDiff(path, staged);
    },
    setIgnoreWhitespace(ignore: boolean): void {
      repoStore.setIgnoreWhitespace(ignore);
    },
    async loadImageBlobs(filePath: string, commitId: string | null, baseId: string | null) {
      const repoPath = get(repoStore).currentPath;
      if (!repoPath) {
        return {
          oldSide: { blob: null, path: filePath, readError: null },
          newSide: { blob: null, path: filePath, readError: null },
        };
      }
      const previousRev = baseId ?? (commitId ? `${commitId}^` : "HEAD");
      const [newSide, oldSide] = await Promise.all([
        readLocalImageSide(repoPath, filePath, commitId),
        readLocalImageSide(repoPath, filePath, previousRev),
      ]);
      return { oldSide, newSide };
    },
    dispose(): void {},
  };
}
