// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

export interface GuardElementLike {
  closest?(selector: string): unknown;
  isContentEditable?: boolean;
  tagName?: string;
}

export interface GuardDocumentLike {
  querySelector?(selector: string): unknown;
}

const INACTIVE_CONTAINER_SELECTOR = ".hidden, [hidden], [inert]";
const MODAL_DIALOG_SELECTOR = '[role="dialog"][aria-modal="true"], dialog[open]';
const INTERACTIVE_BLOCK_SELECTOR = "[data-terminal-dock], [role='dialog']";

/**
 * Returns true only when `surfaceRoot` is mounted and visible (not inside
 * `.hidden`, `[hidden]`, or `[inert]`) and no modal dialog is open above it.
 */
export function isSurfaceShortcutVisible(
  surfaceRoot: GuardElementLike | null | undefined,
  doc: GuardDocumentLike | null | undefined = typeof document !== "undefined" ? document : null,
): boolean {
  if (!surfaceRoot) return false;
  if (surfaceRoot.closest?.(INACTIVE_CONTAINER_SELECTOR)) return false;
  if (doc?.querySelector?.(MODAL_DIALOG_SELECTOR)) return false;
  return true;
}

/**
 * Returns true when a global/window shortcut targeted at `surfaceRoot` is
 * allowed to fire (surface visible, not typing, not inside a terminal dock or dialog).
 */
export function isSurfaceShortcutEligible(
  surfaceRoot: GuardElementLike | null | undefined,
  target: unknown,
  doc: GuardDocumentLike | null | undefined = typeof document !== "undefined" ? document : null,
): boolean {
  if (!isSurfaceShortcutVisible(surfaceRoot, doc)) return false;
  const el = target as GuardElementLike | null | undefined;
  if (!el) return true;
  if (el.isContentEditable === true) return false;
  const tag = el.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return false;
  if (el.closest?.(INTERACTIVE_BLOCK_SELECTOR)) return false;
  return true;
}
