import { invoke } from "../ipc/invoke";
import { saveExport } from "../desktop/saveFile";
import { toastStore } from "../stores/toastStore";
import { formatError } from "../ui/formatError";
import type { MutationOutcome, MutationTarget } from "../stores/repoStore";

/**
 * Mirrors `DiffExportScope` in `src-tauri/src/commands/patch.rs`
 * (pinned by `scripts/enum-variant-contract.test.ts`).
 */
export type DiffExportScope = "unstaged" | "staged" | "head";

/**
 * Mirrors `PatchApplyMode` in `src-tauri/src/engine/git_writer.rs`
 * (pinned by `scripts/enum-variant-contract.test.ts`).
 */
export type PatchApplyMode = "working_tree" | "index" | "mailbox";

/** Mirrors `PatchDryRunReport` in `src-tauri/src/engine/git_writer.rs`. */
export interface PatchDryRunReport {
  files_changed: number;
  additions: number;
  deletions: number;
  clean: boolean;
  warnings: string[];
}

/** Mirrors `PatchPickSummary` in `src-tauri/src/commands/patch.rs`. */
export interface PatchPickSummary {
  session_token: string;
  file_name: string;
  byte_size: number;
  files_changed: number;
  additions: number;
  deletions: number;
  clean: boolean;
  warnings: string[];
  default_mode: PatchApplyMode;
}

/** Mirrors `PatchApplyOutcome` in `src-tauri/src/engine/git_writer.rs`. */
export interface PatchApplyOutcome {
  applied: boolean;
  conflicted: boolean;
  summary: string;
}

export function suggestedCommitPatchName(commitId: string, summary?: string | null): string {
  const short = commitId.trim().slice(0, 8) || "commit";
  const slug = (summary ?? "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
  return slug ? `${short}-${slug}.patch` : `${short}.patch`;
}

/**
 * Exports a single commit via `git format-patch --stdout -1 <oid>` through the
 * native save panel and shows a success toast. Cancellation is a quiet no-op.
 */
export async function exportCommitPatch(
  repoPath: string,
  commitId: string,
  suggestedName?: string,
): Promise<string | null> {
  try {
    const saved = await invoke<string | null>("cmd_export_commit_patch", {
      repoPath,
      commitId,
      suggestedName: suggestedName ?? null,
    });
    if (saved) {
      toastStore.success(`Exported patch to ${saved}`);
    }
    return saved;
  } catch (error: unknown) {
    toastStore.error(formatError(error));
    return null;
  }
}

/**
 * Exports a local working-tree or staged diff via `git diff` through the
 * native save panel and shows a success toast. Cancellation is a quiet no-op.
 */
export async function exportDiffPatch(
  repoPath: string,
  scope: DiffExportScope = "head",
  filePath?: string | null,
  suggestedName?: string,
): Promise<string | null> {
  try {
    const saved = await invoke<string | null>("cmd_export_diff_patch", {
      repoPath,
      scope,
      filePath: filePath ?? null,
      suggestedName: suggestedName ?? null,
    });
    if (saved) {
      toastStore.success(`Exported diff patch to ${saved}`);
    }
    return saved;
  } catch (error: unknown) {
    toastStore.error(formatError(error));
    return null;
  }
}

/**
 * Exports already-rendered unified diff text (e.g. from `UnifiedPatchView`)
 * using `ExportKind::Patch` (`cmd_save_export` in Tauri, anchor fallback in
 * browser harnesses). Cancellation is handled without error.
 */
export async function exportUnifiedPatchText(
  patch: string,
  fileName = "diff.patch",
): Promise<boolean> {
  if (!patch.trim()) {
    toastStore.error("There is no patch content to export.");
    return false;
  }
  try {
    const outcome = await saveExport({
      kind: "patch",
      fileName,
      data: patch,
    });
    if (outcome.status === "saved") {
      toastStore.success(`Exported patch to ${outcome.fileName}`);
      return true;
    }
    if (outcome.status === "requested") {
      toastStore.success(`Download started for ${outcome.fileName}`);
      return true;
    }
    return false;
  } catch (error: unknown) {
    toastStore.error(formatError(error));
    return false;
  }
}

/** Opens the native picker in Rust and returns a bounded dry-run summary + opaque token. */
export function pickPatchFile(
  repoPath: string,
  defaultMode: PatchApplyMode,
): Promise<PatchPickSummary | null> {
  return invoke<PatchPickSummary | null>("cmd_pick_patch_file", {
    repoPath,
    defaultMode,
  });
}

/** Re-runs dry-run validation for an already picked patch session when the user changes mode. */
export function checkPatchSession(
  repoPath: string,
  sessionToken: string,
  mode: PatchApplyMode,
): Promise<PatchDryRunReport> {
  return invoke<PatchDryRunReport>("cmd_check_patch_session", {
    repoPath,
    sessionToken,
    mode,
  });
}

/** Discards a cached patch session when the user cancels the confirmation dialog. */
export function discardPatchSession(sessionToken: string): Promise<void> {
  return invoke<void>("cmd_discard_patch_session", { sessionToken });
}

export interface ApplyPatchFlowDeps {
  applySession: (
    sessionToken: string,
    mode: PatchApplyMode,
    threeWay: boolean,
    target?: MutationTarget | null,
  ) => Promise<MutationOutcome<PatchApplyOutcome>>;
}
