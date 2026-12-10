import { invoke } from "../ipc/invoke";
import type { Guarded } from "../stores/harnessStore";
import type {
  PatchApplyMode,
  PatchApplyResult,
  PatchDryRunStatus,
  PatchExportOptions,
  PatchExportPreview,
  PatchFolderExportResult,
  PatchQueueItemSummary,
  PatchSessionSnapshot,
} from "./types";

export async function previewExportPatch(
  repoPath: string,
  options: PatchExportOptions,
): Promise<PatchExportPreview> {
  return invoke<PatchExportPreview>("cmd_patch_preview_export", {
    repoPath,
    options,
  });
}

export async function exportPatchSeriesToFolder(
  repoPath: string,
  options: PatchExportOptions,
): Promise<PatchFolderExportResult | null> {
  return invoke<PatchFolderExportResult | null>("cmd_patch_export_folder", {
    repoPath,
    options,
  });
}

export async function openPatchSession(repoPath: string): Promise<PatchSessionSnapshot | null> {
  return invoke<PatchSessionSnapshot | null>("cmd_patch_open_session", {
    repoPath,
  });
}

export async function closePatchSession(sessionId: string): Promise<void> {
  await invoke<void>("cmd_patch_close_session", {
    sessionId,
  });
}

export interface ApplyPatchSessionRequest {
  repoPath: string;
  sessionId: string;
  selectedIndices: number[];
  mode: PatchApplyMode;
  threeWay: boolean;
  reject: boolean;
  signoff: boolean;
}

export async function applyPatchSession(
  req: ApplyPatchSessionRequest,
): Promise<Guarded<PatchApplyResult>> {
  return invoke<Guarded<PatchApplyResult>>("cmd_patch_apply_session", {
    repoPath: req.repoPath,
    sessionId: req.sessionId,
    selectedIndices: req.selectedIndices,
    mode: req.mode,
    threeWay: req.threeWay,
    reject: req.reject,
    signoff: req.signoff,
  });
}

/** Human-readable badge label for a patch dry-run status. */
export function dryRunBadgeLabel(status: PatchDryRunStatus): string {
  switch (status) {
    case "clean":
      return "Clean";
    case "three_way":
      return "3-way";
    case "conflict":
      return "Conflict";
  }
}

/** Design-system chip tone for a patch dry-run status. */
export function dryRunBadgeTone(status: PatchDryRunStatus): "ok" | "warn" | "danger" {
  switch (status) {
    case "clean":
      return "ok";
    case "three_way":
      return "warn";
    case "conflict":
      return "danger";
  }
}

/** Returns sorted selected indices from a boolean selection map. */
export function selectedPatchIndices(
  patches: readonly PatchQueueItemSummary[],
  checked: Readonly<Record<number, boolean>>,
): number[] {
  const indices: number[] = [];
  for (const patch of patches) {
    if (checked[patch.index] !== false) {
      indices.push(patch.index);
    }
  }
  return indices;
}

/** Summarizes queue dry-run counts for the Apply tab header. */
export function summarizePatchQueue(patches: readonly PatchQueueItemSummary[]): {
  total: number;
  clean: number;
  threeWay: number;
  conflicts: number;
} {
  let clean = 0;
  let threeWay = 0;
  let conflicts = 0;
  for (const patch of patches) {
    if (patch.dry_run_status === "clean") clean += 1;
    else if (patch.dry_run_status === "three_way") threeWay += 1;
    else conflicts += 1;
  }
  return { total: patches.length, clean, threeWay, conflicts };
}
