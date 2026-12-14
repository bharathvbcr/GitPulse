/**
 * Recursive binary split-pane layout tree for `FileViewer.svelte`.
 *
 * Each leaf owns its own `EditorTabState` (tab strip + active file), while
 * document text, drafts, and save serialization remain shared in
 * `openDocuments.ts`. Split depth is capped at `MAX_EDITOR_LEAF_PANES` (4) so
 * every visible editor can respect `FILE_EDITOR_MIN_WIDTH`.
 */

import {
  activateEditorTab,
  closeEditorTab,
  closeEditorTabs,
  emptyEditorTabs,
  openPinned,
  openPreview,
  pinEditorTab,
  type EditorTabState,
} from "./editorTabs";

export type SplitDirection = "horizontal" | "vertical";

export interface EditorGroupLeaf {
  readonly kind: "leaf";
  readonly id: string;
  readonly tabs: EditorTabState;
}

export interface EditorGroupSplit {
  readonly kind: "split";
  readonly id: string;
  readonly direction: SplitDirection;
  /** Fraction [MIN_SPLIT_RATIO, MAX_SPLIT_RATIO] allocated to `first`. */
  readonly ratio: number;
  readonly first: EditorGroupNode;
  readonly second: EditorGroupNode;
}

export type EditorGroupNode = EditorGroupLeaf | EditorGroupSplit;

export interface EditorGroupTree {
  readonly root: EditorGroupNode;
  readonly focusedGroupId: string;
}

export const MAX_EDITOR_LEAF_PANES = 4;
export const MIN_SPLIT_RATIO = 0.15;
export const MAX_SPLIT_RATIO = 0.85;
export const DEFAULT_SPLIT_RATIO = 0.5;
export const ROOT_GROUP_ID = "group-1";

export function clampSplitRatio(ratio: number): number {
  if (!Number.isFinite(ratio)) return DEFAULT_SPLIT_RATIO;
  return Math.min(MAX_SPLIT_RATIO, Math.max(MIN_SPLIT_RATIO, ratio));
}

export function createSingleGroupTree(
  tabs: EditorTabState = emptyEditorTabs(),
  id: string = ROOT_GROUP_ID,
): EditorGroupTree {
  return {
    root: { kind: "leaf", id, tabs },
    focusedGroupId: id,
  };
}

export function listLeafGroups(node: EditorGroupNode): EditorGroupLeaf[] {
  if (node.kind === "leaf") return [node];
  return [...listLeafGroups(node.first), ...listLeafGroups(node.second)];
}

export function countLeafGroups(node: EditorGroupNode): number {
  if (node.kind === "leaf") return 1;
  return countLeafGroups(node.first) + countLeafGroups(node.second);
}

/**
 * Counts how many horizontal columns the tree currently spans (used to decide
 * whether a narrow container should collapse to the focused leaf).
 */
export function horizontalPaneSpan(node: EditorGroupNode): number {
  if (node.kind === "leaf") return 1;
  if (node.direction === "horizontal") {
    return horizontalPaneSpan(node.first) + horizontalPaneSpan(node.second);
  }
  return Math.max(horizontalPaneSpan(node.first), horizontalPaneSpan(node.second));
}

export function findLeafGroup(
  node: EditorGroupNode,
  groupId: string,
): EditorGroupLeaf | null {
  if (node.kind === "leaf") return node.id === groupId ? node : null;
  return findLeafGroup(node.first, groupId) ?? findLeafGroup(node.second, groupId);
}

export function getFocusedGroup(tree: EditorGroupTree): EditorGroupLeaf {
  return findLeafGroup(tree.root, tree.focusedGroupId) ?? listLeafGroups(tree.root)[0]!;
}

export function canSplitGroup(tree: EditorGroupTree): boolean {
  return countLeafGroups(tree.root) < MAX_EDITOR_LEAF_PANES;
}

function collectNodeIds(node: EditorGroupNode, out: Set<string>): void {
  out.add(node.id);
  if (node.kind === "split") {
    collectNodeIds(node.first, out);
    collectNodeIds(node.second, out);
  }
}

function nextUniqueId(root: EditorGroupNode, prefix: string): string {
  const used = new Set<string>();
  collectNodeIds(root, used);
  let n = 1;
  while (used.has(`${prefix}-${n}`)) n += 1;
  return `${prefix}-${n}`;
}

function replaceNode(
  node: EditorGroupNode,
  targetId: string,
  replacer: (leaf: EditorGroupLeaf) => EditorGroupNode,
): EditorGroupNode {
  if (node.kind === "leaf") {
    return node.id === targetId ? replacer(node) : node;
  }
  const nextFirst = replaceNode(node.first, targetId, replacer);
  const nextSecond = replaceNode(node.second, targetId, replacer);
  if (nextFirst === node.first && nextSecond === node.second) return node;
  return { ...node, first: nextFirst, second: nextSecond };
}

/**
 * Splits `groupId` in `direction`, creating a new sibling leaf.
 * If `initialPath` is given, the new leaf opens that file pinned; otherwise
 * it opens the current group's active file (if any) so side-by-side comparison
 * starts populated. Returns unchanged if the tree is already at `MAX_EDITOR_LEAF_PANES`.
 */
export function splitGroup(
  tree: EditorGroupTree,
  groupId: string,
  direction: SplitDirection,
  initialPath?: string | null,
): EditorGroupTree {
  if (!canSplitGroup(tree)) return tree;
  const target = findLeafGroup(tree.root, groupId);
  if (!target) return tree;

  const newLeafId = nextUniqueId(tree.root, "group");
  const splitId = nextUniqueId(tree.root, "split");
  const seedPath = initialPath !== undefined ? initialPath : target.tabs.active;
  const newTabs = seedPath ? openPinned(emptyEditorTabs(), seedPath) : emptyEditorTabs();
  const newLeaf: EditorGroupLeaf = { kind: "leaf", id: newLeafId, tabs: newTabs };

  const nextRoot = replaceNode(tree.root, groupId, (leaf) => ({
    kind: "split",
    id: splitId,
    direction,
    ratio: DEFAULT_SPLIT_RATIO,
    first: leaf,
    second: newLeaf,
  }));

  return {
    root: nextRoot,
    focusedGroupId: newLeafId,
  };
}

function removeLeaf(node: EditorGroupNode, groupId: string): EditorGroupNode | null {
  if (node.kind === "leaf") {
    return node.id === groupId ? null : node;
  }
  const nextFirst = removeLeaf(node.first, groupId);
  if (nextFirst === null) return node.second;
  const nextSecond = removeLeaf(node.second, groupId);
  if (nextSecond === null) return node.first;
  if (nextFirst === node.first && nextSecond === node.second) return node;
  return { ...node, first: nextFirst, second: nextSecond };
}

/**
 * Closes a leaf group and collapses its parent split, promoting its sibling.
 * A single-leaf tree cannot be removed (its tabs are cleared instead if desired).
 */
export function closeGroup(tree: EditorGroupTree, groupId: string): EditorGroupTree {
  const leaves = listLeafGroups(tree.root);
  if (leaves.length <= 1) return tree;
  const idx = leaves.findIndex((leaf) => leaf.id === groupId);
  if (idx < 0) return tree;

  const nextRoot = removeLeaf(tree.root, groupId);
  if (!nextRoot) return tree;

  const remaining = listLeafGroups(nextRoot);
  const nextFocus =
    tree.focusedGroupId === groupId
      ? remaining[Math.min(idx, remaining.length - 1)]?.id ?? remaining[0]!.id
      : tree.focusedGroupId;

  return {
    root: nextRoot,
    focusedGroupId: nextFocus,
  };
}

function mapSplitRatio(
  node: EditorGroupNode,
  splitId: string,
  ratio: number,
): EditorGroupNode {
  if (node.kind === "leaf") return node;
  if (node.id === splitId) {
    const clamped = clampSplitRatio(ratio);
    return clamped === node.ratio ? node : { ...node, ratio: clamped };
  }
  const nextFirst = mapSplitRatio(node.first, splitId, ratio);
  const nextSecond = mapSplitRatio(node.second, splitId, ratio);
  if (nextFirst === node.first && nextSecond === node.second) return node;
  return { ...node, first: nextFirst, second: nextSecond };
}

export function updateSplitRatio(
  tree: EditorGroupTree,
  splitId: string,
  ratio: number,
): EditorGroupTree {
  const nextRoot = mapSplitRatio(tree.root, splitId, ratio);
  return nextRoot === tree.root ? tree : { ...tree, root: nextRoot };
}

export function focusGroup(tree: EditorGroupTree, groupId: string): EditorGroupTree {
  if (tree.focusedGroupId === groupId) return tree;
  if (!findLeafGroup(tree.root, groupId)) return tree;
  return { ...tree, focusedGroupId: groupId };
}

export function cycleFocusGroup(tree: EditorGroupTree, delta: 1 | -1 = 1): EditorGroupTree {
  const leaves = listLeafGroups(tree.root);
  if (leaves.length <= 1) return tree;
  const idx = leaves.findIndex((leaf) => leaf.id === tree.focusedGroupId);
  const current = idx >= 0 ? idx : 0;
  const nextIdx = (current + delta + leaves.length) % leaves.length;
  return { ...tree, focusedGroupId: leaves[nextIdx]!.id };
}

export function updateLeafTabs(
  tree: EditorGroupTree,
  groupId: string,
  updater: (tabs: EditorTabState) => EditorTabState,
): EditorGroupTree {
  const nextRoot = replaceNode(tree.root, groupId, (leaf) => {
    const nextTabs = updater(leaf.tabs);
    return nextTabs === leaf.tabs ? leaf : { ...leaf, tabs: nextTabs };
  });
  return nextRoot === tree.root ? tree : { ...tree, root: nextRoot };
}

export function openFileInGroup(
  tree: EditorGroupTree,
  groupId: string,
  path: string,
  mode: "preview" | "pinned" = "preview",
  isDirty: (path: string) => boolean = () => false,
): EditorGroupTree {
  if (!path) return tree;
  const targetId = findLeafGroup(tree.root, groupId) ? groupId : getFocusedGroup(tree).id;
  const next = updateLeafTabs(tree, targetId, (tabs) =>
    mode === "pinned" ? openPinned(tabs, path) : openPreview(tabs, path, isDirty),
  );
  return focusGroup(next, targetId);
}

/**
 * Opens `path` in an adjacent split group:
 * - If another leaf already exists, opens `path` pinned in the next leaf and focuses it.
 * - Otherwise splits the focused leaf in `direction` with `path` pinned.
 * - If already at `MAX_EDITOR_LEAF_PANES`, falls back to opening in the next leaf.
 */
export function openFileInSplit(
  tree: EditorGroupTree,
  path: string,
  direction: SplitDirection = "horizontal",
): EditorGroupTree {
  if (!path) return tree;
  const leaves = listLeafGroups(tree.root);
  if (leaves.length > 1) {
    const currentIdx = leaves.findIndex((leaf) => leaf.id === tree.focusedGroupId);
    const nextLeaf = leaves[((currentIdx >= 0 ? currentIdx : 0) + 1) % leaves.length]!;
    return openFileInGroup(tree, nextLeaf.id, path, "pinned");
  }
  return splitGroup(tree, getFocusedGroup(tree).id, direction, path);
}

export function activateTabInGroup(
  tree: EditorGroupTree,
  groupId: string,
  path: string,
): EditorGroupTree {
  return focusGroup(
    updateLeafTabs(tree, groupId, (tabs) => activateEditorTab(tabs, path)),
    groupId,
  );
}

export function pinTabInGroup(
  tree: EditorGroupTree,
  groupId: string,
  path: string,
): EditorGroupTree {
  return updateLeafTabs(tree, groupId, (tabs) => pinEditorTab(tabs, path));
}

export function closeTabInGroup(
  tree: EditorGroupTree,
  groupId: string,
  path: string,
): EditorGroupTree {
  const next = updateLeafTabs(tree, groupId, (tabs) => closeEditorTab(tabs, path));
  const leaf = findLeafGroup(next.root, groupId);
  if (leaf && leaf.tabs.tabs.length === 0 && countLeafGroups(next.root) > 1) {
    return closeGroup(next, groupId);
  }
  return next;
}

export function closeTabsInGroup(
  tree: EditorGroupTree,
  groupId: string,
  paths: readonly string[],
): EditorGroupTree {
  const next = updateLeafTabs(tree, groupId, (tabs) => closeEditorTabs(tabs, paths));
  const leaf = findLeafGroup(next.root, groupId);
  if (leaf && leaf.tabs.tabs.length === 0 && countLeafGroups(next.root) > 1) {
    return closeGroup(next, groupId);
  }
  return next;
}

/** Deduplicated open tab paths across every leaf in the tree, focused group first. */
export function allOpenTabPaths(tree: EditorGroupTree): string[] {
  const focused = getFocusedGroup(tree);
  const seen = new Set<string>();
  const out: string[] = [];
  const pushGroup = (leaf: EditorGroupLeaf) => {
    if (leaf.tabs.active && !seen.has(leaf.tabs.active)) {
      seen.add(leaf.tabs.active);
      out.push(leaf.tabs.active);
    }
    for (const tab of leaf.tabs.tabs) {
      if (!seen.has(tab.path)) {
        seen.add(tab.path);
        out.push(tab.path);
      }
    }
  };
  pushGroup(focused);
  for (const leaf of listLeafGroups(tree.root)) {
    if (leaf.id !== focused.id) pushGroup(leaf);
  }
  return out;
}
