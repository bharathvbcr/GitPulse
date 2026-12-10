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

// Enable the ASCII fast path only when the host's default locale uses standard
// Latin a-z / 0-9 ordering without ASCII contractions (e.g. Czech "ch",
// Danish "aa"). Other locales fall straight through to `collator.compare`.
const ASCII_SAFE_LANGS = new Set(["und", "en", "de", "fr", "it", "pt", "ja", "zh", "ko", "ru"]);
const resolvedBaseLang = collator.resolvedOptions().locale.toLowerCase().split("-")[0];
const useAsciiFastPath = ASCII_SAFE_LANGS.has(resolvedBaseLang);

/**
 * Compares two bare file/directory names with exact parity to
 * `Intl.Collator(undefined, { numeric: true, sensitivity: "base" })`.
 *
 * Uses an ASCII fast path for printable ASCII letters and numeric runs and
 * falls back to `collator.compare` on control/DEL/non-ASCII bytes, differing
 * punctuation, or trailing combining marks after a differing or prefix byte.
 */
function compareNames(a: string, b: string): number {
  if (a === b) return 0;
  if (!useAsciiFastPath) return collator.compare(a, b);

  const la = a.length;
  const lb = b.length;
  let ia = 0;
  let ib = 0;

  while (ia < la && ib < lb) {
    const ca = a.charCodeAt(ia);
    const cb = b.charCodeAt(ib);
    if (ca < 32 || ca >= 127 || cb < 32 || cb >= 127) {
      return collator.compare(a, b);
    }

    const aDigit = ca >= 48 && ca <= 57;
    const bDigit = cb >= 48 && cb <= 57;
    if (aDigit && bDigit) {
      let ea = ia + 1;
      while (ea < la) {
        const c = a.charCodeAt(ea);
        if (c < 48 || c > 57) break;
        ea += 1;
      }
      let eb = ib + 1;
      while (eb < lb) {
        const c = b.charCodeAt(eb);
        if (c < 48 || c > 57) break;
        eb += 1;
      }

      let za = ia;
      while (za < ea && a.charCodeAt(za) === 48) za += 1;
      let zb = ib;
      while (zb < eb && b.charCodeAt(zb) === 48) zb += 1;

      const sigA = ea - za;
      const sigB = eb - zb;
      if (sigA !== sigB) {
        if (
          (ea < la && (a.charCodeAt(ea) < 32 || a.charCodeAt(ea) >= 127)) ||
          (eb < lb && (b.charCodeAt(eb) < 32 || b.charCodeAt(eb) >= 127))
        ) {
          return collator.compare(a, b);
        }
        return sigA < sigB ? -1 : 1;
      }
      for (let k = 0; k < sigA; k += 1) {
        const da = a.charCodeAt(za + k);
        const db = b.charCodeAt(zb + k);
        if (da !== db) {
          if (
            (ea < la && (a.charCodeAt(ea) < 32 || a.charCodeAt(ea) >= 127)) ||
            (eb < lb && (b.charCodeAt(eb) < 32 || b.charCodeAt(eb) >= 127))
          ) {
            return collator.compare(a, b);
          }
          return da < db ? -1 : 1;
        }
      }
      ia = ea;
      ib = eb;
      continue;
    }

    const fa = ca >= 65 && ca <= 90 ? ca + 32 : ca;
    const fb = cb >= 65 && cb <= 90 ? cb + 32 : cb;
    if (fa === fb) {
      ia += 1;
      ib += 1;
      continue;
    }

    const aLetter = fa >= 97 && fa <= 122;
    const bLetter = fb >= 97 && fb <= 122;
    if ((aDigit || aLetter) && (bDigit || bLetter)) {
      if (
        (ia + 1 < la && (a.charCodeAt(ia + 1) < 32 || a.charCodeAt(ia + 1) >= 127)) ||
        (ib + 1 < lb && (b.charCodeAt(ib + 1) < 32 || b.charCodeAt(ib + 1) >= 127))
      ) {
        return collator.compare(a, b);
      }
      return fa < fb ? -1 : 1;
    }

    return collator.compare(a, b);
  }

  if (ia === la && ib === lb) return 0;
  if (ia === la) {
    const next = b.charCodeAt(ib);
    if (next < 32 || next >= 127) return collator.compare(a, b);
    return -1;
  }
  const next = a.charCodeAt(ia);
  if (next < 32 || next >= 127) return collator.compare(a, b);
  return 1;
}

function compareDirs(a: FileTreeDir, b: FileTreeDir): number {
  return compareNames(a.name, b.name);
}

/**
 * Single-pass validator and separator finder for repo-relative paths.
 * Returns:
 * - `-2` when `raw` is invalid (non-string, empty, whitespace-only, leading/
 *   trailing/double separator, `.`/`..` segment, or Windows drive prefix)
 * - `-1` when `raw` is a valid root-level file (no `/` or `\` separator)
 * - `>= 0` as the index of the last `/` or `\` separator in a valid nested path
 */
function scanValidRelativePath(raw: string): number {
  if (typeof raw !== "string") return -2;
  const len = raw.length;
  if (len === 0) return -2;

  const c0 = raw.charCodeAt(0);
  if (c0 === 47 || c0 === 92) return -2;
  // Windows drive letters ("C:/...") are absolute in spirit even after
  // slash normalization; git never emits them repo-relative, and accepting
  // one would fabricate a clickable "C:" dir that exists nowhere.
  if (
    len >= 2 &&
    raw.charCodeAt(1) === 58 &&
    ((c0 >= 65 && c0 <= 90) || (c0 >= 97 && c0 <= 122))
  ) {
    return -2;
  }

  let segStart = 0;
  let lastSep = -1;
  let hasVisibleAscii = false;

  for (let i = 0; i <= len; i += 1) {
    const ch = i < len ? raw.charCodeAt(i) : 47;
    if (ch === 47 || ch === 92) {
      const segLen = i - segStart;
      if (segLen === 0) return -2;
      if (segLen === 1 && raw.charCodeAt(segStart) === 46) return -2;
      if (
        segLen === 2 &&
        raw.charCodeAt(segStart) === 46 &&
        raw.charCodeAt(segStart + 1) === 46
      ) {
        return -2;
      }
      if (i < len) lastSep = i;
      segStart = i + 1;
    } else if (ch > 32 && ch < 127) {
      hasVisibleAscii = true;
    }
  }

  if (!hasVisibleAscii && raw.trim().length === 0) return -2;
  return lastSep;
}

/** True when `raw` is a safe repo-relative path (no absolute, drive, or `..`). */
export function isValidRelativePath(raw: string): boolean {
  return scanValidRelativePath(raw) !== -2;
}

type MergedChild =
  | { kind: "dir"; dir: FileTreeDir }
  | { kind: "file"; path: string; name: string };

/**
 * Pre-merged child lists for mixed (dirs + files) containers built by
 * `buildFileTree`, and bare file names for file-only containers. Stored in
 * `WeakMap`s so public `FileTree` / `FileTreeDir` shapes and `JSON.stringify`
 * output stay completely unchanged while `flattenFileTree` avoids sorting and
 * allocating on every folder toggle.
 */
const mergedChildrenCache = new WeakMap<FileTree | FileTreeDir, readonly MergedChild[]>();
const bareFilesCache = new WeakMap<FileTree | FileTreeDir, readonly string[]>();

function mergeSortedChildren(
  dirs: readonly FileTreeDir[],
  files: readonly string[],
  bareFiles: readonly string[],
): MergedChild[] {
  const merged = new Array<MergedChild>(dirs.length + files.length);
  let di = 0;
  let fi = 0;
  let out = 0;
  while (di < dirs.length && fi < files.length) {
    // Dir wins ties (order 0 < order 1), keeping merge order deterministic.
    if (compareNames(dirs[di].name, bareFiles[fi]) <= 0) {
      merged[out++] = { kind: "dir", dir: dirs[di++] };
    } else {
      merged[out++] = { kind: "file", path: files[fi], name: bareFiles[fi] };
      fi += 1;
    }
  }
  while (di < dirs.length) {
    merged[out++] = { kind: "dir", dir: dirs[di++] };
  }
  while (fi < files.length) {
    merged[out++] = { kind: "file", path: files[fi], name: bareFiles[fi] };
    fi += 1;
  }
  return merged;
}

// Recursive alias: a dir node maps segment -> nested node, and a file
// claims its slot as null. The recursion is what lets ensureTrieDir's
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

let buildCount = 0;

/**
 * How many times `buildFileTree` has run. A probe seam, like `loadedViewCount`:
 * the harness reads it before and after a click or a store publish to count
 * tree rebuilds, which no timer can resolve on a small repository.
 */
export function fileTreeBuildCount(): number {
  return buildCount;
}

/**
 * Records tree builds executed off the main thread (e.g. in the file-tree Web
 * Worker) so harness probes reading `fileTreeBuildCount()` stay accurate.
 */
export function recordFileTreeBuild(count = 1): void {
  if (count > 0) buildCount += count;
}

/**
 * Builds the tree in O(total segments). Nested maps keyed by segment; null
 * marks "this is a file". Duplicate-heavy storms reuse existing nodes, so
 * 100k duplicates cost one 100-path build.
 */
export function buildFileTree(paths: readonly string[]): FileTree {
  buildCount += 1;
  type Node = TrieNode;
  const root: Node = new Map();
  const ensureDir = ensureTrieDir;

  let lastDirPrefix = "";
  let lastDirLen = -1;
  let lastDirNode: Node | null = null;

  for (let p = 0; p < paths.length; p += 1) {
    const raw = paths[p];
    if (typeof raw !== "string") continue;
    const tail = raw.length > 1 ? raw.charCodeAt(raw.length - 1) : 0;
    if (tail === 47 || tail === 92) {
      // A trailing separator marks an explicit (possibly empty) directory.
      // A doubled one ("a//") is not a marker and is rejected like any
      // empty segment.
      const beforeTail = raw.charCodeAt(raw.length - 2);
      if (beforeTail === 47 || beforeTail === 92) continue;
      const candidate = raw.slice(0, -1);
      if (scanValidRelativePath(candidate) === -2) continue;
      let dirCursor: Node = root;
      for (const segment of candidate.replaceAll("\\", "/").split("/")) {
        dirCursor = ensureDir(dirCursor, segment);
      }
      continue;
    }
    const lastSep = scanValidRelativePath(raw);
    if (lastSep === -2) continue;

    if (lastSep === -1) {
      // A dir slot wins over a later file claim at the same name: git cannot
      // produce both, but hostile input can try, and dir wins keeps the walk
      // total (files under it would be lost otherwise).
      if (!root.has(raw)) root.set(raw, null);
      continue;
    }

    let cursor: Node;
    if (lastDirNode !== null && lastSep === lastDirLen && raw.startsWith(lastDirPrefix)) {
      cursor = lastDirNode;
    } else {
      cursor = root;
      let segStart = 0;
      for (let i = 0; i <= lastSep; i += 1) {
        const ch = raw.charCodeAt(i);
        if (ch === 47 || ch === 92) {
          cursor = ensureDir(cursor, raw.slice(segStart, i));
          segStart = i + 1;
        }
      }
      lastDirPrefix = raw.slice(0, lastSep);
      lastDirLen = lastSep;
      lastDirNode = cursor;
    }

    const fileName = raw.slice(lastSep + 1);
    if (!cursor.has(fileName)) cursor.set(fileName, null);
  }

  const rootDirs: FileTreeDir[] = [];
  const rootFiles: string[] = [];
  const pending: Array<{ map: Node; dir: FileTreeDir }> = [];

  for (const [name, child] of root) {
    if (child instanceof Map) {
      const dir: FileTreeDir = { name, path: name, dirs: [], files: [] };
      rootDirs.push(dir);
      pending.push({ map: child, dir });
    } else {
      rootFiles.push(name);
    }
  }

  while (pending.length > 0) {
    const { map, dir } = pending.pop()!;
    const childDirs: FileTreeDir[] = [];
    const bareFiles: string[] = [];
    for (const [name, child] of map) {
      if (child instanceof Map) {
        const nested: FileTreeDir = { name, path: `${dir.path}/${name}`, dirs: [], files: [] };
        childDirs.push(nested);
        pending.push({ map: child, dir: nested });
      } else {
        bareFiles.push(name);
      }
    }
    if (childDirs.length > 1) childDirs.sort(compareDirs);
    if (bareFiles.length > 1) bareFiles.sort(compareNames);

    const fileCount = bareFiles.length;
    const childFiles = new Array<string>(fileCount);
    if (fileCount > 0) {
      const prefix = `${dir.path}/`;
      for (let i = 0; i < fileCount; i += 1) {
        childFiles[i] = prefix + bareFiles[i];
      }
    }
    dir.dirs = childDirs;
    dir.files = childFiles;

    if (childDirs.length > 0 && fileCount > 0) {
      mergedChildrenCache.set(dir, mergeSortedChildren(childDirs, childFiles, bareFiles));
    } else if (fileCount > 0) {
      bareFilesCache.set(dir, bareFiles);
    }
  }

  if (rootDirs.length > 1) rootDirs.sort(compareDirs);
  if (rootFiles.length > 1) rootFiles.sort(compareNames);

  const tree: FileTree = { dirs: rootDirs, files: rootFiles };
  if (rootDirs.length > 0 && rootFiles.length > 0) {
    mergedChildrenCache.set(tree, mergeSortedChildren(rootDirs, rootFiles, rootFiles));
  } else if (rootFiles.length > 0) {
    bareFilesCache.set(tree, rootFiles);
  }
  return tree;
}

/**
 * Overlay-only trie population with the exact validation and backslash
 * normalization `buildFileTree` applies (shared `scanValidRelativePath`).
 */
function populateTrie(paths: readonly string[]): TrieNode {
  const root: TrieNode = new Map();
  for (const raw of paths) {
    if (scanValidRelativePath(raw) === -2) continue;
    const normalized = raw.includes("\\") ? raw.replaceAll("\\", "/") : raw;
    const segments = normalized.split("/");
    const fileName = segments[segments.length - 1];
    let cursor = root;
    for (let i = 0; i < segments.length - 1; i += 1) {
      cursor = ensureTrieDir(cursor, segments[i]);
    }
    // Dir wins over a later file claim at the same name, as in buildFileTree.
    if (!cursor.has(fileName)) cursor.set(fileName, null);
  }
  return root;
}

/**
 * Materializes an overlay-only subtree rooted at `rootPath`, ordered with the
 * same `compareNames` / `compareDirs` as `buildFileTree`. The result carries
 * no WeakMap cache entries, so `flattenFileTree` uses its two-pointer merge
 * fallback for these nodes.
 */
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
      topFiles.push(name);
    }
  }

  while (pending.length > 0) {
    const { map, dir } = pending.pop()!;
    const childDirs: FileTreeDir[] = [];
    const childFiles: string[] = [];
    const prefix = `${dir.path}/`;
    for (const [name, child] of map) {
      if (child instanceof Map) {
        const nested: FileTreeDir = { name, path: `${prefix}${name}`, dirs: [], files: [] };
        childDirs.push(nested);
        pending.push({ map: child, dir: nested });
      } else {
        childFiles.push(name);
      }
    }
    if (childDirs.length > 1) childDirs.sort(compareDirs);
    if (childFiles.length > 1) childFiles.sort(compareNames);
    for (let i = 0; i < childFiles.length; i += 1) {
      childFiles[i] = `${prefix}${childFiles[i]}`;
    }
    dir.dirs = childDirs;
    dir.files = childFiles;
  }
  if (topDirs.length > 1) topDirs.sort(compareDirs);
  if (topFiles.length > 1) topFiles.sort(compareNames);
  // Bare names sort first and take their prefix after, exactly as nested
  // levels do, so an overlay subtree orders like a full build.
  if (rootPath) {
    const rootPrefix = `${rootPath}/`;
    for (let i = 0; i < topFiles.length; i += 1) {
      topFiles[i] = `${rootPrefix}${topFiles[i]}`;
    }
  }

  return { dirs: topDirs, files: topFiles };
}

/**
 * Finds an exact key in a `compareNames`-sorted array and its stable
 * upper-bound insertion index. Because the ordering is base-insensitive,
 * distinct strings like `"a.ts"` and `"A.ts"` compare equal (`0`), so we
 * binary-search to the lower bound and scan the equal run for exact identity.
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
    if (compareNames(keyOf(items[mid]), targetKey) < 0) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  let k = lo;
  while (k < items.length && compareNames(keyOf(items[k]), targetKey) === 0) {
    if (keyOf(items[k]) === targetKey) {
      return { found: k, insertAt: k };
    }
    k += 1;
  }
  return { found: -1, insertAt: k };
}

/**
 * Files at one level share their directory prefix and are ordered by bare
 * name (see buildFileTree), so overlay lookups key on the bare name.
 */
const fileBaseName = (file: string): string => file.slice(file.lastIndexOf("/") + 1);

/**
 * Immutably overlays a small set of extra repo-relative paths onto an existing
 * `FileTree`, cloning only the ancestor `FileTreeDir` nodes along each extra
 * path. Enforces the exact same validation, backslash normalization,
 * directory-wins-over-file precedence, and name ordering as `buildFileTree`,
 * without incrementing `fileTreeBuildCount`. Untouched nodes are shared with
 * `base` (never mutated), so their flatten caches stay valid; cloned nodes
 * have no cache entry and flatten through the two-pointer merge fallback.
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
          const fileLookup = findOrInsertIndex(files, fileBaseName, name);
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
        const fileLookup = findOrInsertIndex(files, fileBaseName, name);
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
 * (one shared ordering per level, matching the tree sorts); collapsing a dir
 * hides its entire subtree.
 */
export function flattenFileTree(
  tree: FileTree,
  isCollapsed: (dirPath: string) => boolean,
): FileRow[] {
  const rows: FileRow[] = [];

  const emitChildren = (container: FileTree | FileTreeDir, depth: number): void => {
    const dirs = container.dirs;
    const files = container.files;

    if (dirs.length === 0) {
      const bareNames = bareFilesCache.get(container);
      for (let i = 0; i < files.length; i += 1) {
        const file = files[i];
        rows.push({
          kind: "file",
          key: `f:${file}`,
          path: file,
          name: bareNames ? bareNames[i] : file.slice(file.lastIndexOf("/") + 1),
          depth,
        });
      }
      return;
    }

    if (files.length === 0) {
      for (let i = 0; i < dirs.length; i += 1) {
        const dir = dirs[i];
        rows.push({ kind: "dir", key: `d:${dir.path}`, path: dir.path, name: dir.name, depth });
        if (!isCollapsed(dir.path)) {
          emitChildren(dir, depth + 1);
        }
      }
      return;
    }

    const cached = mergedChildrenCache.get(container);
    if (cached) {
      for (let i = 0; i < cached.length; i += 1) {
        const child = cached[i];
        if (child.kind === "dir") {
          const dir = child.dir;
          rows.push({ kind: "dir", key: `d:${dir.path}`, path: dir.path, name: dir.name, depth });
          if (!isCollapsed(dir.path)) {
            emitChildren(dir, depth + 1);
          }
        } else {
          rows.push({
            kind: "file",
            key: `f:${child.path}`,
            path: child.path,
            name: child.name,
            depth,
          });
        }
      }
      return;
    }

    // Two-pointer merge fallback for hand-constructed FileTree objects not
    // created by `buildFileTree`.
    let di = 0;
    let fi = 0;
    let fileName = files[0].slice(files[0].lastIndexOf("/") + 1);
    while (di < dirs.length && fi < files.length) {
      const dir = dirs[di];
      if (compareNames(dir.name, fileName) <= 0) {
        rows.push({ kind: "dir", key: `d:${dir.path}`, path: dir.path, name: dir.name, depth });
        if (!isCollapsed(dir.path)) {
          emitChildren(dir, depth + 1);
        }
        di += 1;
      } else {
        const file = files[fi];
        rows.push({ kind: "file", key: `f:${file}`, path: file, name: fileName, depth });
        fi += 1;
        if (fi < files.length) fileName = files[fi].slice(files[fi].lastIndexOf("/") + 1);
      }
    }
    while (di < dirs.length) {
      const dir = dirs[di];
      rows.push({ kind: "dir", key: `d:${dir.path}`, path: dir.path, name: dir.name, depth });
      if (!isCollapsed(dir.path)) {
        emitChildren(dir, depth + 1);
      }
      di += 1;
    }
    while (fi < files.length) {
      const file = files[fi];
      rows.push({
        kind: "file",
        key: `f:${file}`,
        path: file,
        name: fi === 0 ? fileName : file.slice(file.lastIndexOf("/") + 1),
        depth,
      });
      fi += 1;
    }
  };

  emitChildren(tree, 0);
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
