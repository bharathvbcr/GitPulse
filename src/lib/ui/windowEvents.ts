/**
 * Canonical window-level custom event names and typed dispatch/listener helpers
 * for internal Waylode modal and dialog triggers.
 */

export const WAYLODE_EVENTS = {
  diagnostics: "waylode:diagnostics",
  shortcuts: "waylode:shortcuts",
  settings: "waylode:settings",
  branchCleanup: "waylode:branch-cleanup",
} as const;

export type WaylodeEventName = (typeof WAYLODE_EVENTS)[keyof typeof WAYLODE_EVENTS];

/** Dispatches a Waylode window custom event when a target is available. */
export function dispatchWaylodeEvent(
  event: WaylodeEventName,
  target: Pick<EventTarget, "dispatchEvent"> | null | undefined =
    typeof window !== "undefined" ? window : null,
): void {
  if (!target || typeof CustomEvent === "undefined") return;
  target.dispatchEvent(new CustomEvent(event));
}

/** Subscribes to a Waylode window custom event and returns a cleanup callback. */
export function onWaylodeEvent(
  event: WaylodeEventName,
  listener: EventListener,
  target: Pick<EventTarget, "addEventListener" | "removeEventListener"> | null | undefined =
    typeof window !== "undefined" ? window : null,
): () => void {
  if (!target) return () => {};
  target.addEventListener(event, listener);
  return () => target.removeEventListener(event, listener);
}
