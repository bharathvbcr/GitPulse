// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { createGraphStore, type InvokeFn } from "../graphStore";

interface SeenArgs {
  knownToken?: unknown;
  coarsenMode?: unknown;
  expandedSpanIds?: unknown;
}

function makePayload(id: string, token: string, supernodeCount?: number) {
  return {
    rows: [
      {
        id,
        summary: id,
        author_name: "ada",
        timestamp: 1,
        lane: 0,
        parent_ids: [],
        ...(supernodeCount
          ? {
              supernode: {
                span_id: "span:lin:1111222233334444",
                kind: "linear_run",
                commit_count: supernodeCount,
                head_commit_id: id,
                tail_commit_id: `${id}-end`,
              },
            }
          : {}),
      },
    ],
    head_id: id,
    graph_token: token,
  };
}

describe("graphStore coarsening and span expansion", () => {
  it("forwards expandedSpanIds and invalidates knownToken when expanding a supernode", async () => {
    const calls: SeenArgs[] = [];
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        calls.push({
          knownToken: args?.knownToken,
          coarsenMode: args?.coarsenMode,
          expandedSpanIds: args?.expandedSpanIds,
        });
        return (
          calls.length === 1
            ? makePayload("a", "tok-1", 10)
            : makePayload("a", "tok-2")
        ) as never;
      }
      throw new Error(`unexpected cmd: ${cmd}`);
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/repo/deep");
    await store.loadGraph("/repo/deep");

    expect(calls[0]?.coarsenMode).toBeUndefined();
    expect(calls[0]?.expandedSpanIds).toBeUndefined();

    await store.expandSpan("/repo/deep", "span:lin:1111222233334444");

    expect(calls[1]?.knownToken).toBeNull();
    expect(calls[1]?.expandedSpanIds).toEqual(["span:lin:1111222233334444"]);
    expect(get(store).expandedSpanIds).toEqual(["span:lin:1111222233334444"]);

    // Subsequent reload of the same view carries the new token and the expanded span list.
    await store.loadGraph("/repo/deep");
    expect(calls[2]?.knownToken).toBe("tok-2");
    expect(calls[2]?.expandedSpanIds).toEqual(["span:lin:1111222233334444"]);
  });

  it("switches coarsenMode between auto and off, invalidating knownToken and clearing expanded spans", async () => {
    const calls: SeenArgs[] = [];
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        calls.push({
          knownToken: args?.knownToken,
          coarsenMode: args?.coarsenMode,
          expandedSpanIds: args?.expandedSpanIds,
        });
        return makePayload("a", `tok-${calls.length}`) as never;
      }
      throw new Error(`unexpected cmd: ${cmd}`);
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/repo/deep");
    await store.loadGraph("/repo/deep");
    await store.expandSpan("/repo/deep", "span:br:aaaa");

    await store.setCoarsenMode("/repo/deep", "off");
    expect(get(store).coarsenMode).toBe("off");
    expect(get(store).expandedSpanIds).toEqual([]);
    expect(calls[2]?.knownToken).toBeNull();
    expect(calls[2]?.coarsenMode).toBe("off");
    expect(calls[2]?.expandedSpanIds).toBeUndefined();

    await store.setCoarsenMode("/repo/deep", "auto");
    expect(get(store).coarsenMode).toBe("auto");
    expect(calls[3]?.knownToken).toBeNull();
    expect(calls[3]?.coarsenMode).toBeUndefined();
  });
});
