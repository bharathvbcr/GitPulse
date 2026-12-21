// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Lightweight reactive facade for eager shell chrome (ViewTabBar, LiveSpendHud,
 * TerminalPillMenu) to read Mavi badge counts, live spend summaries, and active
 * threads without statically importing `store.svelte.ts` (and its reducer,
 * attachment, and client graph) into the startup bundle.
 *
 * Returns empty defaults until `maviStore` loads (via `MaviBridge`, `MaviView`,
 * or a Mavi action) and registers itself as the live source. Because the source
 * slot is reactive (`$state.raw`), every `$derived` reader automatically
 * re-evaluates and tracks `maviStore`'s `$state` fields as soon as it arrives.
 */
import type { ThreadStatus } from "./threads";
import type { MaviSummary } from "./types";

export interface MaviAttentionCounts {
  needsYou: number;
  failed: number;
  firstNeedsYou: string | null;
}

export interface MaviLiveThread {
  key: string;
  title: string;
  status: ThreadStatus;
}

export interface MaviSummarySource {
  attention(): MaviAttentionCounts;
  summaries(): MaviSummary[];
  liveThreads(): MaviLiveThread[];
}

const EMPTY_ATTENTION: MaviAttentionCounts = {
  needsYou: 0,
  failed: 0,
  firstNeedsYou: null,
};
const EMPTY_SUMMARIES: MaviSummary[] = [];
const EMPTY_LIVE_THREADS: MaviLiveThread[] = [];

class MaviSummaryFacade {
  #source = $state.raw<MaviSummarySource | null>(null);

  register(source: MaviSummarySource | null): void {
    this.#source = source;
  }

  attention(): MaviAttentionCounts {
    return this.#source ? this.#source.attention() : EMPTY_ATTENTION;
  }

  summaries(): MaviSummary[] {
    return this.#source ? this.#source.summaries() : EMPTY_SUMMARIES;
  }

  liveThreads(): MaviLiveThread[] {
    return this.#source ? this.#source.liveThreads() : EMPTY_LIVE_THREADS;
  }
}

export const maviSummary = new MaviSummaryFacade();
