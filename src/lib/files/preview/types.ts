// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Wire types of `cmd_get_file_preview` (Rust `waylode_explorer::formats`).
 * Snake case on purpose: `check:types` compares these names with the structs.
 */

export interface TablePreview {
  delimiter: string;
  header: string[];
  rows: string[][];
  /** A floor when `truncated`. */
  total_rows: number;
  truncated: boolean;
  ragged_rows: number;
}

export interface NotebookOutput {
  /** `text`, `image`, `error` or `omitted`. */
  output_type: string;
  mime: string;
  data: string;
}

export interface NotebookCell {
  /** `code`, `markdown` or `raw`. */
  cell_type: string;
  source: string;
  execution_count: number | null;
  outputs: NotebookOutput[];
}

export interface NotebookPreview {
  language: string;
  cells: NotebookCell[];
  total_cells: number;
  truncated: boolean;
}

export interface ArchiveEntry {
  path: string;
  size: number;
  is_dir: boolean;
  unsafe_path: boolean;
}

export interface ArchivePreview {
  format: string;
  entries: ArchiveEntry[];
  total_entries: number;
  truncated: boolean;
}

export type FilePreview =
  | ({ kind: "table" } & TablePreview)
  | ({ kind: "notebook" } & NotebookPreview)
  | ({ kind: "archive" } & ArchivePreview)
  | { kind: "unreadable"; reason: string }
  | { kind: "none" };
