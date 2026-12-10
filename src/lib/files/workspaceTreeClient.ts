/**
 * Frontend IPC client for the Rust `WorkspaceTreeService`.
 *
 * Keeps repository file trees, filtering, sorting, and collapse state on the
 * Rust side so million-file monorepos never allocate full path arrays in the
 * WebView. Also subscribes to `repoStore.openTabs` so closing a repository tab
 * evicts the corresponding Rust tree and document sessions cleanly.
 */

import type { Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { repoStore } from "../stores/repoStore";
import type { FileRow } from "./fileTree";

export interface TreeFileStatusInput {
  path: string;
  status_code: string;
  is_staged: boolean;
  is_conflicted: boolean;
  additions: number;
  deletions: number;
}

export interface TreeWindowRequest {
  repo_path: string;
  folder_mode: boolean;
  force_reload: boolean;
  query: string;
  status_filter: string;
  selected_ext: string | null;
  sort_order: string;
  statuses: TreeFileStatusInput[];
  offset: number;
  limit: number;
  cancel_token?: string | null;
}

export interface TreeRowDto extends FileRow {
  collapsed: boolean;
}

export interface TreeWindowResponse {
  rows: TreeRowDto[];
  total_rows: number;
  total_files: number;
  available_exts: string[];
  all_collapsed: boolean;
  query_error: string | null;
  truncated: boolean;
  folder_truncated: boolean;
}

export type TreeToggleAction = "toggle" | "expand-all" | "collapse-all" | "reveal-path";

export interface WorkspaceFileQueryResult {
  files: string[];
  total_files: number;
  truncated: boolean;
  query_error: string | null;
}

export function getTreeWindow(request: TreeWindowRequest): Promise<TreeWindowResponse> {
  return invoke<TreeWindowResponse>("cmd_get_tree_window", { request });
}

export function toggleTreeDir(
  repoPath: string,
  action: TreeToggleAction,
  dirPath?: string | null,
): Promise<boolean> {
  return invoke<boolean>("cmd_toggle_tree_dir", {
    repoPath,
    action,
    dirPath: dirPath ?? null,
  });
}

export function queryWorkspaceFiles(
  repoPath: string,
  query = "",
  limit = 200,
  cancelToken?: string | null,
): Promise<WorkspaceFileQueryResult> {
  return invoke<WorkspaceFileQueryResult>("cmd_query_workspace_files", {
    repoPath,
    query,
    limit,
    cancelToken: cancelToken ?? null,
  });
}

export function evictWorkspaceTree(repoPath: string): Promise<boolean> {
  return invoke<boolean>("cmd_evict_workspace_tree", { repoPath });
}

/**
 * Tracks open repository tabs and calls `evict` for any repository path whose
 * tab has been closed so Rust releases its tree arena and open document handles.
 */
export function evictClosedRepoWorkspaces(
  source: Readable<{ openTabs: readonly { path: string }[] }>,
  evict: (repoPath: string) => unknown = evictWorkspaceTree,
): () => void {
  let prevPaths = new Set<string>();
  let seen: readonly { path: string }[] | null = null;
  return source.subscribe(({ openTabs }) => {
    if (openTabs === seen) return;
    seen = openTabs;
    const nextPaths = new Set(openTabs.map((tab) => tab.path));
    for (const closed of prevPaths) {
      if (!nextPaths.has(closed)) {
        void Promise.resolve(evict(closed)).catch(() => {});
      }
    }
    prevPaths = nextPaths;
  });
}

evictClosedRepoWorkspaces(repoStore);
