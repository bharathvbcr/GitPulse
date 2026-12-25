// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Wire types of `cmd_get_file_history` (Rust `engine::file_commits`). */

export interface FileHistoryEntry {
  commit_id: string;
  author: string;
  /** Author time in seconds since the epoch; 0 when the commit has none that can be read. */
  timestamp: number;
  summary: string;
  /** The file's path in this commit. Older entries differ once a rename is crossed. */
  path: string;
  /** Set on the commit that renamed or copied the file here from another path. */
  previous_path: string | null;
  /** `added`, `modified`, `deleted`, `renamed`, `copied` or `type_changed`. */
  change: string;
  /** Null for a binary file, where Git counts no lines. */
  additions: number | null;
  deletions: number | null;
}

export interface FileHistoryPage {
  entries: FileHistoryEntry[];
  /** More commits exist past these; ask again with `skip` moved on by `entries.length`. */
  has_more: boolean;
  /**
   * The commit the read started at. Pass it back as `revision` with `skip` for the
   * next page, so the pages stay in step when the branch moves. Absent when the
   * repository has no commits yet.
   */
  revision?: string;
  /**
   * Present and true when the list ends at a shallow clone's edge: older commits
   * may exist that this clone does not have, and an oldest entry marked `added`
   * is only where the clone begins.
   */
  shallow?: boolean;
}
