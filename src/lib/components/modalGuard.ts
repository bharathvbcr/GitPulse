// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { isDialogEscape } from "../keyboard/dialogEscape";

/**
 * Shared dismiss gate for modals with a long-running operation.
 *
 * Backdrop clicks, Escape, and the Cancel button all funnel through the same
 * `onClose` callback; once the operation starts, that callback is disabled
 * (matching the disabled Cancel button) so a stray click or key cannot tear
 * down a modal whose work is still in flight — cloning a repo, mid-rebase.
 */
export function guardedDismiss(busy: boolean, onClose?: () => void): void {
  if (busy) return;
  onClose?.();
}

/**
 * Escape and scrim clicks for a modal that draws its own scrim, as `Dialog`
 * does it: the Escape of an IME composition is not one, and a press that began
 * inside the card (selecting text) and ended on the scrim does not close it.
 * Put the handlers on the scrim element. The keys stop here, so a modal opened
 * over another closes alone.
 */
export function modalDismiss(close: () => void) {
  let pressedOnScrim = false;
  return {
    onpointerdown(event: Pick<PointerEvent, "target" | "currentTarget">): void {
      pressedOnScrim = event.target === event.currentTarget;
    },
    onclick(event: Pick<MouseEvent, "target" | "currentTarget">): void {
      const hit = pressedOnScrim && event.target === event.currentTarget;
      pressedOnScrim = false;
      if (hit) close();
    },
    onkeydown(event: Pick<KeyboardEvent, "key" | "isComposing" | "keyCode" | "preventDefault" | "stopPropagation">): void {
      if (!isDialogEscape(event)) return;
      event.preventDefault();
      event.stopPropagation();
      close();
    },
  };
}
