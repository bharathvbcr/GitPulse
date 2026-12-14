/**
 * Thin startup facade for Mavi state.
 *
 * Startup chrome (`ViewTabBar`, `LiveSpendHud`) only needs live attention
 * counts and active spend summaries. Keeping this tiny rune registry separate
 * from `store.svelte.ts` lets `MaviBridge` and the full Mavi reducer/client
 * load asynchronously via `LazyMount` after first paint.
 */
import type { MaviSummary } from "./types";
import type { maviStore } from "./store.svelte";

type MaviStore = typeof maviStore;

let runtime = $state.raw<MaviStore | null>(null);

/** Called by `src/lib/mavi/store.svelte.ts` once its chunk loads. */
export function registerMaviStore(store: MaviStore): void {
  runtime = store;
}

/** Returns the loaded Mavi store without forcing its chunk to load. */
export function peekMaviStore(): MaviStore | null {
  return runtime;
}

/** Reactive attention badge counts (`{ needsYou: 0, failed: 0 }` until Mavi loads). */
export function maviAttentionCounts(): { needsYou: number; failed: number } {
  return runtime ? runtime.attention() : { needsYou: 0, failed: 0 };
}

/** Reactive active Mavi spend summaries (`[]` until Mavi loads). */
export function maviActiveSummaries(): MaviSummary[] {
  if (!runtime) return [];
  const store = runtime;
  return store.records
    .map((record) => store.summaryOf(record))
    .filter((summary): summary is MaviSummary => summary !== null);
}
