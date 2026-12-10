import type { MaviSummary } from "./types";
import type { ThreadStatus } from "./threads";

export interface MaviAttentionSnapshot {
  readonly needsYou: number;
  readonly failed: number;
  readonly firstNeedsYou: string | null;
}

export interface MaviLiveThreadSummary {
  readonly key: string;
  readonly title: string;
  readonly status: ThreadStatus;
}

/**
 * Lightweight reactive projection of Mavi state for startup chrome
 * (ViewTabBar, LiveSpendHud, TerminalPillMenu) so none of them statically
 * import `mavi/store.svelte.ts` into the initial bundle.
 *
 * `MaviBridge.svelte` mounts lazily after first paint and keeps this bridge
 * synced with `maviStore`.
 */
class MaviLiveBridge {
  attention = $state<MaviAttentionSnapshot>({ needsYou: 0, failed: 0, firstNeedsYou: null });
  summaries = $state<readonly MaviSummary[]>([]);
  liveThreads = $state<readonly MaviLiveThreadSummary[]>([]);

  publish(next: {
    attention: MaviAttentionSnapshot;
    summaries: readonly MaviSummary[];
    liveThreads: readonly MaviLiveThreadSummary[];
  }): void {
    this.attention = next.attention;
    this.summaries = next.summaries;
    this.liveThreads = next.liveThreads;
  }
}

export const maviLiveBridge = new MaviLiveBridge();
