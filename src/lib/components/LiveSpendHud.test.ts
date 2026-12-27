// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { markMainReady, resetMainReadyForTest } from "../boot/bootReady";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "LiveSpendHud.svelte"), "utf8");

afterEach(() => {
  resetMainReadyForTest();
  vi.restoreAllMocks();
});

describe("LiveSpendHud startup readiness gating", () => {
  it("gates refreshSpend behind fetchSpendSummaryWhenReady() instead of eager spendApi.summary", () => {
    const refreshMatch = source.match(/async function refreshSpend\b[\s\S]*?\n  \}/);
    expect(refreshMatch, "LiveSpendHud.svelte must define refreshSpend").toBeTruthy();
    const refreshBody = refreshMatch![0];

    expect(refreshBody).toContain("fetchSpendSummaryWhenReady(");
    expect(refreshBody).not.toContain("spendApi.summary(");
  });

  it("defers spend summary fetch until markMainReady() resolves", async () => {
    resetMainReadyForTest();
    const spendHudMod = await import("../insights/spendHud");
    const fetchWhenReady = (
      spendHudMod as {
        fetchSpendSummaryWhenReady?: (
          repoPath: string,
          isCurrent: () => boolean,
          summaryFn?: (repoPath: string) => Promise<unknown>,
        ) => Promise<unknown>;
      }
    ).fetchSpendSummaryWhenReady;

    expect(typeof fetchWhenReady).toBe("function");

    const summaryFn = vi.fn(async (repoPath: string) => ({
      repo_path: repoPath,
      period_ym: "2026-12",
      pricing_source: "bundled",
      today_cost_usd: 1.25,
      today_cost_nano_usd: 1_250_000_000,
      month_cost_usd: 12.5,
      month_cost_nano_usd: 12_500_000_000,
      total_input_tokens: 1000,
      total_output_tokens: 500,
      total_cache_read_tokens: 0,
      total_cache_creation_tokens: 0,
      sessions: [],
      breakers: { enabled: false, daily_cap_usd: null, session_cap_usd: null, enforce: false },
      breaker_status: { armed: false, tripped: false, daily_tripped: false, tripped_sessions: [] },
    }));

    const pending = fetchWhenReady!("/repo/active", () => true, summaryFn);
    await Promise.resolve();
    await Promise.resolve();

    // Must not fire before markMainReady().
    expect(summaryFn).not.toHaveBeenCalled();

    markMainReady();
    const result = await pending;
    expect(summaryFn).toHaveBeenCalledTimes(1);
    expect(summaryFn).toHaveBeenCalledWith("/repo/active");
    expect(result).toMatchObject({ repo_path: "/repo/active", today_cost_usd: 1.25 });
  });

  it("skips spendApi.summary if the request was superseded before markMainReady()", async () => {
    resetMainReadyForTest();
    const spendHudMod = await import("../insights/spendHud");
    const fetchWhenReady = (
      spendHudMod as {
        fetchSpendSummaryWhenReady?: (
          repoPath: string,
          isCurrent: () => boolean,
          summaryFn?: (repoPath: string) => Promise<unknown>,
        ) => Promise<unknown>;
      }
    ).fetchSpendSummaryWhenReady;

    expect(typeof fetchWhenReady).toBe("function");

    let current = true;
    const summaryFn = vi.fn(async () => ({}));
    const pending = fetchWhenReady!("/repo/old", () => current, summaryFn);
    await Promise.resolve();
    current = false;
    markMainReady();
    const result = await pending;

    expect(summaryFn).not.toHaveBeenCalled();
    expect(result).toBeNull();
  });
});
