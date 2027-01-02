// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { MaviSummary } from "../mavi/types";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke }));

import { computeLiveSpendHud, spendApi, SPEND_USAGE_READ_EVENT, type SpendBreakerConfig } from "./spendHud";

function mavi(overrides: Partial<MaviSummary>): MaviSummary {
  return {
    id: "m1",
    backend: "claude",
    target: { kind: "local", root: "/repo" },
    mode: "edit",
    model: null,
    effort: null,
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
  const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");

  it("is the app's work, not the page's: a hidden window would hold it back", () => {
    for (const path of ["./spendHud.ts", "../components/LiveSpendHud.svelte"]) {
      const src = read(path);
      expect(src, path).not.toContain("cmd_catch_up");
      expect(src, path).not.toMatch(/setInterval|setTimeout|createAdaptiveTimer/);
    }
    expect(read("../../../src-tauri/src/lib.rs")).toContain("insights::spend_refresh::install(");
  });

  it("the indicator reads its summary again when the app says usage was read", () => {
    expect(read("../../../src-tauri/src/insights/spend_refresh.rs")).toContain(
      `USAGE_READ_EVENT: &str = "${SPEND_USAGE_READ_EVENT}"`,
    );
    expect(read("../components/LiveSpendHud.svelte")).toMatch(
      /listen\(SPEND_USAGE_READ_EVENT, \(\) => \{\s*void refreshSpend\(repo\);/,
    );
  });
});

describe("live HUD from Manvi sessions alone", () => {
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
