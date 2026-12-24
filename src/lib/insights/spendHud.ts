// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { whenMainReady } from "../boot/bootReady";
import { invoke } from "../ipc/invoke";
import type { MaviSummary } from "../mavi/types";
import type { TokenTotals } from "../ledger/runTimeline";

export interface SpendBreakerConfig {
  enabled: boolean;
  daily_cap_usd: number | null;
  session_cap_usd: number | null;
}

export interface SessionSpendRow {
  session_id: string;
  agent_kind: string;
  model: string;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_creation_tokens: number;
  cost_usd: number;
  cost_nano_usd: number;
  tripped: boolean;
}

export interface SpendBreakerStatus {
  armed: boolean;
  tripped: boolean;
  daily_tripped: boolean;
  tripped_sessions: string[];
  reason?: string;
}

export interface SpendSummary {
  repo_path: string;
  period_ym: string;
  pricing_source: string;
  today_cost_usd: number;
  today_cost_nano_usd: number;
  month_cost_usd: number;
  month_cost_nano_usd: number;
  total_input_tokens: number;
  total_output_tokens: number;
  total_cache_read_tokens: number;
  total_cache_creation_tokens: number;
  sessions: SessionSpendRow[];
  breakers: SpendBreakerConfig;
  breaker_status: SpendBreakerStatus;
}

export type BudgetAlertLevel = "ok" | "warn" | "tripped";

export interface LiveSpendHudModel {
  totalTokens: number;
  costUsd: number;
  contextPercent: number | null;
  contextWindowTokens: number | null;
  alertLevel: BudgetAlertLevel;
  alertReason: string | null;
  source: "backend" | "live_sessions" | "combined";
}

export function formatUsd(amount: number): string {
  if (!Number.isFinite(amount) || amount <= 0) return "$0.00";
  if (amount < 0.01) return `$${amount.toFixed(4)}`;
  return `$${amount.toFixed(2)}`;
}

export function formatCompactTokens(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens <= 0) return "0";
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}k`;
  return String(Math.round(tokens));
}

export function inferContextWindowTokens(model: string | null | undefined): number {
  const m = (model ?? "").toLowerCase();
  if (!m) return 200_000;
  if (m.includes("1m") || m.includes("gemini-2") || m.includes("gemini-1.5") || m.includes("gpt-4.1")) {
    return 1_000_000;
  }
  if (m.includes("gpt-5") || m.includes("o3") || m.includes("o4") || m.includes("codex")) {
    return 200_000;
  }
  if (m.includes("claude") || m.includes("opus") || m.includes("sonnet") || m.includes("haiku")) {
    return 200_000;
  }
  return 200_000;
}

/**
 * Reads a cap field from the breaker form; blank means no cap. A bound
 * `<input type="number">` holds a number once edited and null once cleared,
 * not the string it started with.
 */
export function parseOptionalUsd(
  raw: string | number | null,
  label: string,
): { ok: true; value: number | null } | { ok: false; error: string } {
  const trimmed = String(raw ?? "").trim();
  if (!trimmed) return { ok: true, value: null };
  const parsed = Number(trimmed);
  if (!Number.isFinite(parsed) || parsed <= 0 || parsed > 100_000) {
    return { ok: false, error: `${label} must be a positive USD amount up to 100,000.` };
  }
  return { ok: true, value: parsed };
}

/** Fired on `window` after the breaker caps are saved, so open spend HUDs re-read them. */
export const SPEND_BREAKERS_UPDATED_EVENT = "waylode:spend-breakers-updated";

export const spendApi = {
  summary: async (repoPath: string): Promise<SpendSummary> =>
    invoke<SpendSummary>("cmd_spend_summary", { repoPath }),
  saveBreakers: async (config: SpendBreakerConfig): Promise<SpendBreakerConfig> =>
    invoke<SpendBreakerConfig>("cmd_spend_breakers_save", { config }),
};

/**
 * Waits for `cmd_main_ready` before invoking `cmd_spend_summary` so the
 * monthly ledger scan never contends with initial hydration or first paint.
 * Re-checks `isCurrent()` after waking so superseded or unmounted HUD
 * instances skip the IPC.
 */
export async function fetchSpendSummaryWhenReady(
  repoPath: string,
  isCurrent: () => boolean,
  summaryFn: (repo: string) => Promise<SpendSummary> = spendApi.summary,
): Promise<SpendSummary | null> {
  await whenMainReady();
  if (!isCurrent()) return null;
  return summaryFn(repoPath);
}

/**
 * Estimates USD cost from token totals when no explicit `costUsd` was reported.
 * Uses conservative Sonnet-class blended rates as fallback only when `reportedUsd === 0`
 * and tokens > 0.
 */
export function estimateUsdFromTokens(tokens: Pick<TokenTotals, "input" | "output" | "cacheRead" | "cacheCreation">): number {
  const inputRate = 3 / 1_000_000;
  const outputRate = 15 / 1_000_000;
  const cacheReadRate = 0.3 / 1_000_000;
  const cacheCreateRate = 3.75 / 1_000_000;
  return (
    tokens.input * inputRate +
    tokens.output * outputRate +
    tokens.cacheRead * cacheReadRate +
    tokens.cacheCreation * cacheCreateRate
  );
}

/**
 * Projects a compact live token / `$` spend / context-% HUD model from:
 * - Backend `SpendSummary` (when available from `author-w2-primary`),
 * - Live Mavi session summaries (`maviStore.summaryOf(record)`),
 * - Optional active `RunTimeline` token totals (e.g. in `RunActivity.svelte`).
 */
export function computeLiveSpendHud(input: {
  summary?: SpendSummary | null;
  maviSummaries?: readonly MaviSummary[];
  runTokens?: TokenTotals | null;
  model?: string | null;
}): LiveSpendHudModel {
  const summary = input.summary ?? null;
  const maviSummaries = input.maviSummaries ?? [];
  const runTokens = input.runTokens ?? null;

  const liveCostFromMavi = maviSummaries.reduce((acc, s) => {
    return acc + (Number.isFinite(s.cost_usd) ? s.cost_usd : 0);
  }, 0);

  const summaryTokens = summary
    ? summary.total_input_tokens +
      summary.total_output_tokens +
      summary.total_cache_read_tokens +
      summary.total_cache_creation_tokens
    : 0;
  const runTokenTotal = runTokens ? runTokens.total : 0;
  const totalTokens = Math.max(summaryTokens, runTokenTotal);

  const estimatedRunUsd =
    runTokens && runTokens.total > 0 ? estimateUsdFromTokens(runTokens) : 0;
  const summaryCost = summary ? summary.today_cost_usd : 0;
  const costUsd = Math.max(summaryCost, liveCostFromMavi, estimatedRunUsd);

  const activeModel =
    input.model ??
    maviSummaries.find((s) => s.phase !== "ended")?.model ??
    maviSummaries[0]?.model ??
    summary?.sessions[0]?.model ??
    null;
  const contextWindowTokens = activeModel || totalTokens > 0 ? inferContextWindowTokens(activeModel) : null;

  // Estimate context fill from latest session row or run tokens when available.
  const latestSession = summary?.sessions[0];
  const contextTokens = latestSession
    ? latestSession.input_tokens + latestSession.cache_read_tokens + latestSession.cache_creation_tokens
    : runTokens
      ? runTokens.input + runTokens.cacheRead + runTokens.cacheCreation
      : 0;
  const contextPercent =
    contextWindowTokens && contextTokens > 0
      ? Math.min(100, Math.round((contextTokens / contextWindowTokens) * 100))
      : null;

  let alertLevel: BudgetAlertLevel = "ok";
  let alertReason: string | null = null;
  if (summary?.breaker_status.tripped) {
    alertLevel = "tripped";
    alertReason = summary.breaker_status.reason ?? "Spend circuit breaker tripped";
  } else if (
    summary?.breakers.enabled &&
    summary.breakers.daily_cap_usd &&
    costUsd >= summary.breakers.daily_cap_usd * 0.8
  ) {
    alertLevel = "warn";
    alertReason = `Daily spend at ${Math.round((costUsd / summary.breakers.daily_cap_usd) * 100)}% of ${formatUsd(summary.breakers.daily_cap_usd)} cap`;
  } else if (contextPercent !== null && contextPercent >= 85) {
    alertLevel = "warn";
    alertReason = `Context window ${contextPercent}% full`;
  }

  const source =
    summary && (maviSummaries.length > 0 || runTokens)
      ? "combined"
      : summary
        ? "backend"
        : "live_sessions";

  return {
    totalTokens,
    costUsd,
    contextPercent,
    contextWindowTokens,
    alertLevel,
    alertReason,
    source,
  };
}
