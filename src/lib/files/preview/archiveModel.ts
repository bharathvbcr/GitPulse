// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { ArchiveEntry } from "./types";

export type ArchiveSort = "archive" | "path" | "size";

/** Entry indexes in display order; the filter is a case-insensitive part of the path. */
export function archiveView(entries: readonly ArchiveEntry[], filter: string, sort: ArchiveSort): number[] {
  const needle = filter.trim().toLowerCase();
  const view: number[] = [];
  entries.forEach((entry, i) => {
    if (!needle || entry.path.toLowerCase().includes(needle)) view.push(i);
  });
  if (sort === "path") view.sort((a, b) => (entries[a].path < entries[b].path ? -1 : entries[a].path > entries[b].path ? 1 : a - b));
  if (sort === "size") view.sort((a, b) => entries[b].size - entries[a].size || a - b);
  return view;
}

export function archiveTotals(entries: readonly ArchiveEntry[]) {
  let files = 0;
  let bytes = 0;
  let unsafe = 0;
  for (const entry of entries) {
    if (!entry.is_dir) {
      files += 1;
      bytes += entry.size;
    }
    if (entry.unsafe_path) unsafe += 1;
  }
  return { files, bytes, unsafe };
}

/**
 * The path with control and text-direction characters spelled out. An archive
 * can name a file so that `exe.txt` is what a reader sees; this shows the name.
 */
export function visiblePath(path: string): string {
  // eslint-disable-next-line no-control-regex
  return path.replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]/g, (char) =>
    `\\u${char.charCodeAt(0).toString(16).padStart(4, "0")}`,
  );
}
