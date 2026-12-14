import { describe, expect, it, vi } from "vitest";
import type { MaviSummary } from "./types";

describe("mavi startupFacade", () => {
  it("returns empty defaults before registration and delegates after registerMaviStore", async () => {
    vi.resetModules();
    const {
      peekMaviStore,
      maviAttentionCounts,
      maviActiveSummaries,
      registerMaviStore,
    } = await import("./startupFacade.svelte");

    expect(peekMaviStore()).toBeNull();
    expect(maviAttentionCounts()).toEqual({ needsYou: 0, failed: 0 });
    expect(maviActiveSummaries()).toEqual([]);

    const summary = {
      id: "run-1",
      costUsd: 0.42,
    } as unknown as MaviSummary;
    const fakeStore = {
      attention: () => ({ needsYou: 2, failed: 1 }),
      records: [{ id: "run-1" }, { id: "run-2" }],
      summaryOf: (rec: { id: string }) => (rec.id === "run-1" ? summary : null),
    };

    registerMaviStore(fakeStore as unknown as Parameters<typeof registerMaviStore>[0]);

    expect(peekMaviStore()).toBe(fakeStore);
    expect(maviAttentionCounts()).toEqual({ needsYou: 2, failed: 1 });
    expect(maviActiveSummaries()).toEqual([summary]);
  });
});
