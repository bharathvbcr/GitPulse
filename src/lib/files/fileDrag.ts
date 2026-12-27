// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a dragged file or folder carries, whichever surface it leaves from: the
 * file trees, the sidebar's changes, a dock Files tab.
 */

import type { DropZoneRegistry, FileDragOrigin } from "../terminal/dropZoneRegistry";

/** One absolute path: the first of the drag. */
export const FILE_PATH_TYPE = "application/x-waylode-filepath";
/** Every absolute path of the drag, as a JSON array. */
export const FILE_PATHS_TYPE = "application/x-waylode-filepaths";

export interface DraggedRow {
  /** Relative to the checkout, with forward slashes. */
  path: string;
  kind: "file" | "dir";
}

/** `path` inside `base`, spelled with the separator `base` uses. */
export function absoluteIn(base: string, path: string): string {
  const root = base.replace(/[\\/]+$/, "");
  if (!root) return base.startsWith("/") ? `/${path}` : path;
  return root.includes("\\") ? `${root}\\${path.replace(/\//g, "\\")}` : `${root}/${path}`;
}

/** Fills a `dragstart` with `rows` of the checkout at `base` and records the drag. */
export function startFileDrag(
  transfer: DataTransfer | null,
  registry: Pick<DropZoneRegistry, "beginInAppDrag">,
  base: string,
  rows: readonly DraggedRow[],
  origin: Exclude<FileDragOrigin, "native"> = "files",
): void {
  if (rows.length === 0) return;
  const paths = rows.map((row) => absoluteIn(base, row.path));
  if (transfer) {
    transfer.setData(FILE_PATH_TYPE, paths[0]);
    transfer.setData(FILE_PATHS_TYPE, JSON.stringify(paths));
    transfer.setData("text/plain", rows.map((row) => row.path).join("\n"));
    // A dock tab is also moved along its strip, so it allows both.
    transfer.effectAllowed = origin === "dock" ? "copyMove" : "copy";
  }
  registry.beginInAppDrag(paths, rows.every((row) => row.kind === "file"), origin);
}

/**
 * The files a page drag carries, or null when it carries none. `paths` is empty
 * while a browser hides the data (every event but `drop`) and the source did
 * not record its drag.
 */
export function readFileDrag(
  transfer: DataTransfer | null,
  registry: Pick<DropZoneRegistry, "currentInAppDrag">,
): { paths: string[]; filesOnly: boolean } | null {
  const recorded = registry.currentInAppDrag();
  if (recorded) return { paths: recorded.paths, filesOnly: recorded.filesOnly };
  if (!transfer || !transfer.types.includes(FILE_PATH_TYPE)) return null;
  const single = transfer.getData(FILE_PATH_TYPE);
  // Only this module writes the list, and only beside a recorded drag.
  return { paths: single.trim() ? [single] : [], filesOnly: true };
}
