import { writable, type Readable } from "svelte/store";
import type { PagedForgeResult } from "../forge/client";
import { formatError } from "../ui/formatError";
import {
  formatResourceCount,
  remainingCount,
  type ResourceStatus,
} from "./formatCount";

export { formatResourceCount, remainingCount, type ResourceStatus };

export const DEFAULT_MAX_PAGES = 5;
export const DEFAULT_MAX_ITEMS = 250;

export interface RemoteResourceState<T> {
  status: ResourceStatus;
  items: T[];
  nextCursor: string | null;
  totalCount: number | null;
  truncated: boolean;
  loadingMore: boolean;
  pageCount: number;
  capReached: boolean;
  error: string | null;
  warning: string | null;
}

export interface RemoteResourceOptions<T> {
  fetchPage: (pageToken: string | null) => Promise<PagedForgeResult<T>>;
  keyOf?: (item: T) => string | number;
  maxPages?: number;
  maxItems?: number;
}

export interface RemoteResource<T> extends Readable<RemoteResourceState<T>> {
  load(): Promise<void>;
  loadMore(): Promise<void>;
  hydrate(
    page: PagedForgeResult<T>,
    options?: { warning?: string | null; error?: string | null },
  ): void;
  reset(): void;
}

export function initialRemoteResourceState<T>(): RemoteResourceState<T> {
  return {
    status: "idle",
    items: [],
    nextCursor: null,
    totalCount: null,
    truncated: false,
    loadingMore: false,
    pageCount: 0,
    capReached: false,
    error: null,
    warning: null,
  };
}

function dedupeMerge<T>(
  existing: readonly T[],
  incoming: readonly T[],
  keyOf: ((item: T) => string | number) | undefined,
  maxItems: number,
): { items: T[]; hitItemCap: boolean } {
  if (!keyOf) {
    const combined = [...existing, ...incoming];
    if (combined.length > maxItems) {
      return { items: combined.slice(0, maxItems), hitItemCap: true };
    }
    return { items: combined, hitItemCap: false };
  }
  const seen = new Set<string | number>();
  const out: T[] = [];
  for (const item of existing) {
    const key = keyOf(item);
    if (!seen.has(key)) {
      seen.add(key);
      out.push(item);
    }
  }
  for (const item of incoming) {
    if (out.length >= maxItems) {
      return { items: out, hitItemCap: true };
    }
    const key = keyOf(item);
    if (!seen.has(key)) {
      seen.add(key);
      out.push(item);
    }
  }
  return { items: out, hitItemCap: out.length >= maxItems && incoming.length > 0 };
}

/**
 * Shared paginated remote resource store enforcing:
 * - explicit `idle | loading | ready | partial | error` states
 * - client-side accumulation cap (default 5 pages / 250 items)
 * - deduplication across overlapping cursor pages
 * - preservation of loaded items + `partial` status when `loadMore()` fails
 * - stale-request protection via monotonic generation counter
 */
export function createRemoteResource<T>(
  options: RemoteResourceOptions<T>,
): RemoteResource<T> {
  const maxPages = Math.max(1, options.maxPages ?? DEFAULT_MAX_PAGES);
  const maxItems = Math.max(1, options.maxItems ?? DEFAULT_MAX_ITEMS);

  let current = initialRemoteResourceState<T>();
  let generation = 0;
  const store = writable<RemoteResourceState<T>>(current);

  function commit(next: RemoteResourceState<T>) {
    current = next;
    store.set(next);
  }

  async function load(): Promise<void> {
    const token = ++generation;
    commit({
      ...initialRemoteResourceState<T>(),
      status: "loading",
    });
    try {
      const page = await options.fetchPage(null);
      if (token !== generation) return;
      const { items, hitItemCap } = dedupeMerge([], page.items, options.keyOf, maxItems);
      const capReached = hitItemCap || 1 >= maxPages;
      const hasMore = Boolean(page.next_cursor) && !capReached;
      const truncated = Boolean(page.truncated) || Boolean(page.next_cursor) || hitItemCap;
      commit({
        status: truncated ? "partial" : "ready",
        items,
        nextCursor: hasMore ? page.next_cursor : null,
        totalCount: page.total_count ?? null,
        truncated,
        loadingMore: false,
        pageCount: 1,
        capReached: Boolean(page.next_cursor) && capReached,
        error: null,
        warning: null,
      });
    } catch (err) {
      if (token !== generation) return;
      commit({
        ...initialRemoteResourceState<T>(),
        status: "error",
        error: formatError(err),
      });
    }
  }

  async function loadMore(): Promise<void> {
    if (current.loadingMore || !current.nextCursor || current.capReached) {
      return;
    }
    if (current.pageCount >= maxPages || current.items.length >= maxItems) {
      commit({
        ...current,
        nextCursor: null,
        capReached: true,
        truncated: true,
        status: "partial",
      });
      return;
    }
    const token = generation;
    const cursor = current.nextCursor;
    commit({
      ...current,
      loadingMore: true,
      warning: null,
    });
    try {
      const page = await options.fetchPage(cursor);
      if (token !== generation) return;
      const nextPageCount = current.pageCount + 1;
      const { items, hitItemCap } = dedupeMerge(
        current.items,
        page.items,
        options.keyOf,
        maxItems,
      );
      const capReached =
        hitItemCap || nextPageCount >= maxPages || items.length >= maxItems;
      const hasMore = Boolean(page.next_cursor) && !capReached;
      const truncated = Boolean(page.truncated) || Boolean(page.next_cursor) || hitItemCap;
      commit({
        status: truncated ? "partial" : "ready",
        items,
        nextCursor: hasMore ? page.next_cursor : null,
        totalCount: page.total_count ?? current.totalCount,
        truncated,
        loadingMore: false,
        pageCount: nextPageCount,
        capReached: Boolean(page.next_cursor) && capReached,
        error: null,
        warning: null,
      });
    } catch (err) {
      if (token !== generation) return;
      commit({
        ...current,
        status: "partial",
        loadingMore: false,
        warning: formatError(err),
      });
    }
  }

  function hydrate(
    page: PagedForgeResult<T>,
    opts?: { warning?: string | null; error?: string | null },
  ): void {
    generation += 1;
    if (opts?.error && page.items.length === 0) {
      commit({
        ...initialRemoteResourceState<T>(),
        status: "error",
        error: opts.error,
      });
      return;
    }
    const { items, hitItemCap } = dedupeMerge([], page.items, options.keyOf, maxItems);
    const capReached = hitItemCap || 1 >= maxPages;
    const hasMore = Boolean(page.next_cursor) && !capReached;
    const truncated = Boolean(page.truncated) || Boolean(page.next_cursor) || hitItemCap;
    const warning = opts?.warning ?? opts?.error ?? null;
    commit({
      status: truncated || warning ? "partial" : "ready",
      items,
      nextCursor: hasMore ? page.next_cursor : null,
      totalCount: page.total_count ?? null,
      truncated,
      loadingMore: false,
      pageCount: 1,
      capReached: Boolean(page.next_cursor) && capReached,
      error: null,
      warning,
    });
  }

  function reset(): void {
    generation += 1;
    commit(initialRemoteResourceState<T>());
  }

  return {
    subscribe: store.subscribe,
    load,
    loadMore,
    hydrate,
    reset,
  };
}
