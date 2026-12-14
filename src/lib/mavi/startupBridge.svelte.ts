import type { MaviSummary } from "./types";

export interface MaviAttentionSnapshot {
  needsYou: number;
  failed: number;
  firstNeedsYou: string | null;
}

/**
 * Tiny reactive mirror published by `MaviBridge` once it mounts after first paint.
 *
 * Startup chrome (`ViewTabBar`, `LiveSpendHud`) reads from here instead of
 * importing `mavi/store.svelte.ts` statically, keeping the Mavi store, reducer,
 * and transport client out of the initial bundle.
 */
class MaviStartupBridge {
  attention = $state<MaviAttentionSnapshot>({ needsYou: 0, failed: 0, firstNeedsYou: null });
  summaries = $state<MaviSummary[]>([]);
}

export const maviStartupBridge = new MaviStartupBridge();
