/**
 * Which restored background tab takes its session over next, when nobody has
 * asked to see it yet.
 *
 * A reload restores every tab but the shown ones lazily (`deferredTabs`): all of
 * them attaching at once would put a terminal, a watch and an output stream for
 * each of 17+ sessions on a page that is still starting. The cost of laziness
 * is paid at the first show instead: construct, attach and the replayed output
 * all land after the tab is already on screen, which is a blank pane. This
 * takes the same step ahead of time, one tab at a time and only while the page
 * is idle, so the tab a user opens next is already painted.
 *
 * Everything here is a decision; the caller owns the timers and the takeover.
 */

import { PREWARM_TABS } from "../resourceBudgets";

/**
 * The most tabs warmed ahead of a show per page load on any host; the rest stay
 * lazy, so memory stays bounded. What a given host may warm is
 * `prewarmTabLimit` (`resourceBudgets.ts`), never more than this.
 */
export const PREWARM_MAX = Math.max(...Object.values(PREWARM_TABS));
/** Quiet time before the first warm-up, so the shown tabs finish starting first. */
export const PREWARM_START_DELAY_MS = 1500;
/** Quiet time between two warm-ups. */
export const PREWARM_GAP_MS = 300;
/** How long an idle callback may be postponed before it runs anyway. */
export const PREWARM_IDLE_TIMEOUT_MS = 2000;

export interface PrewarmInput {
  /** Every tab id in strip order. */
  readonly order: readonly string[];
  readonly activeId: string | null;
  /** Restored tabs that have not taken their session over. */
  readonly deferred: ReadonlySet<string>;
  /** How many tabs this page has already warmed. */
  readonly warmed: number;
  /** A warmed tab is still starting: one at a time. */
  readonly busy: boolean;
  /** Warm no more than this many in a page's life. */
  readonly max?: number;
}

/**
 * The deferred tab to take over next: the one nearest the active tab in the
 * strip (the one a user is likeliest to open), the earlier of two equally
 * near. `null` when nothing should be warmed now.
 */
export function nextPrewarm(input: PrewarmInput): string | null {
  const max = input.max ?? PREWARM_MAX;
  if (input.busy || input.warmed >= max || input.deferred.size === 0) return null;
  const anchor = input.activeId === null ? -1 : input.order.indexOf(input.activeId);
  let best: string | null = null;
  let bestDistance = Number.POSITIVE_INFINITY;
  input.order.forEach((id, index) => {
    if (!input.deferred.has(id)) return;
    const distance = anchor < 0 ? index : Math.abs(index - anchor);
    if (distance < bestDistance) {
      best = id;
      bestDistance = distance;
    }
  });
  return best;
}

/** Runs `run` once the page is idle, after at least `delayMs`; returns the cancel. */
export function whenIdle(run: () => void, delayMs: number): () => void {
  let idleHandle: number | null = null;
  let cancelled = false;
  const timer = setTimeout(() => {
    if (cancelled) return;
    if (typeof requestIdleCallback === "function") {
      idleHandle = requestIdleCallback(
        () => {
          idleHandle = null;
          if (!cancelled) run();
        },
        { timeout: PREWARM_IDLE_TIMEOUT_MS },
      );
    } else {
      run();
    }
  }, delayMs);
  return () => {
    cancelled = true;
    clearTimeout(timer);
    if (idleHandle !== null && typeof cancelIdleCallback === "function")
      cancelIdleCallback(idleHandle);
  };
}

/** A warmed tab that has not settled by now stops counting as busy (a tab parked on a prompt never starts). */
export const PREWARM_SETTLE_MAX_MS = 8000;

/** The states of `tabStatuses` that mean a started session has finished starting, one way or another. */
const SETTLED_STATUSES: ReadonlySet<string> = new Set(["running", "exited", "error"]);

/** What a whole page has warmed, across every terminal panel it mounts: the bound is per page, not per panel. */
export interface PageWarmCount {
  count: number;
}

/** The count the app's panels share; a ledger made without one counts alone. */
export const pageWarmCount: PageWarmCount = { count: 0 };

/**
 * What this page has warmed and what is still starting.
 *
 * Takeover and the record of it are one call (`begin`), so a caller cannot
 * take a tab over without it counting against the bound and the one-at-a-time
 * gate. A warmed tab stays `settling` from its takeover until its session
 * reports a settled status, it is gone, or `PREWARM_SETTLE_MAX_MS` passes:
 * while it settles its pane is laid out (invisible) so the attach measures a
 * real grid, and afterwards it is hidden again like any background tab.
 */
export function createPrewarmLedger(max: number = PREWARM_MAX, page: PageWarmCount = { count: 0 }) {
  const warmed = new Set<string>();
  const settling = new Map<string, number>();
  return {
    /** The next tab to warm, or null: bounded by the page's count against `input.max` (else `max`) and one at a time. */
    plan(input: Omit<PrewarmInput, "warmed" | "busy">): string | null {
      return nextPrewarm({
        ...input,
        warmed: page.count,
        busy: settling.size > 0,
        max: input.max ?? max,
      });
    },
    /** Takes `id` over and records it, in that order, as one step. */
    begin(id: string, now: number, takeOver: (id: string) => void): void {
      if (!warmed.has(id)) page.count += 1;
      warmed.add(id);
      settling.set(id, now);
      takeOver(id);
    },
    /**
     * Ends the settling of every tab whose status is settled, that is gone, or
     * that has been settling too long; returns the ids released.
     */
    settle(
      now: number,
      statusOf: (id: string) => string | undefined,
      exists: (id: string) => boolean,
    ): string[] {
      const released: string[] = [];
      for (const [id, since] of settling) {
        const status = statusOf(id);
        if (
          !exists(id) ||
          (status !== undefined && SETTLED_STATUSES.has(status)) ||
          now - since >= PREWARM_SETTLE_MAX_MS
        ) {
          settling.delete(id);
          released.push(id);
        }
      }
      return released;
    },
    isSettling: (id: string) => settling.has(id),
    settlingIds: (): string[] => [...settling.keys()],
    warmedCount: () => warmed.size,
  };
}
