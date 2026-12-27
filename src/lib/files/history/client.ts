// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../../ipc/invoke";
import type { FileHistoryPage } from "./types";

export interface FileHistoryQuery {
  /** Where to start; HEAD when absent. For a later page, the first page's `revision`. */
  revision?: string | null;
  /** Commits in the page. The backend defaults to 50 and answers at most 200. */
  limit?: number | null;
  /** Commits already read. */
  skip?: number | null;
}

/** One page of the commits that changed a file, newest first, followed across renames. */
export function getFileHistory(
  repoPath: string,
  filePath: string,
  { revision = null, limit = null, skip = null }: FileHistoryQuery = {},
): Promise<FileHistoryPage> {
  return invoke<FileHistoryPage>("cmd_get_file_history", { repoPath, filePath, revision, limit, skip });
}
