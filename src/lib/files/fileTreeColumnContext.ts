import type { Snippet } from "svelte";

/**
 * Svelte context key letting `FileTreeColumn` inject its single-pointer
 * `PaneResizeMenu` into the existing header of `FileTreePanel` without
 * changing `ExplorerRail`'s public props or adding a duplicate header bar.
 */
export const FILE_TREE_COLUMN_RESIZE_KEY = Symbol("waylode.fileTreeColumnResize");

export type FileTreeColumnResizeContext = Snippet;
