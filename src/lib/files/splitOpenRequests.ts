import { get, writable } from "svelte/store";

/**
 * One-shot request to open a file directly into an adjacent split editor group
 * (e.g. `Cmd+Enter` / `Ctrl+Enter` from `QuickOpenModal.svelte`).
 *
 * Follows the same bounded, expiring single-slot pattern as `pinRequests.ts`.
 */
export interface SplitOpenRequest {
  repo: string;
  path: string;
  direction: "horizontal" | "vertical";
  at: number;
}

export const SPLIT_OPEN_TTL_MS = 30_000;
const MAX_PATH = 1024;

const pending = writable<SplitOpenRequest | null>(null);

export const splitOpenRequest = { subscribe: pending.subscribe };

export function requestSplitOpen(
  repo: string,
  path: string,
  direction: "horizontal" | "vertical" = "horizontal",
  now: number = Date.now(),
): boolean {
  if (!repo || !path || path.length > MAX_PATH) return false;
  pending.set({ repo, path, direction, at: now });
  return true;
}

export function consumeSplitOpen(
  repo: string,
  now: number = Date.now(),
): SplitOpenRequest | null {
  const current = get(pending);
  if (!current) return null;
  if (now - current.at > SPLIT_OPEN_TTL_MS) {
    pending.set(null);
    return null;
  }
  if (current.repo !== repo) return null;
  pending.set(null);
  return current;
}

export function clearSplitOpenRequest(): void {
  pending.set(null);
}
