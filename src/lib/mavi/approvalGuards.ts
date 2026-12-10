import type { ToolItem } from "./types";

/**
 * Minimum time (ms) an approval card must stay mounted before global keymap
 * shortcuts (`mavi.approve` / `mavi.deny`) can act on it, preventing a late
 * card from absorbing a chord aimed at something else.
 */
export const APPROVAL_MOUNT_QUIET_MS = 400;

/**
 * Selector matching every pending-request card rendered in a Mavi timeline:
 * both tool permission cards and open/historical agent question cards.
 */
export const PENDING_REQUEST_SELECTOR = ".mavi-approval[data-request], .mavi-question[data-request]";

export interface ApprovalCardElementLike {
  closest(selector: string): unknown;
  getBoundingClientRect(): {
    width: number;
    height: number;
    top: number;
    bottom: number;
    left: number;
    right: number;
  };
}

export interface ViewportBounds {
  innerWidth: number;
  innerHeight: number;
}

/**
 * Returns true only when an approval card is allowed to answer a global keymap
 * shortcut: mounted inside the focused pane, not inside an `[inert]` subtree,
 * visible in the viewport, and past the initial mount quiet window.
 */
export function canHandleApprovalKeymap(
  cardEl: ApprovalCardElementLike | null | undefined,
  mountedAt: number,
  now: number = Date.now(),
  viewport?: ViewportBounds,
): boolean {
  if (!cardEl) return false;
  if (cardEl.closest("[inert]")) return false;
  if (!cardEl.closest('[data-pane-focused="true"]')) return false;
  if (now - mountedAt < APPROVAL_MOUNT_QUIET_MS) return false;

  const rect = cardEl.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return false;
  if (
    viewport &&
    (rect.bottom <= 0 ||
      rect.top >= viewport.innerHeight ||
      rect.right <= 0 ||
      rect.left >= viewport.innerWidth)
  ) {
    return false;
  }
  return true;
}

/**
 * Disarms Allow whenever the host withheld oversized tool input bytes so the
 * operator cannot approve a payload they could not inspect.
 */
export function isAllowDisarmed(tool: Pick<ToolItem, "approval">): boolean {
  return tool.approval?.hiddenBytes !== undefined;
}

/**
 * Picks the first off-screen open approval or question card for the composer's
 * Review action, falling back to the first open card if all are already on screen.
 */
export function findReviewTarget<T extends { dataset: { request?: string } }>(
  cards: readonly T[],
  openIds: ReadonlySet<string>,
  onScreen: ReadonlySet<string>,
): T | undefined {
  const openCards =
    openIds.size === 0 ? cards : cards.filter((el) => openIds.has(el.dataset.request ?? ""));
  return openCards.find((el) => !onScreen.has(el.dataset.request ?? "")) ?? openCards[0];
}
