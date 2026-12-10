import { get, writable } from "svelte/store";

export interface HealthFocusRequest {
  sectionId: string;
  seq: number;
}

let nextSeq = 1;
const pendingFocus = writable<HealthFocusRequest | null>(null);

/**
 * Pending Health section jump/expand request.
 *
 * Used by status-bar links (`HostLoadSegment`, `InterruptedAgentsNotice`) and
 * `HealthSummaryCard` chips so collapsed `HealthSection` disclosures expand
 * themselves before scrolling into view and receiving keyboard focus.
 */
export const healthFocusRequest = { subscribe: pendingFocus.subscribe };

export function requestHealthFocus(sectionId: string): void {
  pendingFocus.set({ sectionId, seq: nextSeq++ });
}

/**
 * Takes the pending request only when it targets `sectionId`, clearing it so a
 * later mount does not jump unexpectedly.
 */
export function takeHealthFocusFor(sectionId: string): boolean {
  const current = get(pendingFocus);
  if (!current || current.sectionId !== sectionId) return false;
  pendingFocus.set(null);
  return true;
}

export function clearHealthFocus(): void {
  pendingFocus.set(null);
}
