/**
 * Wire types for the dedicated Patch Drawer, mirroring Rust structs and enums in
 * `src-tauri/src/engine/patch_session.rs`.
 */

/** Mirrors `PatchDryRunStatus` in `src-tauri/src/engine/patch_session.rs`. */
export type PatchDryRunStatus = "clean" | "three_way" | "conflict";

/** Mirrors `PatchApplyMode` in `src-tauri/src/engine/patch_session.rs`. */
export type PatchApplyMode = "working_tree" | "index" | "mailbox";

/** Mirrors `PatchExportSource` in `src-tauri/src/engine/patch_session.rs`. */
export type PatchExportSource = "single_commit" | "commit_range" | "working_tree" | "staged";

export interface PatchFileStat {
  path: string;
  additions: number;
  deletions: number;
  binary: boolean;
}

export interface PatchQueueItemSummary {
  index: number;
  source_name: string;
  author_name: string;
  author_email: string;
  date: string;
  subject: string;
  message_id: string;
  has_mailbox_headers: boolean;
  dry_run_status: PatchDryRunStatus;
  dry_run_message: string;
  files_changed: number;
  additions: number;
  deletions: number;
  file_stats: PatchFileStat[];
  diff_preview: string;
  truncated: boolean;
  total_bytes: number;
}

export interface PatchSessionSnapshot {
  session_id: string;
  repo_path: string;
  patches: PatchQueueItemSummary[];
  total_bytes: number;
}

export interface PatchExportOptions {
  source: PatchExportSource;
  commit_id: string | null;
  base_ref: string | null;
  head_ref: string | null;
  subject_prefix: string | null;
  reroll_count: number | null;
  cover_letter: boolean;
}

export interface PatchExportPreviewFile {
  file_name: string;
  subject: string;
  files_changed: number;
  additions: number;
  deletions: number;
}

export interface PatchExportPreview {
  files: PatchExportPreviewFile[];
  combined_patch: string;
  truncated: boolean;
  total_bytes: number;
  total_additions: number;
  total_deletions: number;
  suggested_name: string;
}

export interface PatchApplyResult {
  applied_count: number;
  mode: PatchApplyMode;
  stopped_on_conflict: boolean;
  message: string;
}

export interface PatchFolderExportResult {
  folder_name: string;
  files: string[];
}

export type PatchDrawerTab = "export" | "apply";

export interface PatchDrawerOpenDetail {
  tab?: PatchDrawerTab;
  commitId?: string | null;
  /** Preselects the Export tab's source (native menu "Export Working Tree Diff"). */
  source?: PatchExportSource;
  /** Preselects the Apply tab's mode (native menu "Apply Patch File" / "Apply Mailbox Series"). */
  applyMode?: PatchApplyMode;
}

/** Dispatches the global event that opens the slide-over Patch Drawer. */
export function openPatchDrawer(detail: PatchDrawerOpenDetail = {}): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent<PatchDrawerOpenDetail>("gitpulse:patch-drawer", { detail }));
}
