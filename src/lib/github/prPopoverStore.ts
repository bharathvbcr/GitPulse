/**
 * Shared state for the single portaled `PullRequestQuickPopover` overlay.
 *
 * Keeping one lazy host in `App.svelte` avoids duplicating `LazyMount` and
 * popover state across BranchList, WorktreesPanel, WorkView, FleetView, and
 * ViewBarGlance — saving entry-chunk bytes and ensuring mutual exclusion.
 */
import { get, writable, type Readable } from "svelte/store";
import type { PullRequestInfo } from "./types";

export interface PrPopoverRequest {
  readonly anchor: HTMLElement;
  readonly repoPath: string;
  readonly pr?: PullRequestInfo | null;
  readonly prs?: readonly PullRequestInfo[] | null;
  readonly repoLabel?: string;
  readonly readAt: number | null;
  readonly align?: "start" | "end";
  readonly insideSelector?: string;
}

const store = writable<PrPopoverRequest | null>(null);

export const prPopoverStore: Readable<PrPopoverRequest | null> = {
  subscribe: store.subscribe,
};

export function togglePullRequestPopover(
  event: MouseEvent,
  request: Omit<PrPopoverRequest, "anchor">,
): void {
  event.stopPropagation();
  const anchor = event.currentTarget as HTMLElement;
  const current = get(store);
  if (
    current &&
    current.anchor === anchor &&
    current.repoPath === request.repoPath &&
    current.pr?.number === request.pr?.number
  ) {
    store.set(null);
    return;
  }
  store.set({ ...request, anchor });
}

export function closePullRequestPopover(): void {
  store.set(null);
}
