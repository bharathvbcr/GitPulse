// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../../ipc/invoke";
import type { FilePreview } from "./types";

/** The structured preview of a file in a repository, or in a browsed plain folder. */
export function fetchFilePreview(root: string, filePath: string, folder: boolean): Promise<FilePreview> {
  return invoke<FilePreview>("cmd_get_file_preview", { repoPath: root, filePath, folderMode: folder });
}
