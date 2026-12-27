// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** How long a request must have been on screen before the Allow shortcut answers it. */
export const APPROVAL_ARM_MS = 400;

export interface ApprovalGuard {
  /** The request has just appeared, or come back into view. */
  appeared(): void;
  /**
   * Whether the Allow shortcut may answer now. A press that comes too early is
   * dropped, never queued, and starts the wait again. So does a `held` key's
   * repeat: the first one can come later than the wait lasts.
   */
  admit(held?: boolean): boolean;
}

/**
 * Keeps a chord that was already on its way (meant for the last request, or for
 * the composer) from allowing a request nobody has had time to read.
 */
export function createApprovalGuard(clock: () => number = () => performance.now()): ApprovalGuard {
  let quietFrom: number | null = null;
  return {
    appeared() {
      quietFrom = clock();
    },
    admit(held = false) {
      if (quietFrom === null) return false;
      const now = clock();
      if (!held && now - quietFrom >= APPROVAL_ARM_MS) return true;
      quietFrom = now;
      return false;
    },
  };
}
