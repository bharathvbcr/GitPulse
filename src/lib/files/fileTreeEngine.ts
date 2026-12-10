/**
 * Pure TypeScript engine backing the dedicated file-tree Web Worker.
 *
 * Owns repository path arrays, incremental extension frequency counts,
 * `filterPathsByFileQuery`, `buildFileTree`, pre-sorted `flattenFileTree`,
 * flat sort modes, and viewport window slicing. Kept DOM/Worker-free so the
 * full 250k-file contract is unit-testable in Node/Vitest without a browser.
 */

import { filterRepoFiles } from "../mavi/composerTriggers";
import { filterPathsByFileQuery, parseFileQuery } from "./fileQuery";
import {
  mergeListedAndStatusPaths,
  statusMatchesScope,
  type StatusLike,
} from "./fileStatus";
import { buildFileTree, flattenFileTree, type FileRow, type FileTree } from "./fileTree";

export type TreeSortOrder = "name-asc" | "name-desc" | "status" | "churn";
export type TreeStatusFilter = "all" | "modified" | "staged" | "untracked" | "conflicted";

export interface WorkerStatusEntry extends StatusLike {
  path: string;
  additions?: number;
  deletions?: number;
}

export interface TreeQueryRequest {
  viewId: string;
  generation: number;
  repoPath: string;
  queryText: string;
  effectiveRepoPath: string | null;
  statusFilter: TreeStatusFilter;
  selectedExt: string | null;
  sortOrder: TreeSortOrder;
  collapsed: Record<string, boolean>;
  statuses: readonly WorkerStatusEntry[];
  windowStart: number;
  windowEnd: number;
}

export interface TreeQueryResponse {
  generation: number;
  windowStart: number;
  rows: FileRow[];
  totalRows: number;
  filteredFileCount: number;
  listedFileCount: number;
  filterTruncated: boolean;
  availableExts: string[];
  allCollapsed: boolean;
  queryError: string | null;
  /** True while the repository is still receiving streamed IPC batches. */
  streaming: boolean;
}

export interface TreeWindowRequest {
  viewId: string;
  generation: number;
  windowStart: number;
  windowEnd: number;
}

export interface TreeWindowResponse {
  generation: number;
  windowStart: number;
  rows: FileRow[];
  totalRows: number;
}

export interface TreeLocateRequest {
  viewId: string;
  path: string;
}

export interface TreeLookupRequest {
  repoPath: string;
  relativePath: string;
  caseInsensitive: boolean;
  statusPaths: readonly string[];
}

export interface TreeSingleMatchRequest {
  repoPath: string;
  queryText: string;
  effectiveRepoPath: string | null;
  statusPaths: readonly string[];
}

export interface PathSearchRequest {
  repoPath: string;
  query: string;
  priorityPaths?: readonly string[];
  limit?: number;
}

interface RepoIndex {
  paths: string[];
  extCounts: Map<string, number>;
  availableExts: string[];
  complete: boolean;
  version: number;
}

interface ViewCache {
  filterSignature: string;
  tree: FileTree;
  filteredFileCount: number;
  listedFileCount: number;
  filterTruncated: boolean;
  queryError: string | null;
  flattenSignature: string;
  rows: FileRow[];
  allCollapsed: boolean;
}

function topExtensions(counts: Map<string, number>): string[] {
  return Array.from(counts.entries())
    .filter(([, count]) => count >= 2)
    .sort((a, b) => b[1] - a[1])
    .slice(0, 8)
    .map(([ext]) => ext);
}

function countExtensionsInto(counts: Map<string, number>, paths: readonly string[]): void {
  for (let i = 0; i < paths.length; i += 1) {
    const file = paths[i];
    const dot = file.lastIndexOf(".");
    if (dot > 0 && dot < file.length - 1) {
      const ext = file.slice(dot).toLowerCase();
      counts.set(ext, (counts.get(ext) ?? 0) + 1);
    }
  }
}

function collapsedSignature(collapsed: Record<string, boolean>): string {
  const keys: string[] = [];
  for (const key in collapsed) {
    if (collapsed[key] === true) keys.push(key);
  }
  keys.sort();
  return keys.join("\u0000");
}

function statusSignature(statuses: readonly WorkerStatusEntry[]): string {
  if (statuses.length === 0) return "";
  let sig = "";
  for (let i = 0; i < statuses.length; i += 1) {
    const s = statuses[i];
    sig += `${s.path}\u0001${s.status_code ?? ""}\u0001${s.additions ?? 0}\u0001${s.deletions ?? 0}\u0000`;
  }
  return sig;
}

export class FileTreeWorkerEngine {
  private readonly repos = new Map<string, RepoIndex>();
  private readonly views = new Map<string, ViewCache>();

  /** Begins a new streaming load for `repoPath`, replacing any prior index. */
  loadStart(repoPath: string): void {
    const prev = this.repos.get(repoPath);
    const nextVersion = (prev?.version ?? 0) + 1;
    this.repos.set(repoPath, {
      paths: [],
      extCounts: new Map(),
      availableExts: [],
      complete: false,
      version: nextVersion,
    });
  }

  /** Appends one streamed batch of sorted paths to `repoPath`'s index. */
  loadBatch(
    repoPath: string,
    paths: readonly string[],
    done: boolean,
  ): { totalFiles: number; availableExts: string[]; done: boolean } {
    let index = this.repos.get(repoPath);
    if (!index) {
      index = {
        paths: [],
        extCounts: new Map(),
        availableExts: [],
        complete: false,
        version: 1,
      };
      this.repos.set(repoPath, index);
    }
    if (paths.length > 0) {
      for (let i = 0; i < paths.length; i += 1) {
        index.paths.push(paths[i]);
      }
      countExtensionsInto(index.extCounts, paths);
      index.availableExts = topExtensions(index.extCounts);
    }
    index.complete = done;
    index.version += 1;
    return {
      totalFiles: index.paths.length,
      availableExts: index.availableExts,
      done: index.complete,
    };
  }

  /** Replaces `repoPath`'s index in one shot (folder browse or non-streaming fallback). */
  setPaths(
    repoPath: string,
    paths: readonly string[],
  ): { totalFiles: number; availableExts: string[] } {
    const prev = this.repos.get(repoPath);
    const extCounts = new Map<string, number>();
    countExtensionsInto(extCounts, paths);
    const availableExts = topExtensions(extCounts);
    this.repos.set(repoPath, {
      paths: [...paths],
      extCounts,
      availableExts,
      complete: true,
      version: (prev?.version ?? 0) + 1,
    });
    return { totalFiles: paths.length, availableExts };
  }

  hasRepo(repoPath: string): boolean {
    return this.repos.has(repoPath);
  }

  getRepoPaths(repoPath: string): readonly string[] | null {
    return this.repos.get(repoPath)?.paths ?? null;
  }

  /** Drops one repository's index, or all indexes when `repoPath` is omitted. */
  invalidate(repoPath?: string): void {
    if (repoPath === undefined) {
      this.repos.clear();
      this.views.clear();
    } else {
      this.repos.delete(repoPath);
    }
  }

  /** Drops every repository index whose path is not in `openRepos`. */
  retainOnly(openRepos: readonly string[]): void {
    const keep = new Set(openRepos);
    for (const key of [...this.repos.keys()]) {
      if (!keep.has(key)) this.repos.delete(key);
    }
  }

  disposeView(viewId: string): void {
    this.views.delete(viewId);
  }

  /**
   * Filters, builds (when the filtered path set changed), flattens (without
   * re-sorting on toggle), and slices the requested viewport window.
   */
  queryTree(req: TreeQueryRequest): TreeQueryResponse {
    const index = this.repos.get(req.repoPath);
    const files = index?.paths ?? [];
    const availableExts = index?.availableExts ?? [];
    const streaming = index ? !index.complete : false;

    const statusSig = statusSignature(req.statuses);
    const isFiltering =
      req.queryText.trim().length > 0 ||
      req.statusFilter !== "all" ||
      req.selectedExt !== null;

    const filterSig = [
      req.repoPath,
      String(index?.version ?? 0),
      req.queryText,
      req.effectiveRepoPath ?? "",
      req.statusFilter,
      req.selectedExt ?? "",
      statusSig,
    ].join("\u0002");

    let view = this.views.get(req.viewId);
    const needsRebuild = !view || view.filterSignature !== filterSig;

    let tree: FileTree;
    let filteredFileCount: number;
    let listedFileCount: number;
    let filterTruncated: boolean;
    let queryError: string | null;

    if (needsRebuild) {
      const statusPaths = req.statuses.map((s) => s.path);
      const listedPaths = mergeListedAndStatusPaths(files, statusPaths);
      listedFileCount = listedPaths.length;

      const parsedQuery = parseFileQuery(req.queryText, req.effectiveRepoPath);
      queryError = parsedQuery.error;
      const scanned = filterPathsByFileQuery(listedPaths, parsedQuery);
      let result = scanned.paths;

      const statusMap = new Map<string, WorkerStatusEntry>();
      for (let i = 0; i < req.statuses.length; i += 1) {
        statusMap.set(req.statuses[i].path, req.statuses[i]);
      }

      const pillScope =
        req.statusFilter === "conflicted"
          ? "conflict"
          : req.statusFilter === "modified"
            ? "modified"
            : req.statusFilter;
      const scope = parsedQuery.status !== "all" ? parsedQuery.status : pillScope;
      if (scope !== "all") {
        result = result.filter((p) => statusMatchesScope(statusMap.get(p), scope));
      }

      const ext = req.selectedExt ?? parsedQuery.ext;
      if (ext) {
        result = result.filter((p) => p.toLowerCase().endsWith(ext));
      }

      filteredFileCount = result.length;
      filterTruncated = scanned.truncated;
      tree = buildFileTree(result);
    } else {
      tree = view!.tree;
      filteredFileCount = view!.filteredFileCount;
      listedFileCount = view!.listedFileCount;
      filterTruncated = view!.filterTruncated;
      queryError = view!.queryError;
    }

    const flattenSig = [
      filterSig,
      req.sortOrder,
      isFiltering ? "1" : "0",
      isFiltering ? "" : collapsedSignature(req.collapsed),
    ].join("\u0003");

    let rows: FileRow[];
    let allCollapsed: boolean;

    if (!needsRebuild && view && view.flattenSignature === flattenSig) {
      rows = view.rows;
      allCollapsed = view.allCollapsed;
    } else {
      const flattened = flattenFileTree(tree, (dirPath) =>
        isFiltering ? false : req.collapsed[dirPath] === true,
      );

      if (req.sortOrder === "name-asc") {
        rows = flattened;
      } else {
        const fileRows: FileRow[] = [];
        for (let i = 0; i < flattened.length; i += 1) {
          const row = flattened[i];
          if (row.kind === "file") {
            fileRows.push({ ...row, depth: 0, parentIndex: -1 });
          }
        }
        if (req.sortOrder === "name-desc") {
          rows = fileRows.reverse();
        } else {
          const statusMap = new Map<string, WorkerStatusEntry>();
          for (let i = 0; i < req.statuses.length; i += 1) {
            statusMap.set(req.statuses[i].path, req.statuses[i]);
          }
          if (req.sortOrder === "status") {
            rows = fileRows.sort((a, b) => {
              const sA = statusMap.get(a.path)?.status_code || "zz";
              const sB = statusMap.get(b.path)?.status_code || "zz";
              return sA.localeCompare(sB);
            });
          } else {
            rows = fileRows.sort((a, b) => {
              const chA =
                (statusMap.get(a.path)?.additions || 0) +
                (statusMap.get(a.path)?.deletions || 0);
              const chB =
                (statusMap.get(b.path)?.additions || 0) +
                (statusMap.get(b.path)?.deletions || 0);
              return chB - chA;
            });
          }
        }
      }

      let dirCount = 0;
      let collapsedDirCount = 0;
      for (let i = 0; i < rows.length; i += 1) {
        const r = rows[i];
        if (r.kind === "dir") {
          dirCount += 1;
          if (req.collapsed[r.path] === true) collapsedDirCount += 1;
        }
      }
      allCollapsed = dirCount > 0 && dirCount === collapsedDirCount;

      view = {
        filterSignature: filterSig,
        tree,
        filteredFileCount,
        listedFileCount,
        filterTruncated,
        queryError,
        flattenSignature: flattenSig,
        rows,
        allCollapsed,
      };
      this.views.set(req.viewId, view);
    }

    const totalRows = rows.length;
    const start = Math.max(0, Math.min(req.windowStart, totalRows));
    const end = Math.max(start, Math.min(req.windowEnd, totalRows));

    return {
      generation: req.generation,
      windowStart: start,
      rows: rows.slice(start, end),
      totalRows,
      filteredFileCount,
      listedFileCount,
      filterTruncated,
      availableExts,
      allCollapsed,
      queryError,
      streaming,
    };
  }

  /** Fast O(windowSize) slice of already-flattened rows on scroll. */
  getWindow(req: TreeWindowRequest): TreeWindowResponse {
    const view = this.views.get(req.viewId);
    const rows = view?.rows ?? [];
    const totalRows = rows.length;
    const start = Math.max(0, Math.min(req.windowStart, totalRows));
    const end = Math.max(start, Math.min(req.windowEnd, totalRows));
    return {
      generation: req.generation,
      windowStart: start,
      rows: rows.slice(start, end),
      totalRows,
    };
  }

  /** Returns all visible directory paths for Collapse All. */
  getAllVisibleDirPaths(viewId: string): string[] {
    const view = this.views.get(viewId);
    if (!view) return [];
    const dirs: string[] = [];
    for (let i = 0; i < view.rows.length; i += 1) {
      if (view.rows[i].kind === "dir") dirs.push(view.rows[i].path);
    }
    return dirs;
  }

  /** Returns the global row index and row metadata for `path`, or -1 if absent. */
  locatePath(req: TreeLocateRequest): { index: number; row: FileRow | null } {
    const view = this.views.get(req.viewId);
    if (!view) return { index: -1, row: null };
    for (let i = 0; i < view.rows.length; i += 1) {
      if (view.rows[i].path === req.path) {
        return { index: i, row: view.rows[i] };
      }
    }
    return { index: -1, row: null };
  }

  /** Returns the row at a specific global index (used by keyboard navigation). */
  getRowAt(viewId: string, index: number): FileRow | null {
    const view = this.views.get(viewId);
    if (!view || index < 0 || index >= view.rows.length) return null;
    return view.rows[index];
  }

  /** Exact file lookup against the worker's merged path list. */
  findExactFile(req: TreeLookupRequest): string | null {
    if (!req.relativePath) return null;
    const files = this.repos.get(req.repoPath)?.paths ?? [];
    const listed = mergeListedAndStatusPaths(files, req.statusPaths);
    if (listed.includes(req.relativePath)) return req.relativePath;
    if (req.caseInsensitive) {
      const lower = req.relativePath.toLowerCase();
      return listed.find((candidate) => candidate.toLowerCase() === lower) ?? null;
    }
    return null;
  }

  /** Exact directory lookup against the worker's merged path list. */
  findExactDir(req: TreeLookupRequest): string | null {
    const clean = req.relativePath.replace(/^\/+|\/+$/g, "");
    if (!clean) return null;
    const files = this.repos.get(req.repoPath)?.paths ?? [];
    const listed = mergeListedAndStatusPaths(files, req.statusPaths);
    const prefix = `${clean}/`;
    const lowerPrefix = prefix.toLowerCase();
    const match = listed.find((candidate) =>
      req.caseInsensitive
        ? candidate.toLowerCase().startsWith(lowerPrefix)
        : candidate.startsWith(prefix),
    );
    if (!match) return null;
    return match.slice(0, clean.length);
  }

  /** Returns the sole matching file when `queryText` matches exactly 1 file. */
  findSoleMatch(req: TreeSingleMatchRequest): string | null {
    const files = this.repos.get(req.repoPath)?.paths ?? [];
    const listed = mergeListedAndStatusPaths(files, req.statusPaths);
    const parsed = parseFileQuery(req.queryText, req.effectiveRepoPath);
    const matches = filterPathsByFileQuery(listed, parsed).paths;
    return matches.length === 1 ? matches[0] : null;
  }

  /**
   * Lists existing paths directly inside `parentDir` (plus direct child dir
   * prefixes) so `newPathProblem` can validate collisions synchronously without
   * pulling 250,000 paths onto the main thread.
   */
  listPathsInDir(
    repoPath: string,
    parentDir: string,
    statusPaths: readonly string[],
  ): string[] {
    const files = this.repos.get(repoPath)?.paths ?? [];
    const listed = mergeListedAndStatusPaths(files, statusPaths);
    const prefix = parentDir ? `${parentDir}/` : "";
    const out: string[] = [];
    const seen = new Set<string>();
    for (let i = 0; i < listed.length; i += 1) {
      const path = listed[i];
      if (prefix && !path.startsWith(prefix)) continue;
      const rest = prefix ? path.slice(prefix.length) : path;
      const slash = rest.indexOf("/");
      const direct = slash >= 0 ? `${prefix}${rest.slice(0, slash)}/__child__` : path;
      if (!seen.has(direct)) {
        seen.add(direct);
        out.push(direct);
      }
    }
    return out;
  }

  /** Lists paths under `targetPath` for delete confirmation summaries. */
  listPathsUnder(repoPath: string, targetPath: string): string[] {
    const files = this.repos.get(repoPath)?.paths ?? [];
    const prefix = `${targetPath}/`;
    const out: string[] = [];
    for (let i = 0; i < files.length; i += 1) {
      const p = files[i];
      if (p === targetPath || p.startsWith(prefix)) out.push(p);
    }
    return out;
  }

  /** Searches the worker's path index using Mavi/palette ranking, returning top `limit` hits. */
  searchPaths(req: PathSearchRequest): string[] {
    const files = this.repos.get(req.repoPath)?.paths ?? [];
    return filterRepoFiles(files, req.query, req.priorityPaths, req.limit ?? 12);
  }
}
