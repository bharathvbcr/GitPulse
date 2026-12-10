/**
 * Working-tree file explorer data: build once per repo snapshot, flatten per
 * render. Pure TypeScript so the 100k-path scale contract is testable in
 * Node without a webview.
 *
 * Shape notes:
 * - `FileTree.files` holds full repo-relative paths; at the root a path has
 *   no directory component, so full path and bare name coincide there.
 * - Every accepted path is normalized (`\` → `/`) and segmented strictly:
 *   absolute paths, empty/dot/dot-dot segments, and whitespace-only inputs
 *   are rejected rather than coerced — a coerced traversal escape renders as
 *   a real row and becomes clickable.
 * - Ordering uses one shared `Intl.Collator` (numeric, base-insensitive) so
 *   unicode and spaced names sort identically in the tree, the flattened
 *   rows, and every re-run (the flatten pipeline is deterministic).
 */

export interface FileTreeDir {
  /** Final path segment; never empty. */
  name: string;
  /** Repo-relative path, no trailing slash. */
  path: string;
  dirs: FileTreeDir[];
  /** Full repo-relative paths of the files directly inside this dir. */
  files: string[];
}

export interface FileTree {
  dirs: FileTreeDir[];
  files: string[];
}

export interface FileRow {
  kind: "dir" | "file";
  /** Stable identity for keyed each-blocks; unique across the whole listing. */
  key: string;
  /** Repo-relative path (dirs have no trailing slash). */
  path: string;
  /** Display name: final path segment. */
  name: string;
  /** 0 at the root listing level. */
  depth: number;
}

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

/** True when `raw` is a safe repo-relative path (no absolute, drive, or `..`). */
export function isValidRelativePath(raw: string): boolean {
  if (typeof raw !== "string") return false;
  const normalized = raw.replaceAll("\\", "/");
  if (normalized.trim().length === 0) return false;
  if (normalized.startsWith("/")) return false;
  // Windows drive letters ("C:/...") are absolute in spirit even after
  // slash normalization; git never emits them repo-relative, and accepting
  // one would fabricate a clickable "C:" dir that exists nowhere.
  if (/^[a-zA-Z]:/.test(normalized)) return false;
  const segments = normalized.split("/");
  if (segments.some((segment) => segment.length === 0)) return false;
  return segments.every((segment) => segment !== "." && segment !== "..");
}

let buildCount = 0;

/**
 * How many times `buildFileTree` has run. A probe seam, like `loadedViewCount`:
 * the harness reads it before and after a click or a store publish to count
 * tree rebuilds, which no timer can resolve on a small repository.
 */
export function fileTreeBuildCount(): number {
  return buildCount;
}

// Recursive alias: a dir node maps segment -> nested node, and a file
// claims its slot as null. The recursion is what lets ensureDir's
// instanceof narrow return a properly-typed TrieNode instead of an unknown.
type TrieNode = Map<string, TrieNode | null>;

function ensureTrieDir(parent: TrieNode, segment: string): TrieNode {
  let child = parent.get(segment);
  if (!(child instanceof Map)) {
    child = new Map();
    parent.set(segment, child);
  }
  return child;
}

function populateTrie(paths: readonly string[]): TrieNode {
  const root: TrieNode = new Map();
  for (const raw of paths) {
    if (!isValidRelativePath(raw)) continue;
    const segments = raw.replaceAll("\\", "/").split("/");
    const fileName = segments[segments.length - 1];
    let cursor = root;
    for (let i = 0; i < segments.length - 1; i += 1) {
      cursor = ensureTrieDir(cursor, segments[i]);
    }
    // A dir slot wins over a later file claim at the same name: git cannot
    // produce both, but hostile input can try, and dir wins keeps the walk
    // total (files under it would be lost otherwise).
    if (!cursor.has(fileName)) cursor.set(fileName, null);
  }
  return root;
}

function materializeTrieSubtree(root: TrieNode, rootPath: string): { dirs: FileTreeDir[]; files: string[] } {
  const topDirs: FileTreeDir[] = [];
  const topFiles: string[] = [];
  const pending: Array<{ map: TrieNode; dir: FileTreeDir }> = [];

  for (const [name, child] of root) {
    const fullPath = rootPath ? `${rootPath}/${name}` : name;
    if (child instanceof Map) {
      const dir: FileTreeDir = { name, path: fullPath, dirs: [], files: [] };
      topDirs.push(dir);
      pending.push({ map: child, dir });
    } else {
      topFiles.push(fullPath);
    }
  }

  while (pending.length > 0) {
    const { map, dir } = pending.pop()!;
    const childDirs: FileTreeDir[] = [];
    const childFiles: string[] = [];
    for (const [name, child] of map) {
      if (child instanceof Map) {
        const nested: FileTreeDir = { name, path: `${dir.path}/${name}`, dirs: [], files: [] };
        childDirs.push(nested);
        pending.push({ map: child, dir: nested });
      } else {
        childFiles.push(`${dir.path}/${name}`);
      }
    }
    childDirs.sort((a, b) => collator.compare(a.name, b.name));
    childFiles.sort(collator.compare);
    dir.dirs = childDirs;
    dir.files = childFiles;
  }
  topDirs.sort((a, b) => collator.compare(a.name, b.name));
  topFiles.sort(collator.compare);

  return { dirs: topDirs, files: topFiles };
}

/**
 * Finds an exact key in a collator-sorted array and its stable upper-bound
 * insertion index. Because `collator` uses `sensitivity: "base"`, distinct
 * strings like `"a.ts"` and `"A.ts"` compare equal (`0`), so we binary-search
 * to the lower bound and scan the equal-collation run for exact identity.
 */
function findOrInsertIndex<T>(
  items: readonly T[],
  keyOf: (item: T) => string,
  targetKey: string,
): { found: number; insertAt: number } {
  let lo = 0;
  let hi = items.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (collator.compare(keyOf(items[mid]), targetKey) < 0) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  let k = lo;
  while (k < items.length && collator.compare(keyOf(items[k]), targetKey) === 0) {
    if (keyOf(items[k]) === targetKey) {
      return { found: k, insertAt: k };
    }
    k += 1;
  }
  return { found: -1, insertAt: k };
}

/**
 * Builds the tree in O(total segments). Nested maps keyed by segment; null
 * marks "this is a file". Duplicate-heavy storms reuse existing nodes, so
 * 100k duplicates cost one 100-path build.
 */
export function buildFileTree(paths: readonly string[]): FileTree {
  buildCount += 1;
  const root = populateTrie(paths);
  return materializeTrieSubtree(root, "");
}

/**
 * Immutably overlays a small set of extra repo-relative paths onto an existing
 * `FileTree`, cloning only the ancestor `FileTreeDir` nodes along each extra
 * path. Enforces the exact same validation, backslash normalization,
 * directory-wins-over-file precedence, and `Intl.Collator` ordering as
 * `buildFileTree`, without incrementing `fileTreeBuildCount`.
 */
export function overlayPathsOnTree(base: FileTree, extraPaths: readonly string[]): FileTree {
  if (extraPaths.length === 0) return base;
  const overlayRoot = populateTrie(extraPaths);
  if (overlayRoot.size === 0) return base;

  const mergeLevel = (
    baseDirs: readonly FileTreeDir[],
    baseFiles: readonly string[],
    parentPath: string,
    overlay: TrieNode,
  ): { dirs: FileTreeDir[]; files: string[]; changed: boolean } => {
    let dirs = baseDirs as FileTreeDir[];
    let dirsCopied = false;
    let files = baseFiles as string[];
    let filesCopied = false;

    const ensureDirsCopy = (): FileTreeDir[] => {
      if (!dirsCopied) {
        dirs = baseDirs.slice();
        dirsCopied = true;
      }
      return dirs;
    };

    const ensureFilesCopy = (): string[] => {
      if (!filesCopied) {
        files = baseFiles.slice();
        filesCopied = true;
      }
      return files;
    };

    for (const [name, child] of overlay) {
      const fullPath = parentPath ? `${parentPath}/${name}` : name;
      if (child instanceof Map) {
        const dirLookup = findOrInsertIndex(dirs, (d) => d.name, name);
        if (dirLookup.found !== -1) {
          const existing = dirs[dirLookup.found];
          const merged = mergeLevel(existing.dirs, existing.files, existing.path, child);
          if (merged.changed) {
            ensureDirsCopy()[dirLookup.found] = {
              name: existing.name,
              path: existing.path,
              dirs: merged.dirs,
              files: merged.files,
            };
          }
        } else {
          // Directory-wins-over-file precedence against existing base files.
          const fileLookup = findOrInsertIndex(files, (f) => f, fullPath);
          if (fileLookup.found !== -1) {
            ensureFilesCopy().splice(fileLookup.found, 1);
          }
          const subtree = materializeTrieSubtree(child, fullPath);
          const created: FileTreeDir = {
            name,
            path: fullPath,
            dirs: subtree.dirs,
            files: subtree.files,
          };
          ensureDirsCopy().splice(dirLookup.insertAt, 0, created);
        }
      } else {
        // Directory-wins-over-file precedence against existing dirs.
        if (findOrInsertIndex(dirs, (d) => d.name, name).found !== -1) continue;
        const fileLookup = findOrInsertIndex(files, (f) => f, fullPath);
        if (fileLookup.found !== -1) continue;
        ensureFilesCopy().splice(fileLookup.insertAt, 0, fullPath);
      }
    }

    return { dirs, files, changed: dirsCopied || filesCopied };
  };

  const merged = mergeLevel(base.dirs, base.files, "", overlayRoot);
  return merged.changed ? { dirs: merged.dirs, files: merged.files } : base;
}

/**
 * Depth-first rows honoring collapsed dirs. Children interleave alphabetically
 * via a linear two-pointer merge over the already-sorted `dirs` and `files`
 * arrays (matching the tree collator, with dirs before same-named files on
 * ties); collapsing a dir hides its entire subtree.
 */
export function flattenFileTree(
  tree: FileTree,
  isCollapsed: (dirPath: string) => boolean,
): FileRow[] {
  const rows: FileRow[] = [];

  const emitDir = (dir: FileTreeDir, depth: number): void => {
    rows.push({ kind: "dir", key: `d:${dir.path}`, path: dir.path, name: dir.name, depth });
    if (!isCollapsed(dir.path)) {
      emitChildren(dir.dirs, dir.files, depth + 1);
    }
  };

  const emitChildren = (
    dirs: readonly FileTreeDir[],
    files: readonly string[],
    depth: number,
  ): void => {
    let di = 0;
    let fi = 0;
    if (di < dirs.length && fi < files.length) {
      let file = files[fi];
      let fileName = file.slice(file.lastIndexOf("/") + 1);
      while (di < dirs.length && fi < files.length) {
        const dir = dirs[di];
        if (collator.compare(dir.name, fileName) <= 0) {
          emitDir(dir, depth);
          di += 1;
        } else {
          rows.push({ kind: "file", key: `f:${file}`, path: file, name: fileName, depth });
          fi += 1;
          if (fi < files.length) {
            file = files[fi];
            fileName = file.slice(file.lastIndexOf("/") + 1);
          }
        }
      }
    }
    while (di < dirs.length) {
      emitDir(dirs[di], depth);
      di += 1;
    }
    while (fi < files.length) {
      const file = files[fi];
      rows.push({
        kind: "file",
        key: `f:${file}`,
        path: file,
        name: file.slice(file.lastIndexOf("/") + 1),
        depth,
      });
      fi += 1;
    }
  };

  emitChildren(tree.dirs, tree.files, 0);
  return rows;
}

/**
 * Joins a repository root and a repo-relative path for desktop openers.
 * Returns null instead of coercing a traversal escape into a clickable path.
 */
export function joinWorktreePath(repoPath: string, relative: string): string | null {
  if (typeof repoPath !== "string" || repoPath.trim().length === 0) return null;
  if (!isValidRelativePath(relative)) return null;
  const root = repoPath.replaceAll("\\", "/").replace(/\/+$/, "");
  if (!root || root === "/" || root === "//") return null;
  return `${root}/${relative.replaceAll("\\", "/")}`;
}

/** Ancestor dir paths of a repo-relative file path, nearest last. */
export function ancestorsOf(path: string): string[] {
  const ancestors: string[] = [];
  // Absolute or drive-qualified input is out of contract for a repo-relative
  // tree walk; slicing it anyway would fabricate filesystem ancestors
  // ("/etc", "C:") that no tree row can ever match — reject, don't coerce.
  if (path.startsWith("/") || /^[a-zA-Z]:/.test(path)) return ancestors;
  let cursor = path.lastIndexOf("/");
  while (cursor > 0) {
    ancestors.unshift(path.slice(0, cursor));
    cursor = path.slice(0, cursor).lastIndexOf("/");
  }
  return ancestors;
}

/**
 * Finds the exact visible parent directory for ARIA tree ArrowLeft behavior.
 * Flat status/churn sorts intentionally omit directory rows; in that mode
 * there is no selectable parent, so return -1 instead of trusting a stale
 * depth value and jumping to an unrelated file.
 */
export function parentDirectoryRowIndex(rows: readonly FileRow[], index: number): number {
  const row = rows[index];
  if (!row) return -1;
  const separator = row.path.lastIndexOf("/");
  if (separator <= 0) return -1;
  const parentPath = row.path.slice(0, separator);
  return rows.findIndex((candidate) => candidate.kind === "dir" && candidate.path === parentPath);
}
