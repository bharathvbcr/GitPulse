import { beforeEach, describe, expect, it, vi } from "vitest";
import type { MaviSummary } from "../mavi/types";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke }));

import { computeLiveSpendHud, spendApi, type SpendBreakerConfig } from "./spendHud";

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
    reconnecting: false,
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

  it("asks the backend for one run's exact spend summary by session IDs", async () => {
    invoke.mockResolvedValue({ session_ids: ["run-1", "pty-1"], cost_usd: 0.42 });
    await expect(spendApi.runSummary("/work/tree", ["run-1", "pty-1"])).resolves.toEqual({
      session_ids: ["run-1", "pty-1"],
      cost_usd: 0.42,
    });
    expect(invoke).toHaveBeenCalledWith("cmd_run_spend_summary", {
      repoPath: "/work/tree",
      sessionIds: ["run-1", "pty-1"],
    });
  });

  it("saves breaker caps and returns what the backend stored", async () => {
    const config: SpendBreakerConfig = { enabled: true, daily_cap_usd: 20, session_cap_usd: null };
    invoke.mockResolvedValue({ ...config, daily_cap_usd: 25 });
    await expect(spendApi.saveBreakers(config)).resolves.toEqual({ ...config, daily_cap_usd: 25 });
    expect(invoke).toHaveBeenCalledWith("cmd_spend_breakers_save", { config });
  });

  it("forwards repoPath when saving caps, granting waivers, and revoking waivers", async () => {
    const config: SpendBreakerConfig = { enabled: true, daily_cap_usd: 30, session_cap_usd: 5 };
    invoke.mockResolvedValue(config);
    await spendApi.saveBreakers(config, "/repo");
    expect(invoke).toHaveBeenCalledWith("cmd_spend_breakers_save", { config, repoPath: "/repo" });

    const req = { repo_path: "/repo", scope: "daily" as const, duration_minutes: 30, reason: "urgent" };
    await spendApi.waiveBreaker(req);
    expect(invoke).toHaveBeenCalledWith("cmd_spend_breaker_waive", { request: req });

    await spendApi.revokeWaiver("wvr_123", "/repo");
    expect(invoke).toHaveBeenCalledWith("cmd_spend_breaker_revoke_waiver", {
      waiverId: "wvr_123",
      repoPath: "/repo",
    });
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
