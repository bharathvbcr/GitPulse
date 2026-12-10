/**
 * Deep-link selection bridge for the unified Agents workspace.
 *
 * Allows legacy Mavi routes (`showMaviThread`, `composeMaviThread`), Inbox
 * routes (`requestInboxFocus`), and palette commands to select a specific item
 * or filter inside the unified master-detail Agents workspace without coupling
 * callers to component internals.
 */
import { get, writable } from "svelte/store";
import type { UnifiedAgentFilter } from "./unifiedRoster";

export interface AgentSelectionRequest {
  /** Unified item id (`mavi:<key>`, `plane:<id>`, `inbox:<thread_key>`) or null to only switch filter/compose. */
  readonly itemId: string | null;
  readonly filter?: UnifiedAgentFilter;
  readonly compose?: boolean;
  readonly seq: number;
}

const pending = writable<AgentSelectionRequest | null>(null);
let nextSeq = 0;

export const agentSelectionRequest = { subscribe: pending.subscribe };

export function requestAgentSelection(opts: {
  itemId?: string | null;
  filter?: UnifiedAgentFilter;
  compose?: boolean;
}): void {
  nextSeq += 1;
  pending.set({
    itemId: opts.itemId ?? null,
    filter: opts.filter,
    compose: opts.compose,
    seq: nextSeq,
  });
}

export function takeAgentSelection(): AgentSelectionRequest | null {
  const current = get(pending);
  if (current) pending.set(null);
  return current;
}
