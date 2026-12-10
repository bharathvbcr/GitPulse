/**
 * Stateful, incremental file-tree pipeline engine.
 *
 * Runs identically inside the dedicated Web Worker (`fileTree.worker.ts`) and
 * in the synchronous fallback path when `Worker` is unavailable (Node/Vitest).
 *
 * Key optimizations over the naive per-tick synchronous pipeline:
 * 1. Owns a cached membership `Set<string>` over `baseFiles` built once per
 *    repository listing, avoiding O(N) `new Set(listed)` on every status poll.
 * 2. Tracks `extraPathsKey` so status polls that do not alter the set of
 *    out-of-listing status paths preserve `listedPaths` identity and skip
 *    `buildFileTree` entirely when unfiltered.
 * 3. Uses partitioned O(N + K log K) sorting for `status` and `churn` modes
 *    while preserving bit-for-bit identical order to full stable sorting.
 */

import {
  emptyFileQuery,
  filterPathsByFileQuery,
  parseFileQuery,
  type FileQuery,
  type FileStatusScope,
} from "./fileQuery";
import { statusMatchesScope } from "./fileStatus";
import {
  buildFileTree,
  fileTreeBuildCount,
  flattenFileTree,
  type FileRow,
  type FileTree,
} from "./fileTree";
import {
  encodeCompactFileRows,
  type CompactFileRowsPayload,
  type FileTreePatch,
  type SortOrder,
  type StatusFilter,
  type WorkerStatusEntry,
} from "./fileTreeProtocol";

export interface FileTreePipelineResult {
  rows: CompactFileRowsPayload;
  listedCount: number;
  filteredCount: number;
  filterTruncated: boolean;
  allCollapsed: boolean;
  availableExts: string[];
  buildsPerformed: number;
}

function computeAvailableExts(files: readonly string[]): string[] {
  const counts = new Map<string, number>();
  for (let i = 0; i < files.length; i += 1) {
    const file = files[i];
    const dot = file.lastIndexOf(".");
    if (dot > 0 && dot < file.length - 1) {
      const ext = file.slice(dot).toLowerCase();
      counts.set(ext, (counts.get(ext) ?? 0) + 1);
    }
  }
  return Array.from(counts.entries())
    .filter(([, count]) => count >= 2)
    .sort((a, b) => b[1] - a[1])
    .slice(0, 8)
    .map(([ext]) => ext);
}

function effectiveStatusScope(
  queryStatus: FileStatusScope,
  statusFilter: StatusFilter,
): FileStatusScope {
  if (queryStatus !== "all") return queryStatus;
  if (statusFilter === "conflicted") return "conflict";
  if (statusFilter === "modified") return "modified";
  return statusFilter;
}

/**
 * Partitioned O(N + K log K) status sort that preserves exact stable-sort
 * equivalence with `sA.localeCompare(sB)` where missing status defaults to `"zz"`.
 */
function sortFileRowsByStatus(
  fileRows: readonly FileRow[],
  statusMap: ReadonlyMap<string, WorkerStatusEntry>,
): FileRow[] {
  if (statusMap.size === 0) return fileRows.slice();

  const before: FileRow[] = [];
  const equal: FileRow[] = [];
  const after: FileRow[] = [];

  for (let i = 0; i < fileRows.length; i += 1) {
    const row = fileRows[i];
    const code = statusMap.get(row.path)?.status_code || "";
    if (!code) {
      equal.push(row);
      continue;
    }
    const cmp = code.localeCompare("zz");
    if (cmp < 0) before.push(row);
    else if (cmp > 0) after.push(row);
    else equal.push(row);
  }

  if (before.length > 1) {
    before.sort((a, b) => {
      const sA = statusMap.get(a.path)?.status_code || "zz";
      const sB = statusMap.get(b.path)?.status_code || "zz";
      return sA.localeCompare(sB);
    });
  }
  if (after.length > 1) {
    after.sort((a, b) => {
      const sA = statusMap.get(a.path)?.status_code || "zz";
      const sB = statusMap.get(b.path)?.status_code || "zz";
      return sA.localeCompare(sB);
    });
  }

  return before.concat(equal, after);
}

/**
 * Partitioned O(N + K log K) churn sort that preserves exact stable-sort
 * equivalence with `chB - chA` where clean files have churn 0.
 */
function sortFileRowsByChurn(
  fileRows: readonly FileRow[],
  statusMap: ReadonlyMap<string, WorkerStatusEntry>,
): FileRow[] {
  if (statusMap.size === 0) return fileRows.slice();

  const positive: FileRow[] = [];
  const zero: FileRow[] = [];
  const negative: FileRow[] = [];

  for (let i = 0; i < fileRows.length; i += 1) {
    const row = fileRows[i];
    const st = statusMap.get(row.path);
    const churn = (st?.additions || 0) + (st?.deletions || 0);
    if (churn > 0) positive.push(row);
    else if (churn < 0) negative.push(row);
    else zero.push(row);
  }

  const byChurnDesc = (a: FileRow, b: FileRow): number => {
    const stA = statusMap.get(a.path);
    const stB = statusMap.get(b.path);
    const chA = (stA?.additions || 0) + (stA?.deletions || 0);
    const chB = (stB?.additions || 0) + (stB?.deletions || 0);
    return chB - chA;
  };

  if (positive.length > 1) positive.sort(byChurnDesc);
  if (negative.length > 1) negative.sort(byChurnDesc);

  return positive.concat(zero, negative);
}

export class FileTreePipeline {
  private baseFiles: readonly string[] = [];
  private baseFilesSet: Set<string> = new Set();
  private availableExts: string[] = [];

  private statuses: readonly WorkerStatusEntry[] = [];
  private statusMap: Map<string, WorkerStatusEntry> = new Map();
  private extraPathsKey = "";

  private rawQuery = "";
  private repoRoot: string | null = null;
  private parsedQuery: FileQuery = emptyFileQuery();
  private statusFilter: StatusFilter = "all";
  private selectedExt: string | null = null;
  private collapsed: Record<string, boolean> = {};
  private sortOrder: SortOrder = "name-asc";

  private listedPaths: readonly string[] = [];
  private filteredPaths: readonly string[] = [];
  private filterTruncated = false;
  private tree: FileTree = { dirs: [], files: [] };
  private flattenedRows: FileRow[] = [];
  private finalRows: FileRow[] = [];
  private allCollapsed = false;

  private listedDirty = true;
  private filterDirty = true;
  private treeDirty = true;
  private flattenDirty = true;
  private sortDirty = true;

  private readonly filterMaxMillis?: number;
  private filterClockStepMs = 0;

  constructor(options: { filterMaxMillis?: number } = {}) {
    this.filterMaxMillis = options.filterMaxMillis;
  }

  private isFiltering(): boolean {
    return (
      this.rawQuery.trim().length > 0 ||
      this.statusFilter !== "all" ||
      this.selectedExt !== null
    );
  }

  private rebuildListedPaths(): boolean {
    const prevListed = this.listedPaths;
    const prevExtraKey = this.extraPathsKey;

    if (this.statuses.length === 0) {
      this.extraPathsKey = "";
      this.listedPaths = this.baseFiles;
      return this.listedPaths !== prevListed || prevExtraKey !== "";
    }

    const extra: string[] = [];
    let extraSeen: Set<string> | null = null;
    for (let i = 0; i < this.statuses.length; i += 1) {
      const p = this.statuses[i].path;
      if (this.baseFilesSet.has(p)) continue;
      if (extraSeen === null) extraSeen = new Set();
      if (extraSeen.has(p)) continue;
      extraSeen.add(p);
      extra.push(p);
    }

    if (extra.length === 0) {
      this.extraPathsKey = "";
      this.listedPaths = this.baseFiles;
      return this.listedPaths !== prevListed || prevExtraKey !== "";
    }

    const nextExtraKey = extra.join("\0");
    if (nextExtraKey === prevExtraKey && prevListed !== this.baseFiles) {
      // Same baseFiles and exact same extra status paths: keep listedPaths identity.
      return false;
    }

    this.extraPathsKey = nextExtraKey;
    this.listedPaths = this.baseFiles.concat(extra);
    return true;
  }

  applyPatch(patch: FileTreePatch): FileTreePipelineResult {
    const buildsBefore = fileTreeBuildCount();

    if (patch.files !== undefined) {
      this.baseFiles = patch.files;
      this.baseFilesSet = new Set(patch.files);
      this.availableExts = computeAvailableExts(patch.files);
      this.extraPathsKey = "";
      // Force listedPaths to refresh against the new baseFiles.
      this.listedPaths = [];
      this.listedDirty = true;
    }

    let statusesChanged = false;
    if (patch.statuses !== undefined) {
      this.statuses = patch.statuses;
      const nextMap = new Map<string, WorkerStatusEntry>();
      for (let i = 0; i < patch.statuses.length; i += 1) {
        const st = patch.statuses[i];
        nextMap.set(st.path, st);
      }
      this.statusMap = nextMap;
      statusesChanged = true;
      this.listedDirty = true;
    }

    if (patch.filterClockStepMs !== undefined) {
      this.filterClockStepMs = patch.filterClockStepMs;
    }

    const wasFiltering = this.isFiltering();

    if (patch.query !== undefined) {
      this.rawQuery = patch.query.raw;
      this.repoRoot = patch.query.repoRoot;
      this.parsedQuery = parseFileQuery(this.rawQuery, this.repoRoot);
      this.filterDirty = true;
    }

    if (patch.statusFilter !== undefined) {
      this.statusFilter = patch.statusFilter;
      this.filterDirty = true;
    }

    if (patch.selectedExt !== undefined) {
      this.selectedExt = patch.selectedExt;
      this.filterDirty = true;
    }

    if (patch.collapsed !== undefined) {
      this.collapsed = patch.collapsed;
      this.flattenDirty = true;
    }

    if (patch.sortOrder !== undefined) {
      this.sortOrder = patch.sortOrder;
      this.sortDirty = true;
    }

    const nowFiltering = this.isFiltering();
    if (wasFiltering !== nowFiltering) {
      this.flattenDirty = true;
    }

    if (this.listedDirty) {
      const changed = this.rebuildListedPaths();
      this.listedDirty = false;
      if (changed) {
        this.filterDirty = true;
      }
    }

    const scope = effectiveStatusScope(this.parsedQuery.status, this.statusFilter);
    if (statusesChanged) {
      if (scope !== "all") {
        this.filterDirty = true;
      }
      if (this.sortOrder === "status" || this.sortOrder === "churn") {
        this.sortDirty = true;
      }
    }

    if (this.filterDirty) {
      const prevFiltered = this.filteredPaths;
      const step = this.filterClockStepMs;
      let syntheticClock = 0;
      const filterOpts: { maxMillis?: number; now?: () => number } = {};
      if (this.filterMaxMillis !== undefined) filterOpts.maxMillis = this.filterMaxMillis;
      if (step > 0) filterOpts.now = () => (syntheticClock += step);
      const scanned = filterPathsByFileQuery(
        this.listedPaths,
        this.parsedQuery,
        filterOpts,
      );
      let result = scanned.paths;

      if (scope !== "all") {
        result = result.filter((p) => statusMatchesScope(this.statusMap.get(p), scope));
      }

      const ext = this.selectedExt ?? this.parsedQuery.ext;
      if (ext) {
        result = result.filter((p) => p.toLowerCase().endsWith(ext));
      }

      this.filteredPaths = result;
      this.filterTruncated = scanned.truncated;
      this.filterDirty = false;

      if (result !== prevFiltered || (result.length === 0 && prevFiltered.length === 0 && this.treeDirty)) {
        this.treeDirty = true;
      }
    }

    if (this.treeDirty) {
      this.tree = buildFileTree(this.filteredPaths);
      this.treeDirty = false;
      this.flattenDirty = true;
    }

    if (this.flattenDirty) {
      const filtering = nowFiltering;
      const collapsed = this.collapsed;
      this.flattenedRows = flattenFileTree(this.tree, (dirPath) =>
        filtering ? false : collapsed[dirPath] === true,
      );
      this.flattenDirty = false;
      this.sortDirty = true;
    }

    if (this.sortDirty) {
      if (this.sortOrder === "name-asc") {
        this.finalRows = this.flattenedRows;
      } else {
        const fileRows: FileRow[] = [];
        for (let i = 0; i < this.flattenedRows.length; i += 1) {
          const row = this.flattenedRows[i];
          if (row.kind === "file") {
            fileRows.push(row.depth === 0 ? row : { ...row, depth: 0 });
          }
        }
        if (this.sortOrder === "name-desc") {
          this.finalRows = fileRows.reverse();
        } else if (this.sortOrder === "status") {
          this.finalRows = sortFileRowsByStatus(fileRows, this.statusMap);
        } else {
          this.finalRows = sortFileRowsByChurn(fileRows, this.statusMap);
        }
      }

      let dirCount = 0;
      let allDirsCollapsed = true;
      for (let i = 0; i < this.finalRows.length; i += 1) {
        const row = this.finalRows[i];
        if (row.kind === "dir") {
          dirCount += 1;
          if (this.collapsed[row.path] !== true) {
            allDirsCollapsed = false;
            break;
          }
        }
      }
      this.allCollapsed = dirCount > 0 && allDirsCollapsed;
      this.sortDirty = false;
    }

    const buildsPerformed = fileTreeBuildCount() - buildsBefore;
    const compactRows = encodeCompactFileRows(this.finalRows);

    return {
      rows: compactRows,
      listedCount: this.listedPaths.length,
      filteredCount: this.filteredPaths.length,
      filterTruncated: this.filterTruncated,
      allCollapsed: this.allCollapsed,
      availableExts: this.availableExts,
      buildsPerformed,
    };
  }
}
