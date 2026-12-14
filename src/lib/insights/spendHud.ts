import { invoke } from "../ipc/invoke";
import type { MaviSummary } from "../mavi/types";
import type { TokenTotals } from "../ledger/runTimeline";

export interface SpendOverrideLease {
  id: string;
  expires_at_utc: string;
  extra_daily_usd: number;
  extra_session_usd: number;
  session_id?: string;
  reason?: string;
}

export interface SpendBreakerConfig {
  enabled: boolean;
  daily_cap_usd: number | null;
  session_cap_usd: number | null;
  overrides?: SpendOverrideLease[];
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
  active_today?: boolean;
}

export interface SpendBreakerStatus {
  armed: boolean;
  tripped: boolean;
  daily_tripped: boolean;
  tripped_sessions: string[];
  reason?: string;
  effective_daily_cap_usd?: number;
  effective_session_cap_usd?: number;
  active_overrides?: SpendOverrideLease[];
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

export interface SpendBoostPreset {
  id: string;
  label: string;
  extraUsd: number;
  durationMinutes: number;
}

export const SPEND_BOOST_PRESETS: readonly SpendBoostPreset[] = [
  { id: "boost-5-30m", label: "+$5 / 30m", extraUsd: 5, durationMinutes: 30 },
  { id: "boost-10-60m", label: "+$10 / 1h", extraUsd: 10, durationMinutes: 60 },
  { id: "boost-25-120m", label: "+$25 / 2h", extraUsd: 25, durationMinutes: 120 },
];

export function getActiveOverrides(
  overrides: readonly SpendOverrideLease[] | undefined,
  nowMs: number = Date.now(),
): SpendOverrideLease[] {
  if (!overrides || overrides.length === 0) return [];
  return overrides.filter((lease) => {
    const exp = Date.parse(lease.expires_at_utc);
    return Number.isFinite(exp) && exp > nowMs;
  });
}

export function formatRemainingTime(
  expiresAtUtc: string,
  nowMs: number = Date.now(),
): string | null {
  const exp = Date.parse(expiresAtUtc);
  if (!Number.isFinite(exp)) return null;
  const diffSec = Math.floor((exp - nowMs) / 1000);
  if (diffSec <= 0) return null;
  const hours = Math.floor(diffSec / 3600);
  const mins = Math.floor((diffSec % 3600) / 60);
  const secs = diffSec % 60;
  if (hours > 0) return `${hours}h ${mins}m`;
  if (mins > 0) return `${mins}m ${secs}s`;
  return `${secs}s`;
}

export function computeBurnRateUsdPerHour(
  maviSummaries: readonly MaviSummary[],
  nowMs: number = Date.now(),
): number | null {
  let totalCost = 0;
  let earliestStart = Number.POSITIVE_INFINITY;
  for (const s of maviSummaries) {
    if (s.phase === "ended") continue;
    if (Number.isFinite(s.cost_usd) && s.cost_usd > 0) {
      totalCost += s.cost_usd;
    }
    if (Number.isFinite(s.started_at_ms) && s.started_at_ms > 0) {
      earliestStart = Math.min(earliestStart, s.started_at_ms);
    }
  }
  if (totalCost <= 0 || !Number.isFinite(earliestStart)) return null;
  const elapsedMs = Math.max(nowMs - earliestStart, 60_000);
  return totalCost / (elapsedMs / 3_600_000);
}

export function buildTimedOverrideLease(opts: {
  extraDailyUsd: number;
  extraSessionUsd: number;
  durationMinutes: number;
  sessionId?: string | null;
  reason?: string;
  nowMs?: number;
}): SpendOverrideLease {
  const now = opts.nowMs ?? Date.now();
  const expiresAt = new Date(now + opts.durationMinutes * 60_000).toISOString();
  const rand = Math.random().toString(36).slice(2, 8);
  const lease: SpendOverrideLease = {
    id: `ovr-${now}-${rand}`,
    expires_at_utc: expiresAt,
    extra_daily_usd: opts.extraDailyUsd,
    extra_session_usd: opts.extraSessionUsd,
  };
  if (opts.sessionId && opts.sessionId.trim()) {
    lease.session_id = opts.sessionId.trim();
  }
  if (opts.reason && opts.reason.trim()) {
    lease.reason = opts.reason.trim();
  }
  return lease;
}

export const spendApi = {
  summary: async (repoPath: string): Promise<SpendSummary> =>
    invoke<SpendSummary>("cmd_spend_summary", { repoPath }),
  saveBreakers: async (
    config: SpendBreakerConfig,
    repoPath?: string | null,
  ): Promise<SpendBreakerConfig> => {
    const trimmed = repoPath?.trim();
    if (trimmed) {
      return invoke<SpendBreakerConfig>("cmd_spend_breakers_save", {
        config,
        repoPath: trimmed,
      });
    }
    return invoke<SpendBreakerConfig>("cmd_spend_breakers_save", { config });
  },
};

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
