import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import {
  createGreenRefsStore,
  formatGreenWatermark,
  greenWatermarkDetail,
} from "./greenRefs";
import type { GreenRefStatus } from "./types";

const MAIN_REF: GreenRefStatus = {
  branch: "main",
  full_ref: "refs/gitpulse/green/main",
  verified_oid: "9f2c4a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f",
  commit_timestamp: 1_700_000_000,
  branch_tip_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  commits_ahead: 2,
};

describe("green watermark formatters", () => {
  it("formats watermark pill with distance when branch tip is ahead", () => {
    expect(formatGreenWatermark(MAIN_REF)).toBe("green 9f2c4a1 · 2 behind");
    expect(greenWatermarkDetail(MAIN_REF)).toContain("2 commits ahead");
  });

  it("formats watermark pill without behind suffix at branch tip", () => {
    const atTip: GreenRefStatus = { ...MAIN_REF, commits_ahead: 0 };
    expect(formatGreenWatermark(atTip)).toBe("green 9f2c4a1");
    expect(greenWatermarkDetail(atTip)).toContain("at branch tip");
  });
});

describe("createGreenRefsStore", () => {
  it("loads green refs keyed by branch and oid and clears on repo switch", async () => {
    const invoke = vi.fn().mockResolvedValue([MAIN_REF]);
    const store = createGreenRefsStore({ invoke: invoke as never });

    await store.load("/repo/a");
    expect(invoke).toHaveBeenCalledWith("cmd_list_green_refs", { repoPath: "/repo/a" });

    const state = get(store);
    expect(state.byBranch.main).toEqual(MAIN_REF);
    expect(state.byOid[MAIN_REF.verified_oid]).toEqual([MAIN_REF]);
    expect(state.loading).toBe(false);
    expect(state.error).toBe("");

    store.forRepo("/repo/b");
    expect(get(store).byBranch).toEqual({});
  });

  it("drops stale responses when repository changes mid-flight", async () => {
    let resolveA!: (rows: GreenRefStatus[]) => void;
    const invoke = vi.fn().mockImplementation(
      () => new Promise<GreenRefStatus[]>((resolve) => { resolveA = resolve; }),
    );
    const store = createGreenRefsStore({ invoke: invoke as never });

    const pending = store.load("/repo/a");
    store.forRepo("/repo/b");
    resolveA([MAIN_REF]);
    await pending;

    expect(get(store).byBranch).toEqual({});
  });
});
