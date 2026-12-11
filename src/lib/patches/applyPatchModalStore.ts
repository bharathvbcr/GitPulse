import { writable } from "svelte/store";
import type { MutationTarget } from "../stores/repoStore";
import {
  discardPatchSession,
  pickPatchFile,
  type PatchApplyMode,
  type PatchPickSummary,
} from "./patchActions";
import { toastStore } from "../stores/toastStore";
import { formatError } from "../ui/formatError";

export interface ApplyPatchModalState {
  repoPath: string;
  target?: MutationTarget | null;
  summary: PatchPickSummary;
}

export const applyPatchModal = writable<ApplyPatchModalState | null>(null);

/**
 * Opens the native file picker for `.patch`, `.diff`, or `.mbox`, runs the
 * backend dry-run check, and opens the compact confirmation dialog.
 * Cancellation of the file picker is a quiet no-op.
 */
export async function openApplyPatchDialog(
  repoPath: string,
  defaultMode: PatchApplyMode,
  target?: MutationTarget | null,
): Promise<boolean> {
  try {
    const summary = await pickPatchFile(repoPath, defaultMode);
    if (!summary) return false;
    applyPatchModal.set({ repoPath, target, summary });
    return true;
  } catch (error: unknown) {
    toastStore.error(formatError(error));
    return false;
  }
}

/** Closes the modal and discards the cached backend session token if requested. */
export function closeApplyPatchDialog(discardToken?: string): void {
  applyPatchModal.set(null);
  if (discardToken) {
    void discardPatchSession(discardToken).catch(() => {});
  }
}
