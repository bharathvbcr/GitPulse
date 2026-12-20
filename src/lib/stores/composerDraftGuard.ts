// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Shared unsaved-draft confirmation guard for authoring composers.
 *
 * Uses `askConfirm` from `modalStore` instead of `window.confirm` because
 * WKWebView ignores native browser confirm dialogs. Clean/empty composers
 * proceed immediately without interrupting the user.
 */
import { askConfirm, type ConfirmPromptOptions } from "./modalStore";

export interface DiscardDraftGuardOptions {
  /** Whether the composer currently holds unsaved user content. */
  dirty: boolean;
  /** Dialog title shown when `dirty` is true. */
  title?: string;
  /** Dialog body shown when `dirty` is true. */
  message?: string;
  /** Label for the destructive confirm button. */
  confirmLabel?: string;
  /** Label for the cancel button that keeps editing. */
  cancelLabel?: string;
  /** Confirmation function override for unit tests; defaults to `askConfirm`. */
  confirm?: (options: Omit<ConfirmPromptOptions, "mode">) => Promise<boolean>;
}

const DEFAULT_TITLE = "Discard unsaved draft?";
const DEFAULT_MESSAGE = "Your unsaved text will be discarded.";
const DEFAULT_CONFIRM_LABEL = "Discard draft";
const DEFAULT_CANCEL_LABEL = "Keep editing";

/**
 * Resolves `true` immediately when `dirty` is false; otherwise opens an in-app
 * confirmation dialog via `askConfirm` and resolves `true` only on explicit
 * confirmation.
 */
export async function confirmDiscardDraft(options: DiscardDraftGuardOptions): Promise<boolean> {
  if (!options.dirty) return true;
  const confirmFn = options.confirm ?? askConfirm;
  return confirmFn({
    title: options.title ?? DEFAULT_TITLE,
    message: options.message ?? DEFAULT_MESSAGE,
    confirmLabel: options.confirmLabel ?? DEFAULT_CONFIRM_LABEL,
    cancelLabel: options.cancelLabel ?? DEFAULT_CANCEL_LABEL,
    destructive: true,
  });
}

/**
 * Guards a destructive composer action (Cancel, Escape, line switch) behind
 * {@link confirmDiscardDraft}. Runs `onProceed` only when the composer is
 * clean or the user explicitly confirms discarding the draft.
 */
export async function guardDraftAction(
  options: DiscardDraftGuardOptions,
  onProceed: () => void | Promise<void>,
): Promise<boolean> {
  const ok = await confirmDiscardDraft(options);
  if (!ok) return false;
  await onProceed();
  return true;
}
