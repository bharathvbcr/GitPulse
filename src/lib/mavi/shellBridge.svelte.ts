/**
 * Lightweight reactive shell bridge for Mavi state.
 *
 * Startup chrome (`App.svelte`, `ViewTabBar.svelte`, `LiveSpendHud.svelte`)
 * reads Mavi attention counts and spend summaries through here without
 * statically importing `mavi/store.svelte.ts` (~47 KB). Once Mavi activates
 * (`MaviBridge` or `MaviView` or `loadMaviStore()`), `maviStore` registers
 * itself here and reactive `$derived` readers immediately track its live state.
 */

import type { ThreadRecord, ThreadStatus } from "./threads";
import type { MaviSummary } from "./types";

export interface MaviAttentionCounts {
  needsYou: number;
  failed: number;
  firstNeedsYou: string | null;
}

export interface MaviStoreHandle {
  readonly records: ThreadRecord[];
  readonly openKey: string | null;
  readonly queues: Record<string, readonly unknown[] | undefined>;
  status(record: ThreadRecord): ThreadStatus;
  summaryOf(record: ThreadRecord): MaviSummary | null;
  attention(): MaviAttentionCounts;
}

const EMPTY_ATTENTION: MaviAttentionCounts = { needsYou: 0, failed: 0, firstNeedsYou: null };

let loaded = $state.raw<MaviStoreHandle | null>(null);
let loading: Promise<typeof import("./store.svelte")> | null = null;

export function registerMaviStore(store: MaviStoreHandle): void {
  loaded = store;
}

export function getLoadedMaviStore(): MaviStoreHandle | null {
  return loaded;
}

export function loadMaviStore(): Promise<typeof import("./store.svelte")> {
  if (!loading) {
    loading = import("./store.svelte").then((mod) => {
      registerMaviStore(mod.maviStore);
      return mod;
    });
  }
  return loading;
}

export function maviAttention(): MaviAttentionCounts {
  return loaded ? loaded.attention() : EMPTY_ATTENTION;
}

export function maviSummaries(): MaviSummary[] {
  if (!loaded) return [];
  const store = loaded;
  return store.records
    .map((r) => store.summaryOf(r))
    .filter((s): s is MaviSummary => s !== null);
}
