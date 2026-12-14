import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  createRemoteResource,
  formatResourceCount,
  remainingCount,
} from "./remoteResource";
import type { PagedForgeResult } from "../forge/client";

interface Item {
  id: number;
  label: string;
}

describe("createRemoteResource", () => {
  it("transitions idle -> loading -> partial -> ready across load and loadMore with deduplication", async () => {
    const fetchPage = vi
      .fn<(token: string | null) => Promise<PagedForgeResult<Item>>>()
      .mockResolvedValueOnce({
        items: [
          { id: 1, label: "one" },
          { id: 2, label: "two" },
        ],
        next_cursor: "2",
        total_count: 3,
        truncated: true,
      })
      .mockResolvedValueOnce({
        items: [
          { id: 2, label: "two-dup" },
          { id: 3, label: "three" },
        ],
        next_cursor: null,
        total_count: 3,
        truncated: false,
      });

    const resource = createRemoteResource<Item>({
      fetchPage,
      keyOf: (item) => item.id,
    });

    expect(get(resource).status).toBe("idle");

    await resource.load();
    const afterFirst = get(resource);
    expect(afterFirst.status).toBe("partial");
    expect(afterFirst.items.map((i) => i.id)).toEqual([1, 2]);
    expect(afterFirst.nextCursor).toBe("2");
    expect(afterFirst.totalCount).toBe(3);
    expect(afterFirst.truncated).toBe(true);

    await resource.loadMore();
    const afterSecond = get(resource);
    expect(afterSecond.status).toBe("ready");
    expect(afterSecond.items.map((i) => i.id)).toEqual([1, 2, 3]);
    expect(afterSecond.nextCursor).toBeNull();
    expect(afterSecond.truncated).toBe(false);
    expect(fetchPage).toHaveBeenCalledTimes(2);
    expect(fetchPage).toHaveBeenNthCalledWith(1, null);
    expect(fetchPage).toHaveBeenNthCalledWith(2, "2");
  });

  it("preserves loaded items and surfaces warning when loadMore fails", async () => {
    const fetchPage = vi
      .fn<(token: string | null) => Promise<PagedForgeResult<Item>>>()
      .mockResolvedValueOnce({
        items: [{ id: 1, label: "one" }],
        next_cursor: "2",
        total_count: 10,
        truncated: true,
      })
      .mockRejectedValueOnce(new Error("HTTP 500 upstream error"));

    const resource = createRemoteResource<Item>({ fetchPage, keyOf: (i) => i.id });
    await resource.load();
    await resource.loadMore();

    const state = get(resource);
    expect(state.status).toBe("partial");
    expect(state.items).toHaveLength(1);
    expect(state.nextCursor).toBe("2");
    expect(state.warning).toContain("HTTP 500");
    expect(state.error).toBeNull();
  });

  it("enforces client-side maxPages and maxItems caps", async () => {
    let call = 0;
    const fetchPage = vi.fn(async (): Promise<PagedForgeResult<Item>> => {
      call += 1;
      return {
        items: [
          { id: call * 10 + 1, label: `a${call}` },
          { id: call * 10 + 2, label: `b${call}` },
        ],
        next_cursor: String(call + 1),
        total_count: 100,
        truncated: true,
      };
    });

    const resource = createRemoteResource<Item>({
      fetchPage,
      keyOf: (i) => i.id,
      maxPages: 2,
      maxItems: 50,
    });
    await resource.load();
    expect(get(resource).capReached).toBe(false);
    await resource.loadMore();
    const state = get(resource);
    expect(state.pageCount).toBe(2);
    expect(state.capReached).toBe(true);
    expect(state.nextCursor).toBeNull();

    // Subsequent loadMore is a no-op once capped.
    await resource.loadMore();
    expect(fetchPage).toHaveBeenCalledTimes(2);
  });

  it("formats counts and remaining values accurately", () => {
    expect(remainingCount(30, 114)).toBe(84);
    expect(remainingCount(30, 30)).toBeNull();
    expect(remainingCount(30, null)).toBeNull();

    expect(
      formatResourceCount({ loadedCount: 30, totalCount: 114, truncated: true }),
    ).toBe("Showing 30 of 114");
    expect(
      formatResourceCount({ loadedCount: 50, totalCount: null, truncated: true }),
    ).toBe("Showing 50+");
    expect(
      formatResourceCount({
        loadedCount: 50,
        visibleCount: 0,
        totalCount: 114,
        truncated: true,
        filtered: true,
      }),
    ).toBe("Showing 0 of 50 loaded (114 total)");
  });
});
