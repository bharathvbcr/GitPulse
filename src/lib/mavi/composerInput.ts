/**
 * Pure keyboard guard helpers for `MaviComposer.svelte`.
 *
 * Double-`Esc` opens the Checkpoints tab strictly when the composer is empty,
 * idle (not streaming), and no trigger menu, handoff banner, approval prompt,
 * or modal/popover dialog is open — so it never conflicts with single-`Esc`
 * dismissal or active turn interruption.
 */

export const DOUBLE_ESC_WINDOW_MS = 500;

export interface DoubleEscContext {
  readonly key: string;
  readonly metaKey?: boolean;
  readonly ctrlKey?: boolean;
  readonly altKey?: boolean;
  readonly shiftKey?: boolean;
  readonly disabled: boolean;
  readonly working: boolean;
  readonly draft: string;
  readonly attachmentCount: number;
  readonly hasActiveTrigger: boolean;
  readonly hasPendingHandoff: boolean;
  readonly pendingApprovals: number;
  readonly hasOpenDialog?: boolean;
}

export interface DoubleEscGuard {
  /**
   * Processes a keydown context at `nowMs`. Returns `true` when the second
   * `Escape` within `windowMs` should open the Checkpoints tab.
   */
  handleKeydown(ctx: DoubleEscContext, nowMs?: number): boolean;
  /** Clears any armed first-`Escape` timestamp. */
  reset(): void;
}

export function canArmDoubleEsc(ctx: DoubleEscContext): boolean {
  if (ctx.key !== "Escape") return false;
  if (ctx.metaKey || ctx.ctrlKey || ctx.altKey || ctx.shiftKey) return false;
  if (ctx.disabled || ctx.working) return false;
  if (ctx.hasActiveTrigger || ctx.hasPendingHandoff || ctx.hasOpenDialog) return false;
  if (ctx.pendingApprovals > 0) return false;
  if (ctx.draft.length > 0 || ctx.attachmentCount > 0) return false;
  return true;
}

export function createDoubleEscGuard(windowMs: number = DOUBLE_ESC_WINDOW_MS): DoubleEscGuard {
  let lastEscAt: number | null = null;

  return {
    handleKeydown(ctx: DoubleEscContext, nowMs: number = Date.now()): boolean {
      if (!canArmDoubleEsc(ctx)) {
        lastEscAt = null;
        return false;
      }
      if (lastEscAt !== null && nowMs - lastEscAt <= windowMs) {
        lastEscAt = null;
        return true;
      }
      lastEscAt = nowMs;
      return false;
    },
    reset() {
      lastEscAt = null;
    },
  };
}
