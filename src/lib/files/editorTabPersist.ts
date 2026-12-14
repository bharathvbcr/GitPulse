/**
 * Open editor files and split-pane layout survive quitting the app.
 *
 * Draft text does not: conflict drafts have their own store, and every other
 * unsaved buffer is discarded on purpose. What comes back is the recursive
 * `EditorGroupTree` (split directions, ratios, focused group, and each leaf's
 * open tabs, preview tab, and active file).
 *
 * Storage format `v2` automatically upgrades `v1` blobs on read so users keep
 * their previously open tabs with zero data loss.
 *
 * A save that shrinks the open-file set only sticks when the caller passes
 * `commit`. Preview and activation writes do not, so a partial snapshot cannot
 * close files the user still had open.
 */

import { formatPathParts } from "./formatPath";
import { browserStorage, type StorageLike } from "../repos/persist";
import type { EditorTabState } from "./editorTabs";
import {
  allOpenTabPaths,
  clampSplitRatio,
  createSingleGroupTree,
  findLeafGroup,
  getFocusedGroup,
  listLeafGroups,
  MAX_EDITOR_LEAF_PANES,
  ROOT_GROUP_ID,
  type EditorGroupLeaf,
  type EditorGroupNode,
  type EditorGroupTree,
  type SplitDirection,
} from "./editorGroupTree";

export const EDITOR_TAB_STORAGE_KEY = "gitpulse_editor_tabs_v1";
export const EDITOR_TAB_STORAGE_KEY_V2 = "gitpulse_editor_tabs_v2";
export const EDITOR_TAB_SCHEMA_VERSION = 2;
export const MAX_EDITOR_TABS = 40;
export const MAX_EDITOR_REPOS = 24;

const MAX_PATH = 1024;
const CONTROL = /[\u0000-\u001F\u007F]/;

export interface PersistedEditorTab {
  path: string;
  preview: boolean;
}

interface PersistedLeafNode {
  kind: "leaf";
  id: string;
  tabs: PersistedEditorTab[];
  active: string | null;
}

interface PersistedSplitNode {
  kind: "split";
  id: string;
  direction: SplitDirection;
  ratio: number;
  first: PersistedGroupNode;
  second: PersistedGroupNode;
}

type PersistedGroupNode = PersistedLeafNode | PersistedSplitNode;

interface PersistedEditorRepoV2 {
  epoch: number;
  root: PersistedGroupNode;
  focusedGroupId: string;
}

interface EditorBlobV2 {
  version: 2;
  repos: Record<string, PersistedEditorRepoV2>;
}

function emptyBlob(): EditorBlobV2 {
  return { version: 2, repos: Object.create(null) as Record<string, PersistedEditorRepoV2> };
}

function cleanPath(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const path = value.replace(/\\/g, "/").trim();
  if (!path || path.length > MAX_PATH || CONTROL.test(path)) return null;
  if (path.startsWith("/") || path.split("/").includes("..")) return null;
  return path;
}

function cleanId(value: unknown, fallback: string): string {
  if (typeof value !== "string") return fallback;
  const trimmed = value.trim();
  if (!trimmed || trimmed.length > 64 || CONTROL.test(trimmed)) return fallback;
  return trimmed;
}

/** Repository keys are absolute paths; file paths inside a repo are not. */
function repoKey(value: string): string | null {
  if (!value || value.length > MAX_PATH || CONTROL.test(value)) return null;
  if (value === "__proto__" || value === "constructor" || value === "prototype") return null;
  return value.replace(/\\/g, "/");
}

function sanitizeTabs(rawTabs: unknown): PersistedEditorTab[] {
  const tabs: PersistedEditorTab[] = [];
  const seen = new Set<string>();
  let previewSeen = false;
  if (!Array.isArray(rawTabs)) return tabs;
  for (const item of rawTabs) {
    if (!item || typeof item !== "object") continue;
    const path = cleanPath((item as { path?: unknown }).path);
    if (!path || seen.has(path)) continue;
    seen.add(path);
    const wantsPreview = (item as { preview?: unknown }).preview === true;
    const preview = wantsPreview && !previewSeen;
    if (preview) previewSeen = true;
    tabs.push({ path, preview });
    if (tabs.length >= MAX_EDITOR_TABS) break;
  }
  return tabs;
}

function sanitizeLeaf(raw: unknown, fallbackId: string): PersistedLeafNode {
  const record = raw && typeof raw === "object" && !Array.isArray(raw)
    ? (raw as { id?: unknown; tabs?: unknown; active?: unknown })
    : {};
  const tabs = sanitizeTabs(record.tabs);
  const active = cleanPath(record.active);
  return {
    kind: "leaf",
    id: cleanId(record.id, fallbackId),
    tabs,
    active: active && tabs.some((tab) => tab.path === active) ? active : tabs[0]?.path ?? null,
  };
}

function sanitizeNode(
  raw: unknown,
  state: { leafCount: number; seq: number },
  depth: number = 0,
): PersistedGroupNode | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw) || depth > 8) return null;
  const record = raw as {
    kind?: unknown;
    id?: unknown;
    direction?: unknown;
    ratio?: unknown;
    first?: unknown;
    second?: unknown;
  };
  if (record.kind === "split" && state.leafCount < MAX_EDITOR_LEAF_PANES - 1) {
    const direction: SplitDirection =
      record.direction === "vertical" ? "vertical" : "horizontal";
    const first = sanitizeNode(record.first, state, depth + 1);
    const second =
      state.leafCount < MAX_EDITOR_LEAF_PANES
        ? sanitizeNode(record.second, state, depth + 1)
        : null;
    if (first && second) {
      state.seq += 1;
      return {
        kind: "split",
        id: cleanId(record.id, `split-${state.seq}`),
        direction,
        ratio: clampSplitRatio(typeof record.ratio === "number" ? record.ratio : 0.5),
        first,
        second,
      };
    }
    return first ?? second;
  }
  if (state.leafCount >= MAX_EDITOR_LEAF_PANES) return null;
  state.leafCount += 1;
  return sanitizeLeaf(record, `group-${state.leafCount}`);
}

function parseRepoRecord(raw: unknown): PersistedEditorRepoV2 | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const record = raw as {
    epoch?: unknown;
    tabs?: unknown;
    active?: unknown;
    root?: unknown;
    focusedGroupId?: unknown;
  };
  const epoch =
    typeof record.epoch === "number" && Number.isInteger(record.epoch) && record.epoch >= 0
      ? record.epoch
      : 0;

  // v2 format: recursive `root` tree
  if (record.root && typeof record.root === "object" && !Array.isArray(record.root)) {
    const root = sanitizeNode(record.root, { leafCount: 0, seq: 0 });
    if (!root) return null;
    const focused = cleanId(record.focusedGroupId, ROOT_GROUP_ID);
    return { epoch, root, focusedGroupId: focused };
  }

  // v1 format automatic upgrade: flat `tabs` + `active` -> single-leaf tree
  if (Array.isArray(record.tabs)) {
    const leaf = sanitizeLeaf({ id: ROOT_GROUP_ID, tabs: record.tabs, active: record.active }, ROOT_GROUP_ID);
    return {
      epoch,
      root: leaf,
      focusedGroupId: leaf.id,
    };
  }

  return null;
}

function parseBlobFromJson(rawJson: string | null): EditorBlobV2 {
  const out = emptyBlob();
  if (!rawJson) return out;
  try {
    const parsed: unknown = JSON.parse(rawJson);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return out;
    const repos = (parsed as { repos?: unknown }).repos;
    if (!repos || typeof repos !== "object" || Array.isArray(repos)) return out;
    for (const [repo, raw] of Object.entries(repos as Record<string, unknown>)) {
      const repoPath = repoKey(repo);
      if (!repoPath) continue;
      const parsedRepo = parseRepoRecord(raw);
      if (!parsedRepo) continue;
      out.repos[repoPath] = parsedRepo;
    }
    return out;
  } catch {
    return out;
  }
}

/**
 * Reads `v2` storage first and transparently merges any `v1` entries that have
 * not yet been upgraded to `v2`.
 */
function readBlob(storage: StorageLike): EditorBlobV2 {
  const v1 = parseBlobFromJson(storage.getItem(EDITOR_TAB_STORAGE_KEY));
  const v2 = parseBlobFromJson(storage.getItem(EDITOR_TAB_STORAGE_KEY_V2));
  const merged = emptyBlob();
  for (const [key, value] of Object.entries(v1.repos)) {
    merged.repos[key] = value;
  }
  for (const [key, value] of Object.entries(v2.repos)) {
    merged.repos[key] = value;
  }
  return merged;
}

function toEditorNode(node: PersistedGroupNode): EditorGroupNode {
  if (node.kind === "split") {
    return {
      kind: "split",
      id: node.id,
      direction: node.direction,
      ratio: clampSplitRatio(node.ratio),
      first: toEditorNode(node.first),
      second: toEditorNode(node.second),
    };
  }
  let previewSeen = false;
  const tabs = node.tabs.map((tab) => {
    const preview = tab.preview && !previewSeen;
    if (preview) previewSeen = true;
    return { path: tab.path, name: formatPathParts(tab.path).name, preview };
  });
  return {
    kind: "leaf",
    id: node.id,
    tabs: { tabs, active: node.active },
  };
}

function toPersistedNode(node: EditorGroupNode): PersistedGroupNode {
  if (node.kind === "split") {
    return {
      kind: "split",
      id: node.id,
      direction: node.direction,
      ratio: clampSplitRatio(node.ratio),
      first: toPersistedNode(node.first),
      second: toPersistedNode(node.second),
    };
  }
  const tabs = sanitizeTabs(node.tabs.tabs);
  const active = cleanPath(node.tabs.active);
  return {
    kind: "leaf",
    id: node.id,
    tabs,
    active: active && tabs.some((t) => t.path === active) ? active : tabs[0]?.path ?? null,
  };
}

function toTree(record: PersistedEditorRepoV2): EditorGroupTree {
  const root = toEditorNode(record.root);
  const leaves = listLeafGroups(root);
  const focusedGroupId = findLeafGroup(root, record.focusedGroupId)
    ? record.focusedGroupId
    : leaves[0]?.id ?? ROOT_GROUP_ID;
  return { root, focusedGroupId };
}

function collectPersistedPaths(node: PersistedGroupNode, out: Set<string>): void {
  if (node.kind === "leaf") {
    for (const tab of node.tabs) out.add(tab.path);
    return;
  }
  collectPersistedPaths(node.first, out);
  collectPersistedPaths(node.second, out);
}

/**
 * Loads the persisted `EditorGroupTree` for `repo`, automatically upgrading
 * legacy `v1` blobs into a single-leaf tree.
 */
export function loadPersistedEditorTree(
  repo: string,
  storage: StorageLike | null = browserStorage(),
): EditorGroupTree | null {
  const key = repoKey(repo);
  if (!storage || !key) return null;
  const record = readBlob(storage).repos[key];
  if (!record) return null;
  const tree = toTree(record);
  if (allOpenTabPaths(tree).length === 0) return null;
  return tree;
}

/**
 * Saves an `EditorGroupTree` in `v2` format.
 * @param commit when true, a snapshot that drops previously open files replaces
 * the saved one. Otherwise a shrinking snapshot is ignored.
 */
export function savePersistedEditorTree(
  repo: string,
  tree: EditorGroupTree,
  commit: boolean,
  storage: StorageLike | null = browserStorage(),
): boolean {
  const key = repoKey(repo);
  if (!storage || !key) return false;
  const blob = readBlob(storage);
  const previous = blob.repos[key];
  const nextRoot = toPersistedNode(tree.root);

  const prevPaths = new Set<string>();
  if (previous) collectPersistedPaths(previous.root, prevPaths);
  const nextPaths = new Set<string>();
  collectPersistedPaths(nextRoot, nextPaths);

  const lost = [...prevPaths].some((path) => !nextPaths.has(path));
  if (lost && !commit) return false;

  const focusedLeaf = findLeafGroup(tree.root, tree.focusedGroupId);
  const focusedGroupId = focusedLeaf?.id ?? getFocusedGroup(tree).id;

  delete blob.repos[key];
  blob.repos[key] = {
    epoch: (previous?.epoch ?? 0) + (lost ? 1 : 0),
    root: nextRoot,
    focusedGroupId,
  };

  const repos = Object.keys(blob.repos);
  if (repos.length > MAX_EDITOR_REPOS) {
    for (const extra of repos.slice(0, repos.length - MAX_EDITOR_REPOS)) {
      if (extra !== key) delete blob.repos[extra];
    }
  }

  try {
    storage.setItem(EDITOR_TAB_STORAGE_KEY_V2, JSON.stringify(blob));
    return true;
  } catch {
    return false;
  }
}

/**
 * Backward-compatible single-pane loader (returns the focused group's tabs).
 */
export function loadPersistedEditorTabs(
  repo: string,
  storage: StorageLike | null = browserStorage(),
): EditorTabState | null {
  const tree = loadPersistedEditorTree(repo, storage);
  if (!tree) return null;
  const focused: EditorGroupLeaf = getFocusedGroup(tree);
  return focused.tabs.tabs.length > 0 ? focused.tabs : null;
}

/**
 * Backward-compatible single-pane saver (persists as a single-leaf v2 tree).
 */
export function savePersistedEditorTabs(
  repo: string,
  state: { tabs: readonly { path: string; preview: boolean }[]; active: string | null },
  commit: boolean,
  storage: StorageLike | null = browserStorage(),
): boolean {
  const tabs: EditorTabState = {
    tabs: state.tabs.map((t) => ({
      path: t.path,
      name: formatPathParts(t.path).name,
      preview: t.preview === true,
    })),
    active: state.active,
  };
  return savePersistedEditorTree(repo, createSingleGroupTree(tabs), commit, storage);
}
