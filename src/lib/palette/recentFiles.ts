// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The files looked at lately in each repository, for the palette to offer
 * first. In memory: what survives a restart is what was opened from the
 * palette itself (its usage history).
 */
import type { Readable } from "svelte/store";

export const MAX_RECENT_FILES = 30;
const MAX_REPOSITORIES = 12;

const recent = new Map<string, string[]>();

export function noteFileOpened(repoPath: string, path: string): void {
  const files = [path, ...(recent.get(repoPath) ?? []).filter((held) => held !== path)].slice(0, MAX_RECENT_FILES);
  recent.delete(repoPath);
  recent.set(repoPath, files);
  for (const oldest of recent.keys()) {
    if (recent.size <= MAX_REPOSITORIES) break;
    recent.delete(oldest);
  }
}

/** Newest first. */
export function recentFiles(repoPath: string): readonly string[] {
  return recent.get(repoPath) ?? [];
}

export function forgetRecentFiles(): void {
  recent.clear();
}

/** Notes every file the repository page opens, until the returned function runs. */
export function trackRecentFiles(source: Readable<{ currentPath: string | null; selectedFilePath: string | null }>): () => void {
  let seenRepo: string | null = null;
  let seenFile: string | null = null;
  return source.subscribe(({ currentPath, selectedFilePath }) => {
    if (currentPath === seenRepo && selectedFilePath === seenFile) return;
    seenRepo = currentPath;
    seenFile = selectedFilePath;
    if (currentPath && selectedFilePath) noteFileOpened(currentPath, selectedFilePath);
  });
}
