// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MaviSummary } from "../mavi/types";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke }));

import { computeLiveSpendHud, spendApi, startSpendCatchUp, type SpendBreakerConfig } from "./spendHud";

function mavi(overrides: Partial<MaviSummary>): MaviSummary {
  return {
    id: "m1",
    backend: "claude",
    target: { kind: "local", root: "/repo" },
    mode: "edit",
    model: null,
    phase: "working",
    conversation_id: null,
    pending: 0,
    turns: 1,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 0,
    last_activity_ms: 0,
    exit: null,
    exit_ok: false,
    last_turn: null,
    thread_key: null,
    parent_key: null,
    launcher_id: null,
    ...overrides,
  };
}

describe("spendApi", () => {
  beforeEach(() => invoke.mockReset());

  it("asks the backend for one repository's spend summary", async () => {
    invoke.mockResolvedValue({ repo_path: "/repo" });
    await expect(spendApi.summary("/repo")).resolves.toEqual({ repo_path: "/repo" });
    expect(invoke).toHaveBeenCalledWith("cmd_spend_summary", { repoPath: "/repo" });
  });

  it("saves breaker caps and returns what the backend stored", async () => {
    const config: SpendBreakerConfig = { enabled: true, daily_cap_usd: 20, session_cap_usd: null, enforce: false };
    invoke.mockResolvedValue({ ...config, daily_cap_usd: 25 });
    await expect(spendApi.saveBreakers(config)).resolves.toEqual({ ...config, daily_cap_usd: 25 });
    expect(invoke).toHaveBeenCalledWith("cmd_spend_breakers_save", { config });
  });
});

describe("reading usage while the caps stop agents", () => {
  afterEach(() => vi.useRealTimers());

  it("catches up every minute, then refreshes, even after a failed pass, until stopped", async () => {
    vi.useFakeTimers();
    invoke.mockReset();
    invoke.mockResolvedValueOnce({}).mockRejectedValueOnce(new Error("busy"));
    const refresh = vi.fn();
    const stop = startSpendCatchUp("/repo", refresh);
    expect(invoke).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(invoke).toHaveBeenCalledWith("cmd_catch_up", { repoPath: "/repo" });
    expect(refresh).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(refresh).toHaveBeenCalledTimes(2);
    stop();
    await vi.advanceTimersByTimeAsync(180_000);
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it("runs in the indicator only while enforcing", () => {
    const src = readFileSync(new URL("../components/LiveSpendHud.svelte", import.meta.url), "utf8");
    expect(src).toContain("summary.breakers.enabled && summary.breakers.enforce");
    expect(src).toContain('if (!repo || !enforcing || variant === "terminal" || !isTauri()) return;');
  });
});

describe("live HUD from Mavi sessions alone", () => {
  it("sums finite session costs and takes the model of the first live session", () => {
    const hud = computeLiveSpendHud({
      maviSummaries: [
        mavi({ id: "a", phase: "ended", model: "gemini-2.5-pro", cost_usd: 0.5 }),
        mavi({ id: "b", phase: "working", model: "claude-sonnet-4", cost_usd: 1.25 }),
        mavi({ id: "c", phase: "working", model: "gpt-5", cost_usd: Number.NaN }),
      ],
    });
    expect(hud.costUsd).toBe(1.75);
    // The running Claude session decides the window, not the ended Gemini one.
    expect(hud.contextWindowTokens).toBe(200_000);
    expect(hud.source).toBe("live_sessions");
    expect(hud.alertLevel).toBe("ok");
  });

  it("falls back to the first session's model when every session has ended", () => {
    const hud = computeLiveSpendHud({
      maviSummaries: [mavi({ id: "a", phase: "ended", model: "gemini-2.5-pro", cost_usd: 0 })],
    });
    expect(hud.contextWindowTokens).toBe(1_000_000);
  });
});
