/**
 * Lightweight reactive mirror of Mavi's startup-visible signals (tab attention
 * counts and live spend summaries).
 *
 * Kept outside `mavi/store.svelte.ts` so `ViewTabBar` and `LiveSpendHud` can
 * render on first paint without statically pulling the 50 kB Mavi store and
 * reducer into the startup bundle. `MaviBridge` (lazy-mounted after first
 * paint) keeps these stores in sync once Mavi loads.
 */
import { writable } from "svelte/store";
import type { MaviSummary } from "./types";

export interface MaviAttention {
  needsYou: number;
  failed: number;
  firstNeedsYou: string | null;
}

export const EMPTY_MAVI_ATTENTION: MaviAttention = {
  needsYou: 0,
  failed: 0,
  firstNeedsYou: null,
};

export const maviAttention = writable<MaviAttention>(EMPTY_MAVI_ATTENTION);
export const maviSummaries = writable<MaviSummary[]>([]);
