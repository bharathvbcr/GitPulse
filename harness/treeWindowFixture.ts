/**
 * Harness stand-in for the Rust `WorkspaceTreeService`.
 *
 * The file tree asks the host for a window of rows (`cmd_get_tree_window`) and
 * keeps collapse state there (`cmd_toggle_tree_dir`). A harness page has no
 * host, so this answers both from the page's own repository listing with the
 * same row shape the service returns: one row per directory and file, in name
 * order, a collapsed directory hiding its subtree.
 *
 * It covers what the pages exercise (the hierarchical name order, a text
 * query, the extension and status pills, the flat sorts, collapse and reveal).
 * It is not the service: budgets, cancellation and folder browsing are not
 * modelled here and are covered by the Rust tests.
 */

import { ancestorsOf, buildFileTree, flattenFileTree } from "../src/lib/files/fileTree";
import type {
  TreeFileStatusInput,
  TreeRowDto,
  TreeWindowRequest,
  TreeWindowResponse,
} from "../src/lib/files/workspaceTreeClient";

type Listing = readonly string[];

export interface TreeWindowFixture {
  /** Answers `cmd_get_tree_window`. */
  window(args: { request: TreeWindowRequest }): Promise<TreeWindowResponse>;
  /** Answers `cmd_toggle_tree_dir`; true when the collapse state changed. */
  toggle(args: { repoPath: string; action: string; dirPath?: string | null }): boolean;
  /** Every window request seen, oldest first. */
  requests: TreeWindowRequest[];
}

function extensionOf(path: string): string | null {
  const name = path.slice(path.lastIndexOf("/") + 1);
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot).toLowerCase() : null;
}

function availableExts(paths: Listing): string[] {
  const counts = new Map<string, number>();
  for (const path of paths) {
    const ext = extensionOf(path);
    if (ext) counts.set(ext, (counts.get(ext) ?? 0) + 1);
  }
  return [...counts.entries()]
    .filter(([, count]) => count >= 2)
    .sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0))
    .slice(0, 8)
    .map(([ext]) => ext);
}

function matchesPill(status: TreeFileStatusInput | undefined, pill: string): boolean {
  const known = ["staged", "unstaged", "untracked", "conflict", "conflicted", "modified", "changed"];
  if (!known.includes(pill)) return true;
  if (!status) return false;
  const conflict = status.is_conflicted;
  const code = status.status_code.trim();
  const untracked = !conflict && (code === "?" || code === "??");
  const staged = !conflict && !untracked && status.is_staged;
  if (pill === "staged") return staged;
  if (pill === "untracked") return untracked;
  if (pill === "conflict" || pill === "conflicted") return conflict;
  const worktreeSide = status.status_code.length === 2 ? status.status_code[1] : " ";
  const unstaged = !status.is_staged || (worktreeSide !== " " && worktreeSide !== "?");
  return !conflict && !untracked && unstaged;
}

/**
 * @param listing the page's `cmd_list_repo_files` answer for a repository; it
 *   may throw or wait, exactly as the page's own fixture does.
 */
export function createTreeWindowFixture(
  listing: (repoPath: string) => Listing | Promise<Listing>,
): TreeWindowFixture {
  const collapsed = new Map<string, Set<string>>();
  const known = new Map<string, Listing>();
  const requests: TreeWindowRequest[] = [];

  const stateOf = (repo: string): Set<string> => {
    let set = collapsed.get(repo);
    if (!set) {
      set = new Set();
      collapsed.set(repo, set);
    }
    return set;
  };

  const dirsOf = (paths: Listing): string[] => {
    const dirs = new Set<string>();
    for (const path of paths) for (const dir of ancestorsOf(path)) dirs.add(dir);
    return [...dirs];
  };

  return {
    requests,
    async window({ request }) {
      requests.push(request);
      const repo = request.repo_path;
      const listed = await listing(repo);
      const statuses = new Map(request.statuses.map((status) => [status.path, status]));
      // A file Git reports and the listing does not (just created, not yet
      // re-listed) is still a row, as it is in the service.
      const all = [...new Set([...listed, ...statuses.keys()])];
      known.set(repo, all);

      const query = request.query.trim().toLowerCase();
      const ext = request.selected_ext
        ? request.selected_ext.trim().toLowerCase().replace(/^(?!\.)/, ".")
        : null;
      const pill = request.status_filter;
      const filtering = query !== "" || ext !== null || !matchesPill(undefined, pill);
      const matched = filtering
        ? all.filter(
            (path) =>
              (ext === null || path.toLowerCase().endsWith(ext)) &&
              matchesPill(statuses.get(path), pill) &&
              (query === "" || path.toLowerCase().includes(query)),
          )
        : all;

      const set = stateOf(repo);
      let rows: TreeRowDto[];
      let allCollapsed = false;
      if (request.sort_order && request.sort_order !== "name-asc") {
        // The flat sorts leave directory rows out.
        const files = flattenFileTree(buildFileTree(matched), () => false)
          .filter((row) => row.kind === "file")
          .map((row) => ({ ...row, depth: 0, collapsed: false }));
        if (request.sort_order === "name-desc") files.reverse();
        else if (request.sort_order === "status") {
          const code = (path: string) => statuses.get(path)?.status_code || "zz";
          files.sort((a, b) => (code(a.path) < code(b.path) ? -1 : code(a.path) > code(b.path) ? 1 : 0));
        } else if (request.sort_order === "churn") {
          const churn = (path: string) =>
            (statuses.get(path)?.additions ?? 0) + (statuses.get(path)?.deletions ?? 0);
          files.sort((a, b) => churn(b.path) - churn(a.path));
        }
        rows = files;
      } else if (filtering) {
        // A filtered tree is drawn expanded, whatever was collapsed before.
        rows = flattenFileTree(buildFileTree(matched), () => false).map((row) => ({
          ...row,
          collapsed: false,
        }));
      } else {
        rows = flattenFileTree(buildFileTree(matched), (dir) => set.has(dir)).map((row) => ({
          ...row,
          collapsed: row.kind === "dir" && set.has(row.path),
        }));
        const dirs = rows.filter((row) => row.kind === "dir");
        allCollapsed = dirs.length > 0 && dirs.every((row) => row.collapsed);
      }

      const offset = Math.max(0, request.offset);
      return {
        rows: rows.slice(offset, offset + Math.max(0, request.limit)),
        total_rows: rows.length,
        total_files: matched.length,
        available_exts: availableExts(all),
        all_collapsed: allCollapsed,
        query_error: null,
        truncated: false,
        folder_truncated: false,
      };
    },
    toggle({ repoPath, action, dirPath }) {
      const set = stateOf(repoPath);
      const before = [...set].sort().join("\n");
      const path = dirPath ?? "";
      if (action === "toggle") {
        if (path && !set.delete(path)) set.add(path);
      } else if (action === "expand-all") {
        set.clear();
      } else if (action === "collapse-all") {
        for (const dir of dirsOf(known.get(repoPath) ?? [])) set.add(dir);
      } else if (action === "reveal-path") {
        for (const dir of ancestorsOf(path)) set.delete(dir);
        set.delete(path);
      }
      return [...set].sort().join("\n") !== before;
    },
  };
}
